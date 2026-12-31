//! Framing, per-session codecs, input and optional authenticated video datagrams.
mod wire;
pub use wire::{CHUNK_BYTES, Frame, MAX_CURSOR_EDGE, Op};
mod input;
pub use input::Input;
mod audio;
pub use audio::{OpusSink, OpusSource};
#[cfg(windows)]
mod platform;
#[cfg(windows)]
pub use platform::*;
use std::io;
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

mod fec;
mod game;
pub mod rtp;
pub use game::{GameReceiver, GameSender};
