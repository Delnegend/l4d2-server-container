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

use crate::config::Mode;
use crate::server::a2s;
use crate::setup::bootstrap::apply_mode;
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
    fn spawn(app_state: &AppState, mode: Mode) -> std::io::Result<Self> {
        let s = &app_state.settings;
        let cmd = s.srcds_command(mode);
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

/// How waiting for a process to exit ended.
#[derive(Debug, PartialEq, Eq)]
enum Waited {
    /// The process exited, with an exit description.
    Exited(String),
    /// It was still running when the time ran out.
    TimedOut,
    /// A shutdown was requested while waiting (only when asked to watch for it).
    Shutdown,
}

/// Wait until `pid` shows up on the reaper channel, or the timeout passes. With
/// `cut_short` the wait also ends as soon as a shutdown is requested.
async fn wait_exit(
    exits: &mut mpsc::UnboundedReceiver<Exit>,
    pid: i32,
    limit: Duration,
    shutdown: &mut watch::Receiver<bool>,
    cut_short: bool,
) -> Waited {
    let exited = timeout(limit, async {
        while let Some((p, how)) = exits.recv().await {
            if p == pid {
                return Some(how);
            }
        }
        None
    });
    let stop_requested = async {
        if cut_short {
            let _ = shutdown.wait_for(|stop| *stop).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        result = exited => result.ok().flatten().map_or(Waited::TimedOut, Waited::Exited),
        () = stop_requested => Waited::Shutdown,
    }
}

/// Stop the engine: `quit` on its console, then SIGTERM, then SIGKILL.
///
/// With `cut_short` (a restart, not the container stopping) a shutdown request
/// skips the remaining patience: the next, firmer step follows at once, so the
/// process is still killed but the daemon is not held up for 15 seconds.
async fn stop(
    engine: &mut Engine,
    exits: &mut mpsc::UnboundedReceiver<Exit>,
    shutdown: &mut watch::Receiver<bool>,
    cut_short: bool,
) {
    let wait = Duration::from_secs(5);
    if engine.console("quit") {
        match wait_exit(exits, engine.pid, wait, shutdown, cut_short).await {
            Waited::Exited(how) => {
                info!("Server stopped ({how}).");
                return;
            }
            Waited::Shutdown => info!("Stop requested while restarting; not waiting for quit."),
            Waited::TimedOut => {}
        }
    }
    info!("Server did not quit from the console; sending SIGTERM.");
    engine.signal(Signal::SIGTERM);
    match wait_exit(exits, engine.pid, wait, shutdown, cut_short).await {
        Waited::Exited(how) => {
            info!("Server stopped ({how}).");
            return;
        }
        Waited::Shutdown => info!("Stop requested; not waiting for SIGTERM."),
        Waited::TimedOut => info!("Server ignored SIGTERM; sending SIGKILL."),
    }
    engine.signal(Signal::SIGKILL);
    // SIGKILL cannot be ignored, so this always waits for the exit itself.
    let _ = wait_exit(exits, engine.pid, wait, shutdown, false).await;
}

/// Acknowledge every restart request already waiting in the queue. They asked
/// for what has just happened, so they must not restart the fresh engine
/// again. Returns how many there were.
fn drain_restarts(control: &mut mpsc::Receiver<Control>) -> usize {
    let mut drained: usize = 0;
    while let Ok(Control::Restart { done }) = control.try_recv() {
        let _ = done.send(());
        drained = drained.saturating_add(1);
    }
    drained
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
         - '-nomaster' in EXTRA_ARGS\n  \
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

/// Note a crash at `now`; true when there have been too many lately.
fn record_crash(crashes: &mut VecDeque<Instant>, now: Instant) -> bool {
    crashes.push_back(now);
    while crashes
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) > CRASH_WINDOW)
    {
        crashes.pop_front();
    }
    crashes.len() >= MAX_CRASHES
}

/// Counts how long the server has had nobody on it.
struct IdleTimer {
    /// How long it may stay empty.
    limit: Duration,
    /// When it was first seen empty, if it still is.
    empty_since: Option<Instant>,
}

impl IdleTimer {
    /// A timer that fires after `limit` of nobody being on.
    const fn new(limit: Duration) -> Self {
        Self {
            limit,
            empty_since: None,
        }
    }

    /// Note the human player count seen at `now`; true once the server has been
    /// empty for the whole limit. `None` (not answering queries, or not running
    /// yet) is not "empty": someone may be on, so the count starts over.
    fn observe(&mut self, now: Instant, humans: Option<u8>) -> bool {
        if humans != Some(0) {
            self.empty_since = None;
            return false;
        }
        let since = *self.empty_since.get_or_insert(now);
        now.saturating_duration_since(since) >= self.limit
    }
}

/// The player count the idle timer should see: only a running server that
/// answers queries has one.
fn humans_for_idle(app_state: &AppState) -> Option<u8> {
    if *app_state.phase.borrow() != Phase::Running {
        return None;
    }
    app_state.info.borrow().as_ref().map(|i| i.players)
}

/// How a sleeping server was brought back (or not).
#[derive(Debug, PartialEq, Eq)]
enum Woken {
    /// A restart was requested; its caller has been told the old engine is gone.
    Restart,
    /// The container is shutting down.
    Shutdown,
}

/// Wait with the engine stopped until a restart is requested or the container
/// shuts down. The engine is already gone, so a restart is acknowledged at once.
async fn wait_for_wake(
    control: &mut mpsc::Receiver<Control>,
    shutdown: &mut watch::Receiver<bool>,
) -> Woken {
    tokio::select! {
        Some(Control::Restart { done }) = control.recv() => {
            let _ = done.send(());
            drain_restarts(control);
            Woken::Restart
        }
        _ = shutdown.wait_for(|stop| *stop) => Woken::Shutdown,
        else => Woken::Shutdown,
    }
}

/// Wait until no update is replacing the server files. False when the
/// container was told to stop meanwhile.
async fn wait_for_files(app_state: &AppState, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _files = app_state.install_lock.lock() => true,
        _ = shutdown.wait_for(|stop| *stop) => false,
    }
}

/// Set the mods and `server.cfg` up again when `/mode` changed the player mode
/// since the last start. False when that failed.
fn apply_wanted_mode(app_state: &AppState, applied: &mut Mode) -> bool {
    let wanted = app_state.mode();
    if wanted == *applied {
        return true;
    }
    if let Err(why) = apply_mode(&app_state.settings, wanted) {
        error!("{why}");
        return false;
    }
    *applied = wanted;
    true
}

/// Answer the restart requests that were already waiting, and say so: the
/// restart that just happened covers them.
fn note_covered_restarts(control: &mut mpsc::Receiver<Control>) {
    let extra = drain_restarts(control);
    if extra > 0 {
        info!("{extra} more restart request(s) were already waiting; that restart covers them.");
    }
}

/// Record that an engine process started now.
fn mark_started(app_state: &AppState) {
    *app_state
        .started_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
}

/// Stop polling and clear what described the run that just ended.
async fn forget_the_run(app_state: &AppState, poller: tokio::task::JoinHandle<()>) {
    // Wait for the abort to land so a late write cannot clobber the phase.
    poller.abort();
    let _ = poller.await;
    app_state.info.send_replace(None);
    *app_state
        .started_at
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Wait for whatever ends this engine's run: it exits, a restart is requested,
/// the container shuts down, or the server has been empty for the idle limit.
async fn run_until_event(
    app_state: &AppState,
    pid: i32,
    exits: &mut mpsc::UnboundedReceiver<Exit>,
    control: &mut mpsc::Receiver<Control>,
    shutdown: &mut watch::Receiver<bool>,
) -> Outcome {
    let mut idle = app_state.settings.idle_stop.map(IdleTimer::new);
    let mut idle_tick = tokio::time::interval(POLL_EVERY);
    loop {
        tokio::select! {
            Some((exited, how)) = exits.recv() => {
                if exited == pid {
                    return Outcome::Exited(how);
                }
            }
            Some(Control::Restart { done }) = control.recv() => return Outcome::Restart(done),
            _ = shutdown.wait_for(|stop| *stop) => return Outcome::Shutdown,
            _ = idle_tick.tick(), if idle.is_some() => {
                let humans = humans_for_idle(app_state);
                if idle.as_mut().is_some_and(|t| t.observe(Instant::now(), humans)) {
                    return Outcome::Idle;
                }
            }
        }
    }
}

/// Stop the idle engine and wait, asleep, until a restart or a shutdown.
async fn sleep_until_woken(
    app_state: &AppState,
    engine: &mut Engine,
    exits: &mut mpsc::UnboundedReceiver<Exit>,
    shutdown: &mut watch::Receiver<bool>,
    control: &mut mpsc::Receiver<Control>,
) -> Woken {
    app_state.set_phase(Phase::Sleeping);
    info!(
        "Nobody has been on the server for {} minutes; stopping it. Run /restart in Discord to start it again.",
        app_state.settings.idle_stop.map_or(0, |d| d.as_secs() / 60)
    );
    stop(engine, exits, shutdown, true).await;
    let woken = wait_for_wake(control, shutdown).await;
    if woken == Woken::Restart {
        info!("Waking the server.");
    }
    woken
}

/// Event that ended the current engine run.
enum Outcome {
    /// The engine exited, with an exit description.
    Exited(String),
    /// A restart was requested, with its acknowledgement channel.
    Restart(tokio::sync::oneshot::Sender<()>),
    /// Container shutdown was requested.
    Shutdown,
    /// Nobody was on the server for the idle limit.
    Idle,
}

/// Print the server configuration on its first boot.
fn print_startup(app_state: &AppState) {
    let s = &app_state.settings;
    info!(
        "Starting SRCDS on port {}, map {}",
        s.port,
        crate::config::START_MAP
    );
    info!(
        "Players: {} ({} mode)",
        app_state.mode().max_players(),
        app_state.mode().label()
    );
    if let Some(limit) = s.idle_stop {
        info!(
            "Idle stop: the server stops after {} minutes without players; /restart wakes it.",
            limit.as_secs() / 60
        );
    }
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
            "<none>".to_string()
        } else {
            s.masked_extra_args()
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
    let mut applied = app_state.mode(); // what the mods and `server.cfg` are set up for
    loop {
        // A stop during the last engine's shutdown must not start another one.
        if *shutdown.borrow() || !wait_for_files(&app_state, &mut shutdown).await {
            app_state.set_phase(Phase::Stopping);
            info!("Stop requested; not starting the server.");
            return 0;
        }
        if !apply_wanted_mode(&app_state, &mut applied) {
            return 1;
        }
        app_state.set_phase(Phase::Starting);
        app_state.info.send_replace(None);
        let mut engine = match Engine::spawn(&app_state, applied) {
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
        mark_started(&app_state);
        let poller = tokio::spawn(poll_status(app_state.clone(), first_boot));
        first_boot = false;

        let outcome = run_until_event(
            &app_state,
            engine.pid,
            &mut exits,
            &mut control,
            &mut shutdown,
        )
        .await;
        forget_the_run(&app_state, poller).await;

        match outcome {
            Outcome::Shutdown => {
                app_state.set_phase(Phase::Stopping);
                info!("Stop requested; shutting the server down.");
                stop(&mut engine, &mut exits, &mut shutdown, false).await;
                return 0;
            }
            Outcome::Idle => {
                let woken = sleep_until_woken(
                    &app_state,
                    &mut engine,
                    &mut exits,
                    &mut shutdown,
                    &mut control,
                )
                .await;
                if woken == Woken::Shutdown {
                    app_state.set_phase(Phase::Stopping);
                    info!("Stop requested while the server was asleep.");
                    return 0;
                }
            }
            Outcome::Restart(done) => {
                app_state.set_phase(Phase::Restarting);
                info!("Restart requested.");
                stop(&mut engine, &mut exits, &mut shutdown, true).await;
                let _ = done.send(());
                note_covered_restarts(&mut control);
            }
            Outcome::Exited(how) => {
                info!("Server exited unexpectedly ({how}).");
                if record_crash(&mut crashes, Instant::now()) {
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
                    Some(Control::Restart { done }) = control.recv() => {
                        let _ = done.send(());
                        drain_restarts(&mut control);
                    }
                    _ = shutdown.wait_for(|stop| *stop) => return 0,
                }
            }
        }
    }
}

/// Tests for waiting on exits and for queued restarts.
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;

    /// The timer fires only after the whole limit of nobody being on, and any
    /// player, or an unknown count, starts it over.
    #[test]
    fn idle_timer_needs_a_continuous_empty_stretch() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut timer = IdleTimer::new(Duration::from_secs(100));
        assert!(!timer.observe(at(0), Some(0)));
        assert!(!timer.observe(at(99), Some(0)));
        assert!(timer.observe(at(100), Some(0)));
        // A player resets it.
        let mut timer = IdleTimer::new(Duration::from_secs(100));
        assert!(!timer.observe(at(0), Some(0)));
        assert!(!timer.observe(at(90), Some(2)));
        assert!(!timer.observe(at(100), Some(0)));
        assert!(!timer.observe(at(199), Some(0)));
        assert!(timer.observe(at(200), Some(0)));
        // An unknown count is not empty.
        let mut timer = IdleTimer::new(Duration::from_secs(100));
        assert!(!timer.observe(at(0), Some(0)));
        assert!(!timer.observe(at(60), None));
        assert!(!timer.observe(at(120), Some(0)));
        assert!(!timer.observe(at(219), Some(0)));
        assert!(timer.observe(at(220), Some(0)));
    }

    /// A restart wakes a sleeping server and is confirmed at once; a shutdown
    /// ends the wait.
    #[tokio::test]
    async fn a_sleeping_server_wakes_on_restart_or_shutdown() {
        let (tx, mut control) = mpsc::channel(4);
        let (_stop_tx, mut stop) = watch::channel(false);
        let (done, confirmed) = tokio::sync::oneshot::channel();
        let (extra, extra_confirmed) = tokio::sync::oneshot::channel();
        tx.send(Control::Restart { done }).await.unwrap();
        tx.send(Control::Restart { done: extra }).await.unwrap();
        assert_eq!(wait_for_wake(&mut control, &mut stop).await, Woken::Restart);
        assert!(confirmed.await.is_ok());
        assert!(
            extra_confirmed.await.is_ok(),
            "a queued request is covered too"
        );

        let (_tx, mut control) = mpsc::channel(4);
        let (stop_tx, mut stop) = watch::channel(false);
        stop_tx.send_replace(true);
        assert_eq!(
            wait_for_wake(&mut control, &mut stop).await,
            Woken::Shutdown
        );
    }

    /// An exit of another process is ignored; the right one is reported.
    #[tokio::test]
    async fn wait_reports_the_right_exit() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_stop_tx, mut stop) = watch::channel(false);
        tx.send((7, "exit code 0".to_string())).unwrap();
        tx.send((42, "exit code 3".to_string())).unwrap();
        let got = wait_exit(&mut rx, 42, Duration::from_secs(1), &mut stop, true).await;
        assert_eq!(got, Waited::Exited("exit code 3".into()));
        let got = wait_exit(&mut rx, 42, Duration::from_millis(20), &mut stop, true).await;
        assert_eq!(got, Waited::TimedOut);
    }

    /// A shutdown ends a cut-short wait at once, and is ignored otherwise.
    #[tokio::test]
    async fn shutdown_ends_a_cut_short_wait() {
        let (_tx, mut rx) = mpsc::unbounded_channel::<Exit>();
        let (stop_tx, mut stop) = watch::channel(false);
        stop_tx.send_replace(true);
        let started = Instant::now();
        let got = wait_exit(&mut rx, 1, Duration::from_secs(30), &mut stop, true).await;
        assert_eq!(got, Waited::Shutdown);
        assert!(started.elapsed() < Duration::from_secs(5));
        let got = wait_exit(&mut rx, 1, Duration::from_millis(20), &mut stop, false).await;
        assert_eq!(got, Waited::TimedOut);
    }

    /// Restart requests queued behind the one just served are all answered.
    #[tokio::test]
    async fn queued_restarts_are_acknowledged_together() {
        let (tx, mut rx) = mpsc::channel(4);
        let mut waiting = Vec::new();
        for _ in 0..2 {
            let (done, ack) = oneshot::channel();
            tx.send(Control::Restart { done }).await.unwrap();
            waiting.push(ack);
        }
        assert_eq!(drain_restarts(&mut rx), 2);
        for ack in waiting {
            assert_eq!(ack.await, Ok(()));
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(drain_restarts(&mut rx), 0);
    }
}
