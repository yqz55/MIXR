mod sound;
pub use sound::{
    AudioCapture, AudioInstallGuard, AudioPlayer, AudioRouting, ensure_cable_endpoints,
    localize_virtual_audio, output_volume, reset_virtual_audio_names,
};
mod controls;
pub use controls::{Controller, InputReceiver, desktop_active};

use std::{io, marker::PhantomData, rc::Rc};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

struct Apartment(bool, PhantomData<Rc<()>>);
impl Apartment {
    fn init() -> io::Result<Self> {
        let status = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if status == RPC_E_CHANGED_MODE {
            return Ok(Self(false, PhantomData));
        }
        status.ok().map_err(io::Error::other)?;
        Ok(Self(true, PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

mod codec;
mod optional;
mod presenter;
pub use codec::{Decoder, Picture};
pub use presenter::{Presentation, Presenter};
mod capture;
pub use capture::{Capture, Monitor, VideoConfig, monitors};
mod cursor;
pub use cursor::{CURSOR_COUNT, CursorBitmap, cursor_bitmap, stock_cursor};
mod dxgi;
mod hdr;
mod wgc;
