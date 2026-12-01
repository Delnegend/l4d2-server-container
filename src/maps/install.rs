//! Putting files into `addons/`: downloading a direct link or Workshop item,
//! checking it really is a VPK (or a ZIP of them), and moving it into place.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result, anyhow, bail};

use super::installed::{MapFile, installed_bytes, is_vpk_name};
use crate::maps::vpk;
use crate::maps::workshop;
use crate::net::download::TooLarge;
use crate::net::download::human_size;
use crate::net::fetch::Fetcher;

/// A small stable hash of `text` (FNV-1a, 32 bits), used to keep names that
/// differ only in characters that had to be replaced apart.
fn fnv1a(text: &str) -> u32 {
    text.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

/// Make a download name safe to use as a file name in `addons/`.
///
/// Only ASCII letters, digits and `. - _` are kept. When a character had to be
/// replaced, `_` and 8 hex digits of a hash of the original name go before the
/// extension, so `地图一.vpk` and `地图二.vpk` stay different files. A name
/// that was a `.vpk` keeps that extension even if sanitizing stripped it (a
/// file literally called `.vpk`).
pub fn sanitize(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut replaced = false;
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                replaced = true;
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() {
        return "map".to_string();
    }
    let mut name = if replaced {
        let hash = fnv1a(base);
        match cleaned.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => format!("{stem}_{hash:08x}.{ext}"),
            _ => format!("{cleaned}_{hash:08x}"),
        }
    } else {
        cleaned.to_string()
    };
    if is_vpk_name(base) && !is_vpk_name(&name) {
        name.push_str(".vpk");
    }
    name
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

/// How much more the custom maps may take: the global `limit`, minus what is
/// `used`, plus `freed` (a file about to be replaced).
///
/// # Errors
/// Fails with a plain message when nothing is left.
fn room_left(limit: u64, used: u64, freed: u64) -> Result<u64> {
    let room = limit.saturating_sub(used).saturating_add(freed);
    if room == 0 {
        bail!(
            "the maps folder is full ({} of {} used). Delete a map first",
            human_size(used),
            human_size(limit)
        );
    }
    Ok(room)
}

/// Turn a "file is too large" failure into one that talks about the maps limit.
fn out_of_room(error: anyhow::Error, limit: u64, used: u64) -> anyhow::Error {
    if error.is::<TooLarge>() {
        anyhow!(
            "it does not fit: the maps folder uses {} of its {} limit",
            human_size(used),
            human_size(limit)
        )
    } else {
        error
    }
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
    limit: u64,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<MapFile>> {
    let used = installed_bytes(addons);
    let room = room_left(limit, used, 0)?;
    let incoming = addons.join(".incoming");
    fs::create_dir_all(&incoming)?;
    let download = incoming.join("direct.part");
    let result = async {
        fetcher
            .download(
                &|c: &reqwest::Client| c.get(url),
                &download,
                Some(room),
                progress,
            )
            .await
            .map_err(|e| out_of_room(e, limit, used))?;
        let addons = addons.to_path_buf();
        let incoming = incoming.clone();
        let download = download.clone();
        let name_hint = sanitize(name_hint);
        tokio::task::spawn_blocking(move || {
            install_download(&addons, &incoming, &download, &name_hint, room)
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
/// size (and not older than Steam's last update) is left alone; otherwise it is
/// replaced. One failure does not stop the others. Items past the run's caps
/// (see [`workshop::limit_run`]) are reported as skipped.
pub async fn add_workshop(
    addons: &Path,
    fetcher: &Fetcher,
    items: Vec<workshop::Item>,
    limit: u64,
    mut status: impl FnMut(String),
) -> Vec<Outcome> {
    let incoming = addons.join(".incoming");
    let mut items = items;
    workshop::limit_run(&mut items);
    let total = items.len();
    let mut out = Vec::new();
    for (n, item) in items.into_iter().enumerate() {
        // The title is enough: the Workshop ID is not something to show.
        let label = item.title.clone();
        let result =
            install_workshop_item(addons, &incoming, fetcher, &item, limit, |done, size| {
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
            })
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
    limit: u64,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<Done> {
    if let Some(why) = &item.skip {
        bail!("{why}");
    }
    if !workshop::valid_id(&item.id) {
        bail!("Steam gave an item id that is not a plain number");
    }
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
    let target = addons.join(format!("{}.vpk", item.id));
    // The size of the file this one replaces, which is given back to the budget.
    let replaced = match target.symlink_metadata() {
        Ok(meta) if meta.is_file() && is_current(meta.len(), meta.modified().ok(), item) => {
            return Ok(Done::Current);
        }
        Ok(meta) if !meta.is_file() => {
            bail!("{} exists and is not a regular file", target.display())
        }
        Ok(meta) => Some(meta.len()),
        Err(_) => None,
    };
    let existed = replaced.is_some();
    let used = installed_bytes(addons);
    let room = room_left(limit, used, replaced.unwrap_or(0))?;
    if item.file_size > room {
        bail!(
            "it is {} but only {} is left of the {} limit for maps. Delete a map first",
            human_size(item.file_size),
            human_size(room),
            human_size(limit)
        );
    }
    fs::create_dir_all(incoming)?;
    let part = incoming.join(format!("{}.part", item.id));
    fetcher
        .download(
            &|c: &reqwest::Client| {
                c.get(url)
                    .header(reqwest::header::USER_AGENT, "Valve/Steam")
            },
            &part,
            Some(room),
            progress,
        )
        .await
        .map_err(|e| out_of_room(e, limit, used))?;
    let file = format!("{}.vpk", item.id);
    let expected = item.file_size;
    let map = tokio::task::spawn_blocking(move || -> Result<MapFile> {
        let got = fs::metadata(&part)?.len();
        if expected > 0 && got != expected {
            bail!("the download is incomplete");
        }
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

/// Whether the installed file is the item's current version: the size matches
/// Steam's, and, when Steam says when the item last changed, the file was
/// written at or after that moment.
fn is_current(len: u64, modified: Option<SystemTime>, item: &workshop::Item) -> bool {
    if item.file_size == 0 || len != item.file_size {
        return false;
    }
    let Some(updated) = item.time_updated else {
        return true;
    };
    let Some(updated_at) = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(updated)) else {
        return false;
    };
    modified.is_some_and(|m| m >= updated_at)
}

/// A staged VPK that passed inspection and is ready to move into place.
struct Ready {
    /// Where it is now.
    path: PathBuf,
    /// Its final file name in `addons/`.
    name: String,
    /// What the VPK contains.
    summary: vpk::Summary,
    /// Size in bytes.
    size: u64,
    /// Last write time.
    modified: Option<SystemTime>,
}

/// Move every file into `addons/`, all or nothing: if one move fails, the
/// ones already moved are removed again.
fn place_all(
    addons: &Path,
    ready: Vec<Ready>,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> Result<Vec<MapFile>> {
    let mut placed: Vec<PathBuf> = Vec::new();
    let mut installed = Vec::new();
    for file in ready {
        let dest = addons.join(&file.name);
        if let Err(e) = rename(&file.path, &dest) {
            for done in &placed {
                let _ = fs::remove_file(done);
            }
            return Err(anyhow::Error::new(e).context(format!("could not install `{}`", file.name)));
        }
        placed.push(dest);
        installed.push(MapFile::new(
            file.name,
            file.size,
            file.modified,
            file.summary,
        ));
    }
    Ok(installed)
}

/// Install a downloaded VPK or the VPKs inside a ZIP archive. Either every
/// file in it is installed or none is.
fn install_download(
    addons: &Path,
    incoming: &Path,
    download: &Path,
    name_hint: &str,
    room: u64,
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
        unzip_vpks(download, incoming, room)?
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
    // Look at every file before moving any, so one bad VPK leaves addons/ alone.
    let mut ready = Vec::new();
    for (path, name) in staged {
        let summary =
            vpk::inspect(&path).with_context(|| format!("`{name}` is not a valid VPK"))?;
        let meta = fs::metadata(&path)?;
        ready.push(Ready {
            path,
            name,
            summary,
            size: meta.len(),
            modified: meta.modified().ok(),
        });
    }
    place_all(addons, ready, |from, to| fs::rename(from, to))
}

/// Extract VPKs from an archive, never writing more than `room` bytes in all.
fn unzip_vpks(zip_path: &Path, incoming: &Path, room: u64) -> Result<Vec<(PathBuf, String)>> {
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
        let budget = room.saturating_sub(total);
        let written = std::io::copy(&mut (&mut entry).take(budget.saturating_add(1)), &mut dest)?;
        total = total.saturating_add(written);
        if written > budget {
            bail!(
                "the ZIP is too big for the space left for maps ({})",
                human_size(room)
            );
        }
        out.push((staged, name));
    }
    if out.is_empty() {
        bail!("the ZIP has no .vpk files in it");
    }
    Ok(out)
}

/// Tests for installing files.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps::testing::{Scratch, zip_of};

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize("clean_name-2.vpk"), "clean_name-2.vpk");
        assert_eq!(sanitize(".hidden.vpk"), "hidden.vpk");
        assert_eq!(sanitize(""), "map");
    }

    #[test]
    fn non_ascii_names_stay_distinct() {
        let one = sanitize("地图一.vpk");
        let two = sanitize("地图二.vpk");
        assert_ne!(one, two);
        // "___", "_", 8 hex digits, ".vpk"
        assert!(one.starts_with("____"), "{one}");
        assert!(is_vpk_name(&one));
        assert_eq!(one.len(), 3 + 1 + 8 + 4);
        assert!(
            one.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        );
        // The same input always gives the same name, and the result is final.
        assert_eq!(sanitize("地图一.vpk"), one);
        assert_eq!(sanitize(&one), one);
        // A name without extension, and a mixed one.
        assert_eq!(sanitize("地图").len(), 2 + 1 + 8);
        assert!(sanitize("map 一.zip").starts_with("map__"));
        // Names that were already clean are not touched.
        assert_eq!(sanitize("clean-name_1.vpk"), "clean-name_1.vpk");
        assert_eq!(sanitize("a b.vpk").len(), "a_b".len() + 1 + 8 + 4);
    }

    #[test]
    fn a_file_called_dot_vpk_keeps_its_extension() {
        assert_eq!(sanitize(".vpk"), "vpk.vpk");
        assert_eq!(sanitize(".VPK"), "VPK.vpk");
        assert_eq!(sanitize("dir/.vpk"), "vpk.vpk");
        // Other names that lose a dot are left without one.
        assert_eq!(sanitize(".hidden.zip"), "hidden.zip");

        let s = Scratch::new("dotvpk");
        let dl = s.incoming().join("dl.part");
        fs::write(&dl, zip_of(&[(".vpk", &vpk::tests::sample())])).unwrap();
        let got = install_download(&s.addons(), &s.incoming(), &dl, "c.zip", 1 << 20).unwrap();
        assert_eq!(got[0].file, "vpk.vpk");
        let listed = super::super::installed::list(&s.addons()).unwrap();
        assert_eq!(listed.len(), 1);
    }

    #[test]
    fn zip_with_a_bad_vpk_installs_nothing() {
        let s = Scratch::new("halfzip");
        let dl = s.incoming().join("dl.part");
        let good = vpk::tests::sample();
        fs::write(
            &dl,
            zip_of(&[("a.vpk", &good), ("b.vpk", b"\x34\x12\xaa\x55 broken")]),
        )
        .unwrap();
        let err = install_download(&s.addons(), &s.incoming(), &dl, "c.zip", 1 << 20).unwrap_err();
        assert!(err.to_string().contains("b.vpk"), "{err:#}");
        let left: Vec<_> = fs::read_dir(s.addons())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from(".incoming")]);

        // Fixing the ZIP and retrying is not blocked by a leftover a.vpk.
        fs::write(&dl, zip_of(&[("a.vpk", &good), ("b.vpk", &good)])).unwrap();
        let got = install_download(&s.addons(), &s.incoming(), &dl, "c.zip", 1 << 20).unwrap();
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn a_failed_move_removes_the_ones_already_moved() {
        let s = Scratch::new("rollback");
        let ready: Vec<Ready> = ["a.vpk", "b.vpk", "c.vpk"]
            .iter()
            .map(|name| {
                let path = s.incoming().join(format!("{name}.part"));
                fs::write(&path, vpk::tests::sample()).unwrap();
                Ready {
                    path,
                    name: (*name).to_string(),
                    summary: vpk::Summary::default(),
                    size: 1,
                    modified: None,
                }
            })
            .collect();
        let mut calls = 0usize;
        let err = place_all(&s.addons(), ready, |from, to| {
            calls += 1;
            if calls == 3 {
                Err(std::io::Error::other("disk full"))
            } else {
                fs::rename(from, to)
            }
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("c.vpk"), "{err:#}");
        assert!(!s.addons().join("a.vpk").exists());
        assert!(!s.addons().join("b.vpk").exists());
    }

    #[test]
    fn current_needs_size_and_a_fresh_enough_file() {
        use std::time::{Duration, SystemTime};
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let mut item = workshop::Item::for_test("12345678", "http://x/", 100);
        // Size only, when Steam gives no update time.
        assert!(is_current(100, None, &item));
        assert!(!is_current(99, None, &item));
        item.file_size = 0;
        assert!(!is_current(0, None, &item));
        item.file_size = 100;
        // With an update time the file must be at least as new.
        item.time_updated = Some(1000);
        assert!(is_current(100, Some(at(1000)), &item));
        assert!(is_current(100, Some(at(5000)), &item));
        assert!(!is_current(100, Some(at(999)), &item));
        assert!(!is_current(100, None, &item));
        assert!(!is_current(101, Some(at(5000)), &item));
    }

    /// An item served by a local server, for the Workshop install path.
    async fn workshop_install(s: &Scratch, id: &str, body: Vec<u8>, declared: u64) -> Result<Done> {
        use std::io::Write;
        let (url, _) = crate::net::testing::serve(move |mut c: std::net::TcpStream| {
            crate::net::testing::read_request(&mut c);
            let _ = c.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = c.write_all(&body);
        });
        let item = workshop::Item::for_test(id, &url, declared);
        let fetcher = Fetcher::new().unwrap();
        install_workshop_item(
            &s.addons(),
            &s.incoming(),
            &fetcher,
            &item,
            1 << 20,
            |_, _| {},
        )
        .await
    }

    #[tokio::test]
    async fn workshop_download_must_match_the_declared_size() {
        let s = Scratch::new("wsize");
        let sample = vpk::tests::sample();
        let len = u64::try_from(sample.len()).unwrap();

        let err = workshop_install(&s, "12345678", sample.clone(), len + 10)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("the download is incomplete"),
            "{err:#}"
        );
        assert!(!s.addons().join("12345678.vpk").exists());

        let done = workshop_install(&s, "12345678", sample.clone(), len)
            .await
            .unwrap();
        assert!(matches!(done, Done::Installed(_)));
        // Size 0 means Steam did not say: no size check.
        let done = workshop_install(&s, "23456789", sample, 0).await.unwrap();
        assert!(matches!(done, Done::Installed(_)));
    }

    /// What is left is the global limit minus what is used, with a replaced
    /// file given back, and a full folder says so.
    #[test]
    fn room_is_what_is_left_of_the_limit() {
        assert_eq!(room_left(100, 40, 0).unwrap(), 60);
        assert_eq!(room_left(100, 40, 10).unwrap(), 70);
        assert_eq!(room_left(100, 0, 0).unwrap(), 100);
        // Over the limit already (the limit was lowered): nothing is left.
        for used in [100, 150] {
            let err = room_left(100, used, 0).unwrap_err().to_string();
            assert!(err.contains("folder is full"), "{err}");
        }
        // Replacing a file in a full folder is still possible.
        assert_eq!(room_left(100, 100, 30).unwrap(), 30);
    }

    /// A direct download into a full maps folder is refused before any request.
    #[tokio::test]
    async fn a_full_folder_refuses_direct_downloads() {
        let s = Scratch::new("dfull");
        let sample = vpk::tests::sample();
        fs::write(s.addons().join("old.vpk"), &sample).unwrap();
        let limit = u64::try_from(sample.len()).unwrap();
        let fetcher = Fetcher::new().unwrap();
        let err = add(
            &s.addons(),
            &fetcher,
            "http://127.0.0.1:1/new.vpk",
            "new.vpk",
            limit,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("folder is full"), "{err:#}");
    }

    /// A Workshop item bigger than what is left is refused up front, but a file
    /// that is being replaced gives its own size back.
    #[tokio::test]
    async fn workshop_items_must_fit_the_global_limit() {
        let s = Scratch::new("wroom");
        let sample = vpk::tests::sample();
        let len = u64::try_from(sample.len()).unwrap();
        fs::write(s.addons().join("other.vpk"), &sample).unwrap();
        let fetcher = Fetcher::new().unwrap();
        let try_install = |id: &str, declared: u64, limit: u64| {
            let item = workshop::Item::for_test(id, "http://127.0.0.1:1/", declared);
            let (addons, incoming) = (s.addons(), s.incoming());
            let fetcher = &fetcher;
            async move {
                install_workshop_item(&addons, &incoming, fetcher, &item, limit, |_, _| {}).await
            }
        };
        // 5 bytes left, the item is `len`.
        let err = try_install("12345678", len, len + 5).await.unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("left of the") && text.contains("Delete a map"),
            "{text}"
        );

        // Replacing `<id>.vpk` (same length, newer on Steam) frees its own size,
        // so it passes the size check and only fails on the unreachable address.
        fs::write(s.addons().join("23456789.vpk"), &sample).unwrap();
        let err = try_install("23456789", len + 1, 2 * len + 2)
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("left of the"), "{err:#}");
    }

    #[tokio::test]
    async fn workshop_ids_cannot_escape_addons() {
        let s = Scratch::new("wid");
        for id in ["../evil", "12/34", "", "12345678901234567890123"] {
            let err = workshop_install(&s, id, vpk::tests::sample(), 0)
                .await
                .unwrap_err();
            assert!(
                err.to_string().contains("not a plain number"),
                "{id}: {err:#}"
            );
        }
        assert!(!s.addons().parent().unwrap().join("evil.vpk").exists());
    }

    #[tokio::test]
    async fn skipped_items_are_not_downloaded() {
        let s = Scratch::new("wskip");
        let mut item = workshop::Item::for_test("12345678", "http://127.0.0.1:1/", 1);
        item.skip = Some("too many items in one run".to_string());
        let fetcher = Fetcher::new().unwrap();
        let err = install_workshop_item(
            &s.addons(),
            &s.incoming(),
            &fetcher,
            &item,
            1 << 20,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert_eq!(err.to_string(), "too many items in one run");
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

        let listed = super::super::installed::list(&s.addons()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title.as_deref(), Some("Dead Before Dawn"));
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
        assert!(err.to_string().contains("too big for the space left"));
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
