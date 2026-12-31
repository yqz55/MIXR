use mixr_core::{Kind, Peer, Profile, Status};
use mixr_media::{Input, Picture};
pub use mixr_transfer::{Entry, list_local};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc,
};

#[derive(Clone, Default)]
pub struct Snapshot {
    pub profile: Profile,
    pub status: Status,
    pub peers: Vec<Peer>,
    pub visitors: Vec<Visitor>,
    pub message: String,
}
#[derive(Clone, Debug)]
pub struct Visitor {
    pub id: u64,
    pub address: String,
    pub name: String,
    pub kind: Kind,
    pub rights: i32,
    pub caps: i32,
    pub seconds: u64,
}
pub enum Command {
    Input(Input),
    Release,
    Pointer(bool),
    Focus(bool),
    Foreground(bool),
    Selected(bool),
    /// Per-device feature switches, restricted by the host's current grants.
    Enabled(i32),
    /// None queries the host endpoint. Zero mutes without erasing its level.
    OutputVolume(Option<u8>),
    /// Session-local opt-in. This switch is never restored from a profile.
    Microphone(bool),
    /// Temporarily silence the host while receiving its audio in this tab.
    ListenOnly(bool),
    Quality(Box<mixr_core::Device>),
    Display(i32),
    Control(String, String),
    List(String),
    Upload {
        local: String,
        remote: String,
        replace: bool,
    },
    Download {
        local: String,
        remote: String,
        bytes: u64,
        replace: bool,
    },
    Mkdir(String),
    Rename {
        path: String,
        new_name: String,
        folder: bool,
    },
    Delete {
        path: String,
        folder: bool,
    },
    Cancel,
}
pub enum Event {
    Ready,
    Picture(Picture),
    Cursor(mixr_transfer::records::CursorPosition),
    Rights(i32),
    OutputVolume {
        level: u8,
        muted: bool,
    },
    Microphone(bool),
    ListenOnly(bool),
    Latency(u32),
    Bitrate {
        mbps: f64,
        datagram: bool,
        loss: Option<f64>,
    },
    FrameRate {
        fps: u32,
        /// Mean interval between decoded pictures, not a network round trip.
        frame_ms: Option<u32>,
    },
    Display(i32),
    Configured(Box<mixr_core::Device>),
    Error(String),
    Closed,
    /// The drive listing also includes the remote user's common folders and disk labels.
    Files(String, Vec<Entry>, Vec<mixr_transfer::Place>),
    Progress(u64, u64),
    Done,
    Conflict(String),
    Reply(String, String),
}
#[derive(Default)]
pub(crate) struct SessionState {
    pub closed: AtomicBool,
    pub display_tabs: AtomicBool,
}
pub struct Session {
    pub presentation: mixr_media::Presentation,
    pub(crate) tx: mpsc::SyncSender<Command>,
    pub(crate) rx: mpsc::Receiver<Event>,
    pub(crate) image: Arc<Mutex<Option<Picture>>>,
    pub(crate) state: Arc<SessionState>,
}
impl Session {
    /// The host advertises this before Ready. Older v2 hosts only support one stream.
    pub fn supports_display_tabs(&self) -> bool {
        self.state.display_tabs.load(Ordering::Acquire)
    }
    pub fn poll(&self) -> Option<Event> {
        self.rx
            .try_recv()
            .ok()
            .or_else(|| self.image.lock().unwrap().take().map(Event::Picture))
    }
    pub fn send(&self, c: Command) {
        if self.tx.try_send(c).is_err() {
            self.state.closed.store(true, Ordering::Release)
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.state.closed.store(true, Ordering::Release)
    }
}
