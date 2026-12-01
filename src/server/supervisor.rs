//! Runs the engine as a child process and keeps it running.
//!
//! The daemon is PID 1 in the container, so it also reaps every orphaned
//! process (a blocking `waitpid(-1)` thread) and turns the container's stop
//! signal into a clean engine shutdown.

use std::collections::VecDeque;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::Pid;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use tracing::{error, info};

use crate::server::a2s;
use crate::state::{AppState, Control, Phase};

/// Give up (and let the container restart policy take over) after this many
/// crashes inside `CRASH_WINDOW`.
const MAX_CRASHES: usize = 5;
/// Time window in which repeated crashes count toward the limit.
const CRASH_WINDOW: Duration = Duration::from_secs(600);
/// Delay before restarting after a crash.
const CRASH_BACKOFF: Duration = Duration::from_secs(10);
/// How often the status poller asks the server for its map and players.
const POLL_EVERY: Duration = Duration::from_secs(15);
/// Visibility self-check: attempts, and the wait before each one.
const CHECK_ATTEMPTS: u32 = 12;
/// Delay between visibility self-check attempts.
const CHECK_DELAY: Duration = Duration::from_secs(10);

/// A reaped process identifier and its exit description.
type Exit = (i32, String);

/// Reap every child that exits and report (pid, description) on a channel.
fn start_reaper() -> std::io::Result<mpsc::UnboundedReceiver<Exit>> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("reaper".into())
        .spawn(move || {
            loop {
                match waitpid(None::<Pid>, None) {
                    Ok(WaitStatus::Exited(pid, code)) => {
                        let _ = tx.send((pid.as_raw(), format!("exit code {code}")));
                    }
                    Ok(WaitStatus::Signaled(pid, sig, _)) => {
                        let _ = tx.send((pid.as_raw(), format!("killed by {sig}")));
                    }
                    Ok(_) | Err(Errno::EINTR) => {}
                    // No children right now (or a transient error): wait a bit.
                    Err(_) => std::thread::sleep(Duration::from_millis(500)),
                }
            }
        })?;
    Ok(rx)
}

/// Handle to the running engine process and its console.
struct Engine {
    /// Process group leader identifier.
    pid: i32,
    /// Writable engine console, when available.
    stdin: Option<ChildStdin>,
}

impl Engine {
    /// Start an engine in its own process group.
    fn spawn(app_state: &AppState) -> std::io::Result<Self> {
        let s = &app_state.settings;
        let cmd = s.srcds_command();
        let (program, args) = cmd.split_first().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty engine command")
        })?;
        let mut child = Command::new(program)
            .args(args)
            .current_dir(&s.data_dir)
            // Piped so the daemon can type console commands (`quit`).
            .stdin(Stdio::piped())
            // Its own process group, so signals reach the whole engine tree.
            .process_group(0)
            // The engine and its plugins have no use for these secrets.
            .env_remove("DISCORD_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .spawn()?;
        let pid = i32::try_from(child.id())
            .map_err(|err| std::io::Error::other(format!("invalid child PID: {err}")))?;
        let stdin = child.stdin.take();
        drop(child);
        Ok(Self { pid, stdin })
    }

    /// Send a line to the engine console.
    fn console(&mut self, line: &str) -> bool {
        self.stdin.as_mut().is_some_and(|stdin| {
            stdin
                .write_all(format!("{line}\n").as_bytes())
                .and_then(|()| stdin.flush())
                .is_ok()
        })
    }

    /// Send a signal to the engine's process group.
    fn signal(&self, sig: Signal) {
        let _ = killpg(Pid::from_raw(self.pid), sig);
    }
}

/// Wait until `pid` shows up on the reaper channel, or the timeout passes.
async fn wait_exit(
    exits: &mut mpsc::UnboundedReceiver<Exit>,
    pid: i32,
    limit: Duration,
) -> Option<String> {
    timeout(limit, async {
        while let Some((p, how)) = exits.recv().await {
            if p == pid {
                return Some(how);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// Stop the engine: `quit` on its console, then SIGTERM, then SIGKILL.
async fn stop(engine: &mut Engine, exits: &mut mpsc::UnboundedReceiver<Exit>) {
    if engine.console("quit")
        && let Some(how) = wait_exit(exits, engine.pid, Duration::from_secs(5)).await
    {
        info!("Server stopped ({how}).");
        return;
    }
    info!("Server did not quit from the console; sending SIGTERM.");
    engine.signal(Signal::SIGTERM);
    if let Some(how) = wait_exit(exits, engine.pid, Duration::from_secs(5)).await {
        info!("Server stopped ({how}).");
        return;
    }
    info!("Server ignored SIGTERM; sending SIGKILL.");
    engine.signal(Signal::SIGKILL);
    let _ = wait_exit(exits, engine.pid, Duration::from_secs(5)).await;
}

/// Report that the server did not answer the visibility self-check.
fn print_self_check_failure(port: u16) {
    let secs = u64::from(CHECK_ATTEMPTS).saturating_mul(CHECK_DELAY.as_secs());
    error!(
        "\n==================================================\n \
         SELF-CHECK FAILED - server is NOT discoverable\n\
         ==================================================\n\
         The server process is running, but it answered no A2S query on\n\
         UDP {port} after {secs}s of retrying.\n\n\
         It will NOT appear in the server browser, and it will NOT appear in\n\
         the Steam group server list. Direct 'connect <ip>:{port}' still\n\
         works, so this failure is otherwise silent.\n\n\
         Common causes:\n  \
         - '-insecure' or '-nomaster' in EXTRA_ARGS\n  \
         - sv_lan set to 1\n  \
         - inbound UDP {port} blocked by a firewall or missing port forward\n\
         ==================================================\n"
    );
}

/// Find the query address (logging the self-check result on the first boot),
/// then keep `shared.info` fresh until aborted.
async fn poll_status(app_state: Arc<AppState>, report_self_check: bool) {
    let port = app_state.settings.port;
    let mut found = false;
    for _ in 0..CHECK_ATTEMPTS {
        sleep(CHECK_DELAY).await;
        if let Some((addr, info)) = a2s::locate(port).await {
            *app_state
                .query_addr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(addr);
            app_state.info.send_replace(Some(info));
            found = true;
            break;
        }
    }
    app_state.set_phase(Phase::Running);
    if report_self_check {
        if found {
            info!("Self-check OK: server answers A2S queries on UDP {port} (discoverable).");
        } else {
            print_self_check_failure(port);
        }
    }

    loop {
        sleep(POLL_EVERY).await;
        let known = app_state.query_addr();
        let result = match known {
            Some(addr) => a2s::query_info(addr).await.ok().map(|i| (addr, i)),
            None => None,
        };
        let result = match result {
            Some(r) => Some(r),
            None => a2s::locate(port).await,
        };
        match result {
            Some((addr, info)) => {
                *app_state
                    .query_addr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(addr);
                app_state.info.send_replace(Some(info));
            }
            None => {
                app_state.info.send_replace(None);
            }
        }
    }
}

/// Event that ended the current engine run.
enum Outcome {
    /// The engine exited, with an exit description.
    Exited(String),
    /// A restart was requested, with its acknowledgement channel.
    Restart(tokio::sync::oneshot::Sender<()>),
    /// Container shutdown was requested.
    Shutdown,
}

/// Print the server configuration on its first boot.
fn print_startup(app_state: &AppState) {
    let s = &app_state.settings;
    info!("Starting SRCDS on port {}, map {}", s.port, s.default_map);
    info!("Mode: {}", s.mode.as_str());
    info!(
        "Players: {} (SERVER_MODE={})",
        s.max_players,
        s.mode.as_str()
    );
    info!(
        "No-Steam-logon bypass: {}",
        if s.block_no_steam_logon { "on" } else { "off" }
    );
    info!(
        "Steam group: {} (exclusive: {})",
        if s.steam_group_id.is_empty() {
            "<none>"
        } else {
            &s.steam_group_id
        },
        s.steam_group_exclusive
    );
    info!(
        "Password protected: {}",
        if s.server_password.is_empty() {
            "no"
        } else {
            "yes"
        }
    );
    info!(
        "Extra arguments: {}",
        if s.extra_args.is_empty() {
            "<none>"
        } else {
            &s.extra_args
        }
    );
}

/// Supervise the engine until the container is told to stop. Returns the
/// daemon's exit code.
pub async fn run(
    app_state: Arc<AppState>,
    mut control: mpsc::Receiver<Control>,
    mut shutdown: watch::Receiver<bool>,
) -> i32 {
    let mut exits = match start_reaper() {
        Ok(exits) => exits,
        Err(err) => {
            error!("Could not start reaper thread: {err}");
            return 1;
        }
    };
    let mut crashes: VecDeque<Instant> = VecDeque::new();
    let mut first_boot = true;

    loop {
        app_state.set_phase(Phase::Starting);
        app_state.info.send_replace(None);
        let mut engine = match Engine::spawn(&app_state) {
            Ok(e) => e,
            Err(e) => {
                error!("Could not start srcds_run: {e}");
                return 1;
            }
        };
        if first_boot {
            print_startup(&app_state);
        }
        info!("Server started (pid {}).", engine.pid);
        *app_state
            .started_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        let poller = tokio::spawn(poll_status(app_state.clone(), first_boot));
        first_boot = false;

        let outcome = loop {
            tokio::select! {
                Some((pid, how)) = exits.recv() => {
                    if pid == engine.pid {
                        break Outcome::Exited(how);
                    }
                }
                Some(Control::Restart { done }) = control.recv() => break Outcome::Restart(done),
                _ = shutdown.wait_for(|stop| *stop) => break Outcome::Shutdown,
            }
        };
        // Wait for the abort to land so a late write cannot clobber the phase.
        poller.abort();
        let _ = poller.await;
        app_state.info.send_replace(None);
        *app_state
            .started_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;

        match outcome {
            Outcome::Shutdown => {
                app_state.set_phase(Phase::Stopping);
                info!("Stop requested; shutting the server down.");
                stop(&mut engine, &mut exits).await;
                return 0;
            }
            Outcome::Restart(done) => {
                app_state.set_phase(Phase::Restarting);
                info!("Restart requested.");
                stop(&mut engine, &mut exits).await;
                let _ = done.send(());
            }
            Outcome::Exited(how) => {
                info!("Server exited unexpectedly ({how}).");
                let now = Instant::now();
                crashes.push_back(now);
                while crashes
                    .front()
                    .is_some_and(|t| now.saturating_duration_since(*t) > CRASH_WINDOW)
                {
                    crashes.pop_front();
                }
                if crashes.len() >= MAX_CRASHES {
                    error!(
                        "The server exited {MAX_CRASHES} times within {} minutes; giving up.",
                        CRASH_WINDOW.as_secs() / 60
                    );
                    return 1;
                }
                app_state.set_phase(Phase::Crashed(how));
                info!("Starting it again in {}s.", CRASH_BACKOFF.as_secs());
                tokio::select! {
                    () = sleep(CRASH_BACKOFF) => {}
                    Some(Control::Restart { done }) = control.recv() => { let _ = done.send(()); }
                    _ = shutdown.wait_for(|stop| *stop) => return 0,
                }
            }
        }
    }
}
