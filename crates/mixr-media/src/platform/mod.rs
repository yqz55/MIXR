mod sound;
pub use sound::{AudioCapture, AudioPlayer};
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
mod pixels;
pub use codec::{Decoder, Picture};
mod capture;
pub use capture::{Capture, Monitor, VideoConfig, monitors};
mod dxgi;
mod hdr;
mod software;
