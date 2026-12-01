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

use crate::a2s;
use crate::info;
use crate::state::{AppState, Control, Phase};

const TAG: &str = "Supervisor";
/// Give up (and let the container restart policy take over) after this many
/// crashes inside `CRASH_WINDOW`.
const MAX_CRASHES: usize = 5;
const CRASH_WINDOW: Duration = Duration::from_secs(600);
const CRASH_BACKOFF: Duration = Duration::from_secs(10);
/// How often the status poller asks the server for its map and players.
const POLL_EVERY: Duration = Duration::from_secs(15);
/// Visibility self-check: attempts, and the wait before each one.
const CHECK_ATTEMPTS: u32 = 12;
const CHECK_DELAY: Duration = Duration::from_secs(10);

type Exit = (i32, String);

/// Reap every child that exits and report (pid, description) on a channel.
fn start_reaper() -> mpsc::UnboundedReceiver<Exit> {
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
        })
        .expect("spawn reaper thread");
    rx
}

struct Engine {
    pid: i32,
    stdin: Option<ChildStdin>,
}

impl Engine {
    fn spawn(app_state: &AppState) -> std::io::Result<Engine> {
        let s = &app_state.settings;
        let cmd = s.srcds_command();
        let mut child = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&s.data_dir)
            // Piped so the daemon can type console commands (`quit`).
            .stdin(Stdio::piped())
            // Its own process group, so signals reach the whole engine tree.
            .process_group(0)
            // The engine and its plugins have no use for these secrets.
            .env_remove("DISCORD_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .spawn()?;
        let pid = child.id() as i32;
        // The reaper thread collects the exit status, not this handle.
        let stdin = child.stdin.take();
        drop(child);
        Ok(Engine { pid, stdin })
    }

    fn console(&mut self, line: &str) -> bool {
        match self.stdin.as_mut() {
            Some(stdin) => stdin
                .write_all(format!("{line}\n").as_bytes())
                .and_then(|_| stdin.flush())
                .is_ok(),
            None => false,
        }
    }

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
        info!(TAG, "Server stopped ({how}).");
        return;
    }
    info!(
        TAG,
        "Server did not quit from the console; sending SIGTERM."
    );
    engine.signal(Signal::SIGTERM);
    if let Some(how) = wait_exit(exits, engine.pid, Duration::from_secs(5)).await {
        info!(TAG, "Server stopped ({how}).");
        return;
    }
    info!(TAG, "Server ignored SIGTERM; sending SIGKILL.");
    engine.signal(Signal::SIGKILL);
    let _ = wait_exit(exits, engine.pid, Duration::from_secs(5)).await;
}

fn print_self_check_failure(port: u16) {
    let secs = CHECK_ATTEMPTS as u64 * CHECK_DELAY.as_secs();
    eprintln!(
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
            *app_state.query_addr.lock().unwrap() = Some(addr);
            app_state.info.send_replace(Some(info));
            found = true;
            break;
        }
    }
    app_state.set_phase(Phase::Running);
    if report_self_check {
        if found {
            info!(
                TAG,
                "Self-check OK: server answers A2S queries on UDP {port} (discoverable)."
            );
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
                *app_state.query_addr.lock().unwrap() = Some(addr);
                app_state.info.send_replace(Some(info));
            }
            None => {
                app_state.info.send_replace(None);
            }
        }
    }
}

/// Supervise the engine until the container is told to stop. Returns the
/// daemon's exit code.
pub async fn run(
    app_state: Arc<AppState>,
    mut control: mpsc::Receiver<Control>,
    mut shutdown: watch::Receiver<bool>,
) -> i32 {
    let mut exits = start_reaper();
    let mut crashes: VecDeque<Instant> = VecDeque::new();
    let mut first_boot = true;

    loop {
        app_state.set_phase(Phase::Starting);
        app_state.info.send_replace(None);
        let mut engine = match Engine::spawn(&app_state) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("[{TAG}] Could not start srcds_run: {e}");
                return 1;
            }
        };
        if first_boot {
            let s = &app_state.settings;
            println!("==================================================");
            println!(" Starting SRCDS on Port {}, Map {} ", s.port, s.default_map);
            println!("==================================================");
            info!(TAG, "Mode: {}", s.mode.as_str());
            info!(
                TAG,
                "Players: {} (SERVER_MODE={})",
                s.max_players,
                s.mode.as_str()
            );
            info!(
                TAG,
                "No-Steam-logon bypass: {}",
                if s.block_no_steam_logon { "on" } else { "off" }
            );
            info!(
                TAG,
                "Steam group: {} (exclusive: {})",
                if s.steam_group_id.is_empty() {
                    "<none>"
                } else {
                    &s.steam_group_id
                },
                s.steam_group_exclusive
            );
            info!(
                TAG,
                "Password protected: {}",
                if s.server_password.is_empty() {
                    "no"
                } else {
                    "yes"
                }
            );
            info!(
                TAG,
                "Extra arguments: {}",
                if s.extra_args.is_empty() {
                    "<none>"
                } else {
                    &s.extra_args
                }
            );
        }
        info!(TAG, "Server started (pid {}).", engine.pid);
        *app_state.started_at.lock().unwrap() = Some(Instant::now());
        let poller = tokio::spawn(poll_status(app_state.clone(), first_boot));
        first_boot = false;

        enum Outcome {
            Exited(String),
            Restart(tokio::sync::oneshot::Sender<()>),
            Shutdown,
        }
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
        *app_state.started_at.lock().unwrap() = None;

        match outcome {
            Outcome::Shutdown => {
                app_state.set_phase(Phase::Stopping);
                info!(TAG, "Stop requested; shutting the server down.");
                stop(&mut engine, &mut exits).await;
                return 0;
            }
            Outcome::Restart(done) => {
                app_state.set_phase(Phase::Restarting);
                info!(TAG, "Restart requested.");
                stop(&mut engine, &mut exits).await;
                let _ = done.send(());
            }
            Outcome::Exited(how) => {
                info!(TAG, "Server exited unexpectedly ({how}).");
                let now = Instant::now();
                crashes.push_back(now);
                while crashes
                    .front()
                    .is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW)
                {
                    crashes.pop_front();
                }
                if crashes.len() >= MAX_CRASHES {
                    eprintln!(
                        "[{TAG}] The server exited {MAX_CRASHES} times within {} minutes; giving up.",
                        CRASH_WINDOW.as_secs() / 60
                    );
                    return 1;
                }
                app_state.set_phase(Phase::Crashed(how));
                info!(TAG, "Starting it again in {}s.", CRASH_BACKOFF.as_secs());
                tokio::select! {
                    _ = sleep(CRASH_BACKOFF) => {}
                    Some(Control::Restart { done }) = control.recv() => { let _ = done.send(()); }
                    _ = shutdown.wait_for(|stop| *stop) => return 0,
                }
            }
        }
    }
}
