//! Settings read from the environment once at startup, plus the checks that
//! refuse to start a server that could never be listed publicly.

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;

use crate::log::fail;

/// Values `server.cfg.template` falls back to when the variable is unset.
const TEMPLATE_DEFAULTS: &[(&str, &str)] = &[
    ("SERVER_NAME", "Left 4 Dead 2 Dedicated Server"),
    ("RCON_PASSWORD", "ChangeMeRcon123"),
    ("SERVER_PASSWORD", ""),
    ("STEAM_GROUP_ID", ""),
    ("STEAM_GROUP_EXCLUSIVE", "0"),
    ("SV_CONSISTENCY", "0"),
    ("SV_PURE", "0"),
];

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
#[derive(Clone, Debug)]
pub struct Discord {
    /// Bot authentication token.
    pub token: String,
    /// Users permitted to control the server.
    pub allowed_users: HashSet<u64>,
    /// Optional guild in which commands are registered.
    pub guild_id: Option<u64>,
}

/// Validated server and integration settings.
#[derive(Clone, Debug)]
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
    /// Steam communication port.
    pub steam_port: String,
    /// Map loaded at startup.
    pub default_map: String,
    /// Optional client password.
    pub server_password: String,
    /// The server's remote console password, the same one `server.cfg` gets.
    pub rcon_password: String,
    /// Steam group allowed to find the server.
    pub steam_group_id: String,
    /// Whether the Steam group is exclusive.
    pub steam_group_exclusive: String,
    /// Administrator identifiers and optional permissions.
    pub admin_users: String,
    /// Whether to enable the no-Steam-logon bypass.
    pub block_no_steam_logon: bool,
    /// Additional engine arguments.
    pub extra_args: String,
    /// Description of the installed game manifest.
    pub game_manifest: String,
    /// Optional GitHub API token.
    pub github_token: Option<String>,
    /// Maximum map download size in bytes.
    pub maps_max_bytes: u64,
    /// Optional Discord bot configuration.
    pub discord: Option<Discord>,
}

/// Read a Unicode environment variable if present.
fn var(key: &str) -> Option<String> {
    env::var(key).ok()
}

/// Read an environment variable or use its default.
fn var_or(key: &str, default: &str) -> String {
    var(key).unwrap_or_else(|| default.to_string())
}

/// Lookup used when rendering `server.cfg.template`: the environment first,
/// then the template defaults above.
pub fn template_value(key: &str) -> Option<String> {
    var(key).or_else(|| {
        TEMPLATE_DEFAULTS
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.to_string())
    })
}

/// Check whether an argument occurs as a whitespace-delimited token.
fn has_token(args: &str, token: &str) -> bool {
    args.split_whitespace().any(|t| t == token)
}

/// Reject an unsupported engine flag with an explanation.
fn reject_flag(extra_args: &str, flag: &str, reasons: &[&str]) -> Result<(), String> {
    if has_token(extra_args, flag) {
        let mut lines = vec![
            format!("EXTRA_ARGS contains '{flag}', which this image refuses to run with."),
            String::new(),
        ];
        lines.extend(reasons.iter().map(std::string::ToString::to_string));
        lines.push(String::new());
        lines.push(format!("Current EXTRA_ARGS: {extra_args}"));
        lines.push(format!(
            "Remove '{flag}' from EXTRA_ARGS and restart the container."
        ));
        return Err(fail(&lines));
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

impl Settings {
    /// Load and validate settings from the environment.
    pub fn from_env() -> Result<Self, String> {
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
        reject_flag(
            &extra_args,
            "-insecure",
            &[
                "It disables the Steam/VAC layer, after which the server answers no A2S",
                "queries at all (INFO, PLAYER and RULES are silently dropped). The server",
                "then never appears in the server browser or in the Steam group server",
                "list, while direct 'connect <ip>' keeps working.",
            ],
        )?;
        reject_flag(
            &extra_args,
            "-nomaster",
            &[
                "It stops the server registering with the Steam master server, so it can",
                "never be discovered through the server browser or the Steam group list.",
            ],
        )?;
        reject_flag(
            &extra_args,
            "-lan",
            &[
                "LAN mode disables the master server heartbeat and Steam authentication,",
                "so the server is only reachable from the local network.",
            ],
        )?;
        let padded = format!(" {extra_args} ");
        if padded.contains(" +sv_lan 1 ") || padded.contains(" sv_lan 1 ") {
            return Err(fail(&[
                "EXTRA_ARGS sets sv_lan to 1.".to_string(),
                String::new(),
                "LAN mode disables the master server heartbeat and Steam".into(),
                "authentication, so the server will never be listed publicly.".into(),
                String::new(),
                format!("Current EXTRA_ARGS: {extra_args}"),
                "Remove it from EXTRA_ARGS and restart the container.".into(),
            ]));
        }
        if shlex::split(&extra_args).is_none() {
            return Err(fail(&[
                "EXTRA_ARGS could not be parsed (unbalanced quotes?).".to_string(),
                format!("Current EXTRA_ARGS: {extra_args}"),
            ]));
        }

        let port_raw = var_or("PORT", "27015");
        let port = port_raw.trim().parse::<u16>().map_err(|_| {
            fail(&[format!(
                "PORT must be a number from 1 to 65535, got '{port_raw}'."
            )])
        })?;

        let default_players = if mode == Mode::EightPlayers { "8" } else { "4" };
        let block_raw = var_or("BLOCK_NO_STEAM_LOGON", "1").trim().to_lowercase();

        let maps_max_mb = var_or("MAPS_MAX_SIZE_MB", "4096");
        let maps_max_bytes = maps_max_mb
            .trim()
            .parse::<u64>()
            .map_err(|_| {
                fail(&[format!(
                    "MAPS_MAX_SIZE_MB must be a whole number of megabytes, got '{maps_max_mb}'."
                )])
            })?
            .saturating_mul(1024 * 1024);

        Ok(Self {
            data_dir: PathBuf::from(var_or("DATA_DIR", "/data")),
            overlay_dir: PathBuf::from(var_or("OVERLAY_DIR", "/opt/l4d2-overlay")),
            mode,
            max_players: var_or("MAX_PLAYERS", default_players),
            port,
            steam_port: var_or("STEAM_PORT", "26901"),
            default_map: var_or("DEFAULT_MAP", "c1m1_hotel"),
            server_password: var_or("SERVER_PASSWORD", ""),
            rcon_password: template_value("RCON_PASSWORD").unwrap_or_default(),
            steam_group_id: var_or("STEAM_GROUP_ID", ""),
            steam_group_exclusive: var_or("STEAM_GROUP_EXCLUSIVE", "0"),
            admin_users: var_or("ADMIN_USERS", ""),
            block_no_steam_logon: !matches!(block_raw.as_str(), "0" | "false" | "no" | "off"),
            extra_args,
            game_manifest: var_or("GAME_MANIFEST", ""),
            github_token: var("GITHUB_TOKEN").filter(|t| !t.is_empty()),
            maps_max_bytes,
            discord: discord_from_env()?,
        })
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
fn discord_from_env() -> Result<Option<Discord>, String> {
    let Some(token) = var("DISCORD_TOKEN") else {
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

    /// Flag matching requires a complete token.
    #[test]
    fn flag_match_is_whole_token() {
        assert!(has_token("-foo -insecure", "-insecure"));
        assert!(!has_token("-insecureish", "-insecure"));
    }
}
