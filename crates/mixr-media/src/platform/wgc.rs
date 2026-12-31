//! Monitor capture with the system pointer excluded by the compositor.
//! Keep the frame pool and WinRT apartment on the existing encode thread.
use super::capture::Monitor;
use crate::invalid;
use std::{
    io,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::S_OK,
        Graphics::{
            Direct3D11::{ID3D11Device, ID3D11Texture2D},
            Dxgi::IDXGIDevice,
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize,
        },
    },
    core::{IInspectable, Interface, factory},
};

const BUFFERS: i32 = 2;
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(2);

struct Runtime(PhantomData<Rc<()>>);
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub(super) struct Session {
    capture: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    item: GraphicsCaptureItem,
    closed: Arc<AtomicBool>,
    token: i64,
    size: SizeInt32,
    waiting_since: Option<Instant>,
    // Field order keeps WinRT initialized until every interface has been dropped.
    _runtime: Runtime,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.item.RemoveClosed(self.token);
        let _ = self.capture.Close();
        let _ = self.pool.Close();
    }
}

pub(super) struct Frame(Direct3D11CaptureFrame);
impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}
impl Frame {
    pub fn texture(&self) -> windows::core::Result<ID3D11Texture2D> {
        let access: IDirect3DDxgiInterfaceAccess = self.0.Surface()?.cast()?;
        unsafe { access.GetInterface() }
    }
}

// Drain at most one pool to avoid chasing a producer faster than the encoder.
// windows-rs maps a successful null WinRT object (empty pool) to Error::empty().
fn newest<T>(mut take: impl FnMut() -> windows::core::Result<T>) -> io::Result<Option<T>> {
    let mut latest = None;
    for _ in 0..BUFFERS {
        match take() {
            Ok(frame) => latest = Some(frame),
            Err(e) if e.code() == S_OK => break,
            Err(e) => return Err(io::Error::other(e)),
        }
    }
    Ok(latest)
}

impl Session {
    pub fn open(
        device: &ID3D11Device,
        handle: HMONITOR,
        monitor: &Monitor,
        hdr: bool,
    ) -> io::Result<Self> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(io::Error::other)?;
        let runtime = Runtime(PhantomData);
        if handle.is_invalid() || !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(io::Error::other("monitor capture unavailable"));
        }
        let factory = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(io::Error::other)?;
        let item: GraphicsCaptureItem =
            unsafe { factory.CreateForMonitor(handle) }.map_err(io::Error::other)?;
        let size = item.Size().map_err(io::Error::other)?;
        if (size.Width as u32, size.Height as u32) != (monitor.area.width, monitor.area.height) {
            return Err(invalid("monitor capture size changed"));
        }
        let dxgi: IDXGIDevice = device.cast().map_err(io::Error::other)?;
        let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|d| d.cast())
            .map_err(io::Error::other)?;
        let format = if hdr {
            DirectXPixelFormat::R16G16B16A16Float
        } else {
            DirectXPixelFormat::B8G8R8A8UIntNormalized
        };
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, BUFFERS, size)
            .map_err(io::Error::other)?;
        let capture = pool.CreateCaptureSession(&item).map_err(io::Error::other)?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let token = item
            .Closed(
                &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                    flag.store(true, Ordering::Release);
                    Ok(())
                }),
            )
            .map_err(io::Error::other)?;
        let session = Self {
            capture,
            pool,
            item,
            closed,
            token,
            size,
            waiting_since: Some(Instant::now()),
            _runtime: runtime,
        };
        let capture = &session.capture;
        // Never start a default session: even a single queued frame can contain
        // the pointer. The remote-pointer mode is composited downstream.
        capture
            .SetIsCursorCaptureEnabled(false)
            .map_err(io::Error::other)?;
        if capture.IsCursorCaptureEnabled().map_err(io::Error::other)? {
            return Err(io::Error::other("cannot disable captured cursor"));
        }
        // Best effort on supporting systems. Do not initiate a permission prompt.
        let _ = capture.SetIsBorderRequired(false);
        let _ = capture.SetMinUpdateInterval(TimeSpan { Duration: 0 });
        capture.StartCapture().map_err(io::Error::other)?;
        Ok(session)
    }

    pub fn next(&mut self) -> io::Result<Option<Frame>> {
        if self.closed.load(Ordering::Acquire) {
            return Err(io::Error::other("monitor capture closed"));
        }
        let frame = newest(|| self.pool.TryGetNextFrame().map(Frame))?;
        if let Some(frame) = &frame {
            if frame.0.ContentSize().map_err(io::Error::other)? != self.size {
                return Err(invalid("monitor capture size changed"));
            }
            self.waiting_since = None;
        } else if self
            .waiting_since
            .is_some_and(|t| t.elapsed() >= FIRST_FRAME_TIMEOUT)
        {
            return Err(io::Error::other("no initial monitor frame"));
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::{Win32::Foundation::RO_E_CLOSED, core::Error};

    #[test]
    fn idle_frames_are_distinct_from_closed_capture() {
        assert_eq!(newest::<u8>(|| Err(Error::empty())).unwrap(), None);
        assert!(newest::<u8>(|| Err(Error::from_hresult(RO_E_CLOSED))).is_err());
        let mut frames = [Ok(5), Err(Error::empty())].into_iter();
        assert_eq!(newest(|| frames.next().unwrap()).unwrap(), Some(5));
    }

    #[test]
    fn a_fast_producer_cannot_starve_encoding() {
        let mut index = 0;
        let last = newest(|| {
            index += 1;
            Ok(index)
        })
        .unwrap();
        assert_eq!(last, Some(BUFFERS));
    }
}
