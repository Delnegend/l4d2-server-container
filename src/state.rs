//! State shared between the supervisor, the status poller and the Discord bot.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::Instant;

use tokio::sync::{mpsc, oneshot, watch};

use crate::a2s;
use crate::config::Settings;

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
    pub fn label(&self) -> String {
        match self {
            Phase::Installing(note) => format!("Installing ({note})"),
            Phase::Starting => "Starting".into(),
            Phase::Running => "Running".into(),
            Phase::Restarting => "Restarting".into(),
            Phase::Crashed(why) => format!("Crashed ({why}), restarting"),
            Phase::Stopping => "Shutting down".into(),
        }
    }

    /// Whether the supervisor is up and will act on a restart request.
    pub fn accepts_restart(&self) -> bool {
        matches!(self, Phase::Starting | Phase::Running | Phase::Crashed(_))
    }
}

pub enum Control {
    Restart { done: oneshot::Sender<()> },
}

pub struct AppState {
    pub settings: Settings,
    pub phase: watch::Sender<Phase>,
    /// Latest A2S_INFO answer; `None` while the server is down or silent.
    pub info: watch::Sender<Option<a2s::Info>>,
    /// The address the engine answered queries on, once found.
    pub query_addr: Mutex<Option<SocketAddr>>,
    pub started_at: Mutex<Option<Instant>>,
    pub control: mpsc::Sender<Control>,
}

impl AppState {
    pub fn new(settings: Settings) -> (AppState, mpsc::Receiver<Control>) {
        let (control, control_rx) = mpsc::channel(4);
        let app_state = AppState {
            settings,
            phase: watch::Sender::new(Phase::Installing("checking for updates".into())),
            info: watch::Sender::new(None),
            query_addr: Mutex::new(None),
            started_at: Mutex::new(None),
            control,
        };
        (app_state, control_rx)
    }

    pub fn set_phase(&self, phase: Phase) {
        self.phase.send_replace(phase);
    }

    pub fn query_addr(&self) -> Option<SocketAddr> {
        *self.query_addr.lock().unwrap()
    }
}
