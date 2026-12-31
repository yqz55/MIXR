//! WGC and Desktop Duplication share the selected adapter, D3D11 readback
//! and HDR conversion. A frame stays leased for the entire texture copy.
use super::{
    capture::{Monitor, monitor_handle},
    codec::PADDING,
    hdr, wgc,
};
use crate::invalid;
use std::{io, slice};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN},
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};

pub(super) struct GpuCapture {
    source: Source,
    readback: Readback,
}
enum Source {
    GraphicsCapture(wgc::Session),
    Duplication(IDXGIOutputDuplication),
}
struct Readback {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    staging: Option<ID3D11Texture2D>,
    source: (u32, u32),
    hdr: bool,
    pixels: Vec<u8>,
}
struct Acquisition<'a>(&'a IDXGIOutputDuplication);
impl Drop for Acquisition<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}
struct Mapping<'a>(&'a ID3D11DeviceContext, &'a ID3D11Texture2D);
impl Drop for Mapping<'_> {
    fn drop(&mut self) {
        unsafe {
            self.0.Unmap(self.1, 0);
        }
    }
}

impl GpuCapture {
    pub fn open(monitor: &Monitor, hdr: bool, allow_wgc: bool) -> io::Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(io::Error::other)?;
            for i in 0..64 {
                let Ok(adapter) = factory.EnumAdapters1(i) else {
                    break;
                };
                for j in 0..128 {
                    let Ok(output) = adapter.EnumOutputs(j) else {
                        break;
                    };
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    let name = String::from_utf16_lossy(&desc.DeviceName);
                    if !name
                        .trim_end_matches('\0')
                        .eq_ignore_ascii_case(&monitor.name)
                    {
                        continue;
                    }
                    let readback = match Readback::new(Some(&adapter), monitor, hdr) {
                        Ok(readback) => readback,
                        Err(_) if allow_wgc && !hdr => return Self::indirect(monitor),
                        Err(e) => return Err(e),
                    };
                    let device = &readback.device;
                    let wide = if hdr {
                        let wide: IDXGIOutput6 = output.cast().map_err(io::Error::other)?;
                        if wide.GetDesc1().map_err(io::Error::other)?.ColorSpace
                            != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "HDR is disabled on this monitor",
                            ));
                        }
                        Some(wide)
                    } else {
                        None
                    };
                    // A duplication surface can already include the driver's
                    // software pointer. Prefer explicit exclusion on WGC.
                    let backend = if allow_wgc
                        && let Ok(session) = wgc::Session::open(device, desc.Monitor, monitor, hdr)
                    {
                        Source::GraphicsCapture(session)
                    } else {
                        // Only WGC returns a pre-rotated frame.
                        if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "rotated display",
                            ));
                        }
                        let output = if let Some(wide) = wide {
                            wide.DuplicateOutput1(device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT])
                        } else {
                            output
                                .cast::<IDXGIOutput1>()
                                .map_err(io::Error::other)?
                                .DuplicateOutput(device)
                        }
                        .map_err(io::Error::other)?;
                        Source::Duplication(output)
                    };
                    return Ok(Self {
                        source: backend,
                        readback,
                    });
                }
            }
        }
        if allow_wgc && !hdr {
            return Self::indirect(monitor);
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "DXGI monitor is unavailable",
        ))
    }
    // Some indirect displays lack their own DXGI output/adapter. Use the
    // default adapter for readback only. Never substitute the primary screen.
    fn indirect(monitor: &Monitor) -> io::Result<Self> {
        let handle = monitor_handle(monitor)?;
        let readback = Readback::new(None, monitor, false)?;
        let session = wgc::Session::open(&readback.device, handle, monitor, false)?;
        Ok(Self {
            source: Source::GraphicsCapture(session),
            readback,
        })
    }
    pub fn using_wgc(&self) -> bool {
        matches!(self.source, Source::GraphicsCapture(_))
    }
    pub fn read(&mut self, timeout_ms: u32, repeat: bool) -> io::Result<Option<&[u8]>> {
        let fresh = match &mut self.source {
            Source::GraphicsCapture(session) => {
                if let Some(frame) = session.next()? {
                    self.readback
                        .copy(&frame.texture().map_err(io::Error::other)?)?;
                    true
                } else {
                    false
                }
            }
            Source::Duplication(output) => self.readback.duplicate(output, timeout_ms)?,
        };
        let pixels = &self.readback.pixels;
        Ok((fresh || (repeat && !pixels.is_empty())).then_some(pixels.as_slice()))
    }
}
impl Readback {
    fn new(adapter: Option<&IDXGIAdapter>, monitor: &Monitor, hdr: bool) -> io::Result<Self> {
        let driver = if adapter.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        };
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(io::Error::other)?;
        Ok(Self {
            device: device.ok_or_else(|| invalid("no D3D11 device"))?,
            context: context.ok_or_else(|| invalid("no D3D11 context"))?,
            staging: None,
            source: (monitor.area.width, monitor.area.height),
            hdr,
            pixels: vec![],
        })
    }
    fn duplicate(&mut self, output: &IDXGIOutputDuplication, timeout_ms: u32) -> io::Result<bool> {
        unsafe {
            let mut resource = None;
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            if let Err(e) = output.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(false);
                }
                return Err(io::Error::other(e));
            }
            let _lease = Acquisition(output);
            let texture: ID3D11Texture2D = resource
                .ok_or_else(|| invalid("missing desktop surface"))?
                .cast()
                .map_err(io::Error::other)?;
            self.copy(&texture)?;
            Ok(true)
        }
    }
    fn copy(&mut self, texture: &ID3D11Texture2D) -> io::Result<()> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let expected = if self.hdr {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            };
            if (desc.Width, desc.Height) != self.source || desc.Format != expected {
                return Err(invalid("display format changed"));
            }
            if self.staging.is_none() {
                desc.Usage = D3D11_USAGE_STAGING;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut self.staging))
                    .map_err(io::Error::other)?;
            }
            let staging = self
                .staging
                .as_ref()
                .ok_or_else(|| invalid("missing staging surface"))?;
            self.context.CopyResource(staging, texture);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
                .map_err(io::Error::other)?;
            let _mapping = Mapping(&self.context, staging);
            let bytes = if self.hdr { 8 } else { 4 };
            let (iw, ih) = (desc.Width as usize, desc.Height as usize);
            if map.pData.is_null() || (map.RowPitch as usize) < iw * bytes {
                return Err(invalid("invalid desktop pitch"));
            }
            let bytes_used = iw * ih * 4;
            self.pixels.resize(bytes_used + PADDING, 0);
            for (y, dst) in self.pixels[..bytes_used]
                .chunks_exact_mut(iw * 4)
                .enumerate()
            {
                let src = slice::from_raw_parts(
                    map.pData.cast::<u8>().add(y * map.RowPitch as usize),
                    iw * bytes,
                );
                if self.hdr {
                    hdr::convert_row(src, dst);
                } else {
                    dst.copy_from_slice(src);
                }
            }
            Ok(())
        }
    }
}
