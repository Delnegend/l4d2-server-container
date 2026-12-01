//! Turning what an install did into the text the admin reads.

use std::fmt::Write as _;

use crate::maps::install::{Done, Outcome};
use crate::maps::installed::MapFile;
use crate::net::download::human_size;

/// Describe an installed campaign by its title, size and chapter count. The
/// file name falls back in only when the addon has no title at all.
pub(super) fn describe(m: &MapFile) -> String {
    let title = m
        .local_title()
        .map_or_else(|| m.stem().to_string(), str::to_string);
    let chapters = match &m.mission {
        Some(mission) if !mission.maps.is_empty() => mission.maps.len(),
        _ => m.maps.len(),
    };
    format!(
        "**{title}** ({}), {chapters} chapter(s)",
        human_size(m.size)
    )
}

/// Count the outcomes by kind, as one line like "2 installed, 1 skipped".
pub(super) fn summary(outcomes: &[Outcome]) -> String {
    let (mut installed, mut updated, mut current, mut skipped) = (0usize, 0usize, 0usize, 0usize);
    for o in outcomes {
        let counter = match &o.result {
            Ok(Done::Installed(_)) => &mut installed,
            Ok(Done::Updated(_)) => &mut updated,
            Ok(Done::Current) => &mut current,
            Err(_) => &mut skipped,
        };
        *counter = counter.saturating_add(1);
    }
    [
        (installed, "installed"),
        (updated, "updated"),
        (current, "already up to date"),
        (skipped, "skipped"),
    ]
    .iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect::<Vec<_>>()
    .join(", ")
}

/// Render the result of each requested installation, with a count on top
/// when there were several.
pub(super) fn render_outcomes(outcomes: &[Outcome]) -> String {
    let mut text = String::new();
    if outcomes.len() > 1 {
        let _ = write!(text, "**{}**\n\n", summary(outcomes));
    }
    for o in outcomes {
        let line = match &o.result {
            Ok(Done::Installed(m)) => format!("Installed {}", describe(m)),
            Ok(Done::Updated(m)) => format!("Updated {}", describe(m)),
            Ok(Done::Current) => format!("Already up to date: {}", o.label),
            Err(why) => format!("Skipped {}: {why}", o.label),
        };
        let _ = writeln!(text, "{line}");
    }
    text
}

/// Whether any installation added or replaced a file.
pub(super) fn changed_any(outcomes: &[Outcome]) -> bool {
    outcomes
        .iter()
        .any(|o| matches!(o.result, Ok(Done::Installed(_) | Done::Updated(_))))
}

/// Tests for the result text.
#[cfg(test)]
mod tests {
    use super::*;

    /// The result of a batch starts with a count; a single result has none.
    #[test]
    fn outcomes_are_counted() {
        let skipped = |why: &str| Outcome {
            label: "x".into(),
            result: Err(why.into()),
        };
        let current = || Outcome {
            label: "y".into(),
            result: Ok(Done::Current),
        };
        let one = render_outcomes(&[skipped("boom")]);
        assert_eq!(one, "Skipped x: boom\n");
        let many = render_outcomes(&[current(), skipped("a"), skipped("b"), current(), current()]);
        assert!(
            many.starts_with("**3 already up to date, 2 skipped**\n\n"),
            "{many}"
        );
        assert_eq!(summary(&[]), "");
        assert!(!changed_any(&[current(), skipped("a")]));
    }
}
