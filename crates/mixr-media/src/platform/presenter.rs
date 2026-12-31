//! Direct presentation on the decoder thread. The UI owns the child HWND,
//! never a D3D object. No lock is held over a DXGI call into the window pump.
use super::codec::Picture;
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{
            AtomicBool, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HMODULE, HWND, LPARAM, WPARAM},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            GetClassNameW, GetPropW, GetWindowThreadProcessId, PostMessageW, SetPropW, WM_APP,
        },
    },
    core::{Interface, w},
};

struct Target {
    hwnd: isize,
    generation: usize,
    ready: AtomicBool,
    paused: AtomicBool,
}
impl Target {
    fn valid(&self) -> bool {
        unsafe {
            GetPropW(HWND(self.hwnd as _), w!("MIXR.Stream.Generation")).0 as usize
                == self.generation
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        // The last reference drops after releasing the DXGI swap chain. The
        // UI checks the generation too, including after parent destruction.
        if self.valid() {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as _)),
                    Presentation::RETIRE,
                    WPARAM(self.generation),
                    LPARAM(0),
                );
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct Presentation(Arc<Mutex<Option<Arc<Target>>>>);
impl Presentation {
    pub const RETIRE: u32 = WM_APP + 0x531;
    fn target(&self) -> Option<Arc<Target>> {
        self.0.lock().unwrap().clone()
    }

    /// Attach only a child of our own surface class on its owning UI thread.
    pub fn attach(&self, handle: isize) -> bool {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let mut class = [0u16; 64];
        let mut pid = 0;
        let hwnd = HWND(handle as _);
        let generation = NEXT.fetch_add(1, Relaxed);
        let mut target = self.0.lock().unwrap();
        if target.is_some() || handle == 0 || generation == 0 {
            return false;
        }
        unsafe {
            let len = GetClassNameW(hwnd, &mut class) as usize;
            if GetWindowThreadProcessId(hwnd, Some(&mut pid)) != GetCurrentThreadId()
                || pid != std::process::id()
                || &class[..len] != w!("MIXR.Stream.Surface").as_wide()
                || !GetPropW(hwnd, w!("MIXR.Stream.Generation")).0.is_null()
                || SetPropW(
                    hwnd,
                    w!("MIXR.Stream.Generation"),
                    Some(HANDLE(generation as _)),
                )
                .is_err()
            {
                return false;
            }
        }
        *target = Some(Arc::new(Target {
            hwnd: handle,
            generation,
            ready: AtomicBool::new(false),
            paused: AtomicBool::new(false),
        }));
        true
    }
    pub fn owns(&self, handle: isize) -> bool {
        self.target().is_some_and(|t| t.hwnd == handle && t.valid())
    }
    pub fn detach(&self, handle: isize) {
        let mut slot = self.0.lock().unwrap();
        if let Some(t) = slot.as_ref()
            && t.hwnd == handle
        {
            t.paused.store(true, Release);
            *slot = None;
        }
    }
    pub fn pause(&self, paused: bool) {
        if let Some(t) = self.target() {
            t.paused.store(paused, Release);
            if paused {
                t.ready.store(false, Release);
            }
        }
    }
    pub fn active(&self) -> bool {
        self.target()
            .is_some_and(|t| t.ready.load(Acquire) && !t.paused.load(Acquire) && t.valid())
    }
}

struct Output {
    chain: IDXGISwapChain1,
    context: ID3D11DeviceContext,
    dimensions: (u32, u32),
    hdr: bool,
    // Field drop order keeps the child alive through disposal of the chain.
    target: Arc<Target>,
}
impl Output {
    fn new(target: Arc<Target>, pic: &Picture) -> Option<Self> {
        let (mut device, mut context) = (None, None);
        let hwnd = HWND(target.hwnd as _);
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .ok()?;
            let gpu = device?;
            let dxgi: IDXGIDevice1 = gpu.cast().ok()?;
            let _ = dxgi.SetMaximumFrameLatency(1);
            let factory: IDXGIFactory2 = dxgi.GetAdapter().ok()?.GetParent().ok()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: pic.width,
                Height: pic.height,
                BufferCount: 2,
                Format: if pic.hdr {
                    DXGI_FORMAT_R10G10B10A2_UNORM
                } else {
                    DXGI_FORMAT_R8G8B8A8_UNORM
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                ..Default::default()
            };
            if !target.valid() {
                return None;
            }
            let chain = factory
                .CreateSwapChainForHwnd(&gpu, hwnd, &desc, None, None)
                .ok()?;
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            if pic.hdr {
                let hdr: IDXGISwapChain3 = chain.cast().ok()?;
                let pq = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                if hdr.CheckColorSpaceSupport(pq).ok()?
                    & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32
                    == 0
                {
                    return None;
                }
                hdr.SetColorSpace1(pq).ok()?;
            }
            Some(Self {
                chain,
                context: context?,
                dimensions: (pic.width, pic.height),
                hdr: pic.hdr,
                target,
            })
        }
    }
    fn paint(&mut self, pic: &Picture) -> windows::core::Result<()> {
        unsafe {
            if self.dimensions != (pic.width, pic.height) {
                self.chain.ResizeBuffers(
                    0,
                    pic.width,
                    pic.height,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.dimensions = (pic.width, pic.height);
            }
            let buffer: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            self.context.UpdateSubresource(
                &buffer,
                0,
                None,
                pic.rgba.as_ptr().cast(),
                pic.width * 4,
                0,
            );
            self.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
}

/// Instantiate and drop on the decoder thread. Returning false selects the
/// UI texture path, including for servers without the hardware D3D driver.
pub struct Presenter {
    destination: Presentation,
    output: Option<Output>,
    failed: Option<(Instant, usize, bool)>,
}
impl Presenter {
    pub fn new(destination: Presentation) -> Self {
        Self {
            destination,
            output: None,
            failed: None,
        }
    }
    pub fn present(&mut self, pic: &Picture) -> bool {
        let Some(t) = self.destination.target().filter(|t| t.valid()) else {
            self.output = None;
            return false;
        };
        if t.paused.load(Acquire) {
            return false;
        }
        if pic.width == 0
            || pic.height == 0
            || pic.width > 16384
            || pic.height > 16384
            || pic.rgba.len() != pic.width as usize * pic.height as usize * 4
        {
            t.ready.store(false, Release);
            return false;
        }
        if self.failed.is_some_and(|(time, id, hdr)| {
            id == t.generation && hdr == pic.hdr && time.elapsed() < Duration::from_secs(3)
        }) {
            return false;
        }
        if self
            .output
            .as_ref()
            .is_none_or(|o| o.hdr != pic.hdr || !Arc::ptr_eq(&t, &o.target))
        {
            self.output = None;
            self.output = Output::new(t.clone(), pic);
        }
        let ok = self
            .output
            .as_mut()
            .is_some_and(|out| out.paint(pic).is_ok());
        if ok {
            self.failed = None;
        } else {
            self.output = None;
            self.failed = Some((Instant::now(), t.generation, pic.hdr));
        }
        let active = ok && !t.paused.load(Acquire);
        t.ready.store(active, Release);
        active
    }
}

impl Picture {
    /// Fall back only for overlays or missing DirectX support. Preserve the
    /// original SDR allocation and map full-range PQ/BT.2020 to SDR in-place.
    pub fn into_sdr(mut self) -> Vec<u8> {
        if !self.hdr {
            return self.rgba;
        }
        static TRANSFER: OnceLock<([f32; 1024], [u8; 4096])> = OnceLock::new();
        let (linear, srgb) = TRANSFER.get_or_init(|| {
            let linear = std::array::from_fn(|i| {
                let v = (i as f32 / 1023.).powf(32. / 2523.);
                ((v - 3424. / 4096.).max(0.) / (2413. / 128. - 2392. / 128. * v))
                    .powf(16384. / 2610.)
                    * 125.
            });
            let srgb = std::array::from_fn(|i| {
                let v = i as f32 / 4095.;
                let s = if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                (s * 255.).round() as u8
            });
            (linear, srgb)
        });
        for pixel in self.rgba.chunks_exact_mut(4) {
            let code = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
            let [r, g, b] = [0u32, 10, 20].map(|shift| linear[((code >> shift) & 1023) as usize]);
            let rgb = [
                1.660491 * r - 0.587641 * g - 0.072850 * b,
                -0.124550 * r + 1.132900 * g - 0.008349 * b,
                -0.018151 * r - 0.100579 * g + 1.118730 * b,
            ];
            let scale = 4095. / (1. + rgb.into_iter().fold(0f32, f32::max) * 0.25);
            for (dst, v) in pixel.iter_mut().zip(rgb) {
                *dst = srgb[(v * scale + 0.5).clamp(0., 4095.) as usize];
            }
            pixel[3] = 255;
        }
        self.rgba
    }
}
