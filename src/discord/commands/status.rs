//! `/status`: the server's state, current map and who is playing.

use std::time::{Duration, Instant};

use anyhow::Result;
use poise::CreateReply;
use poise::serenity_prelude as serenity;

use crate::discord::{Context, GREEN, RED, YELLOW, clip};
use crate::maps::installed::installed_bytes;
use crate::net::download::human_size;
use crate::server::a2s;
use crate::state::Phase;

/// Format a duration in seconds for display.
fn fmt_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m {s:02}s"),
        _ => format!("{h}h {m:02}m"),
    }
}

/// What the custom maps take of their total limit, such as "1.2 GB of 10 GB (12%)".
fn storage_line(used: u64, limit: u64) -> String {
    let percent = u128::from(used)
        .saturating_mul(100)
        .checked_div(u128::from(limit))
        .unwrap_or_default();
    format!("{} of {} ({percent}%)", human_size(used), human_size(limit))
}

/// A game build for people: the release tag `vanilla-2.2.4.3` as `2.2.4.3`, and
/// `vanilla-2.2.4.3-26770943` as `2.2.4.3 (build 26770943)`. Empty is unknown.
fn game_version_label(tag: &str) -> String {
    let version = tag.strip_prefix("vanilla-").unwrap_or(tag);
    if version.is_empty() {
        return "unknown".into();
    }
    match version.split_once('-') {
        Some((number, build)) => format!("{number} (build {build})"),
        None => version.to_string(),
    }
}

/// Most characters Discord allows in one embed field.
const FIELD_MAX: usize = 1024;
/// The player list stays under this, leaving room below the field limit.
const PLAYERS_MAX: usize = 1000;
/// Most players listed by name.
const PLAYERS_LISTED: usize = 20;
/// Longest player name shown.
const NAME_MAX: usize = 40;

/// The "Connected" field: one line per player in a code block, as many as fit
/// in [`PLAYERS_MAX`] characters (at most [`PLAYERS_LISTED`]), then how many
/// more there are. `None` for an empty list.
fn players_field(players: &[a2s::Player]) -> Option<String> {
    const OPEN: &str = "```\n";
    const CLOSE: &str = "```";
    if players.is_empty() {
        return None;
    }
    let lines: Vec<String> = players
        .iter()
        .take(PLAYERS_LISTED)
        .map(|p| {
            format!(
                "{} | {} pts | {}\n",
                clip(&p.name.replace('`', "'"), NAME_MAX),
                p.score,
                fmt_duration(
                    Duration::try_from_secs_f32(p.seconds.max(0.0).floor())
                        .map_or(u64::MAX, |duration| duration.as_secs())
                )
            )
        })
        .collect();
    let budget = PLAYERS_MAX
        .saturating_sub(OPEN.len())
        .saturating_sub(CLOSE.len());
    let used = |n: usize| lines.iter().take(n).map(String::len).sum::<usize>();
    // The most lines that fit, then fewer until "and N more" fits too.
    let mut shown = (0..=lines.len())
        .rev()
        .find(|&n| used(n) <= budget)
        .unwrap_or(0);
    let note = loop {
        let more = players.len().saturating_sub(shown);
        if more == 0 {
            break None;
        }
        let note = format!("and {more} more\n");
        if shown == 0 || used(shown).saturating_add(note.len()) <= budget {
            break Some(note);
        }
        shown = shown.saturating_sub(1);
    };
    let body: String = lines
        .iter()
        .take(shown)
        .map(String::as_str)
        .chain(note.as_deref())
        .collect();
    Some(format!("{OPEN}{body}{CLOSE}"))
}

/// Show the server's state, current map and who is playing
#[poise::command(slash_command)]
pub(super) async fn status(ctx: Context<'_>) -> Result<()> {
    ctx.defer().await?;
    let shared = &ctx.data().app_state;
    let s = &shared.settings;
    let phase = shared.phase.borrow().clone();
    let info = shared.info.borrow().clone();
    let uptime = shared
        .started_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .map(|t: Instant| fmt_duration(t.elapsed().as_secs()));
    let players = match (shared.query_addr(), &info) {
        (Some(addr), Some(_)) => a2s::query_players(addr).await.ok(),
        _ => None,
    };

    let color = match (&phase, &info) {
        (Phase::Running, Some(_)) => GREEN,
        (Phase::Crashed(_) | Phase::Stopping, _) => RED,
        _ => YELLOW,
    };
    let mut embed = serenity::CreateEmbed::new()
        .title(clip(
            info.as_ref()
                .map_or("Left 4 Dead 2 server", |i| i.name.as_str()),
            250,
        ))
        .color(color)
        .field("State", phase.label(), true)
        .field("Uptime", uptime.unwrap_or_else(|| "-".into()), true)
        .field("Mode", shared.mode().label(), true);
    match &info {
        Some(i) => {
            embed = embed
                .field(
                    "Map",
                    clip(&shared.catalog().label(&i.map), FIELD_MAX),
                    true,
                )
                .field("Players", format!("{}/{}", i.players, i.max_players), true);
        }
        None if phase == Phase::Running => {
            embed = embed.field(
                "Queries",
                format!("Not answering on UDP {}. See the container log.", s.port),
                false,
            );
        }
        None => {}
    }
    let version = shared.game_version();
    embed = embed
        .field(
            "Maps storage",
            storage_line(installed_bytes(&s.addons_dir()), s.maps_limit_bytes),
            true,
        )
        .field(
            "Backend version",
            format!("v{}", env!("CARGO_PKG_VERSION")),
            true,
        )
        .field(
            "Game server version",
            game_version_label(&version.installed),
            true,
        );
    if let Some(tag) = &version.update {
        embed = embed.field(
            "Update",
            format!(
                "{} is available. It installs at a scheduled check (every six hours) when nobody is on.",
                game_version_label(tag)
            ),
            false,
        );
    }
    if let Some(list) = players.as_deref().and_then(players_field) {
        embed = embed.field("Connected", list, false);
    }
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Tests for the status text.
#[cfg(test)]
mod tests {
    use super::*;

    /// The storage line shows the used size, the limit and a percentage, and
    /// survives a zero limit.
    #[test]
    fn the_storage_line_shows_the_share_used() {
        let gb = 1024 * 1024 * 1024;
        let line = storage_line(gb, 10 * gb);
        assert!(line.contains("of") && line.ends_with("(10%)"), "{line}");
        assert!(storage_line(0, 10 * gb).ends_with("(0%)"));
        assert!(storage_line(5, 0).ends_with("(0%)"));
        assert!(storage_line(11 * gb, 10 * gb).ends_with("(110%)"));
    }

    /// A player with the given name and a long-ish session.
    fn player(name: &str) -> a2s::Player {
        a2s::Player {
            name: name.to_string(),
            score: -123_456,
            seconds: 7200.0,
        }
    }

    /// The player list always fits its Discord field, however many or long.
    #[test]
    fn the_player_list_fits_its_field() {
        assert!(players_field(&[]).is_none());

        let few = players_field(&[player("Ada"), player("Bo`b")]).unwrap();
        assert!(few.starts_with("```\n") && few.ends_with("```"));
        assert!(few.contains("Ada | -123456 pts | 2h 00m"), "{few}");
        assert!(
            few.contains("Bo'b"),
            "backticks cannot close the block: {few}"
        );
        assert!(!few.contains("more"));

        // Long names, and more players than the list shows.
        let long_name = "Dài ".repeat(60);
        let many: Vec<_> = (0..32).map(|_| player(&long_name)).collect();
        let field = players_field(&many).unwrap();
        assert!(
            field.chars().count() <= 1000,
            "{} chars",
            field.chars().count()
        );
        assert!(field.len() <= 1000, "{} bytes", field.len());
        assert!(field.contains("more\n```"), "{field}");
        let listed = field.lines().filter(|l| l.contains(" pts ")).count();
        assert!(
            field.contains(&format!("and {} more", 32 - listed)),
            "{field}"
        );

        // More than 20 short lines: the first 20, then the rest counted.
        let crowd: Vec<_> = (0..25).map(|n| player(&format!("p{n}"))).collect();
        let field = players_field(&crowd).unwrap();
        assert!(field.contains("and 5 more"), "{field}");
        assert!(field.len() <= 1000);
    }

    /// Release tags read as a version, with the build when there is one.
    #[test]
    fn game_versions_read_plainly() {
        assert_eq!(game_version_label("vanilla-2.2.4.3"), "2.2.4.3");
        assert_eq!(
            game_version_label("vanilla-2.2.4.3-26770943"),
            "2.2.4.3 (build 26770943)"
        );
        assert_eq!(game_version_label(""), "unknown");
    }

    /// Durations use the appropriate units.
    #[test]
    fn durations() {
        assert_eq!(fmt_duration(5), "5s");
        assert_eq!(fmt_duration(65), "1m 05s");
        assert_eq!(fmt_duration(3720), "1h 02m");
    }
}
