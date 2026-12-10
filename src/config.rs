//! Settings read from the environment once at startup, plus the checks that
//! refuse to start a server that could never be listed publicly.

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use crate::log::fail;

/// The map the server starts on. Not configurable: players change maps with
/// `/change-map`.
pub const START_MAP: &str = "c1m1_hotel";

/// Length of the RCON password generated at every start.
const GENERATED_PASSWORD_LEN: usize = 24;

/// Characters a generated password is made of.
const PASSWORD_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Engine arguments whose following value is a secret and is never logged.
const SECRET_ARGS: &[&str] = &["rcon_password", "sv_password", "password"];

/// How many players the server takes, and which mods go with it. Chosen in
/// Discord with `/mode`, remembered in `.mode` on the data volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Eight players: `l4dtoolz` and the survivor plugins, and no Steam lobby.
    EightPlayers,
    /// Four players: `SourceMod` without those, and the Steam lobby kept, so
    /// the in-game Invite Friends button works.
    FourPlayers,
}

impl Mode {
    /// The `+maxplayers` argument, and what `sv_maxplayers` is set to.
    pub const fn max_players(self) -> u8 {
        match self {
            Self::EightPlayers => 8,
            Self::FourPlayers => 4,
        }
    }

    /// How the mode is named to people.
    pub const fn label(self) -> &'static str {
        match self {
            Self::EightPlayers => "8 players",
            Self::FourPlayers => "4 players",
        }
    }

    /// How the mode is written to `.mode`.
    const fn token(self) -> &'static str {
        match self {
            Self::EightPlayers => "8players",
            Self::FourPlayers => "4players",
        }
    }

    /// The remembered mode in `data_dir`: four players when nothing usable is
    /// there, which is how a new server starts.
    pub fn load(data_dir: &std::path::Path) -> Self {
        match std::fs::read_to_string(data_dir.join(".mode"))
            .as_deref()
            .map(str::trim)
        {
            Ok("8players") => Self::EightPlayers,
            _ => Self::FourPlayers,
        }
    }

    /// Remember the mode in `data_dir`.
    ///
    /// # Errors
    /// Returns an error when the file cannot be written.
    pub fn save(self, data_dir: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(data_dir.join(".mode"), format!("{}\n", self.token()))
    }
}

/// Credentials and access restrictions for the Discord bot.
#[derive(Clone)]
pub struct Discord {
    /// Bot authentication token.
    pub token: String,
    /// Users permitted to control the server.
    pub allowed_users: HashSet<u64>,
    /// Optional guild in which commands are registered.
    pub guild_id: Option<u64>,
}

impl fmt::Debug for Discord {
    /// Print everything except the token, so it cannot end up in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Discord")
            .field("token", &"***")
            .field("allowed_users", &self.allowed_users)
            .field("guild_id", &self.guild_id)
            .finish()
    }
}

/// Validated server and integration settings.
#[derive(Clone)]
pub struct Settings {
    /// Persistent server data directory.
    pub data_dir: PathBuf,
    /// Directory containing the mod overlay.
    pub overlay_dir: PathBuf,
    /// Game server port.
    pub port: u16,
    /// Name shown in the server browser (`hostname`).
    pub server_name: String,
    /// Steam communication port.
    steam_port: String,
    /// Optional client password.
    pub server_password: String,
    /// The server's remote console password, the same one `server.cfg` gets.
    /// Random for each run; only this program ever uses it.
    pub rcon_password: String,
    /// Steam group allowed to find the server.
    pub steam_group_id: String,
    /// Whether the Steam group is exclusive.
    pub steam_group_exclusive: String,
    /// Administrator identifiers and optional permissions.
    pub admin_users: String,
    /// Additional engine arguments.
    pub extra_args: String,
    /// Optional GitHub API token.
    pub github_token: Option<String>,
    /// Most the custom maps may take up in total, in bytes.
    pub maps_limit_bytes: u64,
    /// How long the server may stay empty before the game is stopped (a
    /// `/restart` wakes it). `None` when switched off, or when no Discord bot
    /// with an allowed user is set up, because then nobody could wake it.
    pub idle_stop: Option<Duration>,
    /// Optional Discord bot configuration.
    pub discord: Option<Discord>,
}

/// Read a Unicode environment variable if present.
fn env_var(key: &str) -> Option<String> {
    env::var(key).ok()
}

/// Build a password from the bytes `fill` supplies. Bytes that would make some
/// characters likelier than others are skipped.
fn generate_password(
    fill: &mut impl FnMut(&mut [u8]) -> std::io::Result<()>,
) -> std::io::Result<String> {
    // The largest multiple of the alphabet size that fits in a byte.
    let size = PASSWORD_ALPHABET.len();
    let limit = 256_usize
        .checked_div(size)
        .and_then(|times| times.checked_mul(size))
        .unwrap_or(256);
    let mut out = String::with_capacity(GENERATED_PASSWORD_LEN);
    for _ in 0..64 {
        let mut buf = [0_u8; 48];
        fill(&mut buf)?;
        for byte in buf {
            let value = usize::from(byte);
            if value >= limit {
                continue;
            }
            let picked = value
                .checked_rem(PASSWORD_ALPHABET.len())
                .and_then(|i| PASSWORD_ALPHABET.get(i));
            if let Some(&c) = picked {
                out.push(char::from(c));
            }
            if out.len() >= GENERATED_PASSWORD_LEN {
                return Ok(out);
            }
        }
    }
    Err(std::io::Error::other(
        "the random source gave unusable data",
    ))
}

/// A random alphanumeric password from the kernel's random source.
fn random_password() -> std::io::Result<String> {
    let mut urandom = std::fs::File::open("/dev/urandom")?;
    generate_password(&mut |buf| urandom.read_exact(buf))
}

/// Refuse a value that cannot be written inside double quotes in `server.cfg`.
/// The value itself is never shown, since it may be a password.
fn check_quotable(name: &str, value: &str) -> Result<(), String> {
    if value.contains(['"', '\n', '\r']) {
        return Err(fail(&[
            format!("{name} contains a double quote or a line break."),
            String::new(),
            "Those characters would corrupt server.cfg (or add commands to it), so the".into(),
            format!("server will not start. Remove them from {name} and restart the container."),
        ]));
    }
    Ok(())
}

/// Show `EXTRA_ARGS` for a log: the value after `+rcon_password`,
/// `+sv_password` and `+password` is replaced by `***`. An argument string
/// that cannot be split is not shown at all.
fn mask_secret_args(args: &str) -> String {
    let Some(tokens) = shlex::split(args) else {
        return "<unreadable>".to_string();
    };
    let mut hide_next = false;
    let mut shown: Vec<String> = Vec::with_capacity(tokens.len());
    for token in tokens {
        if hide_next {
            shown.push("***".to_string());
            hide_next = false;
            continue;
        }
        hide_next = SECRET_ARGS
            .iter()
            .any(|name| token.trim_start_matches('+').eq_ignore_ascii_case(name));
        shown.push(token);
    }
    shown.join(" ")
}

/// Reject an unsupported engine flag with an explanation.
fn reject_flag(tokens: &[String], shown: &str, flag: &str, reasons: &[&str]) -> Result<(), String> {
    if tokens.iter().any(|t| t == flag) {
        let mut lines = vec![
            format!("EXTRA_ARGS contains '{flag}', which this image refuses to run with."),
            String::new(),
        ];
        lines.extend(reasons.iter().map(std::string::ToString::to_string));
        lines.push(String::new());
        lines.push(format!("Current EXTRA_ARGS: {shown}"));
        lines.push(format!(
            "Remove '{flag}' from EXTRA_ARGS and restart the container."
        ));
        return Err(fail(&lines));
    }
    Ok(())
}

/// Whether `value` switches a numeric Source cvar on (any non-zero number).
fn cvar_value_is_on(value: &str) -> bool {
    value
        .trim()
        .trim_matches(['\'', '"'])
        .parse::<f64>()
        .is_ok_and(|n| n != 0.0)
}

/// Whether a single command's tokens switch `cvar` on (`cvar 1`, `+cvar 1`,
/// `sm_cvar cvar 1`, or any non-zero value).
pub fn command_sets_cvar_on(tokens: &[impl AsRef<str>], cvar: &str) -> bool {
    tokens.windows(2).any(|pair| {
        matches!(pair, [name, value]
            if name.as_ref().trim_start_matches('+').eq_ignore_ascii_case(cvar)
                && cvar_value_is_on(value.as_ref()))
    })
}

/// Whether `EXTRA_ARGS` tokens switch `cvar` on, including inside
/// semicolon-separated commands.
fn extra_args_sets_cvar_on(tokens: &[String], cvar: &str) -> bool {
    let mut command: Vec<&str> = Vec::new();
    for token in tokens {
        for (idx, part) in token.split(';').enumerate() {
            if idx > 0 {
                if command_sets_cvar_on(&command, cvar) {
                    return true;
                }
                command.clear();
            }
            if !part.is_empty() {
                command.push(part);
            }
        }
    }
    command_sets_cvar_on(&command, cvar)
}

/// Refuse `EXTRA_ARGS` that would keep the server out of the public list or
/// re-enable in-game voice. The checks run on the same split into arguments the
/// engine will get, so quoting (`"-nomaster"`) cannot get past them.
fn check_extra_args(extra_args: &str) -> Result<(), String> {
    let Some(tokens) = shlex::split(extra_args) else {
        return Err(fail(&[
            "EXTRA_ARGS could not be parsed (unbalanced quotes?).".to_string(),
            "Fix the quotes in EXTRA_ARGS and restart the container.".to_string(),
        ]));
    };
    let shown = mask_secret_args(extra_args);
    reject_flag(
        &tokens,
        &shown,
        "-nomaster",
        &[
            "It stops the server registering with the Steam master server, so it can",
            "never be discovered through the server browser or the Steam group list.",
        ],
    )?;
    reject_flag(
        &tokens,
        &shown,
        "-lan",
        &[
            "LAN mode disables the master server heartbeat and Steam authentication,",
            "so the server is only reachable from the local network.",
        ],
    )?;
    if extra_args_sets_cvar_on(&tokens, "sv_lan") {
        return Err(fail(&[
            "EXTRA_ARGS sets sv_lan to 1.".to_string(),
            String::new(),
            "LAN mode disables the master server heartbeat and Steam".into(),
            "authentication, so the server will never be listed publicly.".into(),
            String::new(),
            format!("Current EXTRA_ARGS: {shown}"),
            "Remove it from EXTRA_ARGS and restart the container.".into(),
        ]));
    }
    if extra_args_sets_cvar_on(&tokens, "sv_voiceenable") {
        return Err(fail(&[
            "EXTRA_ARGS enables in-game voice (sv_voiceenable), which this image refuses to run with."
                .to_string(),
            String::new(),
            "In-game voice is disabled on purpose to avoid the Source 1 voice".into(),
            "codec attack surface and cannot be turned back on.".into(),
            String::new(),
            format!("Current EXTRA_ARGS: {shown}"),
            "Remove it from EXTRA_ARGS and restart the container.".into(),
        ]));
    }
    Ok(())
}

/// Parse a comma or whitespace separated list of Discord snowflake ids.
///
/// # Errors
/// Returns the first token that is not a numeric ID.
fn parse_ids(raw: &str) -> Result<HashSet<u64>, String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"'))
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().map_err(|_| s.to_string()))
        .collect()
}

/// Make up the RCON password for this run. Only this program talks to the
/// server's remote console, so nobody ever needs to know it.
fn new_rcon_password() -> Result<String, String> {
    random_password().map_err(|e| {
        fail(&[
            format!("Could not generate a random RCON password ({e})."),
            "Check that /dev/urandom can be read inside the container.".into(),
        ])
    })
}

impl fmt::Debug for Settings {
    /// Print the settings with every secret hidden, so none can end up in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("data_dir", &self.data_dir)
            .field("overlay_dir", &self.overlay_dir)
            .field("port", &self.port)
            .field("server_name", &self.server_name)
            .field("steam_port", &self.steam_port)
            .field("server_password", &"***")
            .field("rcon_password", &"***")
            .field("steam_group_id", &self.steam_group_id)
            .field("steam_group_exclusive", &self.steam_group_exclusive)
            .field("admin_users", &self.admin_users)
            .field("extra_args", &self.masked_extra_args())
            .field("github_token", &self.github_token.as_ref().map(|_| "***"))
            .field("maps_limit_bytes", &self.maps_limit_bytes)
            .field("idle_stop", &self.idle_stop)
            .field("discord", &self.discord)
            .finish()
    }
}

impl Settings {
    /// Load and validate settings from the environment.
    ///
    /// # Errors
    /// Returns a ready-to-print message naming the first setting that is invalid.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(&env_var)
    }

    /// Load and validate settings, reading each variable through `get`.
    ///
    /// # Errors
    /// Returns a ready-to-print message naming the first setting that is invalid.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let var_or = |key: &str, default: &str| get(key).unwrap_or_else(|| default.to_string());

        let extra_args = var_or("EXTRA_ARGS", "");
        check_extra_args(&extra_args)?;

        let port_raw = var_or("PORT", "27015");
        let port = port_raw
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| {
                fail(&[format!(
                    "PORT must be a number from 1 to 65535, got '{port_raw}'."
                )])
            })?;

        // Values that `server.cfg` carries inside double quotes.
        let server_name = var_or("SERVER_NAME", "Left 4 Dead 2 Dedicated Server");
        let server_password = var_or("SERVER_PASSWORD", "");
        let steam_group_id = var_or("STEAM_GROUP_ID", "");
        let steam_group_exclusive = var_or("STEAM_GROUP_EXCLUSIVE", "0");
        for (name, value) in [
            ("SERVER_NAME", &server_name),
            ("SERVER_PASSWORD", &server_password),
            ("STEAM_GROUP_ID", &steam_group_id),
            ("STEAM_GROUP_EXCLUSIVE", &steam_group_exclusive),
        ] {
            check_quotable(name, value)?;
        }
        let rcon_password = new_rcon_password()?;

        let idle_minutes = var_or("IDLE_STOP_MINUTES", "30");
        let idle_minutes = idle_minutes.trim().parse::<u64>().map_err(|_| {
            fail(&[format!(
                "IDLE_STOP_MINUTES must be a whole number of minutes (0 turns it off), got '{}'.",
                idle_minutes.trim()
            )])
        })?;
        let discord = discord_from_lookup(get)?;
        // Only a bot can wake a stopped server, so without one it stays up.
        let can_wake = discord
            .as_ref()
            .is_some_and(|d| !d.allowed_users.is_empty());
        let idle_stop = (idle_minutes > 0 && can_wake)
            .then(|| Duration::from_secs(idle_minutes.saturating_mul(60)));

        let maps_limit_mb = var_or("MAPS_MAX_TOTAL_MB", "10240");
        let maps_limit_bytes = match maps_limit_mb.trim().parse::<u64>() {
            Ok(mb) if mb > 0 => mb.saturating_mul(1024 * 1024),
            _ => {
                return Err(fail(&[format!(
                    "MAPS_MAX_TOTAL_MB must be a whole number of megabytes above 0, got '{maps_limit_mb}'."
                )]));
            }
        };

        Ok(Self {
            data_dir: PathBuf::from(var_or("DATA_DIR", "/data")),
            overlay_dir: PathBuf::from(var_or("OVERLAY_DIR", "/opt/l4d2-overlay")),
            port,
            server_name,
            steam_port: var_or("STEAM_PORT", "26901"),
            server_password,
            rcon_password,
            steam_group_id,
            steam_group_exclusive,
            admin_users: var_or("ADMIN_USERS", ""),
            extra_args,
            github_token: get("GITHUB_TOKEN").filter(|t| !t.is_empty()),
            maps_limit_bytes,
            idle_stop,
            discord,
        })
    }

    /// `EXTRA_ARGS` with passwords hidden, for logs.
    pub fn masked_extra_args(&self) -> String {
        mask_secret_args(&self.extra_args)
    }

    /// Return the game directory within the data volume.
    pub fn game_dir(&self) -> PathBuf {
        self.data_dir.join("left4dead2")
    }

    /// Return the game add-ons directory.
    pub fn addons_dir(&self) -> PathBuf {
        self.game_dir().join("addons")
    }

    /// The full `srcds_run` command line for `mode`, program first.
    pub fn srcds_command(&self, mode: Mode) -> Vec<String> {
        let mut cmd: Vec<String> = [
            "./srcds_run",
            // srcds_run would otherwise loop on crashes itself; the daemon
            // owns restarts, and with this flag the script execs the engine.
            "-norestart",
            "-game",
            "left4dead2",
            "-console",
            // VAC (Valve Anti-Cheat) off: the Linux client crashes often on
            // VAC servers, and Proton clients must drop their mods to join
            // one. The server still reaches Steam, answers A2S queries and is
            // listed in the Steam group list, all checked on a real server.
            "-insecure",
            "-port",
        ]
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
        cmd.push(self.port.to_string());
        cmd.extend([
            "-sport".to_string(),
            self.steam_port.clone(),
            "+map".to_string(),
            START_MAP.to_string(),
            "+maxplayers".to_string(),
            mode.max_players().to_string(),
            // Keep in-game voice off from engine startup, before server.cfg runs.
            "+sv_voiceenable".to_string(),
            "0".to_string(),
        ]);
        cmd.extend(shlex::split(&self.extra_args).unwrap_or_default());
        cmd
    }
}

/// Load Discord settings when a bot token is configured.
fn discord_from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Option<Discord>, String> {
    let var_or = |key: &str, default: &str| get(key).unwrap_or_else(|| default.to_string());
    let Some(token) = get("DISCORD_TOKEN") else {
        return Ok(None);
    };
    let token = token.trim().to_string();
    if token.is_empty() {
        return Ok(None);
    }
    let allowed_users = parse_ids(&var_or("DISCORD_ALLOWED_USERS", "")).map_err(|bad| {
        fail(&[
            format!("DISCORD_ALLOWED_USERS contains '{bad}', which is not a Discord user ID."),
            String::new(),
            "Use the numeric IDs (Discord: Settings > Advanced > Developer Mode, then".into(),
            "right-click a user > Copy User ID), separated by commas.".into(),
        ])
    })?;
    let guild_raw = var_or("DISCORD_GUILD_ID", "");
    let guild_id = match guild_raw.trim() {
        "" => None,
        g => Some(g.parse::<u64>().map_err(|_| {
            fail(&[format!(
                "DISCORD_GUILD_ID must be a numeric Discord server ID, got '{g}'."
            )])
        })?),
    };
    Ok(Some(Discord {
        token,
        allowed_users,
        guild_id,
    }))
}

/// Configuration parsing tests.
#[cfg(test)]
mod tests {
    use super::*;

    /// IDs accept supported separators and quotes.
    #[test]
    fn ids_accept_commas_spaces_and_quotes() {
        let ids = parse_ids(" 123, '456' \"789\"\n");
        assert!(
            ids.as_ref()
                .is_ok_and(|ids| *ids == HashSet::from([123, 456, 789]))
        );
        assert!(parse_ids("").is_ok_and(|ids| ids.is_empty()));
        assert_eq!(parse_ids("12,abc").err().as_deref(), Some("abc"));
    }

    /// Settings from a list of variables; everything else is unset.
    fn load(vars: &[(&str, &str)]) -> Result<Settings, String> {
        let map: std::collections::HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Settings::from_lookup(&|key| map.get(key).cloned())
    }

    /// The error text of a load that must fail.
    fn refusal(vars: &[(&str, &str)]) -> String {
        load(vars).err().unwrap_or_default()
    }

    /// The server stops after 30 empty minutes by default, but only when a bot
    /// with an allowed user could start it again.
    #[test]
    fn idle_stop_needs_someone_who_can_wake_the_server() {
        let bot = [("DISCORD_TOKEN", "t"), ("DISCORD_ALLOWED_USERS", "123")];
        assert_eq!(load(&bot).unwrap().idle_stop, Some(Duration::from_mins(30)));
        let mut vars = bot.to_vec();
        vars.push(("IDLE_STOP_MINUTES", " 5 "));
        assert_eq!(load(&vars).unwrap().idle_stop, Some(Duration::from_mins(5)));
        // Switched off, or nobody could wake it: it stays up.
        vars.push(("IDLE_STOP_MINUTES", "0"));
        assert_eq!(load(&vars).unwrap().idle_stop, None);
        assert_eq!(load(&[]).unwrap().idle_stop, None, "no bot");
        assert_eq!(
            load(&[("DISCORD_TOKEN", "t")]).unwrap().idle_stop,
            None,
            "nobody allowed"
        );
        for bad in ["-1", "soon", "1.5", ""] {
            let text = refusal(&[("IDLE_STOP_MINUTES", bad)]);
            assert!(text.contains("IDLE_STOP_MINUTES"), "{bad}: {text}");
        }
    }

    /// The player mode is remembered in `.mode`; a missing or unreadable file
    /// means four players, and the player cap follows the mode.
    #[test]
    fn the_player_mode_is_remembered() {
        let dir = std::env::temp_dir().join(format!("l4d2d-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(Mode::load(&dir), Mode::FourPlayers, "nothing saved yet");
        Mode::EightPlayers.save(&dir).unwrap();
        assert_eq!(Mode::load(&dir), Mode::EightPlayers);
        Mode::FourPlayers.save(&dir).unwrap();
        assert_eq!(Mode::load(&dir), Mode::FourPlayers);
        std::fs::write(dir.join(".mode"), "nonsense").unwrap();
        assert_eq!(Mode::load(&dir), Mode::FourPlayers, "unreadable means four");
        let _ = std::fs::remove_dir_all(&dir);

        let settings = load(&[]).unwrap();
        for (mode, cap) in [(Mode::EightPlayers, "8"), (Mode::FourPlayers, "4")] {
            let command = settings.srcds_command(mode);
            let at = command.iter().position(|a| a == "+maxplayers").unwrap();
            assert_eq!(command[at + 1], cap);
            let voice = command.iter().position(|a| a == "+sv_voiceenable").unwrap();
            assert_eq!(command[voice + 1], "0");
            assert_eq!(command.iter().filter(|a| *a == "-insecure").count(), 1);
        }
    }

    /// The maps limit is one total for all custom maps, in whole megabytes.
    #[test]
    fn the_maps_limit_is_a_global_total() {
        assert_eq!(load(&[]).unwrap().maps_limit_bytes, 10_240 * 1024 * 1024);
        assert_eq!(
            load(&[("MAPS_MAX_TOTAL_MB", " 2048 ")])
                .unwrap()
                .maps_limit_bytes,
            2048 * 1024 * 1024
        );
        for bad in ["0", "-5", "lots", "1.5"] {
            let text = refusal(&[("MAPS_MAX_TOTAL_MB", bad)]);
            assert!(text.contains("MAPS_MAX_TOTAL_MB"), "{bad}: {text}");
        }
    }

    /// Flags are found as whole arguments, however they are quoted.
    #[test]
    fn extra_args_guards_see_through_quoting() {
        for args in [
            "'-nomaster'",
            "-foo -lan",
            "+sv_lan 1",
            "+sv_lan \"1\"",
            "sv_lan '1'",
            "+sv_lan  2",
            "+sv_voiceenable 1",
            "+sv_voiceenable \"1\"",
            "sv_voiceenable '1'",
            "+SV_VOICEENABLE 1",
            "+sv_voiceenable 2",
            "+sv_voiceenable -1",
            "+sv_voiceenable 1.0",
            "+sm_cvar sv_voiceenable 1",
            "+sv_voiceenable 1; +map c2m1_highway",
            "+map c2m1_highway;sv_voiceenable 1",
        ] {
            let text = refusal(&[("EXTRA_ARGS", args)]);
            assert!(text.contains("EXTRA_ARGS"), "{args} was accepted");
        }
        for args in [
            "",
            "-insecure",
            "+sv_lan 0",
            "+sv_lan",
            "+sv_voiceenable 0",
            "+sv_voiceenable 0.0",
            "+sv_voiceenable",
            "+map c2m1_highway",
        ] {
            assert!(load(&[("EXTRA_ARGS", args)]).is_ok(), "{args} was refused");
        }
        let text = refusal(&[("EXTRA_ARGS", "+sv_password \"hunter2")]);
        assert!(text.contains("could not be parsed"));
        assert!(!text.contains("hunter2"));
    }

    /// The value after a password argument is hidden in everything logged.
    #[test]
    fn secrets_in_extra_args_are_masked() {
        assert_eq!(
            mask_secret_args("+map x +rcon_password 'hunter 2' +sv_password pw -foo"),
            "+map x +rcon_password *** +sv_password *** -foo"
        );
        assert_eq!(mask_secret_args("+map x"), "+map x");
        assert_eq!(mask_secret_args("+rcon_password \"open"), "<unreadable>");
        let text = refusal(&[("EXTRA_ARGS", "-lan +rcon_password hunter2")]);
        assert!(text.contains("+rcon_password ***"));
        assert!(!text.contains("hunter2"));
        let settings = load(&[("EXTRA_ARGS", "+sv_password hunter2")]).unwrap();
        assert_eq!(settings.masked_extra_args(), "+sv_password ***");
    }

    /// The Debug output hides the token and the passwords.
    #[test]
    fn debug_output_hides_secrets() {
        let settings = load(&[
            ("SERVER_PASSWORD", "joinsecret"),
            ("EXTRA_ARGS", "+rcon_password argsecret"),
            ("DISCORD_TOKEN", "tokensecret"),
            ("GITHUB_TOKEN", "ghsecret"),
        ])
        .unwrap();
        let shown = format!("{settings:?} {:?}", settings.discord);
        for secret in [
            settings.rcon_password.as_str(),
            "joinsecret",
            "argsecret",
            "tokensecret",
            "ghsecret",
        ] {
            assert!(!shown.contains(secret), "{secret} is printed");
        }
        assert!(shown.contains("***"));
    }

    /// Port 0 and anything outside 1 to 65535 is refused.
    #[test]
    fn port_must_be_in_range() {
        for port in ["0", "65536", "-1", "abc", ""] {
            assert!(refusal(&[("PORT", port)]).contains("PORT"), "{port}");
        }
        assert_eq!(load(&[("PORT", " 27016 ")]).unwrap().port, 27016);
        assert_eq!(load(&[]).unwrap().port, 27015);
    }

    /// The RCON password is random, new for each run, and cannot be chosen.
    #[test]
    fn rcon_password_is_random_each_run() {
        let first = load(&[]).unwrap();
        let second = load(&[]).unwrap();
        assert_eq!(first.rcon_password.len(), GENERATED_PASSWORD_LEN);
        assert!(
            first
                .rcon_password
                .chars()
                .all(|c| c.is_ascii_alphanumeric())
        );
        assert_ne!(first.rcon_password, second.rcon_password);
        // An old RCON_PASSWORD in the environment is ignored.
        let ignored = load(&[("RCON_PASSWORD", "chosen")]).unwrap();
        assert_ne!(ignored.rcon_password, "chosen");
    }

    /// The generator uses every byte value fairly and gives up on bad input.
    #[test]
    fn password_generator_skips_biased_bytes() {
        // 248 and above would favour the first characters, so they are skipped.
        let mut calls = 0_u8;
        let mut fill = |buf: &mut [u8]| {
            calls = calls.saturating_add(1);
            buf.fill(if calls == 1 { 255 } else { 1 });
            Ok(())
        };
        assert_eq!(generate_password(&mut fill).unwrap(), "B".repeat(24));
        let mut broken = |buf: &mut [u8]| {
            buf.fill(255);
            Ok(())
        };
        assert!(generate_password(&mut broken).is_err());
        let mut failing = |_: &mut [u8]| Err(std::io::Error::other("no entropy"));
        assert!(generate_password(&mut failing).is_err());
    }

    /// Quotes and line breaks are refused in each value written inside quotes,
    /// and the message names the variable without showing the value.
    #[test]
    fn unquotable_values_are_refused() {
        for name in [
            "SERVER_NAME",
            "SERVER_PASSWORD",
            "STEAM_GROUP_ID",
            "STEAM_GROUP_EXCLUSIVE",
        ] {
            for bad in ["a\"b", "a\nb", "a\rb"] {
                let text = refusal(&[(name, bad)]);
                assert!(text.contains(name), "{name} {bad:?}");
                assert!(!text.contains("a\"b"), "{name} value is printed");
            }
            assert!(load(&[(name, "it's fine; ok")]).is_ok());
        }
    }
}
