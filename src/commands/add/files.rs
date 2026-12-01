//! Putting files into `addons/`: downloading a direct link or Workshop item,
//! checking it really is a VPK (or a ZIP of them), and moving it into place.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::commands::installed::{MapFile, is_vpk_name};
use crate::download::human_size;
use crate::fetch::Fetcher;
use crate::vpk;
use crate::workshop;

/// Make a download name safe to use as a file name in `addons/`.
pub(super) fn sanitize(raw: &str) -> String {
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
pub(super) fn name_from_url(url: &str) -> String {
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

/// Tests for installing files.
#[cfg(test)]
mod tests {
    use super::super::super::testing::{Scratch, zip_of};
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize("../../etc/passwd"), "passwd");
        assert_eq!(sanitize("My Map (v2).vpk"), "My_Map__v2_.vpk");
        assert_eq!(sanitize(".hidden.vpk"), "hidden.vpk");
        assert_eq!(sanitize(""), "map");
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

        let listed = crate::commands::list(&s.addons()).unwrap();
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
        assert!(err.to_string().contains("more than the limit"));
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
