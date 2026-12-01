//! State shared between the supervisor, the status poller and the Discord bot.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use tokio::sync::{mpsc, oneshot, watch};

use crate::config::Settings;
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
            Self::Stopping => "Shutting down".into(),
        }
    }

    /// Whether the supervisor is up and will act on a restart request.
    pub const fn accepts_restart(&self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Crashed(_))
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
    /// Every campaign with readable names; empty until the server files are
    /// in place. Replaced as a whole, never edited.
    catalog: RwLock<Arc<Catalog>>,
    /// Titles of addon files named after Workshop IDs.
    pub steam_titles: Mutex<SteamTitles>,
}

impl AppState {
    /// Initialize shared state and return the supervisor's control receiver.
    pub fn new(settings: Settings) -> (Self, mpsc::Receiver<Control>) {
        let (control, control_rx) = mpsc::channel(4);
        let app_state = Self {
            settings,
            phase: watch::Sender::new(Phase::Installing("checking for updates".into())),
            info: watch::Sender::new(None),
            query_addr: Mutex::new(None),
            started_at: Mutex::new(None),
            control,
            catalog: RwLock::new(Arc::new(Catalog::default())),
            steam_titles: Mutex::new(SteamTitles::default()),
        };
        (app_state, control_rx)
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
            .clone()
    }

    /// Replace the map catalog.
    pub fn set_catalog(&self, catalog: Catalog) {
        *self
            .catalog
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(catalog);
    }

    /// Return the most recently discovered query address.
    pub fn query_addr(&self) -> Option<SocketAddr> {
        *self
            .query_addr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
