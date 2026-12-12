//! Small filesystem helpers. None of them follow links, so a junction placed
//! inside a cache folder can never steer a scan or a delete somewhere else.

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// True for symlinks and junctions, which this app never walks through.
pub fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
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
            if is_reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                if eligible.enters(&entry.file_name().to_string_lossy(), at_top) {
                    stack.push(entry.path());
                }
                continue;
            }
            if eligible.judge(&entry.file_name().to_string_lossy(), &meta) == Verdict::Remove {
                total.bytes += meta.len();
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
