//! One-time setup before the engine starts: install or update the server
//! files on the volume, link the mod overlay, write admins and server.cfg.
//! A straight port of what entrypoint.py used to do.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufReader, Read};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{info, warn};

use crate::config::{self, Mode, Settings};
use crate::log::fail;
use crate::net::download::{self, human_size};
use crate::state::{AppState, Phase};

/// Repository hosting packaged vanilla server releases.
const RELEASE_REPO: &str = "Delnegend/l4d2-server-container";

/// Overlay files used only by the eight-player mode.
const EIGHT_PLAYER_FILES: &[&str] = &[
    "l4dtoolz.so",
    "l4dtoolz.vdf",
    "l4dmultislots.smx",
    "l4d_CreateSurvivorBot.smx",
    "l4d_unreservelobby.smx",
    "l4d_CreateSurvivorBot.txt",
    "l4dmultislots.phrases.txt",
];

/// Unlinked from both modded modes when `BLOCK_NO_STEAM_LOGON` is off; vanilla
/// mode unlinks the whole overlay anyway.
const BLOCK_LOGON_FILES: &[&str] = &[
    "l4d2_block_no_steam_logon.smx",
    "l4d2_block_no_steam_logon.txt",
];

/// Install server files and prepare the game configuration before startup.
pub async fn run(app_state: &AppState) -> Result<(), String> {
    let s = &app_state.settings;
    info!(
        "Left 4 Dead 2 Linux Dedicated Server (l4d2d {})",
        env!("CARGO_PKG_VERSION")
    );

    ensure_server_files(app_state).await?;
    if !s.game_manifest.is_empty() {
        info!("Game manifest: {}.", s.game_manifest);
    }

    let game_dir = setup_game_files(&s.data_dir)
        .map_err(|e| fail(&[format!("Could not prepare {}: {e:#}", s.data_dir.display())]))?;
    setup_mods(s, &game_dir)
        .map_err(|e| fail(&[format!("Could not link the mod overlay: {e:#}")]))?;

    let srcds_run = s.data_dir.join("srcds_run");
    let executable =
        fs::metadata(&srcds_run).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if !executable {
        return Err(fail(&[
            format!("{} is missing or not executable.", srcds_run.display()),
            String::new(),
            format!(
                "Check that {} is a writable volume and that nothing in it",
                s.data_dir.display()
            ),
            "shadows the image install.".into(),
        ]));
    }
    setup_config(s, &game_dir)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Server files
// ---------------------------------------------------------------------------

/// GitHub release metadata needed to install a server.
#[derive(Deserialize)]
struct Release {
    /// Release version tag.
    tag_name: String,
    /// Downloadable release assets.
    #[serde(default)]
    assets: Vec<Asset>,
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
fn installed_tag(data_dir: &Path) -> String {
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

/// Fetch the newest vanilla release from GitHub.
async fn fetch_latest_release(s: &Settings, client: &reqwest::Client) -> Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{RELEASE_REPO}/releases?per_page=10");
    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(15));
    if let Some(token) = &s.github_token {
        req = req.bearer_auth(token);
    }
    let releases: Vec<Release> = req.send().await?.error_for_status()?.json().await?;
    Ok(releases
        .into_iter()
        .find(|r| r.tag_name.starts_with("vanilla-")))
}

/// Install or update server files, retaining an existing install if offline.
async fn ensure_server_files(app_state: &AppState) -> Result<(), String> {
    let s = &app_state.settings;
    let data_dir = &s.data_dir;
    let installed = installed_tag(data_dir);
    let has_installed =
        data_dir.join("srcds_run").is_file() && data_dir.join("left4dead2").is_dir();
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
                    "No server install found in {} and GitHub could not be reached.",
                    data_dir.display()
                ),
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

    let download_dir = data_dir.join(".download");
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

/// Download, verify and unpack the assets of a release.
async fn install_release(
    app_state: &AppState,
    client: &reqwest::Client,
    release: &Release,
    download_dir: &Path,
) -> Result<()> {
    let data_dir = app_state.settings.data_dir.clone();
    let assets: Vec<Asset> = release
        .assets
        .iter()
        .filter(|a| {
            a.name.ends_with(".tar.zst")
                || a.name.contains(".tar.zst.part")
                || a.name == "sha256sums.txt"
        })
        .cloned()
        .collect();
    if !assets.iter().any(|a| a.name.contains(".tar.zst")) {
        bail!(
            "release {} contains no .tar.zst archive assets",
            release.tag_name
        );
    }
    let total_parts = assets.iter().filter(|a| a.name != "sha256sums.txt").count();
    fs::create_dir_all(download_dir)?;

    let mut part: usize = 1;
    for asset in &assets {
        let dest = download_dir.join(&asset.name);
        let is_sums = asset.name == "sha256sums.txt";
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
            info!("Downloading checksums (sha256sums.txt)...");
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
        download_with_retry(app_state, client, asset, &dest, &label).await?;
    }

    app_state.set_phase(Phase::Installing("verifying".into()));
    let dir = download_dir.to_path_buf();
    tokio::task::spawn_blocking(move || verify_checksums(&dir)).await??;

    app_state.set_phase(Phase::Installing("unpacking".into()));
    let dir = download_dir.to_path_buf();
    let dest = data_dir.clone();
    tokio::task::spawn_blocking(move || extract(&dir, &dest)).await??;

    fs::write(
        data_dir.join(".vanilla_version"),
        format!("{}\n", release.tag_name),
    )?;
    Ok(())
}

/// Download one release asset with retries and progress reporting.
async fn download_with_retry(
    app_state: &AppState,
    client: &reqwest::Client,
    asset: &Asset,
    dest: &Path,
    label: &str,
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
                    app_state.set_phase(Phase::Installing(format!("{label}, {pct}%")));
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

/// Verify downloaded files listed in the optional checksum manifest.
fn verify_checksums(download_dir: &Path) -> Result<()> {
    let Ok(sums) = fs::read_to_string(download_dir.join("sha256sums.txt")) else {
        return Ok(());
    };
    for line in sums.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(expected), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = Path::new(name.trim_start_matches('*'))
            .file_name()
            .map_or_default(PathBuf::from);
        let path = download_dir.join(&name);
        if !path.is_file() {
            continue;
        }
        let mut hasher = Sha256::new();
        let mut file = BufReader::with_capacity(1 << 20, fs::File::open(&path)?);
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(buf.get(..n).unwrap_or_default());
        }
        let actual = hasher.finalize().iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        if !actual.eq_ignore_ascii_case(expected) {
            bail!(
                "checksum mismatch for {}!\nExpected: {expected}\nActual:   {actual}",
                name.display()
            );
        }
    }
    Ok(())
}

/// Extract a single or multipart server archive into the data directory.
fn extract(download_dir: &Path, data_dir: &Path) -> Result<()> {
    let mut parts: Vec<PathBuf> = Vec::new();
    let mut single: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(download_dir)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if name.contains(".tar.zst.part") {
            parts.push(path);
        } else if name.ends_with(".tar.zst") {
            single.push(path);
        }
    }
    parts.sort();
    single.sort();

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

// ---------------------------------------------------------------------------
// Game directory, mods, admins, server.cfg
// ---------------------------------------------------------------------------

/// Create game directories and link the Steam client library.
fn setup_game_files(data_dir: &Path) -> Result<PathBuf> {
    let game_dir = data_dir.join("left4dead2");
    for name in ["cfg", "addons", "maps", "scripts"] {
        fs::create_dir_all(game_dir.join(name))?;
    }
    let console_log = data_dir.join("console.log");
    if !console_log.exists() {
        fs::File::create(&console_log)?;
    }

    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/steam".into()));
    let sdk32 = home.join(".steam/sdk32");
    fs::create_dir_all(&sdk32)?;
    let link = sdk32.join("steamclient.so");
    if link.symlink_metadata().is_ok() {
        fs::remove_file(&link)?;
    }
    let steamclient = data_dir.join("bin/steamclient.so");
    if steamclient.is_file() {
        symlink(&steamclient, &link)?;
    }
    Ok(game_dir)
}

/// Every symlink under `dir` (not following linked directories).
fn symlinks_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_symlink() => out.push(path),
            Ok(t) if t.is_dir() => symlinks_under(&path, out),
            _ => {}
        }
    }
}

/// Remove links into the overlay, optionally only those with a given name.
fn unlink_overlay_links(addons: &Path, overlay: &Path, only: Option<&HashSet<&str>>) -> Result<()> {
    let mut links = Vec::new();
    symlinks_under(addons, &mut links);
    for link in links {
        let name = link.file_name().unwrap_or_default().to_string_lossy();
        if only.is_some_and(|names| !names.contains(name.as_ref())) {
            continue;
        }
        if fs::read_link(&link).is_ok_and(|target| target.starts_with(overlay)) {
            fs::remove_file(&link)?;
        }
    }
    Ok(())
}

/// Mirror `src` into `dst`: real directories, symlinked files.
fn link_overlay_tree(src: &Path, dst: &Path, exclude: &HashSet<&str>) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if exclude.contains(name.to_string_lossy().as_ref()) {
            continue;
        }
        let src_path = entry.path();
        let target = dst.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            link_overlay_tree(&src_path, &target, exclude)?;
        } else {
            if target.symlink_metadata().is_ok() {
                fs::remove_file(&target)?;
            }
            symlink(&src_path, &target)?;
        }
    }
    Ok(())
}

/// Configure overlay links and administrators for the selected mode.
fn setup_mods(s: &Settings, game_dir: &Path) -> Result<()> {
    let addons = game_dir.join("addons");
    let overlay_addons = s.overlay_dir.join("left4dead2/addons");

    if s.mode == Mode::Vanilla {
        info!("SERVER_MODE is 'vanilla': running pure 4-player server without mods.");
        if addons.is_dir() {
            unlink_overlay_links(&addons, &s.overlay_dir, None)?;
        }
        return Ok(());
    }
    if s.mode == Mode::SourceMod {
        info!(
            "SERVER_MODE is 'sourcemod': running 4-player server with SourceMod and admin tools."
        );
    } else {
        info!("SERVER_MODE is '8players': running 8-player server with full mod stack.");
    }

    let mut exclude: HashSet<&str> = HashSet::new();
    if s.mode == Mode::SourceMod {
        exclude.extend(EIGHT_PLAYER_FILES);
    }
    if !s.block_no_steam_logon {
        info!("BLOCK_NO_STEAM_LOGON is off: leaving the No-Steam-logon bypass unlinked.");
        exclude.extend(BLOCK_LOGON_FILES);
    }
    // Clean up links excluded by the mode or the toggle on a previous run.
    if !exclude.is_empty() && addons.is_dir() {
        unlink_overlay_links(&addons, &s.overlay_dir, Some(&exclude))?;
    }
    if overlay_addons.is_dir() {
        link_overlay_tree(&overlay_addons, &addons, &exclude)?;
    }

    if s.mode == Mode::EightPlayers {
        let src = s
            .overlay_dir
            .join("left4dead2/cfg/sourcemod/l4dmultislots.cfg");
        let sm_cfg = game_dir.join("cfg/sourcemod");
        let dst = sm_cfg.join("l4dmultislots.cfg");
        if src.is_file() && !dst.exists() {
            fs::create_dir_all(&sm_cfg)?;
            fs::copy(&src, &dst)?;
        }
    }

    if !s.admin_users.is_empty() {
        configure_admins(
            &s.admin_users,
            &game_dir.join("addons/sourcemod/configs/admins_simple.ini"),
        )?;
    }
    Ok(())
}

/// Write the `SourceMod` administrator list from the configured entries.
fn configure_admins(admin_users: &str, path: &Path) -> Result<()> {
    info!("Configuring SourceMod admins from ADMIN_USERS...");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.symlink_metadata().is_ok() {
        fs::remove_file(path)?;
    }
    let mut out = String::from(
        "// Generated by container bootstrap from ADMIN_USERS.\n\
         // To customize permissions per admin, use steamid@flags or edit admins.cfg.\n",
    );
    let unquote = |s: &str| s.trim().trim_matches(|c| c == '\'' || c == '"').to_string();
    for raw in admin_users.split(',') {
        let entry = unquote(raw);
        if entry.is_empty() {
            continue;
        }
        let (id, flags) = match entry.split_once('@').or_else(|| entry.split_once('=')) {
            Some((id, flags)) => (unquote(id), flags.trim().to_string()),
            None => (entry.clone(), "99:z".to_string()),
        };
        let _ = writeln!(out, "\"{id}\" \"{flags}\"");
        info!("  Added admin: {id} ({flags})");
    }
    fs::write(path, out)?;
    Ok(())
}

/// Replace `${NAME}` with the variable's value; unknown names are left as-is.
fn render_template(template: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        let (before, after_start) = rest.split_at(start);
        out.push_str(before);
        let after = after_start.strip_prefix("${").unwrap_or_default();
        let end = after.find('}');
        let name = end.and_then(|e| after.get(..e));
        match name {
            Some(n)
                if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                if let Some(v) = lookup(n) {
                    out.push_str(&v);
                } else {
                    out.push_str("${");
                    out.push_str(n);
                    out.push('}');
                }
                rest = after.get(n.len().saturating_add(1)..).unwrap_or_default();
            }
            _ => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Render server configuration and append persistent overrides.
fn setup_config(s: &Settings, game_dir: &Path) -> Result<(), String> {
    let config_error = |e: std::io::Error| fail(&[format!("Could not write server.cfg: {e:#}")]);
    let cfg_dir = game_dir.join("cfg");
    fs::create_dir_all(&cfg_dir).map_err(config_error)?;
    let custom_cfg = cfg_dir.join("server_custom.cfg");
    if !custom_cfg.is_file() {
        info!(
            "Creating {} for persistent cvar overrides.",
            custom_cfg.display()
        );
        fs::write(
            &custom_cfg,
            "// Persistent cvar overrides, appended to the end of server.cfg.\n\
             //\n\
             // server.cfg is regenerated from /defaults/server.cfg.template on EVERY\n\
             // container start, so anything edited there is lost on the next restart.\n\
             // Whatever is in THIS file is appended to the rendered server.cfg verbatim on\n\
             // every start, so it must not contain `exec`.\n\
             // Put cvars that must survive a restart in THIS file instead - it is never\n\
             // overwritten.\n\
             //\n\
             // Note: L4D2 has no `sv_hibernate_when_empty` cvar (the engine reports\n\
             // \"Unknown command\"). L4D2 hibernates automatically when empty and still\n\
             // answers A2S queries, so nothing is needed to stay listed.\n",
        )
        .map_err(config_error)?;
    }

    info!("Templating server.cfg from /defaults/server.cfg.template...");
    let template_path = Path::new("/defaults/server.cfg.template");
    let Ok(template) = fs::read_to_string(template_path) else {
        return Err(fail(&[format!(
            "Config template not found at {}",
            template_path.display()
        )]));
    };
    let mut rendered = render_template(&template, config::template_value);

    let mut sources: Vec<PathBuf> = Vec::new();
    let default_custom = PathBuf::from("/defaults/server_custom.cfg");
    let non_empty = |p: &Path| fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() > 0);
    if s.mode == Mode::EightPlayers && non_empty(&default_custom) {
        sources.push(default_custom);
    }
    if non_empty(&custom_cfg) {
        sources.push(custom_cfg.clone());
    }
    for src in sources {
        info!("Appending persistent overrides from {}...", src.display());
        let content = fs::read_to_string(&src).map_err(config_error)?;
        let _ = write!(
            rendered,
            "\n\n// ---------------------------------------------------------------------\n\
             // {}, verbatim\n\
             // ---------------------------------------------------------------------\n\
             {content}",
            src.display()
        );
    }

    let server_cfg = cfg_dir.join("server.cfg");
    if let Ok(existing) = fs::read(&server_cfg)
        && existing != rendered.as_bytes()
    {
        warn!(
            "{} differs from the rendered template, so it is being regenerated and those differences are discarded. Move persistent cvars to {}, which is never overwritten.",
            server_cfg.display(),
            custom_cfg.display()
        );
    }
    fs::write(&server_cfg, rendered.as_bytes()).map_err(config_error)?;

    if !s.server_password.is_empty() {
        warn!(
            "SERVER_PASSWORD is set, so clients will be prompted for a password. L4D2 has a long-standing bug where that prompt hangs when sv_allow_lobby_connect_only is 0 (the value used by the template)."
        );
    }
    Ok(())
}

/// Template rendering tests.
#[cfg(test)]
mod tests {
    use super::*;

    /// Known variables are substituted and unknown ones preserved.
    #[test]
    fn template_substitutes_known_and_keeps_unknown() {
        let lookup = |k: &str| (k == "A").then(|| "x".to_string());
        assert_eq!(render_template("a ${A} b ${B} c", lookup), "a x b ${B} c");
        assert_eq!(render_template("${A}${A}", lookup), "xx");
        assert_eq!(render_template("$ {A} ${ ${", lookup), "$ {A} ${ ${");
        assert_eq!(render_template("tail ${A", lookup), "tail ${A");
    }
}
