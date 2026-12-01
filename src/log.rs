//! Logging setup. Everything goes to the container log through `tracing`, so
//! the daemon's lines (`INFO l4d2d::supervisor: ...`) are easy to tell apart
//! from the engine's own output.

use tracing_subscriber::EnvFilter;

/// What gets logged when `RUST_LOG` is unset or empty: this program at `info`,
/// every library at `warn`.
const DEFAULT_FILTER: &str = "warn,l4d2d=info";

/// Build the level filter from the value of `RUST_LOG`. An unset, empty or
/// unparsable value falls back to [`DEFAULT_FILTER`] instead of silencing the
/// logs (an empty filter would otherwise mean "errors only").
fn filter(spec: Option<&str>) -> EnvFilter {
    spec.map(str::trim)
        .filter(|spec| !spec.is_empty())
        .and_then(|spec| EnvFilter::try_new(spec).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT_FILTER))
}

/// Start logging to stdout. Call once, before anything logs. The container
/// runtime adds timestamps (`podman logs -t`), so lines carry none, matching
/// the engine's own output.
pub fn init() {
    let spec = std::env::var("RUST_LOG").ok();
    tracing_subscriber::fmt()
        .with_env_filter(filter(spec.as_deref()))
        .with_ansi(false)
        .without_time()
        .init();
}

/// Format a configuration error as a banner that stands out in the log.
pub fn fail<S: AsRef<str>>(lines: &[S]) -> String {
    let rule = "==================================================";
    let mut out = format!("\n{rule}\n CONFIGURATION ERROR - refusing to start\n{rule}\n");
    for line in lines {
        out.push_str(line.as_ref());
        out.push('\n');
    }
    out.push_str(rule);
    out.push('\n');
    out
}

/// Tests for the log filter.
#[cfg(test)]
mod tests {
    use super::*;

    /// A missing, blank or invalid `RUST_LOG` keeps the defaults; a valid one wins.
    #[test]
    fn filter_falls_back_to_the_defaults() {
        let default = EnvFilter::new(DEFAULT_FILTER).to_string();
        assert_eq!(filter(None).to_string(), default);
        assert_eq!(filter(Some("")).to_string(), default);
        assert_eq!(filter(Some("  \n")).to_string(), default);
        assert_eq!(filter(Some("l4d2d=[bad")).to_string(), default);
        assert_ne!(filter(Some("debug")).to_string(), default);
        assert!(filter(Some("l4d2d=trace")).to_string().contains("trace"));
    }
}
