//! Connection handshake, input dispatch, backpressure and shutdown semantics.

#![forbid(unsafe_code)]

mod backlog;
mod error;
mod files;
mod handshake;
mod net;
mod pacing;
mod params;
mod plugin;
mod reader;
mod session;

pub use error::SessionError;
pub use files::{
    FileEntry, FileError, FileFailure, FileKind, FileRead, FileReply, FileRequest, FileTrace,
    Listing, SessionLinks, WriteChunk,
};
pub use handshake::{handshake, ClientCaps, Handshake, HANDSHAKE_TIMEOUT};
pub use net::connect_tcp;
pub use pacing::{sync_and_check_lag, FramePacer, LAG_GIVE_UP, SYNC_INFLIGHT_LIMIT, SYNC_INTERVAL};
pub use params::Params;
pub use plugin::{BoxFuture, IdentityKind, ProtocolInfo, ProtocolPlugin};
pub use reader::{InstructionReader, SessionInput};
pub use session::{run_session, InputEvent, SessionConfig, SessionCtx, SessionOut, SessionTx};

pub use guac_protocol::{Instruction, Status};

/// Generate a connection id in the form used by guacd (`$` + UUID).
pub fn new_connection_id() -> String {
    format!("${}", uuid::Uuid::new_v4())
}
mod clipboard;
pub use clipboard::Clipboards;
