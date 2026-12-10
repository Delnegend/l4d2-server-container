//! One-time setup before the engine starts: install or update the server
//! files on the volume, link the mod overlay, write admins and server.cfg.
//! A straight port of what entrypoint.py used to do.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use anyhow::Result;
use tracing::{info, warn};

use crate::config::{Mode, Settings};
use crate::log::fail;
use crate::setup::{server_cfg, vanilla};
use crate::state::AppState;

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

/// The overlay file names `mode` leaves out of `addons/`.
fn overlay_excludes(mode: Mode) -> HashSet<&'static str> {
    match mode {
        Mode::EightPlayers => HashSet::new(),
        Mode::FourPlayers => EIGHT_PLAYER_FILES.iter().copied().collect(),
    }
}

/// Install server files and prepare the game configuration before startup.
pub async fn run(app_state: &AppState) -> Result<(), String> {
    info!(
        "Left 4 Dead 2 Linux Dedicated Server (l4d2d {})",
        env!("CARGO_PKG_VERSION")
    );
    vanilla::ensure_server_files(app_state).await?;
    app_state.set_installed_version(vanilla::installed_tag(&app_state.settings.data_dir));
    prepare(app_state)
}

/// Everything that has to be in place around the server files before the
/// engine starts: game folders, mod links, `server.cfg`. Run again after the
/// files were replaced by an update.
///
/// # Errors
/// Returns a ready-to-print message when a step fails.
pub fn prepare(app_state: &AppState) -> Result<(), String> {
    let s = &app_state.settings;
    let game_dir = setup_game_files(&s.data_dir)
        .map_err(|e| fail(&[format!("Could not prepare {}: {e:#}", s.data_dir.display())]))?;
    let mode = app_state.mode();
    info!("Player mode: {}.", mode.label());
    setup_mods(s, &game_dir, mode)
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
    setup_config(s, &game_dir, mode)
}

/// Set up the mods and `server.cfg` for `mode`, for a server that is already
/// installed. The supervisor calls it when `/mode` changed the mode.
///
/// # Errors
/// Returns a ready-to-print message when the links or the file cannot be written.
pub fn apply_mode(s: &Settings, mode: Mode) -> Result<(), String> {
    info!("Switching to {} mode.", mode.label());
    let game_dir = s.game_dir();
    setup_mods(s, &game_dir, mode)
        .map_err(|e| fail(&[format!("Could not link the mod overlay: {e:#}")]))?;
    setup_config(s, &game_dir, mode)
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

/// Remove the links into the overlay that have one of the given names.
fn unlink_overlay_links(addons: &Path, overlay: &Path, only: &HashSet<&str>) -> Result<()> {
    let mut links = Vec::new();
    symlinks_under(addons, &mut links);
    for link in links {
        let name = link.file_name().unwrap_or_default().to_string_lossy();
        if !only.contains(name.as_ref()) {
            continue;
        }
        if fs::read_link(&link).is_ok_and(|target| target.starts_with(overlay)) {
            fs::remove_file(&link)?;
        }
    }
    Ok(())
}

/// Mirror `src` into `dst`: real directories, symlinked files, without the
/// names in `exclude`.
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

/// Link the mod overlay for `mode` into `addons/`, write the survivor plugin's
/// first-run settings (eight players only) and the administrator list.
fn setup_mods(s: &Settings, game_dir: &Path, mode: Mode) -> Result<()> {
    let addons = game_dir.join("addons");
    let overlay_addons = s.overlay_dir.join("left4dead2/addons");
    let exclude = overlay_excludes(mode);
    // Links the mode leaves out may be there from the other mode.
    if !exclude.is_empty() && addons.is_dir() {
        unlink_overlay_links(&addons, &s.overlay_dir, &exclude)?;
    }
    if overlay_addons.is_dir() {
        link_overlay_tree(&overlay_addons, &addons, &exclude)?;
    }

    let multislots = game_dir.join("cfg/sourcemod/l4dmultislots.cfg");
    if mode == Mode::EightPlayers && !multislots.exists() {
        if let Some(parent) = multislots.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&multislots, server_cfg::L4DMULTISLOTS_CFG)?;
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

/// Write a file only its owner can read: `server.cfg` holds the passwords. An
/// existing file is tightened first, so its old contents are never exposed
/// while it is rewritten.
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    match fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents)
}

/// Write `server.cfg` and append the operator's persistent overrides.
fn setup_config(s: &Settings, game_dir: &Path, mode: Mode) -> Result<(), String> {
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
             // server.cfg is regenerated on EVERY container start, so anything edited\n\
             // there is lost on the next restart.\n\
             // Whatever is in THIS file is appended to the rendered server.cfg verbatim on\n\
             // every start, so it must not contain `exec`.\n\
             // Put cvars that must survive a restart in THIS file instead - it is never\n\
             // overwritten.\n\
             //\n\
             // Note: L4D2 has no `sv_hibernate_when_empty` cvar (the engine reports\n\
             // \"Unknown command\"). L4D2 hibernates automatically when empty and still\n\
             // answers A2S queries, so nothing is needed to stay listed.\n\
             //\n\
             // In-game voice (`sv_voiceenable`) stays off and cannot be enabled here.\n",
        )
        .map_err(config_error)?;
    }

    let mut rendered = server_cfg::server_cfg(s, mode);
    if fs::metadata(&custom_cfg).is_ok_and(|m| m.is_file() && m.len() > 0) {
        info!(
            "Appending persistent overrides from {}...",
            custom_cfg.display()
        );
        let content = fs::read_to_string(&custom_cfg).map_err(config_error)?;
        server_cfg::check_custom_cfg(&custom_cfg, &content)?;
        let _ = write!(
            rendered,
            "\n\n// ---------------------------------------------------------------------\n\
             // {}, verbatim\n\
             // ---------------------------------------------------------------------\n\
             {content}",
            custom_cfg.display()
        );
    }

    let server_cfg_path = cfg_dir.join("server.cfg");
    if let Ok(existing) = fs::read(&server_cfg_path)
        && existing != rendered.as_bytes()
    {
        warn!(
            "{} differs from what l4d2d writes, so it is being regenerated and those differences are discarded. Move persistent cvars to {}, which is never overwritten.",
            server_cfg_path.display(),
            custom_cfg.display()
        );
    }
    write_private(&server_cfg_path, rendered.as_bytes()).map_err(config_error)?;

    if !s.server_password.is_empty() {
        warn!(
            "SERVER_PASSWORD is set, so clients will be prompted for a password. L4D2 has a long-standing bug where that prompt hangs when sv_allow_lobby_connect_only is 0 (the value l4d2d writes)."
        );
    }
    Ok(())
}

/// Install state, download checks and private files.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::test_dir::TempDir;

    /// Switching the mode relinks the overlay: the eight-player files appear and
    /// disappear, the rest stays, and the survivor plugin's settings are only
    /// written for eight players.
    #[test]
    fn switching_the_mode_relinks_the_overlay() {
        let dir = TempDir::new();
        let (overlay, data) = (dir.0.join("overlay"), dir.0.join("data"));
        let ovl = overlay.join("left4dead2/addons");
        for file in [
            "l4dtoolz.so",
            "sourcemod/plugins/l4dmultislots.smx",
            "sourcemod/plugins/left4dhooks.smx",
        ] {
            let path = ovl.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"x").unwrap();
        }
        let settings = Settings::from_lookup(&|key| match key {
            "DATA_DIR" => Some(data.display().to_string()),
            "OVERLAY_DIR" => Some(overlay.display().to_string()),
            _ => None,
        })
        .unwrap();
        let game = data.join("left4dead2");
        let linked = |file: &str| game.join("addons").join(file).symlink_metadata().is_ok();

        setup_mods(&settings, &game, Mode::EightPlayers).unwrap();
        assert!(linked("l4dtoolz.so") && linked("sourcemod/plugins/l4dmultislots.smx"));
        assert!(game.join("cfg/sourcemod/l4dmultislots.cfg").is_file());

        setup_mods(&settings, &game, Mode::FourPlayers).unwrap();
        assert!(!linked("l4dtoolz.so") && !linked("sourcemod/plugins/l4dmultislots.smx"));
        assert!(
            linked("sourcemod/plugins/left4dhooks.smx"),
            "shared files stay"
        );

        setup_mods(&settings, &game, Mode::EightPlayers).unwrap();
        assert!(linked("l4dtoolz.so") && linked("sourcemod/plugins/l4dmultislots.smx"));
    }

    /// `server.cfg` is written readable by its owner only, new or old.
    #[test]
    fn private_files_are_mode_0600() {
        let tmp = TempDir::new();
        let path = tmp.0.join("server.cfg");
        write_private(&path, b"rcon_password \"x\"\n").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    /// `setup_config` refuses to start if `server_custom.cfg` tries to turn
    /// in-game voice back on, and writes `server.cfg` cleanly otherwise.
    #[test]
    fn setup_config_refuses_voice_override() {
        let dir = TempDir::new();
        let game = dir.0.join("left4dead2");
        let cfg_dir = game.join("cfg");
        fs::create_dir_all(&cfg_dir).unwrap();
        let settings = Settings::from_lookup(&|_| None).unwrap();

        fs::write(cfg_dir.join("server_custom.cfg"), "sv_voiceenable 1\n").unwrap();
        let err = setup_config(&settings, &game, Mode::FourPlayers).unwrap_err();
        assert!(err.contains("sv_voiceenable"));
        assert!(!cfg_dir.join("server.cfg").exists());

        fs::write(cfg_dir.join("server_custom.cfg"), "// sv_voiceenable 1\n").unwrap();
        setup_config(&settings, &game, Mode::FourPlayers).unwrap();
        let written = fs::read_to_string(cfg_dir.join("server.cfg")).unwrap();
        assert!(written.contains("sv_voiceenable 0"));
    }
}
