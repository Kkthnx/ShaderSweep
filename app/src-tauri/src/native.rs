//! The Win32 calls the app needs.

use std::ffi::{c_void, OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NOT_FOUND,
    ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileDispositionInfo, FileDispositionInfoEx, FindClose, FindFirstFileW,
    GetDiskFreeSpaceExW, GetFinalPathNameByHandleW, GetLongPathNameW, MoveFileExW,
    SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_BASIC_INFO, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, MOVEFILE_DELAY_UNTIL_REBOOT, VOLUME_NAME_DOS, WIN32_FIND_DATAW,
};

use crate::fsutil::{is_inside, plain};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
    RM_PROCESS_INFO,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Classic Win32 calls stop at 260 characters unless the path carries the
/// `\\?\` prefix. Rust's own file calls add it themselves, but a direct call
/// such as `MoveFileExW` does not, so a deep file could be deleted when free
/// yet never queued when locked.
fn long_form(path: &Path) -> PathBuf {
    let text = path.as_os_str();
    if text.len() < 260 || text.to_string_lossy().starts_with(r"\\") {
        return path.to_path_buf();
    }
    let mut long = OsString::from(r"\\?\");
    long.push(text);
    PathBuf::from(long)
}

/// Queues a file the display driver holds open for deletion at the next boot.
///
/// A few `.nvph` index files are mapped by the kernel mode driver itself, so
/// no process or service can release them while Windows is running. This is
/// the same mechanism installers use, and it needs administrator rights
/// because the queue lives in HKLM.
///
/// The destination is a real null pointer. Passing an empty string instead
/// fails with ERROR_PATH_NOT_FOUND.
pub fn delete_on_reboot(path: &Path) -> bool {
    let from = wide(long_form(path).as_os_str());
    // SAFETY: `from` is a valid, nul terminated UTF-16 buffer that outlives
    // the call, and a null destination is the documented way to ask for a
    // delete.
    unsafe { MoveFileExW(from.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) != 0 }
}

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Opens the entry at `path` itself. A link is opened as the link, never as
/// what it points to, and folders open too.
fn open_no_follow(path: &Path, access: u32) -> io::Result<File> {
    fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// Where an open entry really is, with every folder above it resolved, and
/// without the `\\?\` prefix.
fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 300];
    loop {
        // SAFETY: the handle is open for the life of `file`, and the buffer
        // pointer and length describe `buf` exactly.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        } as usize;
        if len == 0 {
            let error = io::Error::last_os_error();
            // Another program deleted the file after it was opened here, so
            // it has no name left. Seen in about 1 of 1,000 runs of a test
            // that races a delete, more on a slower machine. It is gone, not
            // stuck.
            if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            // The entry is open, so it exists. Windows answers path not found
            // when its volume has no drive letter or folder the mount manager
            // knows, as on some RAM disks and virtual drives. Every check here
            // compares drive letter paths, so such a place is refused rather
            // than named another way, and it must not read as already gone.
            if error.raw_os_error() == Some(ERROR_PATH_NOT_FOUND as i32) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "the volume has no drive letter Windows can name",
                ));
            }
            return Err(error);
        }
        // Too small a buffer returns the size needed, nul included.
        if len < buf.len() {
            buf.truncate(len);
            return Ok(plain(Path::new(&OsString::from_wide(&buf))));
        }
        buf.resize(len, 0);
    }
}

/// The real place of a folder that is about to be emptied. A folder that is
/// itself a link is refused, and so is one reached through a link anywhere
/// above it. The folder was checked against the allow list at its real place
/// when the scan resolved it. A parent swapped for a junction since then
/// would move the whole clean somewhere that was never checked, so the
/// folder must still be where its own name says.
pub fn real_folder(path: &Path) -> io::Result<PathBuf> {
    let file = open_no_follow(path, FILE_READ_ATTRIBUTES)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_dir() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let real = final_path(&file)?;
    if !same_place(&real, &long_name(path)?) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    Ok(real)
}

/// `path` with every short 8.3 name spelled out. Unlike the final path this
/// follows no links, so the two differ only when a link lies on the way.
fn long_name(path: &Path) -> io::Result<PathBuf> {
    let wide_path = wide(long_form(path).as_os_str());
    let mut buf = vec![0u16; 300];
    loop {
        // SAFETY: `wide_path` is nul terminated, and the length passed is the
        // buffer's real length.
        let len =
            unsafe { GetLongPathNameW(wide_path.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) }
                as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < buf.len() {
            buf.truncate(len);
            return Ok(plain(Path::new(&OsString::from_wide(&buf))));
        }
        buf.resize(len, 0);
    }
}

/// The same folder, ignoring case and a trailing separator, as Windows does.
fn same_place(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

/// The reparse tag of the entry at `path` itself, or 0 when it is not a
/// reparse point.
///
/// Read from the folder listing, which never opens the entry. A reparse point
/// with a tag no running driver handles was seen to refuse even a no-follow
/// open, and its tag must still be known to tell a link from data.
pub fn reparse_tag(path: &Path) -> io::Result<u32> {
    let name = wide(long_form(path).as_os_str());
    // SAFETY: an all zero WIN32_FIND_DATAW is a valid value of plain data.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is nul terminated and `data` is valid for writes. A
    // Windows file name cannot hold a wildcard, so this finds only `path`.
    let find = unsafe { FindFirstFileW(name.as_ptr(), &mut data) };
    if find == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `find` is the valid search handle opened just above.
    unsafe { FindClose(find) };
    Ok(
        if data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            data.dwReserved0
        } else {
            0
        },
    )
}

/// Another program has marked the entry deleted and not let go of it yet.
/// Such an entry refuses even an open to read its attributes, which a
/// running program's file or a file the user may not delete still allows.
pub fn delete_pending(path: &Path) -> bool {
    matches!(
        open_no_follow(path, FILE_READ_ATTRIBUTES),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied
    )
}

/// Where the entry at `path` really is, if that is inside `root`. Reading
/// attributes is never blocked by another program holding the file, so this
/// answers for locked files too.
pub fn located_inside(path: &Path, root: &Path) -> Option<PathBuf> {
    let file = open_no_follow(path, FILE_READ_ATTRIBUTES).ok()?;
    let real = final_path(&file).ok()?;
    is_inside(&real, root).then_some(real)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delete {
    Done,
    /// The entry resolved to a place outside the folder being cleared, so a
    /// folder above it was swapped for a link after the walk listed it.
    Outside,
}

/// Deletes the file, link or empty folder at `path`, but only once the open
/// handle proves it lies inside `root`.
///
/// A delete by path looks the path up again, so a folder swapped for a link
/// between the walk and the delete would steer it anywhere. Checking and
/// deleting through one handle leaves no gap to swap anything in.
pub fn delete_inside(path: &Path, root: &Path) -> io::Result<Delete> {
    delete_inside_with(path, root, false)
}

fn delete_inside_with(path: &Path, root: &Path, legacy: bool) -> io::Result<Delete> {
    let wanted = DELETE | FILE_READ_ATTRIBUTES;
    // Write access to attributes is only needed to clear read only on older
    // Windows, so a file that refuses it is still deleted without.
    let file = match open_no_follow(path, wanted | FILE_WRITE_ATTRIBUTES) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => open_no_follow(path, wanted)?,
        other => other?,
    };
    if !is_inside(&final_path(&file)?, root) {
        return Ok(Delete::Outside);
    }
    if !legacy {
        match mark_deleted(&file) {
            Err(e)
                if matches!(
                    e.raw_os_error().map(|c| c as u32),
                    Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION)
                ) => {}
            done => return done.map(|()| Delete::Done),
        }
    }
    mark_deleted_legacy(&file).map(|()| Delete::Done)
}

fn set_info<T>(file: &File, class: i32, info: &T) -> io::Result<()> {
    // SAFETY: `info` is the structure `class` names, valid for the call, and
    // the handle is open for the life of `file`.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            class,
            (info as *const T).cast::<c_void>(),
            std::mem::size_of::<T>() as u32,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The name goes at once and read only files go too. Needs Windows 10 1809
/// or later and NTFS.
fn mark_deleted(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    set_info(file, FileDispositionInfoEx, &info)
}

/// For older Windows and for FAT and exFAT drives, where a Steam library may
/// live. Read only has to be cleared by hand first.
fn mark_deleted_legacy(file: &File) -> io::Result<()> {
    let attributes = file.metadata()?.file_attributes();
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        let cleared = attributes & !FILE_ATTRIBUTE_READONLY;
        // Zero times mean leave them as they are. Zero attributes would too,
        // so a file with none left is set to normal instead.
        let basic = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: if cleared == 0 {
                FILE_ATTRIBUTE_NORMAL
            } else {
                cleared
            },
        };
        set_info(file, FileBasicInfo, &basic)?;
    }
    let marked = set_info(
        file,
        FileDispositionInfo,
        &FILE_DISPOSITION_INFO { DeleteFile: true },
    );
    if marked.is_err() && attributes & FILE_ATTRIBUTE_READONLY != 0 {
        // The file stays, so it keeps the read only flag its owner set.
        let restore = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: 0,
            ChangeTime: 0,
            FileAttributes: attributes,
        };
        let _ = set_info(file, FileBasicInfo, &restore);
    }
    marked
}

/// When Windows last started, in seconds since the Unix epoch. A restart
/// resets the uptime counter, so this moves forward after one.
pub fn boot_time_secs() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // SAFETY: takes no arguments and only reads the uptime counter.
    let uptime = unsafe { GetTickCount64() } / 1000;
    now.saturating_sub(uptime)
}

pub fn is_admin() -> bool {
    // SAFETY: takes no arguments and only reads the current token.
    unsafe { IsUserAnAdmin() != 0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disk {
    pub free: u64,
    pub total: u64,
}

/// Free and total space of the drive that holds `path`.
pub fn disk_space(path: &Path) -> Option<Disk> {
    let dir = wide(path.as_os_str());
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: `dir` is nul terminated and the three out pointers are valid
    // for the duration of the call.
    let ok = unsafe { GetDiskFreeSpaceExW(dir.as_ptr(), &mut free, &mut total, &mut total_free) };
    (ok != 0).then_some(Disk { free, total })
}

/// Names of the programs that currently hold any of `paths` open.
///
/// Uses the Windows Restart Manager, the same service installers use to find
/// out which apps to close. A file held by the kernel mode driver reports
/// nothing here, which is itself a useful answer.
pub fn holders(paths: &[PathBuf]) -> Vec<String> {
    if paths.is_empty() {
        return Vec::new();
    }

    let mut names: Vec<String> = Vec::new();
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];

    // SAFETY: every pointer handed to the Restart Manager points at a buffer
    // that lives until the matching `RmEndSession`, and the session handle is
    // only used between a successful start and that end.
    unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
            return names;
        }

        let files: Vec<Vec<u16>> = paths.iter().take(32).map(|p| wide(p.as_os_str())).collect();
        let pointers: Vec<*const u16> = files.iter().map(|f| f.as_ptr()).collect();

        if RmRegisterResources(
            session,
            pointers.len() as u32,
            pointers.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        ) == 0
        {
            let (mut needed, mut count, mut reasons) = (0u32, 0u32, 0u32);
            let first = RmGetList(
                session,
                &mut needed,
                &mut count,
                std::ptr::null_mut(),
                &mut reasons,
            );

            if (first == 0 || first == ERROR_MORE_DATA) && needed > 0 {
                let mut info: Vec<RM_PROCESS_INFO> = vec![std::mem::zeroed(); needed as usize];
                count = needed;
                if RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    info.as_mut_ptr(),
                    &mut reasons,
                ) == 0
                {
                    for item in info.iter().take(count as usize) {
                        let len = item
                            .strAppName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(item.strAppName.len());
                        let name = String::from_utf16_lossy(&item.strAppName[..len]);
                        if !name.is_empty() && !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
            }
        }

        RmEndSession(session);
    }

    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn the_boot_time_is_in_the_past_and_not_absurd() {
        let boot = boot_time_secs();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert!(boot < now, "Windows started before now");
        assert!(now - boot < 3 * 365 * 86_400, "uptime of years is a bug");
    }

    #[test]
    fn reports_free_space_for_the_system_drive() {
        let disk = disk_space(Path::new(r"C:\")).expect("C: should answer");
        assert!(disk.total > 0 && disk.free <= disk.total);
    }

    #[test]
    fn names_the_program_that_holds_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("held.bin");
        fs::write(&path, b"x").unwrap();
        let _guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();

        let names = holders(&[path]);
        assert!(!names.is_empty(), "the test process holds this file");
    }

    #[test]
    fn only_long_paths_get_the_long_prefix() {
        let short = Path::new(r"C:\Users\a\AppData\Local\NVIDIA\DXCache\x.nvph");
        assert_eq!(long_form(short), short);

        let deep = format!(r"C:\{}\x.nvph", "d".repeat(300));
        assert_eq!(
            long_form(Path::new(&deep)),
            PathBuf::from(format!(r"\\?\{deep}"))
        );

        let already = format!(r"\\?\C:\{}", "d".repeat(300));
        assert_eq!(long_form(Path::new(&already)), PathBuf::from(&already));
    }

    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success();
        assert!(made, "could not create the test junction");
    }

    fn read_only(path: &Path) {
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(path, perms).unwrap();
    }

    #[test]
    fn deletes_a_read_only_file_inside_the_folder_both_ways() {
        let dir = tempfile::tempdir().unwrap();
        let root = real_folder(dir.path()).unwrap();
        for (name, legacy) in [("new.bin", false), ("old.bin", true)] {
            let path = root.join(name);
            fs::write(&path, b"x").unwrap();
            read_only(&path);
            assert_eq!(
                delete_inside_with(&path, &root, legacy).unwrap(),
                Delete::Done,
                "{name}"
            );
            assert!(!path.exists(), "{name}");
        }
    }

    #[test]
    fn refuses_a_file_reached_through_a_swapped_folder() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("precious");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"x").unwrap();
        let root = dir.path().join("DXCache");
        fs::create_dir_all(&root).unwrap();
        let root = real_folder(&root).unwrap();

        // What a walk would see after `sub` was swapped for a junction.
        junction(&root.join("sub"), &outside);
        let through = root.join("sub").join("keep.txt");

        assert_eq!(delete_inside(&through, &root).unwrap(), Delete::Outside);
        assert!(outside.join("keep.txt").exists());
        assert_eq!(located_inside(&through, &root), None);
    }

    #[test]
    fn removes_a_link_itself_and_not_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("precious");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"x").unwrap();
        let root = dir.path().join("DXCache");
        fs::create_dir_all(&root).unwrap();
        let root = real_folder(&root).unwrap();
        let link = root.join("link");
        junction(&link, &outside);

        assert_eq!(delete_inside(&link, &root).unwrap(), Delete::Done);
        assert!(fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn a_folder_that_is_a_link_is_not_a_real_folder() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("t");
        fs::create_dir_all(&target).unwrap();
        let link = dir.path().join("DXCache");
        junction(&link, &target);
        assert!(real_folder(&link).is_err());
        assert!(real_folder(&target).is_ok());
    }

    #[test]
    fn reads_the_tag_of_the_entry_itself() {
        let dir = tempfile::tempdir().unwrap();
        let plain_file = dir.path().join("plain.bin");
        fs::write(&plain_file, b"x").unwrap();
        assert_eq!(reparse_tag(&plain_file).unwrap(), 0);

        let link = dir.path().join("link");
        junction(&link, dir.path());
        assert_eq!(reparse_tag(&link).unwrap(), 0xA000_0003, "a mount point");
        assert!(reparse_tag(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_locked_file_is_still_located() {
        let dir = tempfile::tempdir().unwrap();
        let root = real_folder(dir.path()).unwrap();
        let path = root.join("held.nvph");
        fs::write(&path, b"x").unwrap();
        let _guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert_eq!(located_inside(&path, &root), Some(path.clone()));
        assert!(delete_inside(&path, &root).is_err(), "held files stay");
    }

    #[test]
    fn a_free_file_has_no_holders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("free.bin");
        fs::write(&path, b"x").unwrap();
        assert!(holders(&[path]).is_empty());
        assert!(holders(&[]).is_empty());
    }
}
