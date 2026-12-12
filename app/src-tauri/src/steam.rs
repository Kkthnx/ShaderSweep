//! Finds every Steam library so each one's shader cache can be cleared.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use winreg::RegKey;

use crate::fsutil::{dir_size_where, is_reparse, Eligible};
use crate::model::Part;

fn install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(key) =
        RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(r"SOFTWARE\WOW6432Node\Valve\Steam")
    {
        if let Ok(path) = key.get_value::<String, _>("InstallPath") {
            dirs.push(PathBuf::from(path));
        }
    }
    if let Ok(key) = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"SOFTWARE\Valve\Steam") {
        if let Ok(path) = key.get_value::<String, _>("SteamPath") {
            // Steam writes this one with forward slashes.
            dirs.push(PathBuf::from(path.replace('/', "\\")));
        }
    }

    dirs
}

/// Pulls the `"path"` entries out of `libraryfolders.vdf`.
pub fn parse_library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|line| {
            let mut quoted = line.split('"').skip(1).step_by(2);
            let key = quoted.next()?;
            let value = quoted.next()?;
            if key.eq_ignore_ascii_case("path") {
                Some(PathBuf::from(value.replace(r"\\", r"\")))
            } else {
                None
            }
        })
        .collect()
}

/// The game's `"name"` from an `appmanifest_<appid>.acf`. The first one is
/// the app's own, since it comes before any nested section.
pub fn parse_app_name(acf: &str) -> Option<String> {
    acf.lines().find_map(|line| {
        let mut quoted = line.split('"').skip(1).step_by(2);
        let key = quoted.next()?;
        let value = quoted.next()?;
        if key.eq_ignore_ascii_case("name") && !value.trim().is_empty() {
            Some(value.replace(r"\\", r"\"))
        } else {
            None
        }
    })
}

/// Splits a library's `shadercache` folder into one part per game, largest
/// first, named from the library's app manifests. An appid with no readable
/// manifest is shown as the appid. Files outside a game folder are summed
/// into one last part, so the parts always add up to `total`.
pub fn game_breakdown(shadercache: &Path, eligible: &Eligible, total: u64) -> Vec<Part> {
    let Some(steamapps) = shadercache.parent() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(shadercache) else {
        return Vec::new();
    };

    // A row's skip rule applies only directly inside the folder being
    // cleared, so it is checked here and not again one level down.
    let inner = Eligible {
        skip_folder: None,
        ..*eligible
    };
    let mut parts = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let appid = entry.file_name().to_string_lossy().into_owned();
        if is_reparse(&meta) || !meta.is_dir() || !eligible.enters(&appid, true) {
            continue;
        }
        let size = dir_size_where(&entry.path(), &inner);
        if size.bytes == 0 {
            continue;
        }
        let name = fs::read_to_string(steamapps.join(format!("appmanifest_{appid}.acf")))
            .ok()
            .and_then(|text| parse_app_name(&text))
            .unwrap_or(appid);
        parts.push(Part {
            name,
            bytes: size.bytes,
        });
    }
    parts.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));

    // Files can change between the two walks, so this never goes below zero.
    let loose = total.saturating_sub(parts.iter().map(|p| p.bytes).sum());
    if loose > 0 && !parts.is_empty() {
        parts.push(Part {
            name: "Other files".to_string(),
            bytes: loose,
        });
    }
    parts
}

/// Every library root, deduplicated and confirmed to exist.
pub fn libraries() -> Vec<PathBuf> {
    let mut roots = install_dirs();

    for install in roots.clone() {
        let vdf = install.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            roots.extend(parse_library_paths(&text));
        }
    }

    let mut seen = HashSet::new();
    roots
        .into_iter()
        .filter(|p| Path::new(p).join("steamapps").is_dir())
        .filter(|p| seen.insert(p.to_string_lossy().to_ascii_lowercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_library_paths() {
        let vdf = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"C:\\Program Files (x86)\\Steam"
		"label"		""
		"apps"
		{
			"228980"		"254449"
		}
	}
	"1"
	{
		"path"		"D:\\SteamLibrary"
		"label"		""
	}
}
"#;
        let paths = parse_library_paths(vdf);
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\Program Files (x86)\Steam"),
                PathBuf::from(r"D:\SteamLibrary"),
            ]
        );
    }

    #[test]
    fn ignores_other_keys() {
        assert!(parse_library_paths("\t\"label\"\t\t\"path\"\n").is_empty());
    }

    #[test]
    fn reads_app_name() {
        let acf = r#"
"AppState"
{
	"appid"		"730"
	"Universe"		"1"
	"name"		"Counter-Strike 2"
	"StateFlags"		"4"
	"installdir"		"Counter-Strike Global Offensive"
	"UserConfig"
	{
		"name"		"Something else"
		"language"		"english"
	}
}
"#;
        assert_eq!(parse_app_name(acf).as_deref(), Some("Counter-Strike 2"));
    }

    #[test]
    fn app_name_missing_or_blank_is_none() {
        assert_eq!(
            parse_app_name("\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n}\n"),
            None
        );
        assert_eq!(parse_app_name("\t\"name\"\t\t\"  \"\n"), None);
        assert_eq!(parse_app_name(""), None);
    }

    fn put(path: &Path, len: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![7u8; len]).unwrap();
    }

    #[test]
    fn breaks_a_library_down_by_game() {
        let dir = tempfile::tempdir().unwrap();
        let steamapps = dir.path().join("steamapps");
        let cache = steamapps.join("shadercache");
        put(&cache.join("730").join("fozpipelinesv6").join("a.foz"), 400);
        put(&cache.join("730").join("b.bin"), 12);
        put(&cache.join("570").join("c.foz"), 900);
        // No manifest for this one, so it keeps its appid.
        put(&cache.join("1234567").join("d.foz"), 50);
        // An empty game folder adds nothing worth a line.
        fs::create_dir_all(cache.join("999")).unwrap();
        put(&cache.join("loose.bin"), 3);
        fs::write(
            steamapps.join("appmanifest_730.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"730\"\n\t\"name\"\t\t\"Counter-Strike 2\"\n}\n",
        )
        .unwrap();
        fs::write(
            steamapps.join("appmanifest_570.acf"),
            "\"AppState\"\n{\n\t\"name\"\t\t\"Dota 2\"\n}\n",
        )
        .unwrap();

        let eligible = Eligible::default();
        let total = dir_size_where(&cache, &eligible).bytes;
        let parts = game_breakdown(&cache, &eligible, total);

        let part = |name: &str, bytes| Part {
            name: name.to_string(),
            bytes,
        };
        assert_eq!(
            parts,
            vec![
                part("Dota 2", 900),
                part("Counter-Strike 2", 412),
                part("1234567", 50),
                part("Other files", 3),
            ]
        );
        assert_eq!(parts.iter().map(|p| p.bytes).sum::<u64>(), total);
    }

    #[test]
    fn missing_shadercache_has_no_breakdown() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("steamapps").join("shadercache");
        assert!(game_breakdown(&cache, &Eligible::default(), 0).is_empty());
    }
}
