//! State shared between the supervisor, the status poller and the Discord bot.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

use crate::config::{Mode, Settings};
use crate::maps::names::Catalog;
use crate::server::a2s;

/// Workshop titles already fetched from Steam, so each is asked for only once.
#[derive(Debug, Default)]
pub struct SteamTitles {
    /// Workshop ID to title.
    pub known: HashMap<String, String>,
    /// IDs already asked about, whether or not Steam knew them.
    pub asked: HashSet<String>,
}

impl SteamTitles {
    /// Note Steam's answer for one item. Any answer counts as asked, even
    /// "unknown item" (a result other than 1), which is not worth asking
    /// again. Only a successful answer gives a title.
    pub fn record(&mut self, id: String, result: i64, title: String) {
        self.asked.insert(id.clone());
        if result == 1 {
            self.known.insert(id, title);
        }
    }
}

/// Current lifecycle phase of the game server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Downloading or unpacking server files; the text is a progress note.
    Installing(String),
    /// The engine process exists but has not answered a query yet.
    Starting,
    /// The engine process is up (whether it answers queries is in `info`).
    Running,
    /// A restart was requested and the old process is being stopped.
    Restarting,
    /// The engine exited on its own and is about to be started again.
    Crashed(String),
    /// Nobody was on the server for a while, so the game was stopped. A
    /// `/restart` starts it again.
    Sleeping,
    /// The container is shutting down.
    Stopping,
}

impl Phase {
    /// Format the phase for display.
    pub fn label(&self) -> String {
        match self {
            Self::Installing(note) => format!("Installing ({note})"),
            Self::Starting => "Starting".into(),
            Self::Running => "Running".into(),
            Self::Restarting => "Restarting".into(),
            Self::Crashed(why) => format!("Crashed ({why}), restarting"),
            Self::Sleeping => "Sleeping (no players)".into(),
            Self::Stopping => "Shutting down".into(),
        }
    }

    /// Whether the supervisor is up and will act on a restart request.
    pub const fn accepts_restart(&self) -> bool {
        matches!(
            self,
            Self::Starting | Self::Running | Self::Crashed(_) | Self::Sleeping
        )
    }
}

/// Requests sent to the engine supervisor.
pub enum Control {
    /// Restart the engine and acknowledge when the old process has stopped.
    Restart {
        /// Receives the restart acknowledgement.
        done: oneshot::Sender<()>,
    },
}

/// The channel for requests to the supervisor: everyone may send through the
/// sender kept in [`AppState`], and only the supervisor reads the receiver.
pub fn control_channel() -> (mpsc::Sender<Control>, mpsc::Receiver<Control>) {
    mpsc::channel(4)
}

/// Proof that this task is the one restarting the server from Discord.
/// Dropping it lets the next request through.
#[derive(Debug)]
pub struct RestartGuard<'a>(&'a AtomicBool);

impl Drop for RestartGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Which game build is installed, and whether a newer one is waiting.
#[derive(Clone, Debug, Default)]
pub struct GameVersion {
    /// The installed release tag, such as `vanilla-2.2.4.3-26770943`; empty
    /// when it cannot be told.
    pub installed: String,
    /// The newer release tag found by the scheduled check and not installed yet.
    pub update: Option<String>,
}

/// Configuration and live state shared by daemon tasks.
pub struct AppState {
    /// Validated daemon settings.
    pub settings: Settings,
    /// Current engine lifecycle phase.
    pub phase: watch::Sender<Phase>,
    /// Latest `A2S_INFO` answer; `None` while the server is down or silent.
    pub info: watch::Sender<Option<a2s::Info>>,
    /// The address the engine answered queries on, once found.
    pub query_addr: Mutex<Option<SocketAddr>>,
    /// Time the current engine process started, if any.
    pub started_at: Mutex<Option<Instant>>,
    /// Channel for requests to the supervisor.
    pub control: mpsc::Sender<Control>,
    /// Every campaign with readable names (empty until the server files are
    /// in place) and the ticket of the scan it came from. Replaced as a
    /// whole, never edited.
    catalog: RwLock<(u64, Arc<Catalog>)>,
    /// Source of scan tickets, see [`Self::next_scan_ticket`].
    scan_tickets: AtomicU64,
    /// Set while a restart requested from Discord is under way.
    restart_busy: AtomicBool,
    /// Titles of addon files named after Workshop IDs.
    pub steam_titles: Mutex<SteamTitles>,
    /// The player mode the next engine start uses. `/mode` changes it.
    mode: Mutex<Mode>,
    /// The installed game build, and a newer one if the scheduled check found it.
    game_version: Mutex<GameVersion>,
    /// Held while the server files are being replaced by an update. The
    /// supervisor will not start the engine until it is free.
    pub install_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    /// Initialize shared state. `control` is the sending end of the channel
    /// whose receiving end the supervisor owns (see [`control_channel`]).
    pub fn new(settings: Settings, control: mpsc::Sender<Control>) -> Self {
        let mode = Mode::load(&settings.data_dir);
        Self {
            settings,
            phase: watch::Sender::new(Phase::Installing("checking for updates".into())),
            info: watch::Sender::new(None),
            query_addr: Mutex::new(None),
            started_at: Mutex::new(None),
            control,
            catalog: RwLock::new((0, Arc::new(Catalog::default()))),
            scan_tickets: AtomicU64::new(0),
            restart_busy: AtomicBool::new(false),
            steam_titles: Mutex::new(SteamTitles::default()),
            mode: Mutex::new(mode),
            game_version: Mutex::new(GameVersion::default()),
            install_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// The player mode the next engine start uses.
    pub fn mode(&self) -> Mode {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Choose the player mode for the next engine start.
    pub fn set_mode(&self, mode: Mode) {
        *self
            .mode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
    }

    /// The installed game build and any newer one that was found.
    pub fn game_version(&self) -> GameVersion {
        self.game_version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Record the installed game build (and that it is the newest known).
    pub fn set_installed_version(&self, tag: String) {
        *self
            .game_version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = GameVersion {
            installed: tag,
            update: None,
        };
    }

    /// Record the newer game build the scheduled check found, or that there is none.
    pub fn set_update_available(&self, tag: Option<String>) {
        self.game_version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .update = tag;
    }

    /// Publish a new lifecycle phase.
    pub fn set_phase(&self, phase: Phase) {
        self.phase.send_replace(phase);
    }

    /// The current map catalog.
    pub fn catalog(&self) -> Arc<Catalog> {
        self.catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
            .clone()
    }

    /// Replace the map catalog, whatever scan the current one came from.
    pub fn set_catalog(&self, catalog: Catalog) {
        self.catalog
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1 = Arc::new(catalog);
    }

    /// Take a ticket for a new scan of the addons folder. Take it before the
    /// scan starts: a later ticket means a scan that started later.
    pub fn next_scan_ticket(&self) -> u64 {
        self.scan_tickets
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1)
    }

    /// Replace the map catalog with the result of the scan that took `ticket`,
    /// unless a scan that started later has already published its result.
    /// Returns whether the catalog was replaced.
    pub fn set_catalog_if_latest(&self, ticket: u64, catalog: Catalog) -> bool {
        let mut current = self
            .catalog
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if ticket <= current.0 {
            return false;
        }
        *current = (ticket, Arc::new(catalog));
        true
    }

    /// Players connected right now. `None` when the server is running but its
    /// last query got no answer, so the count is unknown (not zero). While the
    /// server is in any other phase there is nobody to ask, so that is zero.
    pub fn players_online(&self) -> Option<u8> {
        if let Some(info) = self.info.borrow().as_ref() {
            return Some(info.players);
        }
        if *self.phase.borrow() == Phase::Running {
            None
        } else {
            Some(0)
        }
    }

    /// Claim the right to restart the server from Discord. `None` when
    /// another restart from Discord is already under way; the claim is given
    /// back when the guard is dropped.
    pub fn try_begin_restart(&self) -> Option<RestartGuard<'_>> {
        self.restart_busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| RestartGuard(&self.restart_busy))
    }

    /// Ask the supervisor to stop the engine and wait for the old process to
    /// stop; the supervisor then starts it again. `false` means it did not stop
    /// within 60 seconds, or the supervisor dropped the request without
    /// confirming the stop.
    ///
    /// # Errors
    /// Returns an error if the supervisor's control channel is closed.
    pub async fn request_restart(&self) -> Result<bool> {
        let (done, stopped) = oneshot::channel();
        self.control.send(Control::Restart { done }).await?;
        Ok(confirmed(&timeout(Duration::from_secs(60), stopped).await))
    }

    /// Return the most recently discovered query address.
    pub fn query_addr(&self) -> Option<SocketAddr> {
        *self
            .query_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Whether the supervisor confirmed the stop: a dropped sender or a timeout is not.
const fn confirmed(
    waited: &Result<Result<(), oneshot::error::RecvError>, tokio::time::error::Elapsed>,
) -> bool {
    matches!(waited, Ok(Ok(())))
}

/// Tests for the shared state.
#[cfg(test)]
mod tests {
    use super::*;

    /// A state with made-up settings; nothing here touches the disk.
    fn state() -> AppState {
        let settings = Settings::from_lookup(&|name| match name {
            "DATA_DIR" | "OVERLAY_DIR" => Some("/nonexistent".to_string()),
            _ => None,
        })
        .expect("test settings");
        let (control, _requests) = control_channel();
        AppState::new(settings, control)
    }

    /// A query answer with the given number of human players.
    fn answer(players: u8) -> a2s::Info {
        a2s::Info {
            name: "x".into(),
            map: "c1m1_hotel".into(),
            players,
            max_players: 8,
            bots: 0,
        }
    }

    /// The mode starts as four players and can be changed for the next start.
    #[test]
    fn the_player_mode_can_be_chosen() {
        let app = state();
        assert_eq!(app.mode(), Mode::FourPlayers);
        app.set_mode(Mode::EightPlayers);
        assert_eq!(app.mode(), Mode::EightPlayers);
    }

    /// A sleeping server takes a restart request (that is how it wakes) and
    /// says what it is doing.
    #[test]
    fn a_sleeping_server_accepts_a_restart() {
        assert!(Phase::Sleeping.accepts_restart());
        assert!(Phase::Sleeping.label().starts_with("Sleeping"));
        let app = state();
        app.set_phase(Phase::Sleeping);
        assert_eq!(
            app.players_online(),
            Some(0),
            "nobody is on a stopped server"
        );
    }

    /// A running server whose query got no answer has an unknown player count.
    #[test]
    fn unknown_players_are_not_zero() {
        let app = state();
        assert_eq!(app.players_online(), Some(0), "installing: nobody");
        app.set_phase(Phase::Running);
        assert_eq!(app.players_online(), None, "running, no answer");
        app.info.send_replace(Some(answer(3)));
        assert_eq!(app.players_online(), Some(3));
        app.info.send_replace(Some(answer(0)));
        assert_eq!(app.players_online(), Some(0));
        app.info.send_replace(None);
        app.set_phase(Phase::Restarting);
        assert_eq!(app.players_online(), Some(0), "restarting: nobody");
    }

    /// An older scan finishing last does not overwrite a newer one.
    #[test]
    fn a_stale_scan_does_not_replace_a_newer_catalog() {
        let app = state();
        let older = app.next_scan_ticket();
        let newer = app.next_scan_ticket();
        assert!(older < newer);
        let marked = |n: usize| {
            Catalog::default().with_custom(
                (0..n)
                    .map(|k| crate::maps::names::CampaignInfo {
                        title: format!("c{k}"),
                        chapters: Vec::new(),
                        custom: true,
                        newest_file: None,
                    })
                    .collect(),
            )
        };
        assert!(app.set_catalog_if_latest(newer, marked(2)));
        assert!(!app.set_catalog_if_latest(older, marked(1)));
        assert_eq!(app.catalog().campaigns().len(), 2);
        let newest = app.next_scan_ticket();
        assert!(app.set_catalog_if_latest(newest, marked(3)));
        assert_eq!(app.catalog().campaigns().len(), 3);
    }

    /// Ids are only marked as asked once Steam has answered for them.
    #[test]
    fn steam_answers_are_recorded_per_item() {
        let mut titles = SteamTitles::default();
        titles.record("111".into(), 1, "Found".into());
        titles.record("222".into(), 9, String::new());
        assert_eq!(titles.known.get("111").map(String::as_str), Some("Found"));
        assert!(!titles.known.contains_key("222"));
        assert!(titles.asked.contains("111") && titles.asked.contains("222"));
        assert!(!titles.asked.contains("333"), "never answered");
    }

    /// Only a real confirmation counts as stopped.
    #[tokio::test]
    async fn a_dropped_confirmation_is_not_a_stop() {
        let (done, stopped) = oneshot::channel();
        done.send(()).unwrap();
        assert!(confirmed(&timeout(Duration::from_secs(1), stopped).await));

        let (done, stopped) = oneshot::channel::<()>();
        drop(done);
        assert!(!confirmed(&timeout(Duration::from_secs(1), stopped).await));

        let (_done, stopped) = oneshot::channel::<()>();
        assert!(!confirmed(
            &timeout(Duration::from_millis(10), stopped).await
        ));
    }

    /// The installed build is remembered, and a newer one is noted next to it
    /// until the installed build is set again.
    #[test]
    fn the_game_version_tracks_an_update() {
        let app = state();
        assert_eq!(app.game_version().installed, "");
        app.set_installed_version("vanilla-1".into());
        app.set_update_available(Some("vanilla-2".into()));
        let v = app.game_version();
        assert_eq!(
            (v.installed.as_str(), v.update.as_deref()),
            ("vanilla-1", Some("vanilla-2"))
        );
        app.set_installed_version("vanilla-2".into());
        assert_eq!(app.game_version().update, None);
    }

    /// Only one restart at a time, and the claim comes back when it is dropped.
    #[test]
    fn only_one_restart_at_a_time() {
        let app = state();
        let first = app.try_begin_restart();
        assert!(first.is_some());
        assert!(app.try_begin_restart().is_none());
        drop(first);
        assert!(app.try_begin_restart().is_some());
    }
}
