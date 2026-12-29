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
    pub applications: Vec<String>,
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
    Audio(bool),
    Clipboard(bool),
    Quality(i32),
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
    Cancel,
}
pub enum Event {
    Ready,
    Picture(Picture),
    Cursor(mixr_transfer::records::CursorPosition),
    Rights(i32),
    Latency(u32),
    Bitrate(f64),
    Error(String),
    Closed,
    Files(String, Vec<Entry>),
    Progress(u64, u64),
    Done,
    Conflict(String),
    Reply(String, String),
}
pub struct Session {
    pub(crate) tx: mpsc::SyncSender<Command>,
    pub(crate) rx: mpsc::Receiver<Event>,
    pub(crate) image: Arc<Mutex<Option<Picture>>>,
    pub(crate) closed: Arc<AtomicBool>,
}
impl Session {
    pub fn poll(&self) -> Option<Event> {
        self.rx
            .try_recv()
            .ok()
            .or_else(|| self.image.lock().unwrap().take().map(Event::Picture))
    }
    pub fn send(&self, c: Command) {
        if self.tx.try_send(c).is_err() {
            self.closed.store(true, Ordering::Release)
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release)
    }
}
