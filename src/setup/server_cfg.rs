//! The game's own configuration, written at every start: `server.cfg` from the
//! settings, and the first-run `l4dmultislots.cfg` for the survivor plugin.

use std::path::Path;

use crate::config::{Mode, Settings, command_sets_cvar_on};
use crate::log::fail;

/// Settings of the `l4dmultislots` plugin, written to
/// `cfg/sourcemod/l4dmultislots.cfg` on the first start only. Without it the
/// plugin would make its own file with the official four-survivor values.
pub(super) const L4DMULTISLOTS_CFG: &str = "\
// l4dmultislots: turn spare slots into actual survivors.
// Written once on the first start. Edit it here, it is never overwritten.

l4d_multislots_max_survivors \"10\"
l4d_multislots_min_survivors \"8\"

// Pre-fill the start safe room with eight survivors at round start, so the
// fifth player arriving mid-round is not the only extra one.
l4d_multislots_spawn_survivors_roundstart \"1\"
";

/// What the eight-player mode adds to `server.cfg`. A Steam lobby is what caps a
/// co-op campaign at four survivors, so the lobby is dropped (l4dtoolz).
/// `sv_maxplayers` is the player cap, and `precache_all_survivors` stops
/// crashes when more than four different survivors are in play. The four-player
/// mode has none of this: it keeps the lobby, and l4dtoolz is not loaded.
const EIGHT_PLAYER_CVARS: &str = "
// Eight players.
sv_force_unreserved 1
sv_maxplayers {max}
precache_all_survivors 1
";

/// The text of `server.cfg` before the operator's own `server_custom.cfg` is
/// added below it. The text values were already checked to hold no quote or
/// line break.
pub(super) fn server_cfg(s: &Settings, mode: Mode) -> String {
    let extra = match mode {
        Mode::EightPlayers => EIGHT_PLAYER_CVARS.replace("{max}", &mode.max_players().to_string()),
        Mode::FourPlayers => String::new(),
    };
    format!(
        "\
// Written by l4d2d at every start, so edits here are lost. Put your own cvars
// in cfg/server_custom.cfg: it is added below and never overwritten.

// Server name and passwords
hostname \"{name}\"
rcon_password \"{rcon}\"
sv_password \"{password}\"

// Region and LAN. 255 = worldwide, 0 = US East, 1 = US West, 2 = South America,
// 3 = Europe, 4 = Asia, 5 = Australia.
sv_region 255
sv_lan 0

// Visibility
sv_allow_lobby_connect_only 0
sv_steamgroup \"{group}\"
sv_steamgroup_exclusive \"{exclusive}\"

// Network. sv_minupdaterate and sv_maxupdaterate are left out on purpose: L4D2
// has no such cvars and logs \"Unknown command\" for them.
sv_minrate 30000
sv_maxrate 100000
sv_mincmdrate 30
sv_maxcmdrate 100
net_splitpacket_maxrate 50000

// Consistency and pure checks stay off: sv_consistency rejects the extra model
// files once a co-op campaign seats more than four survivors, and sv_pure can
// lock players out of custom campaigns.
sv_consistency 0
sv_pure 0

// Voice is off on purpose (Source 1 voice codec hardening) and cannot be
// turned back on in EXTRA_ARGS or server_custom.cfg.
sv_voiceenable 0
sv_alltalk 0

// Logging
log on
sv_logecho 1
sv_logfile 1
sv_log_onefile 0
{extra}",
        name = s.server_name,
        rcon = s.rcon_password,
        password = s.server_password,
        group = s.steam_group_id,
        exclusive = s.steam_group_exclusive,
        extra = extra,
    )
}

/// Split one Source `.cfg` line into commands: `//` outside double quotes
/// starts a comment, `;` outside double quotes ends a command, and double
/// quotes group a token.
fn cfg_line_commands(line: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = Vec::new();
    let mut command: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut in_token = false;
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if !in_quotes && ch == '/' && chars.peek() == Some(&'/') {
            break;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            in_token = true;
            continue;
        }
        if !in_quotes && ch == ';' {
            if in_token {
                command.push(std::mem::take(&mut token));
                in_token = false;
            }
            if !command.is_empty() {
                commands.push(std::mem::take(&mut command));
            }
            continue;
        }
        if !in_quotes && ch.is_whitespace() {
            if in_token {
                command.push(std::mem::take(&mut token));
                in_token = false;
            }
            continue;
        }
        token.push(ch);
        in_token = true;
    }
    if in_token {
        command.push(token);
    }
    if !command.is_empty() {
        commands.push(command);
    }
    commands
}

/// Refuse a `server_custom.cfg` that tries to turn in-game voice back on.
///
/// # Errors
/// Returns a ready-to-print message naming `path` when an active command sets
/// `sv_voiceenable` to a non-zero value.
pub(super) fn check_custom_cfg(path: &Path, content: &str) -> Result<(), String> {
    let enables_voice = content.lines().any(|line| {
        cfg_line_commands(line)
            .iter()
            .any(|cmd| command_sets_cvar_on(cmd, "sv_voiceenable"))
    });
    if enables_voice {
        return Err(fail(&[
            format!(
                "{} enables in-game voice (sv_voiceenable), which this image refuses to run with.",
                path.display()
            ),
            String::new(),
            "In-game voice is disabled on purpose to avoid the Source 1 voice".into(),
            "codec attack surface and cannot be turned back on.".into(),
            String::new(),
            format!(
                "Remove sv_voiceenable from {} and restart the container.",
                path.display()
            ),
        ]));
    }
    Ok(())
}

/// Tests for the generated configuration.
#[cfg(test)]
mod tests {
    use super::*;

    /// Settings with the defaults and the given variables.
    fn settings(vars: &[(&str, &str)]) -> Settings {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Settings::from_lookup(&|key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()))
            .unwrap()
    }

    /// The lines that do something: no comments, no blanks.
    fn effective(text: &str) -> Vec<&str> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("//"))
            .collect()
    }

    /// The cvars that matter, in order: the base settings, then the eight-player
    /// block. A change here changes how every server behaves, so it is pinned.
    #[test]
    fn the_cvars_are_the_expected_ones() {
        let s = settings(&[]);
        let rcon = format!("rcon_password \"{}\"", s.rcon_password);
        let name = format!("hostname \"{}\"", s.server_name);
        let cfg = server_cfg(&s, Mode::EightPlayers);
        assert_eq!(
            effective(&cfg),
            [
                name.as_str(),
                rcon.as_str(),
                "sv_password \"\"",
                "sv_region 255",
                "sv_lan 0",
                "sv_allow_lobby_connect_only 0",
                "sv_steamgroup \"\"",
                "sv_steamgroup_exclusive \"0\"",
                "sv_minrate 30000",
                "sv_maxrate 100000",
                "sv_mincmdrate 30",
                "sv_maxcmdrate 100",
                "net_splitpacket_maxrate 50000",
                "sv_consistency 0",
                "sv_pure 0",
                "sv_voiceenable 0",
                "sv_alltalk 0",
                "log on",
                "sv_logecho 1",
                "sv_logfile 1",
                "sv_log_onefile 0",
                "sv_force_unreserved 1",
                "sv_maxplayers 8",
                "precache_all_survivors 1",
            ]
        );
    }

    /// Four players is the same file without the eight-player block: the lobby
    /// is kept, and none of those cvars (which l4dtoolz provides) is written.
    #[test]
    fn four_players_leaves_out_the_eight_player_block() {
        let s = settings(&[]);
        let eight = server_cfg(&s, Mode::EightPlayers);
        let four = server_cfg(&s, Mode::FourPlayers);
        let (eight, four) = (effective(&eight), effective(&four));
        assert_eq!(four, eight[..eight.len() - 3]);
        assert_eq!(
            eight[eight.len() - 3..],
            [
                "sv_force_unreserved 1",
                "sv_maxplayers 8",
                "precache_all_survivors 1"
            ]
        );
        assert!(four.contains(&"sv_allow_lobby_connect_only 0"));
    }

    /// The settings end up in the file, and the plugin file keeps its values.
    #[test]
    fn settings_are_written() {
        let s = settings(&[
            ("SERVER_NAME", "My Server"),
            ("SERVER_PASSWORD", "joinme"),
            ("STEAM_GROUP_ID", "123456"),
            ("STEAM_GROUP_EXCLUSIVE", "1"),
        ]);
        let cfg = server_cfg(&s, Mode::EightPlayers);
        for line in [
            "hostname \"My Server\"",
            "sv_password \"joinme\"",
            "sv_steamgroup \"123456\"",
            "sv_steamgroup_exclusive \"1\"",
        ] {
            assert!(cfg.lines().any(|l| l == line), "{line}");
        }
        assert_eq!(
            effective(L4DMULTISLOTS_CFG),
            [
                "l4d_multislots_max_survivors \"10\"",
                "l4d_multislots_min_survivors \"8\"",
                "l4d_multislots_spawn_survivors_roundstart \"1\"",
            ]
        );
    }

    /// `server_custom.cfg` cannot turn `sv_voiceenable` back on, while
    /// comments, zero values and unrelated quoted text stay allowed.
    #[test]
    fn custom_cfg_cannot_enable_voice() {
        let path = Path::new("/data/left4dead2/cfg/server_custom.cfg");
        for bad in [
            "sv_voiceenable 1",
            "sv_voiceenable \"1\"",
            "\"sv_voiceenable\" \"1\"",
            "SV_VOICEENABLE 1",
            "sv_voiceenable 2",
            "sv_voiceenable -1",
            "sv_voiceenable 1.0",
            "sm_cvar sv_voiceenable 1",
            "sm_cvar \"sv_voiceenable\" \"1\"",
            "sv_maxplayers 12; sv_voiceenable 1",
            "sv_maxplayers 12;sv_voiceenable 1",
            "hostname \"http://example.com\"; sv_voiceenable 1",
            "sv_voiceenable 1 // re-enable voice",
            "sv_voiceenable 1//no space",
        ] {
            let err = check_custom_cfg(path, bad).unwrap_err();
            assert!(
                err.contains("server_custom.cfg") && err.contains("sv_voiceenable"),
                "{bad}: {err}"
            );
        }
        for ok in [
            "",
            "// sv_voiceenable 1",
            "   // sv_voiceenable 1",
            "sv_voiceenable 0",
            "sv_voiceenable \"0\"",
            "sv_voiceenable 0.0",
            "sv_voiceenable",
            "hostname \"sv_voiceenable 1\"",
            "sv_maxplayers 12 // keep sv_voiceenable 1 commented",
        ] {
            assert!(check_custom_cfg(path, ok).is_ok(), "{ok} was refused");
        }
    }
}
