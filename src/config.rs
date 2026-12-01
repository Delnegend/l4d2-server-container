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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    EightPlayers,
    SourceMod,
    Vanilla,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::EightPlayers => "8players",
            Mode::SourceMod => "sourcemod",
            Mode::Vanilla => "vanilla",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Discord {
    pub token: String,
    pub allowed_users: HashSet<u64>,
    pub guild_id: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub overlay_dir: PathBuf,
    pub mode: Mode,
    pub max_players: String,
    pub port: u16,
    pub steam_port: String,
    pub default_map: String,
    pub server_password: String,
    pub steam_group_id: String,
    pub steam_group_exclusive: String,
    pub admin_users: String,
    pub block_no_steam_logon: bool,
    pub extra_args: String,
    pub game_manifest: String,
    pub github_token: Option<String>,
    pub maps_max_bytes: u64,
    pub discord: Option<Discord>,
}

fn var(key: &str) -> Option<String> {
    env::var(key).ok()
}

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

fn has_token(args: &str, token: &str) -> bool {
    args.split_whitespace().any(|t| t == token)
}

fn reject_flag(extra_args: &str, flag: &str, reasons: &[&str]) {
    if has_token(extra_args, flag) {
        let mut lines = vec![
            format!("EXTRA_ARGS contains '{flag}', which this image refuses to run with."),
            String::new(),
        ];
        lines.extend(reasons.iter().map(|s| s.to_string()));
        lines.push(String::new());
        lines.push(format!("Current EXTRA_ARGS: {extra_args}"));
        lines.push(format!(
            "Remove '{flag}' from EXTRA_ARGS and restart the container."
        ));
        fail(&lines);
    }
}

/// Parse a comma or whitespace separated list of Discord snowflake ids.
pub fn parse_ids(raw: &str) -> Result<HashSet<u64>, String> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"'))
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u64>().map_err(|_| s.to_string()))
        .collect()
}

impl Settings {
    pub fn from_env() -> Settings {
        let raw_mode = var_or("SERVER_MODE", "8players").trim().to_lowercase();
        let mode = match raw_mode.as_str() {
            "8players" => Mode::EightPlayers,
            "sourcemod" => Mode::SourceMod,
            "vanilla" => Mode::Vanilla,
            _ => fail(&[
                format!("Invalid SERVER_MODE: '{raw_mode}'."),
                String::new(),
                "Valid options:".into(),
                "  - '8players'  : 8-player co-op with full mod stack (default)".into(),
                "  - 'sourcemod' : 4-player server with SourceMod and admin tools".into(),
                "  - 'vanilla'   : pure 4-player vanilla server without mods".into(),
            ]),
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
        );
        reject_flag(
            &extra_args,
            "-nomaster",
            &[
                "It stops the server registering with the Steam master server, so it can",
                "never be discovered through the server browser or the Steam group list.",
            ],
        );
        reject_flag(
            &extra_args,
            "-lan",
            &[
                "LAN mode disables the master server heartbeat and Steam authentication,",
                "so the server is only reachable from the local network.",
            ],
        );
        let padded = format!(" {extra_args} ");
        if padded.contains(" +sv_lan 1 ") || padded.contains(" sv_lan 1 ") {
            fail(&[
                "EXTRA_ARGS sets sv_lan to 1.".to_string(),
                String::new(),
                "LAN mode disables the master server heartbeat and Steam".into(),
                "authentication, so the server will never be listed publicly.".into(),
                String::new(),
                format!("Current EXTRA_ARGS: {extra_args}"),
                "Remove it from EXTRA_ARGS and restart the container.".into(),
            ]);
        }
        if shlex::split(&extra_args).is_none() {
            fail(&[
                "EXTRA_ARGS could not be parsed (unbalanced quotes?).".to_string(),
                format!("Current EXTRA_ARGS: {extra_args}"),
            ]);
        }

        let port_raw = var_or("PORT", "27015");
        let port = port_raw.trim().parse::<u16>().unwrap_or_else(|_| {
            fail(&[format!(
                "PORT must be a number from 1 to 65535, got '{port_raw}'."
            )])
        });

        let default_players = if mode == Mode::EightPlayers { "8" } else { "4" };
        let block_raw = var_or("BLOCK_NO_STEAM_LOGON", "1").trim().to_lowercase();

        let maps_max_mb = var_or("MAPS_MAX_SIZE_MB", "4096");
        let maps_max_bytes = maps_max_mb
            .trim()
            .parse::<u64>()
            .unwrap_or_else(|_| {
                fail(&[format!(
                    "MAPS_MAX_SIZE_MB must be a whole number of megabytes, got '{maps_max_mb}'."
                )])
            })
            .saturating_mul(1024 * 1024);

        Settings {
            data_dir: PathBuf::from(var_or("DATA_DIR", "/data")),
            overlay_dir: PathBuf::from(var_or("OVERLAY_DIR", "/opt/l4d2-overlay")),
            mode,
            max_players: var_or("MAX_PLAYERS", default_players),
            port,
            steam_port: var_or("STEAM_PORT", "26901"),
            default_map: var_or("DEFAULT_MAP", "c1m1_hotel"),
            server_password: var_or("SERVER_PASSWORD", ""),
            steam_group_id: var_or("STEAM_GROUP_ID", ""),
            steam_group_exclusive: var_or("STEAM_GROUP_EXCLUSIVE", "0"),
            admin_users: var_or("ADMIN_USERS", ""),
            block_no_steam_logon: !matches!(block_raw.as_str(), "0" | "false" | "no" | "off"),
            extra_args,
            game_manifest: var_or("GAME_MANIFEST", ""),
            github_token: var("GITHUB_TOKEN").filter(|t| !t.is_empty()),
            maps_max_bytes,
            discord: discord_from_env(),
        }
    }

    pub fn game_dir(&self) -> PathBuf {
        self.data_dir.join("left4dead2")
    }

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
        .map(|s| s.to_string())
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

fn discord_from_env() -> Option<Discord> {
    let token = var("DISCORD_TOKEN")?.trim().to_string();
    if token.is_empty() {
        return None;
    }
    let allowed_users = parse_ids(&var_or("DISCORD_ALLOWED_USERS", "")).unwrap_or_else(|bad| {
        fail(&[
            format!("DISCORD_ALLOWED_USERS contains '{bad}', which is not a Discord user ID."),
            String::new(),
            "Use the numeric IDs (Discord: Settings > Advanced > Developer Mode, then".into(),
            "right-click a user > Copy User ID), separated by commas.".into(),
        ])
    });
    let guild_raw = var_or("DISCORD_GUILD_ID", "");
    let guild_id = match guild_raw.trim() {
        "" => None,
        g => Some(g.parse::<u64>().unwrap_or_else(|_| {
            fail(&[format!(
                "DISCORD_GUILD_ID must be a numeric Discord server ID, got '{g}'."
            )])
        })),
    };
    Some(Discord {
        token,
        allowed_users,
        guild_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_accept_commas_spaces_and_quotes() {
        let ids = parse_ids(" 123, '456' \"789\"\n").unwrap();
        assert_eq!(ids, HashSet::from([123, 456, 789]));
        assert!(parse_ids("").unwrap().is_empty());
        assert_eq!(parse_ids("12,abc").unwrap_err(), "abc");
    }

    #[test]
    fn flag_match_is_whole_token() {
        assert!(has_token("-foo -insecure", "-insecure"));
        assert!(!has_token("-insecureish", "-insecure"));
    }
}
