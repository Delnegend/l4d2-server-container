//! What is installed: the custom VPKs in `left4dead2/addons/`, which is the
//! only place the engine mounts them from, and their grouping into campaigns.
//! New or removed VPKs take effect on the next server restart.
//!
//! Shared by the map commands and by the name catalog. Installing is in
//! `install.rs`, and deleting is part of the `/delete-map` command.
//!
//! Listing follows references/l4d2-maps.py.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use anyhow::Result;
use tracing::debug;

use crate::maps::vpk::{self, Mission};

/// A locally installed custom map VPK and its metadata.
#[derive(Debug, Clone)]
pub struct MapFile {
    /// File name within the addons directory.
    pub file: String,
    /// File size in bytes.
    pub size: u64,
    /// `addontitle` from addoninfo.txt.
    pub(super) title: Option<String>,
    /// `maps/*.bsp` inside the VPK.
    pub maps: Vec<String>,
    /// Campaign mission metadata, if present.
    pub mission: Option<Mission>,
    /// When the file was last written. A file newer than the running server
    /// has not been loaded by it yet.
    modified: Option<std::time::SystemTime>,
}

impl MapFile {
    /// Build an installed file record from inspected metadata.
    pub(super) fn new(
        file: String,
        size: u64,
        modified: Option<std::time::SystemTime>,
        summary: vpk::Summary,
    ) -> Self {
        Self {
            file,
            size,
            title: summary.title,
            maps: summary.maps,
            mission: summary.mission,
            modified,
        }
    }

    /// The file name without `.vpk`; a Workshop ID for Workshop downloads.
    pub fn stem(&self) -> &str {
        self.file
            .get(..self.file.len().saturating_sub(4))
            .filter(|_| is_vpk_name(&self.file))
            .unwrap_or(&self.file)
    }

    /// Best local name: campaign title, then addon title, then file name.
    pub fn local_title(&self) -> Option<&str> {
        self.mission
            .as_ref()
            .and_then(|m| m.title.as_deref())
            .or(self.title.as_deref())
    }
}

/// Custom VPKs: regular `.vpk` files directly in `addons/`. Symlinks are the
/// image's mod overlay and are never listed. Local only, no network.
///
/// # Errors
/// Returns an error if the addons directory cannot be read.
pub fn list(addons: &Path) -> Result<Vec<MapFile>> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(addons) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e.into()),
    };
    for entry in entries.flatten() {
        // A name that is not valid UTF-8 cannot be told apart from another
        // lossy name, nor deleted by name later, so it is left out.
        let Ok(name) = entry.file_name().into_string() else {
            debug!(
                "Skipping a file in the addons folder whose name is not valid UTF-8: {}",
                entry.file_name().to_string_lossy()
            );
            continue;
        };
        let Ok(meta) = entry.path().symlink_metadata() else {
            continue;
        };
        if !meta.is_file() || !is_vpk_name(&name) {
            continue;
        }
        let summary = vpk::inspect(&entry.path()).unwrap_or_default();
        out.push(MapFile::new(
            name,
            meta.len(),
            meta.modified().ok(),
            summary,
        ));
    }
    out.sort_by(|a, b| vpk::natural_cmp(&a.file, &b.file));
    Ok(out)
}

/// Total size of the custom VPKs in `addons`: regular `.vpk` files only, so the
/// image's mod overlay (symlinks) does not count. A missing folder is empty.
pub fn installed_bytes(addons: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(addons) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| is_vpk_name(&e.file_name().to_string_lossy()))
        .filter_map(|e| e.path().symlink_metadata().ok())
        .filter(std::fs::Metadata::is_file)
        .fold(0u64, |total, meta| total.saturating_add(meta.len()))
}

/// File names that are Workshop IDs, for a title lookup.
pub fn workshop_ids(files: &[MapFile]) -> Vec<String> {
    files
        .iter()
        .map(MapFile::stem)
        .filter(|s| is_workshop_id(s))
        .map(str::to_string)
        .collect()
}

/// Whether a file stem looks like a Workshop ID: only digits.
fn is_workshop_id(stem: &str) -> bool {
    !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit())
}

/// Title for a numbered file whose real title is not known (yet).
const UNRESOLVED_TITLE: &str = "Workshop map";

/// An installed VPK belonging to a campaign.
#[derive(Debug)]
pub struct CampaignFile {
    /// File name within the addons directory.
    pub file: String,
    /// File size in bytes.
    pub size: u64,
    /// When the file was last written.
    pub modified: Option<std::time::SystemTime>,
}

/// One campaign: a single VPK, or the parts of a multi-part upload.
#[derive(Debug)]
pub struct Campaign {
    /// Display title for the campaign.
    pub title: String,
    /// Installed VPKs comprising the campaign.
    pub files: Vec<CampaignFile>,
    /// Chapters in play order as (map name, display name or ""); the first is
    /// the start map.
    pub maps: Vec<(String, String)>,
}

/// Drop a trailing "Part 2" or "v1.2" so the parts of one upload group.
fn base_title(title: &str) -> String {
    let t = title.trim_end();
    // ASCII only, so the byte offsets found in `lower` are valid in `t` too
    // (full Unicode lowercasing can change a character's length).
    let lower = t.to_ascii_lowercase();
    let at_word_start = |i: usize| {
        i.checked_sub(1)
            .and_then(|previous| lower.as_bytes().get(previous))
            .is_none_or(|byte| !byte.is_ascii_alphanumeric())
    };
    let digits_end = lower.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits_end < lower.len() {
        let before = lower.get(..digits_end).unwrap_or_default().trim_end();
        if let Some(stem) = before.strip_suffix("part")
            && at_word_start(stem.len())
            && let Some(original) = t.get(..stem.len())
        {
            return original.trim_end().to_string();
        }
        let version_start = lower
            .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
            .len();
        let version = lower.get(version_start..).unwrap_or_default();
        if let Some(previous) = version_start.checked_sub(1)
            && lower.as_bytes().get(previous) == Some(&b'v')
            && at_word_start(previous)
            && version.starts_with(|c: char| c.is_ascii_digit())
            && !version.ends_with('.')
            && !version.contains("..")
            && let Some(original) = t.get(..previous)
        {
            return original.trim_end().to_string();
        }
    }
    t.to_string()
}

/// Group VPKs into campaigns: by mission file when they have one, otherwise
/// by title with any "Part N" or version suffix removed.
pub fn group(files: Vec<MapFile>, steam_titles: &HashMap<String, String>) -> Vec<Campaign> {
    /// Accumulates a campaign and both sources of chapter names.
    struct Pending {
        /// Campaign metadata and constituent files.
        campaign: Campaign,
        /// Ordered chapters from the mission metadata.
        mission_maps: Vec<(String, String)>,
        /// Fallback map names found in VPKs.
        loose_maps: Vec<String>,
    }
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Pending> = HashMap::new();
    for f in files {
        let steam_title = steam_titles.get(f.stem()).cloned();
        let title = f
            .local_title()
            .map(str::to_string)
            .or_else(|| steam_title.clone())
            .unwrap_or_else(|| {
                if is_workshop_id(f.stem()) {
                    UNRESOLVED_TITLE.to_string()
                } else {
                    f.stem().to_string()
                }
            });
        let clean = base_title(&title);
        // A file with no name from anywhere but its Workshop ID is shown as
        // "Workshop map" and stays its own campaign: the ID is the key, since
        // the shared display title would merge unrelated files.
        let unresolved =
            f.local_title().is_none() && steam_title.is_none() && is_workshop_id(f.stem());
        let key = match &f.mission {
            Some(m) if !m.key.is_empty() => format!("mission:{}", m.key),
            _ if unresolved => format!("file:{}", f.stem()),
            // A title that is only a suffix ("Part 2", "v3") has no base left,
            // so the whole title is the key.
            _ if clean.is_empty() => format!("title:{}", title.to_lowercase()),
            _ => format!("title:{}", clean.to_lowercase()),
        };
        let pending = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            Pending {
                campaign: Campaign {
                    title: if clean.is_empty() {
                        title.clone()
                    } else {
                        clean
                    },
                    files: Vec::new(),
                    maps: Vec::new(),
                },
                mission_maps: Vec::new(),
                loose_maps: Vec::new(),
            }
        });
        if let Some(m) = &f.mission
            && pending.mission_maps.is_empty()
        {
            pending.mission_maps.clone_from(&m.maps);
        }
        for m in &f.maps {
            if !pending.loose_maps.contains(m) {
                pending.loose_maps.push(m.clone());
            }
        }
        pending.campaign.files.push(CampaignFile {
            file: f.file,
            size: f.size,
            modified: f.modified,
        });
    }
    order
        .into_iter()
        .filter_map(|k| groups.remove(&k))
        .map(|p| {
            let mut campaign = p.campaign;
            // Mission chapters are in play order and named; loose .bsp
            // files are the fallback.
            campaign.maps = if p.mission_maps.is_empty() {
                p.loose_maps
                    .into_iter()
                    .map(|m| (m, String::new()))
                    .collect()
            } else {
                p.mission_maps
            };
            campaign
        })
        .collect()
}

/// Whether a file name has a VPK extension, ignoring case.
pub(super) fn is_vpk_name(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".vpk")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::testing::Scratch;

    /// A file record with only the fields grouping looks at.
    fn file(name: &str, title: Option<&str>, mission: Option<Mission>, maps: &[&str]) -> MapFile {
        MapFile {
            file: name.to_string(),
            size: 1024 * 1024,
            title: title.map(str::to_string),
            maps: maps.iter().map(std::string::ToString::to_string).collect(),
            mission,
            modified: None,
        }
    }

    #[test]
    fn titles_lose_part_and_version_suffixes() {
        assert_eq!(base_title("Dead Before Dawn Part 2"), "Dead Before Dawn");
        assert_eq!(base_title("Dead Before Dawn part2"), "Dead Before Dawn");
        assert_eq!(base_title("Urban Flight v1.2"), "Urban Flight");
        assert_eq!(base_title("Dev2"), "Dev2");
        assert_eq!(base_title("Counterpart 3"), "Counterpart 3");
        assert_eq!(base_title("Plain"), "Plain");
    }

    #[test]
    fn groups_by_mission_then_title() {
        let mission = Mission {
            key: "dbd2".into(),
            title: Some("Dead Before Dawn 2".into()),
            maps: vec![
                ("dbd2_m1".into(), "Mall".into()),
                ("dbd2_m2".into(), String::new()),
            ],
        };
        let files = vec![
            file(
                "111111111.vpk",
                None,
                Some(mission.clone()),
                &["dbd2_m2", "dbd2_m1"],
            ),
            file(
                "222222222.vpk",
                Some("whatever"),
                Some(Mission {
                    title: None,
                    maps: vec![],
                    ..mission
                }),
                &[],
            ),
            file("333333333.vpk", None, None, &["uf_m1"]),
            file("444444444.vpk", None, None, &["uf_m2"]),
            file("solo.vpk", Some("Solo Map"), None, &["solo_1"]),
        ];
        let steam = HashMap::from([
            ("333333333".to_string(), "Urban Flight Part 1".to_string()),
            ("444444444".to_string(), "Urban Flight Part 2".to_string()),
        ]);
        let groups = group(files, &steam);
        let titles: Vec<&str> = groups.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Dead Before Dawn 2", "Urban Flight", "Solo Map"]);
        assert_eq!(groups[0].files.len(), 2);
        assert_eq!(
            groups[0].maps[0],
            ("dbd2_m1".to_string(), "Mall".to_string())
        );
        assert_eq!(groups[1].files.len(), 2);
        assert_eq!(
            groups[1].maps,
            vec![
                ("uf_m1".into(), String::new()),
                ("uf_m2".into(), String::new())
            ]
        );
    }

    /// Titles whose lowercase form has other byte lengths still lose their suffix.
    #[test]
    fn non_ascii_titles_lose_suffixes_cleanly() {
        // Turkish capital I with dot: 2 bytes, but 3 bytes when lowercased in full.
        assert_eq!(base_title("\u{130}stanbul Part 2"), "\u{130}stanbul");
        assert_eq!(base_title("\u{130}stanbul v1.2"), "\u{130}stanbul");
        assert_eq!(
            base_title("\u{130}\u{130}\u{130} part3"),
            "\u{130}\u{130}\u{130}"
        );
        assert_eq!(base_title("\u{130}stanbul"), "\u{130}stanbul");
    }

    /// Titles that are only a suffix keep their own group, one per title.
    #[test]
    fn suffix_only_titles_do_not_merge() {
        let files = vec![
            file("a.vpk", Some("Part 2"), None, &["a_1"]),
            file("b.vpk", Some("v3"), None, &["b_1"]),
            file("c.vpk", Some("part 2"), None, &["c_1"]),
        ];
        let groups = group(files, &HashMap::new());
        let titles: Vec<&str> = groups.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Part 2", "v3"]);
        assert_eq!(groups[0].files.len(), 2, "same title, same campaign");
    }

    /// A numbered file with no title anywhere is "Workshop map", never its ID,
    /// and several of them stay separate campaigns.
    #[test]
    fn unresolved_workshop_files_are_separate_and_unnumbered() {
        let files = vec![
            file("555555555.vpk", None, None, &["x_1"]),
            file("666666666.vpk", None, None, &["y_1"]),
            file("777777777.vpk", None, None, &["z_1"]),
        ];
        let steam = HashMap::from([("777777777".to_string(), "Found It".to_string())]);
        let groups = group(files, &steam);
        let titles: Vec<&str> = groups.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Workshop map", "Workshop map", "Found It"]);
        assert!(groups.iter().all(|c| c.files.len() == 1));
    }

    /// A file whose name is not valid UTF-8 is not listed: it could not be
    /// deleted by name afterwards.
    #[test]
    fn names_that_are_not_utf8_are_skipped() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;
        let s = Scratch::new("utf8");
        fs::write(s.addons().join("good.vpk"), vpk::tests::sample()).unwrap();
        let bad = s.addons().join(OsStr::from_bytes(b"bad\xff.vpk"));
        fs::write(bad, vpk::tests::sample()).unwrap();
        let listed = list(&s.addons()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].file, "good.vpk");
    }

    /// The total counts real `.vpk` files only: not links, other files or folders.
    #[test]
    fn installed_bytes_counts_only_real_vpks() {
        let s = Scratch::new("bytes");
        assert_eq!(installed_bytes(&s.addons().join("missing")), 0);
        assert_eq!(installed_bytes(&s.addons()), 0);
        fs::write(s.addons().join("a.vpk"), [0u8; 100]).unwrap();
        fs::write(s.addons().join("B.VPK"), [0u8; 50]).unwrap();
        fs::write(s.addons().join("notes.txt"), [0u8; 1000]).unwrap();
        fs::create_dir_all(s.addons().join("dir.vpk")).unwrap();
        std::os::unix::fs::symlink(s.addons().join("a.vpk"), s.addons().join("link.vpk")).unwrap();
        // `.incoming` (partial downloads) is a folder and does not count.
        assert_eq!(installed_bytes(&s.addons()), 150);
    }

    /// Only regular `.vpk` files count: the image's overlay symlinks do not.
    #[test]
    fn symlinks_are_not_custom_maps() {
        let s = Scratch::new("list");
        fs::write(s.addons().join("real.vpk"), vpk::tests::sample()).unwrap();
        std::os::unix::fs::symlink(s.addons().join("real.vpk"), s.addons().join("link.vpk"))
            .unwrap();
        let listed = list(&s.addons()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title.as_deref(), Some("Dead Before Dawn"));
    }
}
