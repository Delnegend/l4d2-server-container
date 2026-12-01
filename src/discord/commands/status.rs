//! `/status`: the server's state, current map and who is playing.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::Result;
use poise::CreateReply;
use poise::serenity_prelude as serenity;

use crate::discord::{Context, GREEN, RED, YELLOW};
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

/// Show the server's state, current map and who is playing
#[poise::command(slash_command)]
pub async fn status(ctx: Context<'_>) -> Result<()> {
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
        .title(
            info.as_ref()
                .map_or("Left 4 Dead 2 server", |i| i.name.as_str()),
        )
        .color(color)
        .field("State", phase.label(), true)
        .field("Mode", s.mode.as_str(), true)
        .field("Uptime", uptime.unwrap_or_else(|| "-".into()), true);
    match &info {
        Some(i) => {
            embed = embed
                .field("Map", shared.catalog().label(&i.map), true)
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
    if let Some(players) = players.filter(|p| !p.is_empty()) {
        let mut list = String::new();
        for p in players.iter().take(20) {
            let _ = writeln!(
                list,
                "{} | {} pts | {}",
                p.name.replace('`', "'"),
                p.score,
                fmt_duration(
                    Duration::try_from_secs_f32(p.seconds.max(0.0).floor())
                        .map_or(u64::MAX, |duration| duration.as_secs())
                )
            );
        }
        embed = embed.field("Connected", format!("```\n{list}```"), false);
    }
    ctx.send(CreateReply::default().embed(embed)).await?;
    Ok(())
}

/// Tests for the status text.
#[cfg(test)]
mod tests {
    use super::*;

    /// Durations use the appropriate units.
    #[test]
    fn durations() {
        assert_eq!(fmt_duration(5), "5s");
        assert_eq!(fmt_duration(65), "1m 05s");
        assert_eq!(fmt_duration(3720), "1h 02m");
    }
}
