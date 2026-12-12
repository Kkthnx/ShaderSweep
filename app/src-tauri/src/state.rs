//! What the app remembers between runs: which driver each GPU had at the last
//! shader clean, how much it has freed, and which files it queued for the
//! next restart so it can check afterwards that Windows really removed them.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::drivers::Adapter;
use crate::model::QueueCheck;

/// A file queued for deletion at the next restart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueuedFile {
    pub path: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LastClean {
    /// Seconds since the Unix epoch, at the last shader clean.
    pub at: u64,
    /// Adapter key to the driver version it had at the time.
    pub drivers: BTreeMap<String, String>,
    /// Bytes freed by every real clean so far.
    #[serde(default)]
    pub total_freed: u64,
    /// Files waiting for the next restart, not yet confirmed gone.
    #[serde(default)]
    pub queued: Vec<QueuedFile>,
    /// When the newest file was queued. A restart after this settles them.
    #[serde(default)]
    pub queued_at: u64,
}

/// What a finished run adds to the record.
pub struct RunSummary<'a> {
    /// Set when a shader cache was really cleared, so the driver versions
    /// and the "last cleaned" time move forward.
    pub shader_adapters: Option<&'a [Adapter]>,
    pub freed: u64,
    pub queued: Vec<QueuedFile>,
}

fn file() -> Option<PathBuf> {
    let base = env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(base).join("ShaderSweep").join("state.json"))
}

pub fn load() -> Option<LastClean> {
    load_from(&file()?).ok().flatten()
}

/// `Ok(None)` when there is no record yet, `Err` when there is one that
/// cannot be read as a record.
fn load_from(path: &Path) -> std::io::Result<Option<LastClean>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))
}

/// Held while a record is read, changed and written, so the window and a
/// scheduled command line run cannot each overwrite what the other wrote.
/// Windows drops the lock with the handle, even if the process dies.
struct Lock(#[allow(dead_code)] fs::File);

const ERROR_SHARING_VIOLATION: i32 = 32;

fn lock(path: &Path) -> std::io::Result<Lock> {
    let lock_path = path.with_extension("lock");
    let mut tries = 0;
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(&lock_path)
        {
            Ok(file) => return Ok(Lock(file)),
            // A record takes milliseconds to write, so two seconds of waiting
            // means something is wrong rather than busy.
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) && tries < 80 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Reads the record for changing it. A record that cannot be read is kept
/// beside it as `state.json.bad` rather than silently replaced, since it holds
/// the total freed and the files waiting for a restart.
fn load_for_update(path: &Path) -> std::io::Result<Option<LastClean>> {
    match load_from(path) {
        Err(e) if e.kind() == ErrorKind::InvalidData => {
            // The first damaged record held the longest history, so a later
            // one goes beside it instead of over it. Two at most.
            let first = path.with_extension("json.bad");
            let aside = if first.exists() {
                path.with_extension("json.bad2")
            } else {
                first
            };
            fs::rename(path, aside)?;
            Ok(None)
        }
        other => other,
    }
}

/// Reads, changes and writes the record under the lock.
fn update(change: impl FnOnce(Option<LastClean>) -> Option<LastClean>) -> std::io::Result<()> {
    let Some(path) = file() else {
        return Ok(());
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let _held = lock(&path)?;
    match change(load_for_update(&path)?) {
        Some(record) => write_to(&path, &record),
        None => Ok(()),
    }
}

/// The record that follows a run, carrying the totals and the queue forward.
pub fn next_record(previous: Option<&LastClean>, run: &RunSummary, now: u64) -> LastClean {
    let mut record = previous.cloned().unwrap_or_default();

    if let Some(adapters) = run.shader_adapters {
        record.at = now;
        record.drivers = adapters
            .iter()
            .map(|a| (a.key(), a.version.clone()))
            .collect();
    }
    record.total_freed = record.total_freed.saturating_add(run.freed);

    if !run.queued.is_empty() {
        // The same file queued twice is still one file.
        for file in &run.queued {
            if !record
                .queued
                .iter()
                .any(|q| q.path.eq_ignore_ascii_case(&file.path))
            {
                record.queued.push(file.clone());
            }
        }
        record.queued_at = now;
    }

    record
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_to(path: &Path, record: &LastClean) -> std::io::Result<()> {
    // Through a temporary file, so a crash never leaves half a record. The
    // name carries the process id, so two processes never share one.
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written =
        fs::write(&tmp, serde_json::to_vec_pretty(record)?).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        // Each process id leaves its own name, so a failed write would
        // otherwise add a new stray file every run.
        let _ = fs::remove_file(&tmp);
    }
    written
}

pub fn save(run: &RunSummary) -> std::io::Result<()> {
    let now = now_secs();
    update(|previous| Some(next_record(previous.as_ref(), run, now)))
}

/// Forgets the queued files once their outcome has been reported.
pub fn clear_queue() -> std::io::Result<()> {
    update(|record| {
        let mut record = record?;
        if record.queued.is_empty() {
            return None;
        }
        record.queued.clear();
        record.queued_at = 0;
        Some(record)
    })
}

/// Keeps the text of the last real run beside the state file.
pub fn write_log(text: &str) -> std::io::Result<()> {
    let Some(path) = file() else {
        return Ok(());
    };
    fs::write(path.with_file_name("last-run.txt"), text)
}

/// Adapters whose driver differs from the last clean. Empty when nothing has
/// been cleaned yet, because there is nothing to compare against.
pub fn changed_since<'a>(last: Option<&LastClean>, now: &'a [Adapter]) -> Vec<&'a Adapter> {
    let Some(last) = last else {
        return Vec::new();
    };
    if last.drivers.is_empty() {
        return Vec::new();
    }
    now.iter()
        .filter(|a| last.drivers.get(&a.key()) != Some(&a.version))
        .collect()
}

/// Works out what happened to the queued files. `boot_secs` is when Windows
/// last started, and `exists` says whether a path is still on disk.
///
/// After a restart, a file that is gone was removed by Windows and one that
/// is still there was not. Before a restart nothing has been decided yet.
pub fn check_queue(
    record: &LastClean,
    boot_secs: u64,
    exists: impl Fn(&str) -> bool,
) -> Option<QueueCheck> {
    if record.queued.is_empty() {
        return None;
    }

    let restarted = boot_secs > record.queued_at;
    let mut check = QueueCheck {
        restarted,
        removed: 0,
        removed_bytes: 0,
        remaining: 0,
        remaining_bytes: 0,
    };
    for file in &record.queued {
        if exists(&file.path) {
            check.remaining += 1;
            check.remaining_bytes += file.bytes;
        } else {
            check.removed += 1;
            check.removed_bytes += file.bytes;
        }
    }
    Some(check)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, version: &str) -> Adapter {
        Adapter {
            vendor: "nvidia".into(),
            name: name.into(),
            version: version.into(),
            date: "2026-09-04".into(),
        }
    }

    fn queued(path: &str, bytes: u64) -> QueuedFile {
        QueuedFile {
            path: path.into(),
            bytes,
        }
    }

    fn record(drivers: &[(&str, &str)]) -> LastClean {
        LastClean {
            at: 1,
            drivers: drivers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..LastClean::default()
        }
    }

    #[test]
    fn no_record_means_no_change() {
        let now = [adapter("RTX 5070", "616.92")];
        assert!(changed_since(None, &now).is_empty());
    }

    #[test]
    fn flags_a_new_driver_version() {
        let last = record(&[("nvidia:RTX 5070", "610.10")]);
        let now = [adapter("RTX 5070", "616.92")];
        assert_eq!(changed_since(Some(&last), &now).len(), 1);
    }

    #[test]
    fn same_version_is_not_a_change() {
        let last = record(&[("nvidia:RTX 5070", "616.92")]);
        let now = [adapter("RTX 5070", "616.92")];
        assert!(changed_since(Some(&last), &now).is_empty());
    }

    #[test]
    fn a_gpu_missing_from_a_real_record_counts_as_changed() {
        let last = record(&[("nvidia:GTX 1080", "500.00")]);
        let now = [adapter("RTX 5070", "616.92")];
        assert_eq!(changed_since(Some(&last), &now).len(), 1);
    }

    #[test]
    fn a_record_with_no_drivers_yet_flags_nothing() {
        // Only housekeeping has been cleaned so far, so there is no driver to
        // compare against.
        let last = LastClean {
            total_freed: 5,
            ..LastClean::default()
        };
        let now = [adapter("RTX 5070", "616.92")];
        assert!(changed_since(Some(&last), &now).is_empty());
    }

    #[test]
    fn the_total_carries_forward_and_never_overflows() {
        let now = [adapter("RTX 5070", "616.92")];
        let run = |freed| RunSummary {
            shader_adapters: Some(&now),
            freed,
            queued: vec![],
        };

        let first = next_record(None, &run(100), 10);
        assert_eq!((first.total_freed, first.at), (100, 10));

        let second = next_record(Some(&first), &run(50), 20);
        assert_eq!(second.total_freed, 150);

        let capped = next_record(Some(&second), &run(u64::MAX), 30);
        assert_eq!(capped.total_freed, u64::MAX);
    }

    #[test]
    fn a_housekeeping_only_run_keeps_the_driver_record() {
        let now = [adapter("RTX 5070", "616.92")];
        let first = next_record(
            None,
            &RunSummary {
                shader_adapters: Some(&now),
                freed: 10,
                queued: vec![],
            },
            100,
        );
        let after = next_record(
            Some(&first),
            &RunSummary {
                shader_adapters: None,
                freed: 5,
                queued: vec![],
            },
            200,
        );

        assert_eq!(after.at, 100, "the last shader clean did not move");
        assert_eq!(after.drivers, first.drivers);
        assert_eq!(after.total_freed, 15);
    }

    #[test]
    fn queued_files_accumulate_without_duplicates() {
        let none: [Adapter; 0] = [];
        let a = next_record(
            None,
            &RunSummary {
                shader_adapters: Some(&none),
                freed: 0,
                queued: vec![queued(r"C:\x\one.nvph", 10), queued(r"C:\x\two.nvph", 20)],
            },
            100,
        );
        let b = next_record(
            Some(&a),
            &RunSummary {
                shader_adapters: None,
                freed: 0,
                queued: vec![queued(r"c:\X\ONE.nvph", 10), queued(r"C:\x\three.nvph", 5)],
            },
            200,
        );

        assert_eq!(b.queued.len(), 3);
        assert_eq!(b.queued_at, 200, "a restart must come after the newest");
    }

    #[test]
    fn old_state_files_without_the_newer_fields_still_load() {
        let text = r#"{"at": 5, "drivers": {"nvidia:RTX": "1.0"}}"#;
        let parsed: LastClean = serde_json::from_str(text).unwrap();
        assert_eq!(parsed.total_freed, 0);
        assert!(parsed.queued.is_empty());
    }

    #[test]
    fn a_damaged_record_is_kept_aside_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, b"{ half a rec").unwrap();

        assert!(
            load_from(&path).is_err(),
            "damaged is not the same as missing"
        );
        assert_eq!(load_for_update(&path).unwrap(), None);
        assert_eq!(
            fs::read(path.with_extension("json.bad")).unwrap(),
            b"{ half a rec"
        );
        assert!(!path.exists());

        // A second damaged record does not replace the first.
        fs::write(&path, b"also broken").unwrap();
        assert_eq!(load_for_update(&path).unwrap(), None);
        assert_eq!(
            fs::read(path.with_extension("json.bad")).unwrap(),
            b"{ half a rec"
        );
        assert_eq!(
            fs::read(path.with_extension("json.bad2")).unwrap(),
            b"also broken"
        );
    }

    #[test]
    fn a_failed_write_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        // A folder where the record should be makes the final rename fail.
        let path = dir.path().join("state.json");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("inside.txt"), b"x").unwrap();

        assert!(write_to(&path, &LastClean::default()).is_err());
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("state.json")]);
    }

    #[test]
    fn a_missing_record_is_simply_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_from(&dir.path().join("state.json")).unwrap(), None);
    }

    #[test]
    fn only_one_process_holds_the_lock_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let first = lock(&path).unwrap();
        // The lock file is opened exclusively, so a second open fails until
        // the first is dropped.
        assert!(fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(path.with_extension("lock"))
            .is_err());
        drop(first);
        assert!(lock(&path).is_ok());
    }

    #[test]
    fn a_written_record_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let record = LastClean {
            total_freed: 42,
            ..LastClean::default()
        };
        write_to(&path, &record).unwrap();
        assert_eq!(load_from(&path).unwrap(), Some(record));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no temp left");
    }

    // ---- checking the queue after a restart ----

    fn waiting() -> LastClean {
        LastClean {
            queued: vec![
                queued(r"C:\a.nvph", 100),
                queued(r"C:\b.nvph", 200),
                queued(r"C:\c.nvph", 300),
            ],
            queued_at: 1_000,
            ..LastClean::default()
        }
    }

    #[test]
    fn nothing_queued_means_nothing_to_report() {
        assert_eq!(check_queue(&LastClean::default(), 5_000, |_| false), None);
    }

    #[test]
    fn before_a_restart_the_files_are_simply_still_waiting() {
        // Windows last started before the files were queued.
        let check = check_queue(&waiting(), 500, |_| true).unwrap();
        assert!(!check.restarted);
        assert_eq!(check.remaining, 3);
        assert_eq!(check.removed, 0);
    }

    #[test]
    fn after_a_restart_gone_files_were_removed() {
        let check = check_queue(&waiting(), 2_000, |_| false).unwrap();
        assert!(check.restarted);
        assert_eq!((check.removed, check.removed_bytes), (3, 600));
        assert_eq!(check.remaining, 0);
    }

    #[test]
    fn after_a_restart_a_file_still_there_means_windows_could_not_remove_it() {
        let check = check_queue(&waiting(), 2_000, |p| p.ends_with("b.nvph")).unwrap();
        assert!(check.restarted);
        assert_eq!((check.removed, check.removed_bytes), (2, 400));
        assert_eq!((check.remaining, check.remaining_bytes), (1, 200));
    }

    #[test]
    fn a_restart_exactly_at_queue_time_does_not_count() {
        let check = check_queue(&waiting(), 1_000, |_| true).unwrap();
        assert!(!check.restarted);
    }
}
