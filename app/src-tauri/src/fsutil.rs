//! Small filesystem helpers. None of them follow links, so a junction placed
//! inside a cache folder can never steer a scan or a delete somewhere else.

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::native;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// The tag bit that says a reparse point stands for another name, as
/// symlinks, junctions and mount points do.
const IO_REPARSE_TAG_NAME_SURROGATE: u32 = 0x2000_0000;

/// True for any reparse point. Used where only a plain folder is trusted,
/// such as a cache folder itself.
pub fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// True for a symlink, junction, mount point or any other reparse point that
/// stands for another name. Such an entry is never walked through or sized,
/// only removed as itself.
///
/// Other reparse points, such as OneDrive placeholders and deduplicated
/// files, hold their own data, so they are plain files and folders here and
/// are still deleted only through a handle that does not follow them. A tag
/// that cannot be read counts as a link, which is the cautious answer.
pub fn is_link(path: &Path, meta: &fs::Metadata) -> bool {
    is_reparse(meta) && native::reparse_tag(path).map_or(true, is_name_surrogate)
}

fn is_name_surrogate(tag: u32) -> bool {
    tag & IO_REPARSE_TAG_NAME_SURROGATE != 0
}

/// Read from the attribute itself, so a folder counts as a folder whatever
/// its reparse tag.
pub fn is_folder(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
}

/// Bytes deleting the file gives back. A cloud or archived file whose data is
/// not on this PC frees nothing, whatever size it reports.
pub fn local_len(meta: &fs::Metadata) -> u64 {
    let remote = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if meta.file_attributes() & remote != 0 {
        0
    } else {
        meta.len()
    }
}

/// `path` without the `\\?\` prefix Windows puts on resolved paths, so it
/// compares and displays like the paths the providers build. A path that is
/// not valid Unicode is returned as it is.
pub fn plain(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{share}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// True when `child` lies somewhere below `root`, never `root` itself.
/// Both are expected to be resolved already. Case is ignored the way NTFS
/// ignores it for the names this app deals with.
pub fn is_inside(child: &Path, root: &Path) -> bool {
    let child: Vec<_> = child.components().collect();
    let root: Vec<_> = root.components().collect();
    child.len() > root.len()
        && child.iter().zip(&root).all(|(c, r)| {
            c.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&r.as_os_str().to_string_lossy())
        })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub bytes: u64,
    pub files: u64,
}

/// Which files in a folder a clean is allowed to remove. The scan and the
/// clean share this, so the size shown is the size that can really go.
#[derive(Debug, Default, Clone, Copy)]
pub struct Eligible {
    /// Leave files changed more recently than this alone.
    pub min_age: Option<Duration>,
    /// Remove only files whose name passes, and do not enter subfolders.
    pub file_filter: Option<fn(&str) -> bool>,
    /// Leave these folders, found directly in the folder being cleared, to
    /// another row.
    pub skip_folder: Option<fn(&str) -> bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Remove,
    /// Wanted by name, but changed too recently to touch.
    TooRecent,
    Keep,
}

impl Eligible {
    pub fn judge(&self, name: &str, meta: &fs::Metadata) -> Verdict {
        if let Some(passes) = self.file_filter {
            if !passes(name) {
                return Verdict::Keep;
            }
        }
        if let Some(age) = self.min_age {
            let recent = meta
                .modified()
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|since| since < age);
            if recent {
                return Verdict::TooRecent;
            }
        }
        Verdict::Remove
    }

    /// Whether the subfolder `name`, found directly inside the folder being
    /// cleared when `at_top` is true, is entered. A filtered clear is flat,
    /// so it enters none.
    pub fn enters(&self, name: &str, at_top: bool) -> bool {
        self.file_filter.is_none() && !(at_top && self.skip_folder.is_some_and(|skip| skip(name)))
    }
}

/// Total size of every regular file below `root`.
pub fn dir_size(root: &Path) -> Size {
    dir_size_where(root, &Eligible::default())
}

/// Total size of the files below `root` that `eligible` would let a clean
/// remove.
pub fn dir_size_where(root: &Path, eligible: &Eligible) -> Size {
    let mut total = Size::default();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let at_top = dir == root;
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if is_link(&entry.path(), &meta) {
                continue;
            }
            if is_folder(&meta) {
                if eligible.enters(&entry.file_name().to_string_lossy(), at_top) {
                    stack.push(entry.path());
                }
                continue;
            }
            if eligible.judge(&entry.file_name().to_string_lossy(), &meta) == Verdict::Remove {
                total.bytes += local_len(&meta);
                total.files += 1;
            }
        }
    }

    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;

    #[test]
    fn sums_nested_files() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        fs::File::create(dir.path().join("one.bin"))
            .unwrap()
            .write_all(&[0u8; 10])
            .unwrap();
        fs::File::create(nested.join("two.bin"))
            .unwrap()
            .write_all(&[0u8; 25])
            .unwrap();

        let size = dir_size(dir.path());
        assert_eq!(
            size,
            Size {
                bytes: 35,
                files: 2
            }
        );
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

    fn write(path: &Path, len: usize) {
        fs::File::create(path)
            .unwrap()
            .write_all(&vec![1u8; len])
            .unwrap();
    }

    #[test]
    fn only_name_surrogate_tags_are_links() {
        for (tag, name) in [
            (0xA000_0003, "mount point and junction"),
            (0xA000_000C, "symlink"),
            (0xA000_0027, "container link"),
            (0x2000_7a11, "a third party tag with the surrogate bit"),
        ] {
            assert!(is_name_surrogate(tag), "{name}");
        }
        for (tag, name) in [
            (0x9000_001A, "cloud placeholder"),
            (0x9000_F01A, "cloud placeholder with flags"),
            (0x8000_0013, "deduplicated file"),
            (0x8000_0017, "compressed system file"),
            (0x8000_001B, "app execution alias"),
            (0x8000_0023, "AF_UNIX socket"),
            (0x0000_7a11, "a third party data tag"),
        ] {
            assert!(!is_name_surrogate(tag), "{name}");
        }
    }

    #[test]
    fn a_junction_inside_is_not_sized() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("elsewhere");
        fs::create_dir_all(&outside).unwrap();
        write(&outside.join("big.bin"), 1000);
        let root = dir.path().join("DXCache");
        fs::create_dir_all(&root).unwrap();
        write(&root.join("plain.bin"), 10);
        let link = root.join("link");
        junction(&link, &outside);

        assert!(is_link(&link, &fs::symlink_metadata(&link).unwrap()));
        assert_eq!(
            dir_size(&root),
            Size {
                bytes: 10,
                files: 1
            }
        );
    }

    #[test]
    fn a_file_whose_data_is_not_here_frees_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloud.bin");
        write(&path, 50);
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a nul terminated path that outlives the call.
        let set = unsafe {
            windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                wide.as_ptr(),
                FILE_ATTRIBUTE_OFFLINE,
            )
        };
        assert_ne!(set, 0, "could not mark the file offline");
        assert_eq!(dir_size(dir.path()), Size { bytes: 0, files: 1 });
    }

    #[test]
    fn plain_drops_only_the_verbatim_prefix() {
        assert_eq!(plain(Path::new(r"\\?\C:\a\b")), PathBuf::from(r"C:\a\b"));
        assert_eq!(
            plain(Path::new(r"\\?\UNC\nas\games\x")),
            PathBuf::from(r"\\nas\games\x")
        );
        assert_eq!(plain(Path::new(r"C:\a")), PathBuf::from(r"C:\a"));
    }

    #[test]
    fn inside_means_strictly_below() {
        let root = Path::new(r"C:\Users\a\AppData\Local\NVIDIA\DXCache");
        assert!(is_inside(&root.join("x.nvph"), root));
        assert!(is_inside(
            Path::new(r"c:\users\A\appdata\local\nvidia\dxcache\sub\y"),
            root
        ));
        assert!(!is_inside(root, root));
        assert!(!is_inside(
            Path::new(r"C:\Users\a\AppData\Local\NVIDIA\DXCacheOld\x"),
            root
        ));
        assert!(!is_inside(Path::new(r"C:\Windows\System32\x"), root));
    }

    #[test]
    fn missing_folder_is_empty() {
        let size = dir_size(Path::new(r"Z:\definitely\not\here"));
        assert_eq!(size, Size::default());
    }
}
