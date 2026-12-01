//! Settings read from the environment once at startup, plus the checks that
//! refuse to start a server that could never be listed publicly.

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::io::Read;
use std::ops::RangeInclusive;
use std::path::PathBuf;

use tracing::{info, warn};

use crate::log::fail;

/// Example passwords that were published in this project's files. A server
/// using one of them can be taken over by anyone who has read the repository.
const PLACEHOLDER_PASSWORDS: &[&str] = &[
    "ChangeMeRcon123",
    "ChangeThisRconPassword123",
    "ChangeThisRcon123",
];

/// Length of the RCON password generated when `RCON_PASSWORD` is unset.
const GENERATED_PASSWORD_LEN: usize = 24;

/// Characters a generated password is made of.
const PASSWORD_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Engine arguments whose following value is a secret and is never logged.
const SECRET_ARGS: &[&str] = &["rcon_password", "sv_password", "password"];

/// Supported server configurations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Eight-player server with the full mod stack.
    EightPlayers,
    /// Four-player server with administrative mods.
    SourceMod,
    /// Unmodified four-player server.
    Vanilla,
}

impl Mode {
    /// Return the environment representation of this mode.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EightPlayers => "8players",
            Self::SourceMod => "sourcemod",
            Self::Vanilla => "vanilla",
        }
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
    /// Selected server configuration.
    pub mode: Mode,
    /// Maximum player count passed to the engine.
    pub max_players: String,
    /// Game server port.
    pub port: u16,
    /// Name shown in the server browser (`hostname`).
    pub server_name: String,
    /// `sv_consistency` value, validated.
    pub sv_consistency: String,
    /// `sv_pure` value, validated.
    pub sv_pure: String,
    /// Steam communication port.
    pub steam_port: String,
    /// Map loaded at startup.
    pub default_map: String,
    /// Optional client password.
    pub server_password: String,
    /// The server's remote console password, the same one `server.cfg` gets.
    /// Random for this run when `RCON_PASSWORD` is not set.
    pub rcon_password: String,
    /// Steam group allowed to find the server.
    pub steam_group_id: String,
    /// Whether the Steam group is exclusive.
    pub steam_group_exclusive: String,
    /// Administrator identifiers and optional permissions.
    pub admin_users: String,
    /// Additional engine arguments.
    pub extra_args: String,
    /// Description of the installed game manifest.
    pub game_manifest: String,
    /// Optional GitHub API token.
    pub github_token: Option<String>,
    /// Most the custom maps may take up in total, in bytes.
    pub maps_limit_bytes: u64,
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

/// Whether `password` is one of the example passwords this project published.
fn is_placeholder_password(password: &str) -> bool {
    PLACEHOLDER_PASSWORDS.contains(&password)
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

/// Parse a small whole number that must lie in `allowed`. A blank value gives
/// `default`. The number is returned in its plain form (`" 1 "` becomes `"1"`).
fn small_int(
    name: &str,
    raw: &str,
    default: &str,
    allowed: &RangeInclusive<i8>,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default.to_string());
    }
    match trimmed.parse::<i8>() {
        Ok(n) if allowed.contains(&n) => Ok(n.to_string()),
        _ => Err(fail(&[format!(
            "{name} must be a whole number from {} to {}, got '{trimmed}'.",
            allowed.start(),
            allowed.end()
        )])),
    }
}

/// Show `EXTRA_ARGS` for a log: the value after `+rcon_password`,
/// `+sv_password` and `+password` is replaced by `***`. An argument string
/// that cannot be split is not shown at all.
pub fn mask_secret_args(args: &str) -> String {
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

/// Whether the arguments switch `sv_lan` on (`+sv_lan 1`, or any non-zero value).
fn sets_sv_lan(tokens: &[String]) -> bool {
    tokens.windows(2).any(|pair| {
        matches!(pair, [name, value]
            if name.trim_start_matches('+') == "sv_lan"
                && value.trim().parse::<i64>().is_ok_and(|n| n != 0))
    })
}

/// Refuse `EXTRA_ARGS` that would keep the server out of the public list.
/// The checks run on the same split into arguments the engine will get, so
/// quoting (`"-insecure"`) cannot get past them.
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
        "-insecure",
        &[
            "It disables the Steam/VAC layer, after which the server answers no A2S",
            "queries at all (INFO, PLAYER and RULES are silently dropped). The server",
            "then never appears in the server browser or in the Steam group server",
            "list, while direct 'connect <ip>' keeps working.",
        ],
    )?;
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
    if sets_sv_lan(&tokens) {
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
    Ok(())
}

/// Parse a comma or whitespace separated list of Discord snowflake ids.
///
/// # Errors
/// Returns the first token that is not a numeric ID.
pub fn parse_ids(raw: &str) -> Result<HashSet<u64>, String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"'))
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().map_err(|_| s.to_string()))
        .collect()
}

/// Decide the RCON password: the configured one, or a random one for this run.
fn rcon_password_from(configured: Option<String>) -> Result<String, String> {
    let Some(password) = configured else {
        let password = random_password().map_err(|e| {
            fail(&[
                format!("Could not generate a random RCON password ({e})."),
                "Set RCON_PASSWORD to a password of your own and restart the container.".into(),
            ])
        })?;
        info!(
            "RCON_PASSWORD is not set, so a random password is in use until the container restarts. The Discord bot uses it automatically; to use the server console from outside, set RCON_PASSWORD."
        );
        return Ok(password);
    };
    if password.is_empty() {
        return Err(fail(&[
            "RCON_PASSWORD is set but empty, which turns the server's remote console off.".into(),
            String::new(),
            "Set it to a password of your own, or remove the line to get a random one.".into(),
        ]));
    }
    check_quotable("RCON_PASSWORD", &password)?;
    if is_placeholder_password(&password) {
        warn!(
            "RCON_PASSWORD is a published example password: anyone who has read the project files knows it. Change it now."
        );
    }
    Ok(password)
}

impl fmt::Debug for Settings {
    /// Print the settings with every secret hidden, so none can end up in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("data_dir", &self.data_dir)
            .field("overlay_dir", &self.overlay_dir)
            .field("mode", &self.mode)
            .field("max_players", &self.max_players)
            .field("port", &self.port)
            .field("server_name", &self.server_name)
            .field("sv_consistency", &self.sv_consistency)
            .field("sv_pure", &self.sv_pure)
            .field("steam_port", &self.steam_port)
            .field("default_map", &self.default_map)
            .field("server_password", &"***")
            .field("rcon_password", &"***")
            .field("steam_group_id", &self.steam_group_id)
            .field("steam_group_exclusive", &self.steam_group_exclusive)
            .field("admin_users", &self.admin_users)
            .field("extra_args", &self.masked_extra_args())
            .field("game_manifest", &self.game_manifest)
            .field("github_token", &self.github_token.as_ref().map(|_| "***"))
            .field("maps_limit_bytes", &self.maps_limit_bytes)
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
        let raw_mode = var_or("SERVER_MODE", "8players").trim().to_lowercase();
        let mode = match raw_mode.as_str() {
            "8players" => Mode::EightPlayers,
            "sourcemod" => Mode::SourceMod,
            "vanilla" => Mode::Vanilla,
            _ => {
                return Err(fail(&[
                    format!("Invalid SERVER_MODE: '{raw_mode}'."),
                    String::new(),
                    "Valid options:".into(),
                    "  - '8players'  : 8-player co-op with full mod stack (default)".into(),
                    "  - 'sourcemod' : 4-player server with SourceMod and admin tools".into(),
                    "  - 'vanilla'   : pure 4-player vanilla server without mods".into(),
                ]));
            }
        };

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
        let rcon_password = rcon_password_from(get("RCON_PASSWORD"))?;
        // Values that `server.cfg` carries as bare numbers.
        let sv_consistency = small_int(
            "SV_CONSISTENCY",
            &var_or("SV_CONSISTENCY", "0"),
            "0",
            &(0..=1),
        )?;
        let sv_pure = small_int("SV_PURE", &var_or("SV_PURE", "0"), "0", &(-1..=2))?;

        let default_players = if mode == Mode::EightPlayers { "8" } else { "4" };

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
            mode,
            max_players: var_or("MAX_PLAYERS", default_players),
            port,
            server_name,
            sv_consistency,
            sv_pure,
            steam_port: var_or("STEAM_PORT", "26901"),
            default_map: var_or("DEFAULT_MAP", "c1m1_hotel"),
            server_password,
            rcon_password,
            steam_group_id,
            steam_group_exclusive,
            admin_users: var_or("ADMIN_USERS", ""),
            extra_args,
            game_manifest: var_or("GAME_MANIFEST", ""),
            github_token: get("GITHUB_TOKEN").filter(|t| !t.is_empty()),
            maps_limit_bytes,
            discord: discord_from_lookup(get)?,
        })
    }

    /// The value `server.cfg.template` gets for `${key}`; `None` for names it
    /// does not know.
    pub fn template_value(&self, key: &str) -> Option<String> {
        Some(match key {
            "SERVER_NAME" => self.server_name.clone(),
            "RCON_PASSWORD" => self.rcon_password.clone(),
            "SERVER_PASSWORD" => self.server_password.clone(),
            "STEAM_GROUP_ID" => self.steam_group_id.clone(),
            "STEAM_GROUP_EXCLUSIVE" => self.steam_group_exclusive.clone(),
            "SV_CONSISTENCY" => self.sv_consistency.clone(),
            "SV_PURE" => self.sv_pure.clone(),
            _ => return None,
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

    /// The full `srcds_run` command line, program first.
    pub fn srcds_command(&self) -> Vec<String> {
        let mut cmd: Vec<String> = [
            "./srcds_run",
            // srcds_run would otherwise loop on crashes itself; the daemon
            // owns restarts, and with this flag the script execs the engine.
            "-norestart",
            "-game",
            "left4dead2",
            "-console",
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
            self.default_map.clone(),
            "+maxplayers".to_string(),
            self.max_players.clone(),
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
            "-insecure",
            "\"-insecure\"",
            "'-nomaster'",
            "-foo -lan",
            "+sv_lan 1",
            "+sv_lan \"1\"",
            "sv_lan '1'",
            "+sv_lan  2",
        ] {
            let text = refusal(&[("EXTRA_ARGS", args)]);
            assert!(text.contains("EXTRA_ARGS"), "{args} was accepted");
        }
        for args in [
            "",
            "-insecureish",
            "+sv_lan 0",
            "+sv_lan",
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
        let text = refusal(&[("EXTRA_ARGS", "-insecure +rcon_password hunter2")]);
        assert!(text.contains("+rcon_password ***"));
        assert!(!text.contains("hunter2"));
        let settings = load(&[("EXTRA_ARGS", "+sv_password hunter2")]).unwrap();
        assert_eq!(settings.masked_extra_args(), "+sv_password ***");
    }

    /// The Debug output hides the token and the passwords.
    #[test]
    fn debug_output_hides_secrets() {
        let settings = load(&[
            ("RCON_PASSWORD", "rconsecret"),
            ("SERVER_PASSWORD", "joinsecret"),
            ("EXTRA_ARGS", "+rcon_password argsecret"),
            ("DISCORD_TOKEN", "tokensecret"),
            ("GITHUB_TOKEN", "ghsecret"),
        ])
        .unwrap();
        let shown = format!("{settings:?} {:?}", settings.discord);
        for secret in [
            "rconsecret",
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

    /// An unset RCON password becomes a random one; each run gets its own.
    #[test]
    fn unset_rcon_password_is_random() {
        let first = load(&[]).unwrap().rcon_password;
        let second = load(&[]).unwrap().rcon_password;
        assert_eq!(first.len(), GENERATED_PASSWORD_LEN);
        assert!(first.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(first, second);
        assert!(!is_placeholder_password(&first));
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

    /// An empty RCON password is a configuration error; a real one is kept.
    #[test]
    fn empty_rcon_password_is_refused() {
        assert!(refusal(&[("RCON_PASSWORD", "")]).contains("RCON_PASSWORD"));
        let settings = load(&[("RCON_PASSWORD", "Sup3rSecret")]).unwrap();
        assert_eq!(settings.rcon_password, "Sup3rSecret");
        assert_eq!(
            settings.template_value("RCON_PASSWORD").as_deref(),
            Some("Sup3rSecret")
        );
    }

    /// Every published example password is recognised (and still accepted).
    #[test]
    fn placeholder_passwords_are_recognised() {
        for password in PLACEHOLDER_PASSWORDS {
            assert!(is_placeholder_password(password));
            assert!(load(&[("RCON_PASSWORD", password)]).is_ok());
        }
        assert!(!is_placeholder_password("Sup3rSecret"));
    }

    /// Quotes and line breaks are refused in each value written inside quotes,
    /// and the message names the variable without showing the value.
    #[test]
    fn unquotable_values_are_refused() {
        for name in [
            "SERVER_NAME",
            "RCON_PASSWORD",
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

    /// `sv_consistency` and `sv_pure` take only the numbers the engine knows.
    #[test]
    fn numeric_cvars_are_validated() {
        for (name, good, bad) in [
            (
                "SV_CONSISTENCY",
                ["0", "1"].as_slice(),
                ["2", "-1", "x", "1\nfoo 1", "0 1"].as_slice(),
            ),
            (
                "SV_PURE",
                ["-1", "0", "1", "2"].as_slice(),
                ["3", "-2", "yes", "0\nrcon_password x"].as_slice(),
            ),
        ] {
            for value in good {
                assert!(load(&[(name, value)]).is_ok(), "{name}={value}");
            }
            for value in bad {
                assert!(refusal(&[(name, value)]).contains(name), "{name}={value:?}");
            }
        }
        let settings = load(&[("SV_PURE", " 2 "), ("SV_CONSISTENCY", "")]).unwrap();
        assert_eq!(settings.sv_pure, "2");
        assert_eq!(settings.sv_consistency, "0");
    }
}
