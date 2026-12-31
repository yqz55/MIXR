//! MIXR Super Screen. Only the authenticated peer dispatcher calls Server::handle.
//! Local installation and the SCM broker have no peer-facing entry points.
mod protocol;
pub use protocol::*;
mod server;
pub use server::Server;
#[cfg(windows)]
mod win;
use sha2::{Digest, Sha256};
#[cfg(windows)]
pub use win::{install, legacy_available, outputs, remove_legacy, run_service, uninstall};

pub(crate) fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:X}", Sha256::digest(data))
}
pub fn demand_key() -> String {
    digest("MIXR:SWD:2:usbmmidd")
}

#[cfg(windows)]
pub use win::{Platform, platform, process_sid, require_protected, user_sid};

#[cfg(windows)]
pub use win::capture_gdi;
