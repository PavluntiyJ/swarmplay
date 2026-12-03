//! Outpace engine lifecycle, port selection, process supervision, and locking.

pub mod api;
mod detached;
pub mod isolated_data;
pub mod local_transport;
pub mod port;
pub mod process;
pub mod state;
pub mod supervisor;

use std::error::Error;
use std::fmt;
use std::path::PathBuf;

pub use api::{ApiMode, EngineApi, OutpaceApi, StreamEndpoints, StreamRoutes};
pub use isolated_data::{IsolatedDataDir, isolated_data_root};
pub use local_transport::LocalTransportServer;
pub use port::{probe_healthz, select_loopback_port};
pub use process::{ManagedChild, build_outpace_command, resolve_outpace_binary};
pub use state::{
    EngineLock, EngineState, SessionGuard, count_active_sessions, read_engine_state,
    remove_engine_state, write_engine_state_atomic,
};
pub use supervisor::{
    EngineHandle, SupervisorOptions, ensure_engine_running, ensure_engine_with_supervisor_cmd,
    run_supervisor, run_supervisor_with_options, wait_for_child_healthz, wait_for_healthz,
};

/// Errors produced while resolving, launching, or supervising the local Outpace engine.
#[derive(Debug)]
pub enum EngineError {
    Io {
        context: &'static str,
        source: std::io::Error,
    },
    OutpaceNotFound(Vec<PathBuf>),
    StartupTimeout {
        port: u16,
        timeout_secs: u64,
    },
    PrematureExit {
        status: Option<i32>,
    },
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::OutpaceNotFound(checked) => {
                write!(f, "outpace binary not found (checked: ")?;
                for (idx, path) in checked.iter().enumerate() {
                    if idx > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", path.display())?;
                }
                write!(f, ")")
            }
            Self::StartupTimeout { port, timeout_secs } => write!(
                f,
                "outpace failed to respond on 127.0.0.1:{port}/healthz within {timeout_secs}s"
            ),
            Self::PrematureExit { status } => match status {
                Some(code) => write!(f, "outpace exited prematurely with status code {code}"),
                None => write!(f, "outpace exited prematurely via signal"),
            },
        }
    }
}

impl Error for EngineError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
