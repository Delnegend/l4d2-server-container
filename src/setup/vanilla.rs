//! The game's own files: which build is installed, which is the newest, and
//! downloading, checking and unpacking one. Used at start-up (`bootstrap`) and
//! by the scheduled update (`server::updater`).

use std::fmt::Write as _;
use std::fs;
use std::io::{BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::config::Settings;
use crate::log::fail;
use crate::net::download::{self, human_size};
use crate::state::{AppState, Phase};

/// Repository hosting packaged vanilla server releases.
const RELEASE_REPO: &str = "Delnegend/l4d2-server-container";

/// Name of the checksum list inside a release.
const SUMS_FILE: &str = "sha256sums.txt";

/// File in the data directory that exists while server files are being
/// unpacked. If it is still there at the next start, the unpacking was cut
/// short and the install cannot be trusted.
const INSTALLING_MARKER: &str = ".installing";

/// Releases requested per page from the GitHub API (the API's maximum).
const RELEASES_PER_PAGE: usize = 100;

/// Maximum number of release pages walked before giving up.
const MAX_RELEASE_PAGES: u32 = 10;

/// GitHub release metadata needed to install a server.
#[derive(Deserialize)]
pub struct Release {
    /// Release version tag.
    tag_name: String,
    /// Draft releases are excluded even when queried with a token.
    #[serde(default)]
    draft: bool,
    /// Downloadable release assets.
    #[serde(default)]
    assets: Vec<Asset>,
}

impl Release {
    /// The release's version tag, such as `vanilla-2.2.4.3-26770943`.
    pub fn tag(&self) -> &str {
        &self.tag_name
    }

    /// The archive pieces and the checksum list: what has to be downloaded.
    fn files(&self) -> Vec<Asset> {
        self.assets
            .iter()
            .filter(|a| {
                a.name.ends_with(".tar.zst")
                    || a.name.contains(".tar.zst.part")
                    || a.name == SUMS_FILE
            })
            .cloned()
            .collect()
    }

    /// The names of the archive pieces (not the checksum list).
    fn archives(&self) -> Vec<String> {
        self.files()
            .into_iter()
            .filter(|a| a.name != SUMS_FILE)
            .map(|a| a.name)
            .collect()
    }
}

/// Downloadable GitHub release asset.
#[derive(Deserialize, Clone)]
struct Asset {
    /// Asset filename.
    name: String,
    /// Published size, when available.
    size: Option<u64>,
    /// Direct download URL.
    browser_download_url: String,
}

/// Determine the installed vanilla version from its marker or Steam metadata.
pub fn installed_tag(data_dir: &Path) -> String {
    if let Ok(tag) = fs::read_to_string(data_dir.join(".vanilla_version")) {
        let tag = tag.trim();
        if !tag.is_empty() {
            return tag.to_string();
        }
    }
    let inf = fs::read_to_string(data_dir.join("left4dead2/steam.inf")).unwrap_or_default();
    inf.lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("patchversion")
                .then(|| format!("vanilla-{}", value.trim()))
        })
        .unwrap_or_default()
}

/// What is on the volume: `None` when there is no usable install (nothing
/// there, or an unpacking that was interrupted), otherwise the installed
/// version tag, which is empty when it cannot be told.
fn complete_install(data_dir: &Path) -> Option<String> {
    let present = data_dir.join("srcds_run").is_file() && data_dir.join("left4dead2").is_dir();
    let interrupted = data_dir.join(INSTALLING_MARKER).exists();
    (present && !interrupted).then(|| installed_tag(data_dir))
}

/// Fetch the newest vanilla release from GitHub.
///
/// # Errors
/// Returns an error when GitHub cannot be reached or answers badly.
pub async fn fetch_latest_release(
    s: &Settings,
    client: &reqwest::Client,
) -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases");
    fetch_latest_release_from(&url, s.github_token.as_deref(), client, RELEASES_PER_PAGE).await
}

/// Walk release pages from `releases_url` until a published `vanilla-*`
/// release is found or the list ends.
async fn fetch_latest_release_from(
    releases_url: &str,
    token: Option<&str>,
    client: &reqwest::Client,
    per_page: usize,
) -> Result<Option<Release>> {
    for page in 1..=MAX_RELEASE_PAGES {
        let url = format!("{releases_url}?per_page={per_page}&page={page}");
        let mut req = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(15));
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        let releases: Vec<Release> = req.send().await?.error_for_status()?.json().await?;
        let count = releases.len();
        if let Some(found) = releases
            .into_iter()
            .find(|r| !r.draft && r.tag_name.starts_with("vanilla-"))
        {
            return Ok(Some(found));
        }
        if count < per_page {
            return Ok(None);
        }
    }
    Ok(None)
}

/// Install or update server files, retaining an existing install if offline.
pub async fn ensure_server_files(app_state: &AppState) -> Result<(), String> {
    let s = &app_state.settings;
    let data_dir = &s.data_dir;
    let interrupted = data_dir.join(INSTALLING_MARKER).exists();
    let installed_tag = complete_install(data_dir);
    let has_installed = installed_tag.is_some();
    let installed = installed_tag.unwrap_or_default();
    if interrupted {
        warn!(
            "A previous install in {} was cut short; installing again over it.",
            data_dir.display()
        );
    }
    let client = download::client()
        .map_err(|e| fail(&[format!("Could not create download client: {e:#}")]))?;

    info!("Checking for Left 4 Dead 2 server updates from {RELEASE_REPO}...");
    let release = match fetch_latest_release(s, &client).await {
        Ok(r) => r,
        Err(e) if has_installed => {
            let shown = if installed.is_empty() {
                "unknown"
            } else {
                &installed
            };
            warn!(
                "Could not check for updates ({e:#}). Continuing with installed version ({shown})."
            );
            return Ok(());
        }
        Err(e) => {
            return Err(fail(&[
                format!("Failed to check releases on {RELEASE_REPO}: {e:#}"),
                String::new(),
                format!(
                    "No complete server install found in {} and GitHub could not be reached.",
                    data_dir.display()
                ),
                "Check the network and restart the container.".into(),
            ]));
        }
    };

    let Some(release) = release else {
        if has_installed {
            info!("No vanilla release found on {RELEASE_REPO}. Continuing with installed version.");
            return Ok(());
        }
        return Err(fail(&[
            format!(
                "No server install found in {}, and no 'vanilla-*' releases exist on {RELEASE_REPO}.",
                data_dir.display()
            ),
            String::new(),
            "Run the Upstream Vanilla Release workflow on GitHub to package and publish the server files.".into(),
        ]));
    };

    let target = release.tag_name.clone();
    if has_installed && installed == target {
        info!(
            "Server files in {} are up to date ({target}).",
            data_dir.display()
        );
        return Ok(());
    }
    if has_installed {
        let from = if installed.is_empty() {
            "unknown"
        } else {
            &installed
        };
        info!(
            "Updating server files in {}: {from} -> {target}...",
            data_dir.display()
        );
    } else {
        info!(
            "Installing vanilla server ({target}) into {}...",
            data_dir.display()
        );
    }

    let download_dir = download_dir(data_dir);
    let result = install_release(app_state, &client, &release, &download_dir).await;
    let _ = fs::remove_dir_all(&download_dir);
    match result {
        Ok(()) => {
            info!("Server files ready ({target}).");
            Ok(())
        }
        Err(e) => Err(fail(&[format!("Installing {target} failed: {e:#}")])),
    }
}

/// Where a release is downloaded to before it is unpacked.
pub fn download_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(".download")
}

/// File in the download folder naming the release its files belong to.
const STAGED_TAG_FILE: &str = ".release";

/// Make `download_dir` ready for the files of the release `tag`: files left
/// there by another release are cleared, those of the same release are kept.
fn stage_download_dir(download_dir: &Path, tag: &str) -> Result<()> {
    fs::create_dir_all(download_dir)?;
    let stamp = download_dir.join(STAGED_TAG_FILE);
    if fs::read_to_string(&stamp).ok().as_deref().map(str::trim) != Some(tag) {
        let _ = fs::remove_dir_all(download_dir);
        fs::create_dir_all(download_dir)?;
        fs::write(&stamp, format!("{tag}\n"))?;
    }
    Ok(())
}

/// Download, verify and unpack the assets of a release, reporting each step
/// as the server's state.
async fn install_release(
    app_state: &AppState,
    client: &reqwest::Client,
    release: &Release,
    download_dir: &Path,
) -> Result<()> {
    let report = |note: &str| app_state.set_phase(Phase::Installing(note.to_string()));
    download_release(client, release, download_dir, &report).await?;
    report("verifying");
    verify_release(release, download_dir).await?;
    report("unpacking");
    unpack_release(release, download_dir, &app_state.settings.data_dir).await
}

/// Download the files of `release` into `download_dir`. Files already there
/// from an earlier try at the same release, and complete, are kept; anything
/// left by another release is cleared first. `report` hears the progress.
///
/// # Errors
/// Returns an error when a file cannot be downloaded or written.
pub async fn download_release(
    client: &reqwest::Client,
    release: &Release,
    download_dir: &Path,
    report: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let assets = release.files();
    if !assets.iter().any(|a| a.name.contains(".tar.zst")) {
        bail!(
            "release {} contains no .tar.zst archive assets",
            release.tag()
        );
    }
    let total_parts = release.archives().len();
    stage_download_dir(download_dir, release.tag())?;

    let mut part: usize = 1;
    for asset in &assets {
        let dest = download_dir.join(&asset.name);
        let is_sums = asset.name == SUMS_FILE;
        if let (Ok(meta), Some(size)) = (fs::metadata(&dest), asset.size)
            && meta.is_file()
            && meta.len() == size
        {
            if !is_sums {
                part = part.saturating_add(1);
            }
            continue;
        }
        let label = if is_sums {
            info!("Downloading checksums ({SUMS_FILE})...");
            "checksums".to_string()
        } else {
            info!(
                "Downloading part {part}/{total_parts}: {} ({})...",
                asset.name,
                human_size(asset.size.unwrap_or(0))
            );
            let l = format!("part {part}/{total_parts}");
            part = part.saturating_add(1);
            l
        };
        download_with_retry(client, asset, &dest, &label, report).await?;
    }
    Ok(())
}

/// Check the downloaded files against the release's checksum list.
///
/// # Errors
/// Returns an error when a file is missing, unlisted or does not match.
pub async fn verify_release(release: &Release, download_dir: &Path) -> Result<()> {
    let dir = download_dir.to_path_buf();
    let names = release.archives();
    tokio::task::spawn_blocking(move || verify_checksums(&dir, &names)).await?
}

/// Unpack the downloaded files over the install and record the new version.
/// An error leaves a mix of old and new files, which the marker file tells the
/// next start about, so the caller must not start the game on it.
///
/// # Errors
/// Returns an error when unpacking or writing the version fails.
pub async fn unpack_release(release: &Release, download_dir: &Path, data_dir: &Path) -> Result<()> {
    // From here until the version file is written the files on the volume are
    // a mix of old and new; the marker tells the next start not to trust them.
    let marker = data_dir.join(INSTALLING_MARKER);
    fs::write(&marker, format!("{}\n", release.tag()))?;
    let (dir, dest, archives) = (
        download_dir.to_path_buf(),
        data_dir.to_path_buf(),
        release.archives(),
    );
    tokio::task::spawn_blocking(move || extract(&dir, &dest, &archives)).await??;
    fs::write(
        data_dir.join(".vanilla_version"),
        format!("{}\n", release.tag()),
    )?;
    fs::remove_file(&marker)?;
    Ok(())
}

/// Download one release asset with retries and progress reporting.
async fn download_with_retry(
    client: &reqwest::Client,
    asset: &Asset,
    dest: &Path,
    label: &str,
    report: &(dyn Fn(&str) + Sync),
) -> Result<()> {
    let total = asset.size.filter(|&n| n > 0);
    let mut last_err = None;
    for attempt in 0..4 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let mut last_pct = None;
        let mut last_log = Instant::now();
        let result = download::to_file(
            client.get(&asset.browser_download_url),
            dest,
            None,
            |done, _| {
                let Some(total) = total else { return };
                let pct = u128::from(done)
                    .saturating_mul(100)
                    .checked_div(u128::from(total))
                    .unwrap_or_default();
                if (Some(pct) != last_pct && pct % 10 == 0)
                    || last_log.elapsed() >= Duration::from_secs(3)
                {
                    last_pct = Some(pct);
                    last_log = Instant::now();
                    info!(
                        "  [{}] {pct:3}% ({}/{})",
                        bar(done, total),
                        mb(done),
                        mb(total)
                    );
                    report(&format!("{label}, {pct}%"));
                }
            },
        )
        .await;
        match result {
            Ok(_) => {
                if let Some(total) = total
                    && last_pct != Some(100)
                {
                    info!(
                        "  [{}] 100% ({}/{})",
                        bar(total, total),
                        mb(total),
                        mb(total)
                    );
                }
                return Ok(());
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("download failed without an error")))
        .with_context(|| format!("failed to download {}", asset.name))
}

/// Render a fixed-width download progress bar.
fn bar(done: u64, total: u64) -> String {
    let filled = usize::try_from(
        u128::from(done)
            .saturating_mul(25)
            .checked_div(u128::from(total.max(1)))
            .unwrap_or_default()
            .min(25),
    )
    .unwrap_or(25);
    format!(
        "{}{}",
        "=".repeat(filled),
        "-".repeat(25_usize.saturating_sub(filled))
    )
}

/// Format a byte count in mebibytes for progress output.
fn mb(bytes: u64) -> String {
    let whole = bytes / 1_048_576;
    let tenth = (bytes % 1_048_576)
        .saturating_mul(10)
        .saturating_add(524_288)
        / 1_048_576;
    format!("{}.{:01} MB", whole.saturating_add(tenth / 10), tenth % 10)
}

/// The SHA-256 of a file, as lowercase hex.
fn sha256_hex(path: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut file = BufReader::with_capacity(1 << 20, fs::File::open(path)?);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(buf.get(..n).unwrap_or_default());
    }
    Ok(hasher.finalize().iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    }))
}

/// Check the downloaded `archives` against the release's checksum list. Every
/// archive must be listed and match. A release without a checksum list is
/// installed unchecked (with a warning), as before.
fn verify_checksums(download_dir: &Path, archives: &[String]) -> Result<()> {
    let Ok(sums) = fs::read_to_string(download_dir.join(SUMS_FILE)) else {
        warn!("This release has no {SUMS_FILE}, so the download cannot be verified.");
        return Ok(());
    };
    let mut expected: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in sums.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = Path::new(name.trim_start_matches('*'))
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        expected.insert(name, hash.to_lowercase());
    }
    for name in archives {
        let Some(want) = expected.get(name) else {
            bail!("{name} is not listed in {SUMS_FILE}, so it cannot be verified");
        };
        let actual = sha256_hex(&download_dir.join(name))?;
        if actual != *want {
            bail!("checksum mismatch for {name}!\nExpected: {want}\nActual:   {actual}");
        }
    }
    Ok(())
}

/// Sort the named release assets into multipart pieces and single archives,
/// each in name order, as full paths inside `download_dir`.
fn split_archives(download_dir: &Path, names: &[String]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut parts: Vec<PathBuf> = Vec::new();
    let mut single: Vec<PathBuf> = Vec::new();
    for name in names {
        if name.contains(".tar.zst.part") {
            parts.push(download_dir.join(name));
        } else if name.ends_with(".tar.zst") {
            single.push(download_dir.join(name));
        }
    }
    parts.sort();
    single.sort();
    (parts, single)
}

/// Extract a single or multipart server archive into the data directory.
/// Only the release's own `names` are used, whatever else is in the folder.
fn extract(download_dir: &Path, data_dir: &Path, names: &[String]) -> Result<()> {
    let (parts, single) = split_archives(download_dir, names);

    let reader: Box<dyn Read> = if !parts.is_empty() {
        info!(
            "Extracting multi-part zstd archive into {}...",
            data_dir.display()
        );
        // The parts are one zstd stream cut into pieces: read them back to back.
        let mut chained: Box<dyn Read> = Box::new(std::io::empty());
        for part in &parts {
            chained = Box::new(chained.chain(fs::File::open(part)?));
        }
        chained
    } else if let Some(archive) = single.first() {
        info!(
            "Extracting {} into {}...",
            archive.file_name().unwrap_or_default().to_string_lossy(),
            data_dir.display()
        );
        Box::new(fs::File::open(archive)?)
    } else {
        bail!("no .tar.zst archive found in downloaded assets");
    };

    let decoder = zstd::stream::read::Decoder::new(BufReader::with_capacity(1 << 20, reader))?;
    let mut archive = tar::Archive::new(decoder);
    archive.set_overwrite(true);
    archive.unpack(data_dir).context("extraction failed")?;

    for bin in ["srcds_run", "srcds_linux"] {
        let path = data_dir.join(bin);
        if path.is_file() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

/// Tests for installing and checking the game files.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::test_dir::TempDir;

    /// Put the files of a finished install into `dir`.
    fn fake_install(dir: &Path) {
        fs::create_dir_all(dir.join("left4dead2")).unwrap();
        fs::write(dir.join("srcds_run"), "#!/bin/sh\n").unwrap();
        fs::write(
            dir.join("left4dead2/steam.inf"),
            "ClientVersion=1\nPatchVersion=2.2.4.3\n",
        )
        .unwrap();
    }

    /// An install counts only when its files are there and no unpacking was
    /// left unfinished.
    #[test]
    fn interrupted_install_is_not_complete() {
        let tmp = TempDir::new();
        let dir = &tmp.0;
        assert_eq!(complete_install(dir), None);

        fake_install(dir);
        assert_eq!(complete_install(dir).as_deref(), Some("vanilla-2.2.4.3"));

        fs::write(dir.join(".vanilla_version"), "vanilla-9\n").unwrap();
        assert_eq!(complete_install(dir).as_deref(), Some("vanilla-9"));

        // Killed during unpacking: the marker is still there.
        fs::write(dir.join(INSTALLING_MARKER), "vanilla-10\n").unwrap();
        assert_eq!(complete_install(dir), None);

        fs::remove_file(dir.join(INSTALLING_MARKER)).unwrap();
        assert_eq!(complete_install(dir).as_deref(), Some("vanilla-9"));
    }

    /// Files of the same release are kept for the next try; another release's are cleared.
    #[test]
    fn a_download_is_kept_only_for_the_same_release() {
        let tmp = TempDir::new();
        let dir = tmp.0.join(".download");
        stage_download_dir(&dir, "vanilla-1").unwrap();
        fs::write(dir.join("part"), "x").unwrap();
        stage_download_dir(&dir, "vanilla-1").unwrap();
        assert!(dir.join("part").exists(), "same release: kept");
        stage_download_dir(&dir, "vanilla-2").unwrap();
        assert!(!dir.join("part").exists(), "other release: cleared");
        assert_eq!(
            fs::read_to_string(dir.join(STAGED_TAG_FILE))
                .unwrap()
                .trim(),
            "vanilla-2"
        );
    }

    /// Only the release's own archives are picked, parts in order.
    #[test]
    fn extraction_is_limited_to_the_named_assets() {
        let dir = Path::new("/dl");
        let names: Vec<String> = ["b.tar.zst.part01", "b.tar.zst.part00", "sha256sums.txt"]
            .map(String::from)
            .to_vec();
        let (parts, single) = split_archives(dir, &names);
        assert_eq!(
            parts,
            [dir.join("b.tar.zst.part00"), dir.join("b.tar.zst.part01")]
        );
        assert_eq!(single.len(), 0);

        let (parts, single) = split_archives(dir, &["new.tar.zst".to_string()]);
        assert_eq!(parts.len(), 0);
        assert_eq!(single, [dir.join("new.tar.zst")]);
    }

    /// Extraction ignores an old archive left in the folder.
    #[test]
    fn extract_uses_the_named_archive_only() {
        let tmp = TempDir::new();
        let (dl, out) = (tmp.0.join("dl"), tmp.0.join("out"));
        fs::create_dir_all(&dl).unwrap();
        fs::create_dir_all(&out).unwrap();
        let pack = |name: &str, file: &str| {
            let mut tar = tar::Builder::new(Vec::new());
            let body = b"x";
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, file, &body[..]).unwrap();
            let bytes = zstd::encode_all(&tar.into_inner().unwrap()[..], 1).unwrap();
            fs::write(dl.join(name), bytes).unwrap();
        };
        pack("a-old.tar.zst", "old.txt");
        pack("z-new.tar.zst", "new.txt");
        extract(&dl, &out, &["z-new.tar.zst".to_string()]).unwrap();
        assert!(out.join("new.txt").is_file());
        assert!(!out.join("old.txt").exists());
    }

    /// Hash of the text "abc", a well-known test value.
    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    /// A download that is listed and matches passes; anything else fails.
    #[test]
    fn checksums_must_list_and_match_every_archive() {
        let tmp = TempDir::new();
        let dir = &tmp.0;
        let archives = vec!["x.tar.zst".to_string()];
        fs::write(dir.join("x.tar.zst"), "abc").unwrap();

        // No checksum list at all: installed unchecked, as before.
        assert!(verify_checksums(dir, &archives).is_ok());

        fs::write(dir.join(SUMS_FILE), format!("{ABC_SHA256}  x.tar.zst\n")).unwrap();
        assert!(verify_checksums(dir, &archives).is_ok());

        // Binary-mode marker and upper case are accepted.
        let upper = ABC_SHA256.to_uppercase();
        fs::write(dir.join(SUMS_FILE), format!("{upper} *x.tar.zst\n")).unwrap();
        assert!(verify_checksums(dir, &archives).is_ok());

        // Wrong hash.
        fs::write(
            dir.join(SUMS_FILE),
            format!("{}  x.tar.zst\n", "0".repeat(64)),
        )
        .unwrap();
        let err = verify_checksums(dir, &archives).unwrap_err().to_string();
        assert!(err.contains("checksum mismatch"));

        // Present but not listed.
        fs::write(
            dir.join(SUMS_FILE),
            format!("{ABC_SHA256}  other.tar.zst\n"),
        )
        .unwrap();
        let err = verify_checksums(dir, &archives).unwrap_err().to_string();
        assert!(err.contains("not listed"));
    }

    /// Release lookup walks past non-vanilla pages and skips draft releases.
    #[tokio::test]
    async fn fetch_latest_release_paginates_and_skips_drafts() {
        use std::io::Write as _;

        let (base, calls) = crate::net::testing::serve(|mut stream| {
            let mut buf = [0u8; 1024];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let body = if first_line.contains("page=1") {
                r#"[{"tag_name":"v2.6.0","assets":[]},{"tag_name":"vanilla-draft","draft":true,"assets":[]}]"#
            } else if first_line.contains("page=2") {
                r#"[{"tag_name":"v2.5.0","assets":[]},{"tag_name":"vanilla-2.2.4.3-26770943","assets":[]}]"#
            } else {
                "[]"
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        });

        let client = reqwest::Client::new();
        let url = format!("{base}releases");
        let found = fetch_latest_release_from(&url, None, &client, 2)
            .await
            .unwrap()
            .expect("should find vanilla release on page 2");
        assert_eq!(found.tag(), "vanilla-2.2.4.3-26770943");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
