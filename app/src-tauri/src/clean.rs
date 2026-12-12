//! Empties a folder and reports what really happened.
//!
//! Freed space is counted per file that was actually deleted, never taken from
//! the size before the run, so a file that stays locked is never reported as
//! freed.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use crate::fsutil::{is_folder, is_link, local_len, Eligible, Verdict};
use crate::native;
use crate::pending;

/// How many stuck files are kept to ask Windows who is holding them.
const SAMPLE_LIMIT: usize = 24;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub freed: u64,
    pub removed_files: u32,
    pub queued_files: u32,
    pub queued_bytes: u64,
    pub failed_files: u32,
    pub failed_bytes: u64,
    /// A few of the files that could not be removed.
    pub failed_samples: Vec<PathBuf>,
    /// The run was stopped before it reached the end of this folder.
    pub cancelled: bool,
    /// Files left alone because they changed too recently.
    pub skipped_recent: u32,
    /// Every file queued for the next restart, with its size, so a later
    /// launch can check that Windows really removed it.
    pub queued_paths: Vec<(PathBuf, u64)>,
}

impl Outcome {
    pub fn add(&mut self, other: Outcome) {
        self.freed += other.freed;
        self.removed_files += other.removed_files;
        self.queued_files += other.queued_files;
        self.queued_bytes += other.queued_bytes;
        self.failed_files += other.failed_files;
        self.failed_bytes += other.failed_bytes;
        self.cancelled |= other.cancelled;
        self.skipped_recent += other.skipped_recent;
        self.queued_paths.extend(other.queued_paths);
        let room = SAMPLE_LIMIT.saturating_sub(self.failed_samples.len());
        self.failed_samples
            .extend(other.failed_samples.into_iter().take(room));
    }
}

/// How a folder should be cleared.
pub struct Options<'a> {
    /// Queue files that stay locked for deletion at the next restart.
    pub queue_locked: bool,
    /// Files Windows already has queued, so none is queued twice.
    pub pending: &'a HashSet<String>,
    /// Checked between files. Setting it stops the run cleanly.
    pub cancel: &'a AtomicBool,
    /// Which files may go. Age keeps a clean away from files running apps are
    /// still using, and a name filter keeps it off the rest of a mixed folder.
    pub eligible: Eligible,
}

impl<'a> Options<'a> {
    pub fn new(queue_locked: bool, pending: &'a HashSet<String>, cancel: &'a AtomicBool) -> Self {
        Self {
            queue_locked,
            pending,
            cancel,
            eligible: Eligible::default(),
        }
    }
}

/// Reported after every file, so the window can show work happening.
pub struct Tick<'a> {
    /// Bytes freed so far in this folder.
    pub freed: u64,
    /// Files removed so far in this folder.
    pub files: u32,
    pub current: &'a Path,
}

/// What became of one file.
#[derive(Debug, PartialEq, Eq)]
enum Removal {
    Removed,
    /// Something else deleted it after the walk saw it. Temp and launcher
    /// folders change under a running app. It is not freed by this run and it
    /// is not stuck either, so it is counted as neither and never queued.
    AlreadyGone,
    Stuck,
    /// It turned out to live outside the folder being cleared, because a
    /// folder above it was swapped for a link. Left alone, counted as failed
    /// and never queued.
    Refused,
}

/// Removes one entry below `root`, which must be the folder's real place.
/// Read only files go too.
fn try_remove(path: &Path, root: &Path) -> Removal {
    let settle = |result: std::io::Result<native::Delete>| match result {
        Ok(native::Delete::Done) => Some(Removal::Removed),
        Ok(native::Delete::Outside) => Some(Removal::Refused),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Removal::AlreadyGone),
        Err(_) => None,
    };
    let mut result = native::delete_inside(path, root);
    // Two deletes of one file at the same moment, ours and another program's,
    // leave the loser with access denied while the winner's delete is still
    // pending. On this PC that clears within 2 ms. On a slower machine with
    // antivirus looking at every file it took longer, so the wait backs off,
    // about 90 ms at most. A running program's file or one the user may not
    // delete also answers access denied, but is not pending, so it is called
    // stuck at once rather than waited on for every such file.
    for wait in RETRY_WAITS_MS {
        let denied = matches!(&result, Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied);
        if !denied || !native::delete_pending(path) {
            break;
        }
        thread::sleep(Duration::from_millis(wait));
        result = native::delete_inside(path, root);
    }
    match settle(result) {
        Some(Removal::Refused) | None if is_gone(path) => Removal::AlreadyGone,
        Some(done) => done,
        None => Removal::Stuck,
    }
}

const RETRY_WAITS_MS: [u64; 5] = [2, 5, 10, 25, 50];

/// The name no longer exists, so whatever went wrong, another program has
/// already deleted the file.
fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Most deleting threads at once. A delete spends nearly all its time waiting
/// on the file system and on antivirus, so a handful of threads is faster than
/// one. Measured through this very function on a 16 thread PC, clearing 10,000
/// files of 8 KB: 1 thread 1.35 s, 8 threads 0.46 s, about 3 times faster and
/// the same on repeat runs. A plain delete loop measured past 8 threads gained
/// little (8 threads 6,682 files/s, 16 threads 7,658), so 8 is the cap.
const MAX_WORKERS: usize = 8;

/// Files waiting for a deleting thread. Walking is far faster than deleting, so
/// without a limit the whole folder piles up here. Measured on 200,000 files,
/// the unbounded queue pushed the peak up by 34 MB.
const QUEUE_DEPTH: usize = 1024;

fn workers() -> usize {
    thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(2, MAX_WORKERS)
}

/// A poisoned lock only means another worker panicked. The data is still the
/// plain counters and list it was before, so carry on.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The running totals and the progress callback, behind one lock so each tick
/// reports totals that only ever go up.
struct Running<'a> {
    freed: u64,
    files: u32,
    on_tick: &'a mut (dyn FnMut(&Tick) + Send),
}

/// Counts one file that is left behind and will not be queued.
fn count_failed(out: &mut Outcome, path: PathBuf, len: u64) {
    out.failed_files += 1;
    out.failed_bytes += len;
    if out.failed_samples.len() < SAMPLE_LIMIT {
        out.failed_samples.push(path);
    }
}

/// Deletes everything inside `root` and keeps `root` itself, so the driver
/// refills the same folder. Links inside are removed without being followed.
///
/// One thread walks the folder and hands files to a few others that delete
/// them, so deleting starts at once and a huge folder is never held in memory.
///
/// Every delete checks through its own handle that the entry still lies in
/// `root`, so a subfolder swapped for a link while the walk runs can never
/// send a delete outside it.
pub fn clear_contents(
    root: &Path,
    options: &Options,
    on_tick: &mut (dyn FnMut(&Tick) + Send),
) -> Outcome {
    let mut out = Outcome::default();
    let mut dirs: Vec<PathBuf> = Vec::new();

    // A missing folder, or one that is itself a link, has nothing to clear.
    let Ok(root) = native::real_folder(root) else {
        return out;
    };
    let root = root.as_path();

    let running = Mutex::new(Running {
        freed: 0,
        files: 0,
        on_tick,
    });
    let stuck: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());
    let refused: Mutex<Vec<(PathBuf, u64)>> = Mutex::new(Vec::new());
    let mut links_removed = 0u32;
    let stopped = AtomicBool::new(false);
    let (send, receive) = mpsc::sync_channel::<(PathBuf, u64)>(QUEUE_DEPTH);
    let receive = Mutex::new(receive);

    thread::scope(|scope| {
        for _ in 0..workers() {
            scope.spawn(|| loop {
                let next = locked(&receive).recv();
                let Ok((path, len)) = next else {
                    break;
                };
                // Once stopped, the rest of the queue is drained, not deleted.
                if options.cancel.load(Ordering::Relaxed) {
                    stopped.store(true, Ordering::Relaxed);
                    continue;
                }

                let removed = match try_remove(&path, root) {
                    Removal::Removed => true,
                    Removal::AlreadyGone => continue,
                    Removal::Stuck => {
                        locked(&stuck).push((path.clone(), len));
                        false
                    }
                    Removal::Refused => {
                        locked(&refused).push((path.clone(), len));
                        false
                    }
                };

                let mut now = locked(&running);
                if removed {
                    now.freed += len;
                    now.files += 1;
                }
                let tick = Tick {
                    freed: now.freed,
                    files: now.files,
                    current: &path,
                };
                (now.on_tick)(&tick);
            });
        }

        let mut stack = vec![root.to_path_buf()];
        'walk: while let Some(dir) = stack.pop() {
            let at_top = dir == root;
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if options.cancel.load(Ordering::Relaxed) {
                    out.cancelled = true;
                    break 'walk;
                }

                let path = entry.path();
                // Read from the folder listing, so a link reports itself here,
                // not what it points to.
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                // Only a reparse point that stands for another name is a
                // link. A cloud placeholder or deduplicated file holds its own
                // data, so it is sized, entered and deleted like any other.
                let link = is_link(&path, &meta);

                if is_folder(&meta) && !link {
                    if options
                        .eligible
                        .enters(&entry.file_name().to_string_lossy(), at_top)
                    {
                        dirs.push(path.clone());
                        stack.push(path);
                    }
                    continue;
                }

                // A link passes the same name filter and age rule as a file,
                // so a filtered or age limited clean leaves other links alone.
                match options
                    .eligible
                    .judge(&entry.file_name().to_string_lossy(), &meta)
                {
                    Verdict::Keep => continue,
                    Verdict::TooRecent => {
                        out.skipped_recent += 1;
                        continue;
                    }
                    Verdict::Remove => {}
                }

                if link {
                    // Only the link goes, never what it points at. It holds no
                    // data, so it frees nothing and is never queued.
                    match try_remove(&path, root) {
                        Removal::Removed => links_removed += 1,
                        Removal::AlreadyGone => {}
                        Removal::Stuck | Removal::Refused => count_failed(&mut out, path, 0),
                    }
                    continue;
                }

                let _ = send.send((path, local_len(&meta)));
            }
        }

        // Closing the channel is what tells the workers the walk is over.
        drop(send);
    });

    out.cancelled |= stopped.load(Ordering::Relaxed);
    let totals = running.into_inner().unwrap_or_else(PoisonError::into_inner);
    out.freed = totals.freed;
    out.removed_files = totals.files + links_removed;
    let locked_files = stuck.into_inner().unwrap_or_else(PoisonError::into_inner);
    for (path, len) in refused.into_inner().unwrap_or_else(PoisonError::into_inner) {
        count_failed(&mut out, path, len);
    }

    // Deepest first, so a folder is empty by the time it is removed. One that
    // still holds a locked file stays, which is expected.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in dirs {
        let _ = native::delete_inside(&dir, root);
    }

    // A stopped run leaves the locked files alone instead of queueing them,
    // but still reports them, so the result does not look cleaner than it is.
    if out.cancelled {
        for (path, len) in locked_files {
            count_failed(&mut out, path, len);
        }
        return out;
    }

    for (path, len) in locked_files {
        // The queue is carried out by path at the next start, so queue only a
        // file proven to be inside the folder right now, under its real path
        // with no link in it.
        let Some(real) = native::located_inside(&path, root) else {
            // Released and deleted by its owner since, so neither stuck nor
            // queued.
            if is_gone(&path) {
                continue;
            }
            count_failed(&mut out, path, len);
            continue;
        };
        let already = options
            .pending
            .contains(&pending::normalize(&real.to_string_lossy()));
        if options.queue_locked && (already || native::delete_on_reboot(&real)) {
            out.queued_files += 1;
            out.queued_bytes += len;
            out.queued_paths.push((real, len));
        } else {
            count_failed(&mut out, real, len);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::{Duration, SystemTime};

    fn file(path: &Path, len: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::File::create(path)
            .unwrap()
            .write_all(&vec![1u8; len])
            .unwrap();
    }

    /// Clears a folder with no restart queue, no cancel and no progress.
    fn quiet(root: &Path) -> Outcome {
        run(root, false, &AtomicBool::new(false), &mut |_| {})
    }

    fn run(
        root: &Path,
        queue_locked: bool,
        cancel: &AtomicBool,
        on_tick: &mut (dyn FnMut(&Tick) + Send),
    ) -> Outcome {
        let pending = HashSet::new();
        let options = Options::new(queue_locked, &pending, cancel);
        clear_contents(root, &options, on_tick)
    }

    fn run_with(root: &Path, tweak: impl FnOnce(&mut Options)) -> Outcome {
        let pending = HashSet::new();
        let cancel = AtomicBool::new(false);
        let mut options = Options::new(false, &pending, &cancel);
        tweak(&mut options);
        clear_contents(root, &options, &mut |_| {})
    }

    fn age(path: &Path, seconds_ago: u64) {
        let when = SystemTime::now() - Duration::from_secs(seconds_ago);
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    #[test]
    fn recent_files_are_left_alone_when_an_age_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Temp");
        let old = root.join("old.tmp");
        let fresh = root.join("fresh.tmp");
        file(&old, 100);
        file(&fresh, 40);
        age(&old, 3 * 86_400);

        let out = run_with(&root, |o| {
            o.eligible.min_age = Some(Duration::from_secs(86_400))
        });

        assert_eq!(out.freed, 100);
        assert_eq!(out.skipped_recent, 1);
        assert!(!old.exists());
        assert!(fresh.exists(), "a file in use right now must survive");
    }

    #[test]
    fn a_filter_removes_only_named_files_and_never_enters_folders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Explorer");
        file(&root.join("thumbcache_256.db"), 10);
        file(&root.join("thumbcache_idx.db"), 5);
        file(&root.join("settings.dat"), 3);
        file(&root.join("sub").join("thumbcache_1.db"), 7);

        let out = run_with(&root, |o| {
            o.eligible.file_filter =
                Some(|name| name.starts_with("thumbcache_") && name.ends_with(".db"));
        });

        assert_eq!(out.freed, 15);
        assert!(root.join("settings.dat").exists());
        assert!(
            root.join("sub").join("thumbcache_1.db").exists(),
            "subfolders are not entered"
        );
    }

    #[test]
    fn empties_the_folder_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        file(&root.join("a.bin"), 100);
        file(&root.join("sub").join("deep").join("b.bin"), 50);

        let out = quiet(&root);

        assert_eq!(out.freed, 150);
        assert_eq!(out.removed_files, 2);
        assert_eq!(out.failed_files, 0);
        assert!(!out.cancelled);
        assert!(root.is_dir());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn reports_progress_after_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        for n in 0..5 {
            file(&root.join(format!("f{n}.bin")), 10);
        }

        let mut seen: Vec<(u64, u32)> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        run(&root, false, &AtomicBool::new(false), &mut |t| {
            seen.push((t.freed, t.files));
            names.push(
                t.current
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
        });

        assert_eq!(seen.len(), 5);
        // Running totals only ever go up, and end at the full amount.
        assert!(seen.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        assert_eq!(seen.last(), Some(&(50, 5)));
        assert!(names.iter().all(|n| n.ends_with(".bin")));
    }

    #[test]
    fn a_cancel_stops_the_run_and_keeps_what_is_left() {
        let total = 400;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        for n in 0..total {
            file(&root.join(format!("f{n}.bin")), 10);
        }

        let cancel = AtomicBool::new(false);
        let out = run(&root, false, &cancel, &mut |t| {
            if t.files >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        });

        // Files already being deleted by another thread finish, so a few more
        // than three can go. Nothing near the whole folder may.
        assert!(out.cancelled);
        assert!(out.removed_files >= 3);
        assert!(out.removed_files <= 3 + 2 * MAX_WORKERS as u32);
        assert_eq!(out.freed, u64::from(out.removed_files) * 10);
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            total - out.removed_files as usize
        );
    }

    #[test]
    fn a_big_folder_is_cleared_completely_and_counted_exactly() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        for n in 0..600u64 {
            file(
                &root.join(format!("d{}", n % 7)).join(format!("f{n}.bin")),
                (n % 13 + 1) as usize,
            );
        }
        let expected: u64 = (0..600u64).map(|n| n % 13 + 1).sum();

        let mut last = (0, 0);
        let out = run(&root, false, &AtomicBool::new(false), &mut |t| {
            last = (t.freed, t.files);
        });

        assert_eq!(out.freed, expected);
        assert_eq!(out.removed_files, 600);
        assert_eq!(out.failed_files, 0);
        assert_eq!(last, (expected, 600), "the last tick shows the full total");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn a_file_that_is_already_gone_is_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = native::real_folder(dir.path()).unwrap();
        assert_eq!(
            try_remove(&root.join("never-existed.bin"), &root),
            Removal::AlreadyGone
        );
        assert_eq!(
            try_remove(&root.join("no-such-folder").join("x.bin"), &root),
            Removal::AlreadyGone
        );
    }

    #[test]
    fn a_delete_another_program_keeps_pending_for_a_while_is_not_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let root = native::real_folder(dir.path()).unwrap();
        let path = root.join("slow.tmp");
        file(&path, 10);

        // Another program opens the file, marks it deleted the classic way,
        // and is slow to let go, the way a busy machine with antivirus is.
        // Until it closes, every other open is told access denied.
        let held = fs::OpenOptions::new()
            .read(true)
            .access_mode(0x0001_0000 | 0x80) // DELETE | FILE_READ_ATTRIBUTES
            .share_mode(7)
            .open(&path)
            .unwrap();
        let info: u8 = 1;
        // SAFETY: a valid open handle and a one byte FILE_DISPOSITION_INFO.
        let marked = unsafe {
            windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle(
                std::os::windows::io::AsRawHandle::as_raw_handle(&held),
                windows_sys::Win32::Storage::FileSystem::FileDispositionInfo,
                (&info as *const u8).cast(),
                1,
            )
        };
        assert_ne!(marked, 0, "could not mark the file for deletion");
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            drop(held);
        });

        assert_eq!(try_remove(&path, &root), Removal::AlreadyGone);
        release.join().unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn files_another_program_removes_mid_run_are_not_counted_as_failed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Temp");
        let total = 400usize;
        for n in 0..total {
            file(&root.join(format!("f{n}.tmp")), 10);
        }

        // The first tick plays the part of an app emptying its own temp files
        // while the walk is still handing them to the deleters.
        let mut swept = false;
        // The restart queue stays off so a regression here fails the test
        // instead of writing real entries to the machine's pending list.
        let out = run(&root, false, &AtomicBool::new(false), &mut |_| {
            if !swept {
                swept = true;
                for entry in fs::read_dir(&root).unwrap().flatten() {
                    let _ = fs::remove_file(entry.path());
                }
            }
        });

        // On failure, say which files and whether they still exist, so a run
        // on a slow machine shows which case it hit.
        let left: Vec<String> = out
            .failed_samples
            .iter()
            .map(|p| format!("{} exists={}", p.display(), !is_gone(p)))
            .collect();
        assert_eq!(
            out.failed_files, 0,
            "a vanished file is not a failure: {left:?}"
        );
        assert_eq!(out.failed_bytes, 0);
        assert_eq!(out.freed, u64::from(out.removed_files) * 10);
        assert!(out.removed_files as usize <= total);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn removes_read_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("GLCache");
        let ro = root.join("ro.bin");
        file(&ro, 10);
        let mut perms = fs::metadata(&ro).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&ro, perms).unwrap();

        let out = quiet(&root);

        assert_eq!(out.freed, 10);
        assert_eq!(out.failed_files, 0);
    }

    #[test]
    fn an_open_file_is_reported_as_failed_not_freed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("VkCache");
        let held = root.join("held.bin");
        file(&held, 40);
        file(&root.join("free.bin"), 5);

        // Rust opens files with share-delete by default, which would let the
        // delete through. A share mode of zero is what a driver holding the
        // file looks like.
        let _guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&held)
            .unwrap();
        let out = quiet(&root);

        assert_eq!(out.freed, 5);
        assert_eq!(out.failed_files, 1);
        assert_eq!(out.failed_bytes, 40);
        assert!(held.exists());
    }

    /// Writes a real entry into the system's pending delete queue, so it only
    /// runs on request: cargo test -- --ignored
    #[test]
    #[ignore]
    fn a_held_file_is_queued_for_the_next_reboot() {
        if !native::is_admin() {
            eprintln!("skipped: queueing a delete needs administrator rights");
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        let held = root.join("held-by-driver.nvph");
        file(&held, 33);
        let _guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&held)
            .unwrap();

        let out = run(&root, true, &AtomicBool::new(false), &mut |_| {});

        assert_eq!(out.queued_files, 1);
        assert_eq!(out.queued_bytes, 33);
        assert_eq!(out.failed_files, 0);

        // The queue is a REG_MULTI_SZ under Session Manager.
        let queue: Vec<String> = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"SYSTEM\CurrentControlSet\Control\Session Manager")
            .unwrap()
            .get_value("PendingFileRenameOperations")
            .unwrap();
        // Windows stores the expanded path, not the 8.3 name a temp folder
        // may be reported under, so match on the unique file name.
        let wanted = "held-by-driver.nvph";
        assert!(
            queue
                .iter()
                .any(|entry| entry.to_ascii_lowercase().contains(wanted)),
            "{wanted} is not in the pending queue"
        );
    }

    /// mklink /J needs no special privilege.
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

    #[test]
    fn never_follows_a_junction_out_of_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("precious");
        file(&outside.join("keep.txt"), 7);

        let root = dir.path().join("DXCache");
        fs::create_dir_all(&root).unwrap();
        let link = root.join("link");
        junction(&link, &outside);

        let out = quiet(&root);

        assert!(
            outside.join("keep.txt").exists(),
            "the junction target was deleted"
        );
        assert!(fs::symlink_metadata(&link).is_err(), "the link is gone");
        assert_eq!(out.removed_files, 1, "the link is counted");
        assert_eq!(out.freed, 0, "a link frees nothing");
        assert_eq!(out.failed_files, 0);
    }

    #[test]
    fn a_file_whose_data_is_elsewhere_is_removed_but_frees_nothing() {
        use std::os::windows::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        file(&root.join("here.bin"), 20);
        let away = root.join("away.bin");
        file(&away, 40);
        let wide: Vec<u16> = away
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a nul terminated path that outlives the call.
        // 0x1000 is FILE_ATTRIBUTE_OFFLINE, what an archived file carries.
        let set = unsafe {
            windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(wide.as_ptr(), 0x1000)
        };
        assert_ne!(set, 0, "could not mark the file offline");

        let out = quiet(&root);

        assert_eq!(out.freed, 20, "only the local file frees space");
        assert_eq!(out.removed_files, 2);
        assert_eq!(out.failed_files, 0);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn a_filtered_clean_leaves_links_it_was_not_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("elsewhere");
        fs::create_dir_all(&outside).unwrap();
        let root = dir.path().join("Explorer");
        file(&root.join("thumbcache_256.db"), 10);
        let link = root.join("Recent");
        junction(&link, &outside);

        let out = run_with(&root, |o| {
            o.eligible.file_filter =
                Some(|name| name.starts_with("thumbcache_") && name.ends_with(".db"));
        });

        assert_eq!(out.freed, 10);
        assert!(
            fs::symlink_metadata(&link).is_ok(),
            "a link the filter does not name stays"
        );
    }

    #[test]
    fn a_fresh_link_is_kept_by_the_age_rule() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("elsewhere");
        fs::create_dir_all(&outside).unwrap();
        let root = dir.path().join("Temp");
        fs::create_dir_all(&root).unwrap();
        let link = root.join("in-use");
        junction(&link, &outside);

        let out = run_with(&root, |o| {
            o.eligible.min_age = Some(Duration::from_secs(86_400))
        });

        assert_eq!(out.skipped_recent, 1);
        assert!(fs::symlink_metadata(&link).is_ok());
    }

    #[test]
    fn a_file_reached_through_a_swapped_folder_is_refused_not_queued() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("precious");
        file(&outside.join("keep.txt"), 7);
        let root = dir.path().join("DXCache");
        fs::create_dir_all(&root).unwrap();
        let real = native::real_folder(&root).unwrap();
        junction(&real.join("sub"), &outside);

        // The walk never enters a link, so this plays the walk having listed
        // `sub` as a plain folder just before it was swapped.
        let through = real.join("sub").join("keep.txt");
        assert_eq!(try_remove(&through, &real), Removal::Refused);
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn a_folder_that_is_itself_a_link_is_not_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("precious");
        file(&outside.join("keep.txt"), 7);
        let root = dir.path().join("DXCache");
        junction(&root, &outside);

        assert_eq!(quiet(&root), Outcome::default());
        assert!(outside.join("keep.txt").exists());
    }

    #[test]
    fn a_folder_whose_parent_became_a_link_after_the_scan_is_not_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("precious");
        file(&outside.join("Cache").join("keep.txt"), 7);
        // The scan resolved and approved this folder at its real place.
        let root = dir.path().join("Battle.net").join("Cache");
        file(&root.join("old.bin"), 5);
        let approved = native::real_folder(&root).unwrap();

        // Then its parent is swapped for a junction to a folder that happens
        // to have a child of the same name.
        fs::rename(dir.path().join("Battle.net"), dir.path().join("moved")).unwrap();
        junction(&dir.path().join("Battle.net"), &outside);

        assert_eq!(quiet(&approved), Outcome::default());
        assert!(outside.join("Cache").join("keep.txt").exists());
    }

    #[test]
    fn a_running_program_is_called_stuck_without_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let root = native::real_folder(dir.path()).unwrap();
        let exe = root.join("ping.exe");
        fs::copy(r"C:\Windows\System32\PING.EXE", &exe).unwrap();
        let mut child = std::process::Command::new(&exe)
            .args(["-n", "4", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Long enough for the image to be mapped, far shorter than its run.
        thread::sleep(Duration::from_millis(150));

        let started = std::time::Instant::now();
        let removal = try_remove(&exe, &root);
        let took = started.elapsed();
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(removal, Removal::Stuck);
        assert!(took < Duration::from_millis(40), "waited {took:?}");
    }

    #[test]
    fn missing_folder_is_a_no_op() {
        let out = quiet(Path::new(r"Z:\no\such\folder"));
        assert_eq!(out, Outcome::default());
    }

    /// Run by hand with `SHADERSWEEP_BENCH=1 cargo test --release bench_clear -- --ignored --nocapture`.
    /// Set BENCH_FILES to change the size. Prints time and peak memory.
    #[test]
    #[ignore]
    fn bench_clear() {
        if !crate::testmem::bench_enabled() {
            return;
        }
        let files: u64 = std::env::var("BENCH_FILES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100_000);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        let made = std::time::Instant::now();
        for n in 0..files {
            let sub = root.join(format!("d{}", n % 64));
            if n < 64 {
                fs::create_dir_all(&sub).unwrap();
            }
            fs::File::create(sub.join(format!("shader_{n}.bin")))
                .unwrap()
                .write_all(&[1u8; 64])
                .unwrap();
        }
        println!("created {files} files in {:.2?}", made.elapsed());
        let before = crate::testmem::read().peak_mb;

        let scanned = std::time::Instant::now();
        let size = crate::fsutil::dir_size(&root);
        println!("scan {:?} in {:.2?}", size, scanned.elapsed());

        let cleared = std::time::Instant::now();
        let out = quiet(&root);
        let took = cleared.elapsed();
        println!(
            "clear removed {} in {:.2?} ({:.0} files/s), peak {:.1} MB (was {:.1} MB before the clear)",
            out.removed_files,
            took,
            f64::from(out.removed_files) / took.as_secs_f64(),
            crate::testmem::read().peak_mb,
            before
        );
    }

    /// Run by hand with `SHADERSWEEP_BENCH=1 cargo test --release bench_repeat -- --ignored --nocapture`.
    /// Fills and clears a folder over and over. Private memory and handles
    /// should level off, and a leak shows as either one climbing.
    #[test]
    #[ignore]
    fn bench_repeat() {
        if !crate::testmem::bench_enabled() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("DXCache");
        for round in 1..=30 {
            for n in 0..3000u64 {
                file(
                    &root.join(format!("d{}", n % 16)).join(format!("f{n}.bin")),
                    32,
                );
            }
            let out = quiet(&root);
            assert_eq!(out.removed_files, 3000);
            if round == 1 || round % 5 == 0 {
                let mem = crate::testmem::read();
                println!(
                    "round {round:2}: private {:.1} MB, peak {:.1} MB, {} handles",
                    mem.private_mb, mem.peak_mb, mem.handles
                );
            }
        }
    }
}
