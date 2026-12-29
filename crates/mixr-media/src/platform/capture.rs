use super::{
    codec::{VideoEncoder, check_size},
    desktop_active,
    dxgi::Duplication,
    hdr,
    pixels::nv12,
    software::full_chroma,
};
use crate::{Area, Frame, invalid};
use std::{
    io, ptr, slice,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::*,
        UI::WindowsAndMessaging::*,
    },
    core::BOOL,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoConfig {
    /// Desktop quality word, or zero for a game.
    pub quality: i32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub hdr: bool,
    pub full: bool,
    pub remote_pointer: bool,
}
impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            quality: (60 << 8) | 2,
            width: 1920,
            height: 1080,
            fps: 60,
            kbps: 20000,
            hdr: false,
            full: false,
            remote_pointer: true,
        }
    }
}
impl VideoConfig {
    fn format(self, area: Area) -> io::Result<(u32, u32, u32, u32)> {
        let (w, h) = (area.width & !1, area.height & !1);
        check_size(w, h)?;
        if self.quality != 0 {
            let fps = (self.quality >> 8) as u32;
            let factor = match self.quality & 127 {
                1 => 0.50,
                2 => 0.67,
                3 => 1.50,
                4 => 2.0,
                _ => return Err(invalid("invalid desktop quality")),
            };
            if !matches!(fps, 30 | 60 | 90 | 120) || self.hdr {
                return Err(invalid("invalid desktop options"));
            }
            let rate =
                ((w as f64 * h as f64 * fps as f64 * factor / 6700.) as u32).clamp(500, 180000);
            Ok((w, h, fps, rate))
        } else {
            let (mut ow, mut oh) = (self.width & !1, self.height & !1);
            check_size(ow, oh)?;
            if ow * h > oh * w {
                ow = 2 * ((oh * w + h) / (2 * h));
            } else {
                oh = 2 * ((ow * h + w) / (2 * w));
            }
            check_size(ow, oh)?;
            if !(1..=240).contains(&self.fps) || !(500..=500000).contains(&self.kbps) {
                return Err(invalid("invalid playback settings"));
            }
            Ok((ow, oh, self.fps, self.kbps))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub name: String,
    pub area: Area,
    pub primary: bool,
}
pub fn monitors() -> io::Result<Vec<Monitor>> {
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, arg: LPARAM) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
            let rect = info.monitorInfo.rcMonitor;
            let list = unsafe { &mut *(arg.0 as *mut Vec<Monitor>) };
            if list.len() < 128 {
                let len = info
                    .szDevice
                    .iter()
                    .position(|&v| v == 0)
                    .unwrap_or(info.szDevice.len());
                list.push(Monitor {
                    name: String::from_utf16_lossy(&info.szDevice[..len]),
                    area: Area {
                        x: rect.left,
                        y: rect.top,
                        width: rect.right.saturating_sub(rect.left) as u32,
                        height: rect.bottom.saturating_sub(rect.top) as u32,
                    },
                    primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
        }
        BOOL(1)
    }
    let mut list = Vec::<Monitor>::new();
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(visit),
            LPARAM(&mut list as *mut _ as isize),
        )
    };
    if !ok.as_bool() || list.is_empty() {
        return Err(io::Error::other("no display available"));
    }
    Ok(list)
}

struct Bitmap {
    screen: HDC,
    target: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u8,
    width: u32,
    height: u32,
}
impl Bitmap {
    fn new(width: u32, height: u32) -> io::Result<Self> {
        check_size(width, height)?;
        unsafe {
            let mut this = Self {
                screen: GetDC(None),
                target: HDC::default(),
                bitmap: HBITMAP::default(),
                previous: HGDIOBJ::default(),
                pixels: ptr::null_mut(),
                width,
                height,
            };
            if this.screen.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            this.target = CreateCompatibleDC(Some(this.screen));
            if this.target.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut p = ptr::null_mut();
            this.bitmap =
                CreateDIBSection(Some(this.screen), &info, DIB_RGB_COLORS, &mut p, None, 0)
                    .map_err(io::Error::other)?;
            this.pixels = p.cast();
            this.previous = SelectObject(this.target, this.bitmap.into());
            if this.previous.is_invalid() || p.is_null() {
                return Err(io::Error::last_os_error());
            }
            SetStretchBltMode(this.target, COLORONCOLOR);
            Ok(this)
        }
    }
    fn read(
        &mut self,
        area: Area,
        pointer: bool,
        desktop: Option<&[u8]>,
        full: bool,
    ) -> io::Result<Vec<u8>> {
        unsafe {
            let (w, h) = (self.width as i32, self.height as i32);
            if let Some(data) = desktop {
                if data.len() != (self.width * self.height * 4) as usize {
                    return Err(invalid("invalid desktop size"));
                }
                ptr::copy_nonoverlapping(data.as_ptr(), self.pixels, data.len());
            } else if area.width == self.width && area.height == self.height {
                BitBlt(
                    self.target,
                    0,
                    0,
                    w,
                    h,
                    Some(self.screen),
                    area.x,
                    area.y,
                    SRCCOPY | CAPTUREBLT,
                )
                .map_err(io::Error::other)?;
            } else if !StretchBlt(
                self.target,
                0,
                0,
                w,
                h,
                Some(self.screen),
                area.x,
                area.y,
                area.width as i32,
                area.height as i32,
                SRCCOPY | CAPTUREBLT,
            )
            .as_bool()
            {
                return Err(io::Error::last_os_error());
            }
            if pointer {
                let mut info = CURSORINFO {
                    cbSize: size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                let mut icon = ICONINFO::default();
                if GetCursorInfo(&mut info).is_ok()
                    && info.flags == CURSOR_SHOWING
                    && GetIconInfo(HICON(info.hCursor.0), &mut icon).is_ok()
                {
                    let x = (info.ptScreenPos.x - area.x) * w / area.width as i32
                        - icon.xHotspot as i32;
                    let y = (info.ptScreenPos.y - area.y) * h / area.height as i32
                        - icon.yHotspot as i32;
                    let _ = DrawIconEx(
                        self.target,
                        x,
                        y,
                        HICON(info.hCursor.0),
                        0,
                        0,
                        0,
                        None,
                        DI_NORMAL,
                    );
                    for bitmap in [icon.hbmMask, icon.hbmColor] {
                        if !bitmap.is_invalid() {
                            let _ = DeleteObject(bitmap.into());
                        }
                    }
                }
            }
            if !GdiFlush().as_bool() {
                return Err(io::Error::last_os_error());
            }
            let pixels =
                slice::from_raw_parts(self.pixels, (self.width * self.height * 4) as usize);
            Ok(if full {
                full_chroma(pixels)
            } else {
                nv12(pixels, self.width as usize, self.height as usize)
            })
        }
    }
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_invalid() {
                let _ = SelectObject(self.target, self.previous);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.target.is_invalid() {
                let _ = DeleteDC(self.target);
            }
            if !self.screen.is_invalid() {
                ReleaseDC(None, self.screen);
            }
        }
    }
}

pub struct Capture {
    config: VideoConfig,
    monitor: Monitor,
    position: usize,
    count: usize,
    selection: Option<usize>,
    last_check: Instant,
    next: Instant,
    bitmap: Option<Bitmap>,
    encoder: Option<VideoEncoder>,
    gpu: Option<Duplication>,
    gpu_attempted: bool,
    last_sent: Option<Instant>,
    rate_factor: f64,
    last_adjusted: Instant,
}

impl Capture {
    pub fn new(config: VideoConfig) -> io::Result<Self> {
        if !desktop_active() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "inactive desktop",
            ));
        }
        let list = monitors()?;
        let position = list.iter().position(|m| m.primary).unwrap_or(0);
        let monitor = list[position].clone();
        config.format(monitor.area)?;
        let now = Instant::now();
        Ok(Self {
            config,
            monitor,
            position,
            count: list.len(),
            selection: None,
            last_check: now,
            next: now,
            bitmap: None,
            encoder: None,
            rate_factor: 1.,
            last_adjusted: now,
            gpu: None,
            gpu_attempted: false,
            last_sent: None,
        })
    }
    pub fn area(&self) -> Area {
        self.monitor.area
    }
    pub fn update(&mut self, config: VideoConfig) {
        if config != self.config {
            self.config = config;
            self.encoder = None;
            self.bitmap = None;
            self.gpu = None;
            self.gpu_attempted = false;
            self.rate_factor = 1.;
            self.next = Instant::now();
        }
    }
    pub fn select(&mut self, index: usize) {
        if index < 128 {
            self.selection = Some(index);
        }
    }
    pub fn force_keyframe(&mut self) {
        self.encoder = None;
    }
    pub fn sent_in(&mut self, elapsed: Duration) {
        if self.config.quality & 127 != 2
            || self.last_adjusted.elapsed() < Duration::from_millis(2500)
        {
            return;
        }
        self.last_adjusted = Instant::now();
        let old = self.rate_factor;
        if elapsed > Duration::from_millis(150) {
            self.rate_factor = (old * 0.75).max(0.35);
        } else if elapsed < Duration::from_millis(20) {
            self.rate_factor = (old + 0.1).min(1.);
        }
        if (old - self.rate_factor).abs() > 0.01 {
            self.force_keyframe();
        }
    }
    pub fn next_frame(&mut self) -> io::Result<Option<Frame>> {
        let now = Instant::now();
        if now < self.next {
            return Ok(None);
        }
        if !desktop_active() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "inactive desktop",
            ));
        }
        if self.selection.is_some() || self.last_check.elapsed() > Duration::from_millis(500) {
            let list = monitors()?;
            self.position = self
                .selection
                .take()
                .filter(|&n| n < list.len())
                .or_else(|| list.iter().position(|m| m.name == self.monitor.name))
                .or_else(|| list.iter().position(|m| m.primary))
                .unwrap_or(0);
            self.count = list.len();
            if self.monitor != list[self.position] {
                self.monitor = list[self.position].clone();
                self.bitmap = None;
                self.encoder = None;
                self.gpu = None;
                self.gpu_attempted = false;
            }
            self.last_check = now;
        }
        let (w, h, fps, kbps) = self.config.format(self.area())?;
        self.next = now + Duration::from_secs_f64(1. / fps as f64);
        if !self.gpu_attempted {
            match Duplication::open(&self.monitor, self.config.hdr) {
                Ok(output) => self.gpu = Some(output),
                Err(e) if self.config.hdr => return Err(e),
                Err(_) => {}
            }
            self.gpu_attempted = true;
        }
        let repeat = self.config.remote_pointer
            || self.encoder.is_none()
            || self
                .last_sent
                .is_none_or(|t| t.elapsed() > Duration::from_secs(1));
        let full = if self.config.quality == 0 {
            self.config.full
        } else {
            self.config.quality & 128 != 0
        };
        if self.encoder.is_none() {
            self.encoder = Some(VideoEncoder::new(
                w,
                h,
                fps,
                ((kbps as f64 * self.rate_factor) as u32).max(500),
                self.config.hdr,
                full,
            )?);
        }
        let area = self.area();
        let image = if let Some(gpu) = &mut self.gpu {
            match gpu.read(w, h, repeat) {
                Ok(Some(image)) => Some(image),
                Ok(None) => return Ok(None),
                Err(e) if self.config.hdr => return Err(e),
                Err(_) => {
                    self.gpu = None;
                    None
                }
            }
        } else {
            None
        };
        let data = match image {
            Some(image) if self.config.hdr => hdr::encode(image, w as usize, h as usize, full),
            Some(image) if !self.config.remote_pointer && full => full_chroma(image),
            Some(image) if !self.config.remote_pointer => nv12(image, w as usize, h as usize),
            _ => {
                if self.bitmap.is_none() {
                    self.bitmap = Some(Bitmap::new(w, h)?);
                }
                self.bitmap
                    .as_mut()
                    .unwrap()
                    .read(area, self.config.remote_pointer, image, full)?
            }
        };
        let Some(mut frame) = self.encoder.as_mut().unwrap().encode(&data)? else {
            return Ok(None);
        };
        self.last_sent = Some(now);
        frame.a |= self.config.quality;
        frame.b = ((self.count as i32) << 8) | (self.position as i32 + 1);
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn format_preserves_aspect_and_validates_rates() {
        let area = Area {
            x: -1600,
            y: 0,
            width: 1600,
            height: 1200,
        };
        let desktop = VideoConfig::default();
        let mut game = VideoConfig {
            quality: 0,
            ..desktop
        };
        assert_eq!(game.format(area).unwrap(), (1440, 1080, 60, 20000));
        assert_eq!(desktop.format(area).unwrap(), (1600, 1200, 60, 11520));
        game.kbps = u32::MAX;
        assert!(game.format(area).is_err());
    }
}
