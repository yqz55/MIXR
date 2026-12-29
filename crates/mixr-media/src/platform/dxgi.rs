//! Session-local Desktop Duplication. The mapped texture never escapes the
//! owner thread, even if display topology changes during an acquisition.
use super::capture::Monitor;
use crate::invalid;
use std::{io, slice};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};

pub(super) struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutputDuplication,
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

impl Duplication {
    pub fn open(monitor: &Monitor, hdr: bool) -> io::Result<Self> {
        let source = (monitor.area.width, monitor.area.height);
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
                    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                        return Err(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "rotated display",
                        ));
                    }
                    let (mut device, mut context) = (None, None);
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )
                    .map_err(io::Error::other)?;
                    let device = device.ok_or_else(|| invalid("no D3D11 device"))?;
                    let context = context.ok_or_else(|| invalid("no D3D11 context"))?;
                    let output = if hdr {
                        let wide: IDXGIOutput6 = output.cast().map_err(io::Error::other)?;
                        if wide.GetDesc1().map_err(io::Error::other)?.ColorSpace
                            != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                "HDR is disabled on this monitor",
                            ));
                        }
                        wide.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT])
                    } else {
                        output
                            .cast::<IDXGIOutput1>()
                            .map_err(io::Error::other)?
                            .DuplicateOutput(&device)
                    }
                    .map_err(io::Error::other)?;
                    return Ok(Self {
                        device,
                        context,
                        output,
                        staging: None,
                        source,
                        hdr,
                        pixels: vec![],
                    });
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "DXGI monitor is unavailable",
        ))
    }
    pub fn read(&mut self, width: u32, height: u32, repeat: bool) -> io::Result<Option<&[u8]>> {
        unsafe {
            let mut resource = None;
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            if let Err(e) = self.output.AcquireNextFrame(0, &mut info, &mut resource) {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(
                        (repeat && !self.pixels.is_empty()).then_some(self.pixels.as_slice())
                    );
                }
                return Err(io::Error::other(e));
            }
            let _lease = Acquisition(&self.output);
            let texture: ID3D11Texture2D = resource
                .ok_or_else(|| invalid("missing desktop surface"))?
                .cast()
                .map_err(io::Error::other)?;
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
            self.context.CopyResource(staging, &texture);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
                .map_err(io::Error::other)?;
            let _mapping = Mapping(&self.context, staging);
            let bytes = if self.hdr { 8 } else { 4 };
            let (iw, ih) = (desc.Width as usize, desc.Height as usize);
            let (ow, oh) = (width as usize, height as usize);
            if map.pData.is_null() || (map.RowPitch as usize) < iw * bytes {
                return Err(invalid("invalid desktop pitch"));
            }
            self.pixels.resize(ow * oh * bytes, 0);
            for (y, dst) in self.pixels.chunks_exact_mut(ow * bytes).enumerate() {
                let src = slice::from_raw_parts(
                    map.pData
                        .cast::<u8>()
                        .add(y * ih / oh * map.RowPitch as usize),
                    iw * bytes,
                );
                if iw == ow {
                    dst.copy_from_slice(src);
                } else {
                    for (x, pixel) in dst.chunks_exact_mut(bytes).enumerate() {
                        let start = x * iw / ow * bytes;
                        pixel.copy_from_slice(&src[start..start + bytes]);
                    }
                }
            }
            Ok(Some(&self.pixels))
        }
    }
}
