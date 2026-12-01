//! Console output. Everything goes to the container log, so lines carry a
//! `[Tag]` prefix to tell the daemon apart from the engine's own output.

/// Print one tagged line to stdout, e.g. `info!("Bootstrap", "...")`.
#[macro_export]
macro_rules! info {
    ($tag:expr, $($arg:tt)*) => {
        println!("[{}] {}", $tag, format_args!($($arg)*))
    };
}

/// Print a configuration error banner to stderr and exit with status 1.
pub fn fail<S: AsRef<str>>(lines: &[S]) -> ! {
    let rule = "==================================================";
    let mut out = format!("\n{rule}\n CONFIGURATION ERROR - refusing to start\n{rule}\n");
    for line in lines {
        out.push_str(line.as_ref());
        out.push('\n');
    }
    out.push_str(rule);
    out.push('\n');
    eprintln!("{out}");
    std::process::exit(1);
}
