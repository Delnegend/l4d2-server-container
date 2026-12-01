//! Reading the text of the Download maps form: one link or ID per line.

use anyhow::Result;

use crate::maps::install::name_from_url;
use crate::maps::workshop;

/// How many lines of the Download maps box are used; later ones are rejected.
pub(super) const MAX_LINES: usize = 25;

/// What a line of the Download maps box can be: a direct download or Workshop IDs.
pub(super) enum Source {
    /// A direct download, with a file name to fall back on.
    Direct {
        /// Download URL.
        url: String,
        /// Suggested file name.
        hint: String,
    },
    /// Steam Workshop items or collections.
    Workshop(Vec<String>),
}

/// Parse one line: a download URL or a Workshop link or ID.
pub(super) fn parse_line(line: &str) -> Result<Source, &'static str> {
    let s = line.trim();
    if s.starts_with("https://") || s.starts_with("http://") {
        let host = s
            .split("://")
            .nth(1)
            .and_then(|r| r.split(['/', '?', '#', ':']).next())
            .unwrap_or("")
            .to_lowercase();
        if host != "steamcommunity.com" && !host.ends_with(".steamcommunity.com") {
            return Ok(Source::Direct {
                url: s.to_string(),
                hint: name_from_url(s),
            });
        }
    }
    let ids = workshop::extract_ids(s);
    if ids.is_empty() {
        return Err("not a Steam Workshop link or ID, or an http(s) link to a .vpk or .zip");
    }
    Ok(Source::Workshop(ids))
}

/// Everything the Download maps box asked for.
#[derive(Default)]
pub(super) struct Plan {
    /// Direct downloads as (URL, suggested file name), in the order given.
    pub(super) direct: Vec<(String, String)>,
    /// Workshop IDs from every Workshop line, merged so that items two lines
    /// share (or require) are only fetched once.
    pub(super) workshop: Vec<String>,
    /// Lines that are neither, each with the reason.
    pub(super) rejected: Vec<(String, &'static str)>,
}

impl Plan {
    /// Whether nothing at all was entered.
    pub(super) const fn is_empty(&self) -> bool {
        self.direct.is_empty() && self.workshop.is_empty() && self.rejected.is_empty()
    }
}

/// Split the text of the Download maps box into a plan: one link or ID per line,
/// blank lines ignored, repeats dropped, and at most [`MAX_LINES`] lines used.
pub(super) fn parse_sources(raw: &str) -> Plan {
    let mut plan = Plan::default();
    let lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    for (n, line) in lines.enumerate() {
        if n >= MAX_LINES {
            plan.rejected
                .push((line.to_string(), "beyond the first 25 lines"));
            continue;
        }
        match parse_line(line) {
            Ok(Source::Direct { url, hint }) => {
                if !plan.direct.iter().any(|(known, _)| *known == url) {
                    plan.direct.push((url, hint));
                }
            }
            Ok(Source::Workshop(ids)) => {
                for id in ids {
                    if !plan.workshop.contains(&id) {
                        plan.workshop.push(id);
                    }
                }
            }
            Err(why) => plan.rejected.push((line.to_string(), why)),
        }
    }
    plan
}

/// Tests for reading the form.
#[cfg(test)]
mod tests {
    use super::*;

    /// One line, one source: Workshop links and bare IDs, or a direct link.
    #[test]
    fn a_single_line_is_one_source() {
        let workshop =
            parse_sources("https://steamcommunity.com/sharedfiles/filedetails/?id=3079158071");
        assert_eq!(workshop.workshop, vec!["3079158071"]);
        assert!(workshop.direct.is_empty() && workshop.rejected.is_empty());

        let direct = parse_sources("https://cdn.example.org/maps/dbd2.zip?x=1");
        assert_eq!(
            direct.direct,
            vec![(
                "https://cdn.example.org/maps/dbd2.zip?x=1".to_string(),
                "dbd2.zip".to_string()
            )]
        );
        assert_eq!(direct.workshop.len(), 0);

        // A look-alike host is a direct link, not Workshop.
        let lookalike = parse_sources("https://steamcommunity.com.evil.example/x?id=12345678");
        assert_eq!(lookalike.direct.len(), 1);
        assert_eq!(lookalike.workshop.len(), 0);
    }

    /// Several lines mix Workshop and direct sources; blanks and repeats vanish.
    #[test]
    fn several_lines_are_several_sources() {
        let plan = parse_sources(
            "https://steamcommunity.com/sharedfiles/filedetails/?id=3845250632\r\n\
             \r\n\
             12345678\n\
             https://x.org/a.zip\n\
             \x20  https://x.org/b.vpk  \n\
             12345678\n\
             https://x.org/a.zip\n\
             https://steamcommunity.com/workshop/filedetails/?id=3845250632\n",
        );
        // Workshop lines merge into one batch, in order, without repeats.
        assert_eq!(plan.workshop, vec!["3845250632", "12345678"]);
        let names: Vec<&str> = plan.direct.iter().map(|(_, hint)| hint.as_str()).collect();
        assert_eq!(names, ["a.zip", "b.vpk"]);
        assert_eq!(plan.rejected.len(), 0);
    }

    /// A bad line is reported by itself and does not spoil the good ones.
    #[test]
    fn a_bad_line_is_rejected_alone() {
        let plan = parse_sources("hello there\n12345678\nftp://x.org/a.zip");
        assert_eq!(plan.workshop, vec!["12345678"]);
        let bad: Vec<&str> = plan
            .rejected
            .iter()
            .map(|(line, _)| line.as_str())
            .collect();
        assert_eq!(bad, ["hello there", "ftp://x.org/a.zip"]);
        assert!(!plan.is_empty());
        assert!(parse_sources("  \n\r\n \t").is_empty());
        assert!(parse_sources("").is_empty());
    }

    /// Only the first lines count, so a giant paste cannot queue endless downloads.
    #[test]
    fn long_pastes_are_capped() {
        let lines: Vec<String> = (0..MAX_LINES + 5)
            .map(|n| format!("1000000{n:02}"))
            .collect();
        let plan = parse_sources(&lines.join("\n"));
        assert_eq!(plan.workshop.len(), MAX_LINES);
        assert_eq!(plan.rejected.len(), 5);
        assert!(
            plan.rejected
                .iter()
                .all(|(_, why)| why.contains("first 25"))
        );
    }
}
