//! Custom map management: addon VPKs in `left4dead2/addons/`, which is the
//! only place the engine mounts them from. New or removed VPKs take effect on
//! the next server restart.
//!
//! Listing and Workshop installs follow references/l4d2-maps.py and
//! references/l4d2-download.py.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::download::human_size;
use crate::fetch::Fetcher;
use crate::vpk::{self, Mission};
use crate::workshop;

/// A locally installed custom map VPK and its metadata.
#[derive(Debug, Clone)]
pub struct MapFile {
    /// File name within the addons directory.
    pub file: String,
    /// File size in bytes.
    pub size: u64,
    /// `addontitle` from addoninfo.txt.
    pub title: Option<String>,
    /// `maps/*.bsp` inside the VPK.
    pub maps: Vec<String>,
    /// Campaign mission metadata, if present.
    pub mission: Option<Mission>,
    /// When the file was last written. A file newer than the running server
    /// has not been loaded by it yet.
    pub modified: Option<std::time::SystemTime>,
}

impl MapFile {
    /// Build an installed file record from inspected metadata.
    fn new(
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
        let name = entry.file_name().to_string_lossy().into_owned();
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

/// File names that are Workshop IDs, for a title lookup.
pub fn workshop_ids(files: &[MapFile]) -> Vec<String> {
    files
        .iter()
        .map(MapFile::stem)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_string)
        .collect()
}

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
    let lower = t.to_lowercase();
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
            .unwrap_or_else(|| f.stem().to_string());
        let clean = base_title(&title);
        let key = match &f.mission {
            Some(m) if !m.key.is_empty() => format!("mission:{}", m.key),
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
fn is_vpk_name(name: &str) -> bool {
    name.to_lowercase().ends_with(".vpk")
}

/// Make a download name safe to use as a file name in `addons/`.
pub fn sanitize(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        "map".to_string()
    } else {
        cleaned
    }
}

/// The last path segment of a URL, without query or fragment.
pub fn name_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let path = path.split("://").nth(1).unwrap_or(path);
    // Drop the host, then take the last non-empty path segment.
    let after_host = path.split_once('/').map_or("", |(_, rest)| rest);
    let segment = after_host
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or("map");
    sanitize(segment)
}

/// Download `url` and install every VPK it contains (a bare VPK, or a ZIP of
/// them). Returns what was installed.
///
/// # Errors
/// Returns an error if downloading, unpacking, or installing the VPKs fails.
pub async fn add(
    addons: &Path,
    fetcher: &Fetcher,
    url: &str,
    name_hint: &str,
    max_bytes: u64,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<MapFile>> {
    let incoming = addons.join(".incoming");
    fs::create_dir_all(&incoming)?;
    let download = incoming.join("direct.part");
    let result = async {
        fetcher
            .download(
                &|c: &reqwest::Client| c.get(url),
                &download,
                Some(max_bytes),
                progress,
            )
            .await?;
        let addons = addons.to_path_buf();
        let incoming = incoming.clone();
        let download = download.clone();
        let name_hint = sanitize(name_hint);
        tokio::task::spawn_blocking(move || {
            install_download(&addons, &incoming, &download, &name_hint, max_bytes)
        })
        .await?
    }
    .await;
    let _ = fs::remove_dir_all(&incoming);
    result
}

/// Result of successfully processing a Workshop item.
#[derive(Debug)]
pub enum Done {
    /// A new VPK was installed.
    Installed(MapFile),
    /// An existing VPK was replaced.
    Updated(MapFile),
    /// Already installed with the same size.
    Current,
}

/// The result of processing one requested item.
#[derive(Debug)]
pub struct Outcome {
    /// Human-readable item identifier.
    pub label: String,
    /// Installation result or an explanatory error.
    pub result: Result<Done, String>,
}

/// Download Workshop items as `<id>.vpk`. An installed file with the same
/// size is left alone; a different size is replaced. One failure does not
/// stop the others.
pub async fn add_workshop(
    addons: &Path,
    fetcher: &Fetcher,
    items: Vec<workshop::Item>,
    max_bytes: u64,
    mut status: impl FnMut(String),
) -> Vec<Outcome> {
    let incoming = addons.join(".incoming");
    let total = items.len();
    let mut out = Vec::new();
    for (n, item) in items.into_iter().enumerate() {
        // The title is enough: the Workshop ID is not something to show.
        let label = item.title.clone();
        let result = install_workshop_item(
            addons,
            &incoming,
            fetcher,
            &item,
            max_bytes,
            |done, size| {
                let pct = size.filter(|&s| s > 0).map(|s| {
                    format!(
                        " ({}%)",
                        u128::from(done)
                            .saturating_mul(100)
                            .checked_div(u128::from(s))
                            .unwrap_or_default()
                    )
                });
                status(format!(
                    "Downloading {}/{total}: {}\n{}{}{}",
                    n.saturating_add(1),
                    item.title,
                    human_size(done),
                    size.map_or_default(|s| format!(" of {}", human_size(s))),
                    pct.unwrap_or_default()
                ));
            },
        )
        .await
        .map_err(|e| format!("{e:#}"));
        out.push(Outcome { label, result });
    }
    let _ = fs::remove_dir_all(&incoming);
    out
}

/// Download and install one Workshop item, unless it is already current.
async fn install_workshop_item(
    addons: &Path,
    incoming: &Path,
    fetcher: &Fetcher,
    item: &workshop::Item,
    max_bytes: u64,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<Done> {
    if item.result != 1 {
        bail!(
            "Steam has no file for it; it may be removed or private (result code {})",
            item.result
        );
    }
    let Some(url) = item.file_url.as_deref() else {
        bail!("Steam gives no direct download link for it");
    };
    if workshop::is_preview_url(url) {
        bail!("it is a collection or preview only, with no game file");
    }
    if item.file_size > max_bytes {
        bail!(
            "it is {} but the limit is {}",
            human_size(item.file_size),
            human_size(max_bytes)
        );
    }
    let target = addons.join(format!("{}.vpk", item.id));
    let existed = match target.symlink_metadata() {
        Ok(meta) if meta.is_file() && item.file_size > 0 && meta.len() == item.file_size => {
            return Ok(Done::Current);
        }
        Ok(meta) if !meta.is_file() => {
            bail!("{} exists and is not a regular file", target.display())
        }
        Ok(_) => true,
        Err(_) => false,
    };
    fs::create_dir_all(incoming)?;
    let part = incoming.join(format!("{}.part", item.id));
    fetcher
        .download(
            &|c: &reqwest::Client| {
                c.get(url)
                    .header(reqwest::header::USER_AGENT, "Valve/Steam")
            },
            &part,
            Some(max_bytes),
            progress,
        )
        .await?;
    let file = format!("{}.vpk", item.id);
    let map = tokio::task::spawn_blocking(move || -> Result<MapFile> {
        let summary = vpk::inspect(&part).context("the download is not a valid VPK")?;
        let meta = fs::metadata(&part)?;
        fs::rename(&part, &target)?;
        Ok(MapFile::new(
            file,
            meta.len(),
            meta.modified().ok(),
            summary,
        ))
    })
    .await??;
    Ok(if existed {
        Done::Updated(map)
    } else {
        Done::Installed(map)
    })
}

/// Install a downloaded VPK or the VPKs inside a ZIP archive.
fn install_download(
    addons: &Path,
    incoming: &Path,
    download: &Path,
    name_hint: &str,
    max_bytes: u64,
) -> Result<Vec<MapFile>> {
    let mut head = [0u8; 4];
    fs::File::open(download)?
        .read_exact(&mut head)
        .context("the download is empty")?;

    // (staged path, final file name)
    let staged: Vec<(PathBuf, String)> = if vpk::has_signature(&head) {
        let name = if is_vpk_name(name_hint) {
            name_hint.to_string()
        } else {
            format!("{}.vpk", name_hint.trim_end_matches(".zip"))
        };
        vec![(download.to_path_buf(), name)]
    } else if head == *b"PK\x03\x04" {
        unzip_vpks(download, incoming, max_bytes)?
    } else {
        bail!(
            "the download is neither a .vpk nor a .zip (check that the link points at the file itself, not a web page)"
        );
    };

    for (_, name) in &staged {
        if addons.join(name).symlink_metadata().is_ok() {
            bail!("`{name}` is already installed; delete it first to replace it");
        }
    }
    let mut installed = Vec::new();
    for (path, name) in staged {
        let summary =
            vpk::inspect(&path).with_context(|| format!("`{name}` is not a valid VPK"))?;
        let meta = fs::metadata(&path)?;
        fs::rename(&path, addons.join(&name))?;
        installed.push(MapFile::new(
            name,
            meta.len(),
            meta.modified().ok(),
            summary,
        ));
    }
    Ok(installed)
}

/// Extract VPKs from an archive while enforcing the total size limit.
fn unzip_vpks(zip_path: &Path, incoming: &Path, max_bytes: u64) -> Result<Vec<(PathBuf, String)>> {
    let mut archive = zip::ZipArchive::new(fs::File::open(zip_path)?).context("unreadable ZIP")?;
    let mut out = Vec::new();
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Some(inner) = entry.enclosed_name() else {
            continue;
        };
        let Some(file_name) = inner.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if !is_vpk_name(&file_name) {
            continue;
        }
        let name = sanitize(&file_name);
        if out.iter().any(|(_, n): &(PathBuf, String)| n == &name) {
            bail!("the ZIP contains `{name}` twice");
        }
        let staged = incoming.join(format!("{}.vpk.part", out.len()));
        let mut dest = fs::File::create(&staged)?;
        // Cap what is written, whatever the ZIP's headers claim.
        let budget = max_bytes.saturating_sub(total);
        let written = std::io::copy(&mut (&mut entry).take(budget.saturating_add(1)), &mut dest)?;
        total = total.saturating_add(written);
        if written > budget {
            bail!(
                "the ZIP unpacks to more than the limit of {}",
                human_size(max_bytes)
            );
        }
        out.push((staged, name));
    }
    if out.is_empty() {
        bail!("the ZIP has no .vpk files in it");
    }
    Ok(out)
}

/// Delete one custom VPK by file name.
///
/// # Errors
/// Returns an error if the map does not exist or cannot be removed.
pub fn delete(addons: &Path, name: &str) -> Result<()> {
    let known = list(addons)?;
    let Some(entry) = known.iter().find(|m| m.file == name) else {
        bail!("no custom map named `{name}`; see /maps list");
    };
    fs::remove_file(addons.join(&entry.file))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize("My Map (v2).vpk"), "My_Map__v2_.vpk");
        assert_eq!(sanitize(".hidden.vpk"), "hidden.vpk");
        assert_eq!(sanitize(""), "map");
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("l4d2d-maps-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("addons/.incoming")).unwrap();
            Self(dir)
        }
        fn addons(&self) -> PathBuf {
            self.0.join("addons")
        }
        fn incoming(&self) -> PathBuf {
            self.0.join("addons/.incoming")
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in files {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn installs_bare_vpk_and_refuses_duplicate() {
        let s = Scratch::new("bare");
        let dl = s.incoming().join("dl.part");
        fs::write(&dl, vpk::tests::sample()).unwrap();
        // No extension in the link: content decides, .vpk is appended.
        let got = install_download(&s.addons(), &s.incoming(), &dl, "download", 1 << 20).unwrap();
        assert_eq!(got[0].file, "download.vpk");
        assert_eq!(got[0].maps, vec!["dbd_m1", "dbd_m2"]);

        fs::write(&dl, vpk::tests::sample()).unwrap();
        let err = install_download(&s.addons(), &s.incoming(), &dl, "download.vpk", 1 << 20);
        assert!(err.unwrap_err().to_string().contains("already installed"));

        // Overlay symlinks are not custom maps.
        std::os::unix::fs::symlink(s.addons().join("download.vpk"), s.addons().join("link.vpk"))
            .unwrap();
        let listed = list(&s.addons()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title.as_deref(), Some("Dead Before Dawn"));

        assert!(delete(&s.addons(), "link.vpk").is_err());
        delete(&s.addons(), "download.vpk").unwrap();
        assert!(list(&s.addons()).unwrap().is_empty());
    }

    #[test]
    fn installs_vpks_from_zip() {
        let s = Scratch::new("zip");
        let dl = s.incoming().join("dl.part");
        let sample = vpk::tests::sample();
        fs::write(
            &dl,
            zip_of(&[
                ("readme.txt", b"hi"),
                ("campaign/../../evil one.vpk", &sample),
                ("campaign/two.VPK", &sample),
            ]),
        )
        .unwrap();
        let got = install_download(&s.addons(), &s.incoming(), &dl, "c.zip", 1 << 20).unwrap();
        let mut names: Vec<_> = got.iter().map(|m| m.file.clone()).collect();
        names.sort();
        // The path-escaping entry is skipped, not written outside addons/.
        assert_eq!(names, vec!["two.VPK"]);
        assert!(s.addons().join("two.VPK").is_file());
    }

    #[test]
    fn rejects_web_pages_and_oversized_zips() {
        let s = Scratch::new("bad");
        let dl = s.incoming().join("dl.part");
        fs::write(&dl, b"<!doctype html><html>").unwrap();
        let err = install_download(&s.addons(), &s.incoming(), &dl, "x.vpk", 1 << 20).unwrap_err();
        assert!(err.to_string().contains("neither a .vpk nor a .zip"));

        fs::write(&dl, zip_of(&[("big.vpk", &vec![0u8; 4096])])).unwrap();
        let err = install_download(&s.addons(), &s.incoming(), &dl, "x.zip", 1024).unwrap_err();
        assert!(err.to_string().contains("more than the limit"));
    }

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

    #[test]
    fn names_from_urls() {
        assert_eq!(
            name_from_url("https://x.org/files/dbd2.zip?dl=1"),
            "dbd2.zip"
        );
        assert_eq!(name_from_url("https://x.org/"), "map");
        assert_eq!(name_from_url("https://x.org/a/b/"), "b");
    }
}
