use super::{
    codec::{PADDING, VideoEncoder, size as raw_size},
    desktop_active,
    dxgi::GpuCapture,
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
    pub fps: u32,
    pub kbps: u32,
    pub hdr: bool,
    pub full: bool,
    pub remote_pointer: bool,
}
impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            fps: 60,
            kbps: 20000,
            hdr: false,
            full: false,
            remote_pointer: false,
        }
    }
}
impl VideoConfig {
    fn dimensions(self, area: Area) -> io::Result<(u32, u32)> {
        if !(1..=240).contains(&self.fps) || !(500..=500000).contains(&self.kbps) {
            return Err(invalid("invalid stream settings"));
        }
        let (w, h) = (area.width, area.height);
        // Only the currently captured display sets the encoded size. Preserve
        // the raw bounds for input and round odd dimensions down for 4:2:0.
        raw_size(w, h)?;
        Ok((w & !1, h & !1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub name: String,
    pub area: Area,
    pub primary: bool,
}
pub fn monitors() -> io::Result<Vec<Monitor>> {
    Ok(displays()?
        .into_iter()
        .map(|(_, display)| display)
        .collect())
}

pub(super) fn monitor_handle(target: &Monitor) -> io::Result<HMONITOR> {
    displays()?
        .into_iter()
        .find_map(|(handle, display)| (&display == target).then_some(handle))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "monitor disconnected"))
}

fn displays() -> io::Result<Vec<(HMONITOR, Monitor)>> {
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, arg: LPARAM) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
            let rect = info.monitorInfo.rcMonitor;
            let list = unsafe { &mut *(arg.0 as *mut Vec<(HMONITOR, Monitor)>) };
            if list.len() < 128 {
                let len = info
                    .szDevice
                    .iter()
                    .position(|&v| v == 0)
                    .unwrap_or(info.szDevice.len());
                list.push((
                    monitor,
                    Monitor {
                        name: String::from_utf16_lossy(&info.szDevice[..len]),
                        area: Area {
                            x: rect.left,
                            y: rect.top,
                            width: rect.right.saturating_sub(rect.left) as u32,
                            height: rect.bottom.saturating_sub(rect.top) as u32,
                        },
                        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    },
                ));
            }
        }
        BOOL(1)
    }
    let mut list = Vec::<(HMONITOR, Monitor)>::new();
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
        raw_size(width, height)?;
        // Allocate a whole number of DIB rows for the scaler's input padding.
        let pad_rows = PADDING.div_ceil(width as usize * 4) as i32;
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
                    biHeight: -(height as i32 + pad_rows),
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
            Ok(this)
        }
    }
    fn read(&mut self, area: Area, pointer: bool, desktop: Option<&[u8]>) -> io::Result<&[u8]> {
        unsafe {
            let (w, h) = (self.width as i32, self.height as i32);
            let bytes = (self.width * self.height * 4) as usize;
            if let Some(data) = desktop {
                if data.len() < bytes {
                    return Err(invalid("invalid desktop size"));
                }
                ptr::copy_nonoverlapping(data.as_ptr(), self.pixels, bytes);
            } else {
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
                    let x = info.ptScreenPos.x - area.x - icon.xHotspot as i32;
                    let y = info.ptScreenPos.y - area.y - icon.yHotspot as i32;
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
            ptr::write_bytes(self.pixels.add(bytes), 0, PADDING);
            Ok(slice::from_raw_parts(self.pixels, bytes + PADDING))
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

/// Keep GPU pixels untouched. Composite the remote pointer on a separate SDR DIB or
/// packed HDR buffer so repeating a static frame never leaves a cursor trail.
#[derive(Default)]
struct Surfaces {
    gpu: Option<GpuCapture>,
    wgc_failed: bool,
    bitmap: Option<Bitmap>,
    hdr_overlay: Vec<u8>,
    probe_after: Option<Instant>,
}

impl Surfaces {
    fn read(
        &mut self,
        monitor: &Monitor,
        config: VideoConfig,
        repeat: bool,
        pinned: bool,
    ) -> io::Result<Option<&[u8]>> {
        if self.gpu.is_none() && self.probe_after.is_none_or(|t| Instant::now() >= t) {
            match GpuCapture::open(monitor, config.hdr, !self.wgc_failed) {
                Ok(output) => {
                    self.gpu = Some(output);
                    self.probe_after = None;
                    if !config.remote_pointer || config.hdr {
                        self.bitmap = None;
                    }
                }
                Err(e) if config.hdr => return Err(e),
                Err(_) => self.probe_after = Some(Instant::now() + Duration::from_secs(3)),
            }
        }
        let pointer = config.remote_pointer;
        let image = if let Some(gpu) = self.gpu.as_mut() {
            let timeout = (1000 / config.fps).clamp(1, 30);
            let wgc = gpu.using_wgc();
            let image = match gpu.read(timeout, repeat) {
                Ok(Some(image)) => image,
                Ok(None) => return Ok(None),
                Err(e) => {
                    self.wgc_failed |= wgc;
                    return Err(e);
                }
            };
            if !pointer {
                return Ok(Some(image));
            }
            if config.hdr {
                // GDI DrawIconEx would interpret packed 10-bit PQ as BGRA.
                let mut info = CURSORINFO {
                    cbSize: size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                if unsafe { GetCursorInfo(&mut info) }.is_ok()
                    && info.flags == CURSOR_SHOWING
                    && let Some(icon) = super::cursor_bitmap(info.hCursor.0 as usize)
                {
                    self.hdr_overlay.resize(image.len(), 0);
                    self.hdr_overlay.copy_from_slice(image);
                    super::hdr::draw_pointer(
                        &mut self.hdr_overlay,
                        monitor.area,
                        info.ptScreenPos.x,
                        info.ptScreenPos.y,
                        &icon,
                    );
                    return Ok(Some(&self.hdr_overlay));
                }
                return Ok(Some(image));
            }
            Some(image)
        } else {
            // BitBlt uses virtual desktop coordinates, not a monitor handle.
            // Never use stale bounds after a pinned display is unplugged.
            if pinned && !monitors()?.contains(monitor) {
                return Err(io::Error::other("固定采集显示器已变化"));
            }
            None
        };
        let area = monitor.area;
        if self.bitmap.is_none() {
            self.bitmap = Some(Bitmap::new(area.width, area.height)?);
        }
        self.bitmap
            .as_mut()
            .unwrap()
            .read(area, pointer, image)
            .map(Some)
    }
}

fn choose_monitor(
    list: &[Monitor],
    pinned: Option<&str>,
    selection: Option<usize>,
    current: &str,
) -> io::Result<usize> {
    let named = |name: &str| list.iter().position(|m| m.name.eq_ignore_ascii_case(name));
    if let Some(name) = pinned {
        return named(name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "固定采集显示器已断开"));
    }
    selection
        .filter(|&n| n < list.len())
        .or_else(|| named(current))
        .or_else(|| list.iter().position(|m| m.primary))
        .or_else(|| (!list.is_empty()).then_some(0))
        .ok_or_else(|| io::Error::other("没有可用显示器"))
}

pub struct Capture {
    config: VideoConfig,
    monitor: Monitor,
    position: usize,
    count: usize,
    pinned: Option<String>,
    strict: bool,
    selection: Option<usize>,
    last_check: Option<Instant>,
    next: Instant,
    surfaces: Surfaces,
    encoder: Option<VideoEncoder>,
    last_sent: Option<Instant>,
    failures: u32,
}

impl Capture {
    pub fn new(config: VideoConfig) -> io::Result<Self> {
        Self::open(config, None)
    }

    /// Start directly on the assigned output. The primary display may have an
    /// unsupported encoding size, and must never be used for a sibling stream.
    pub fn new_pinned(config: VideoConfig, gdi: String) -> io::Result<Self> {
        Self::open(config, Some(gdi))
    }

    fn open(config: VideoConfig, pinned: Option<String>) -> io::Result<Self> {
        if !desktop_active() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "inactive desktop",
            ));
        }
        Self::from_displays(config, pinned, &monitors()?)
    }

    fn from_displays(
        config: VideoConfig,
        pinned: Option<String>,
        list: &[Monitor],
    ) -> io::Result<Self> {
        let position = choose_monitor(list, pinned.as_deref(), None, "")?;
        let monitor = list[position].clone();
        config.dimensions(monitor.area)?;
        let now = Instant::now();
        Ok(Self {
            config,
            monitor,
            position,
            count: list.len(),
            pinned,
            strict: false,
            selection: None,
            last_check: Some(now),
            next: now,
            surfaces: Surfaces::default(),
            encoder: None,
            last_sent: None,
            failures: 0,
        })
    }
    /// Only report a resolved output. A pending switch or a lost display has
    /// no safe input coordinates and cannot be offered as a free display.
    pub fn current_gdi(&self) -> Option<&str> {
        (self.last_check.is_some() && self.selection.is_none()).then_some(&self.monitor.name)
    }

    pub fn area(&self) -> Area {
        self.current_gdi()
            .map_or_else(Area::default, |_| self.monitor.area)
    }

    /// Freeze a normally switchable capture on its current output while
    /// sibling streams own other displays. A host pin always takes precedence.
    pub fn set_strict(&mut self, strict: bool) {
        if self.strict != strict {
            self.strict = strict;
            self.selection = None;
            self.last_check = None;
            self.next = Instant::now();
        }
    }
    pub fn update(&mut self, config: VideoConfig) {
        let old = self.config;
        if config == old {
            return;
        }
        self.config = config;
        if old.hdr != config.hdr {
            self.surfaces = Surfaces::default();
        }
        // Changing only cursor ownership must not reset the codec or capture.
        if old.fps != config.fps
            || old.kbps != config.kbps
            || old.full != config.full
            || old.hdr != config.hdr
        {
            self.encoder = None;
        }
        self.last_sent = None;
        self.next = Instant::now();
    }
    pub fn pin(&mut self, name: String) {
        if self.pinned.as_ref() != Some(&name) {
            self.pinned = Some(name);
            self.selection = None;
            self.last_check = None;
            self.next = Instant::now();
        }
    }
    pub fn select(&mut self, index: usize) {
        if index < 128 && self.pinned.is_none() && !self.strict {
            self.selection = Some(index);
            self.next = Instant::now();
        }
    }
    pub fn force_keyframe(&mut self) {
        if let Some(encoder) = &mut self.encoder {
            encoder.force_keyframe();
        }
        self.last_sent = None;
    }

    fn inspect(&mut self, now: Instant) -> io::Result<()> {
        self.resolve(&monitors()?, now)
    }

    fn resolve(&mut self, list: &[Monitor], now: Instant) -> io::Result<()> {
        self.last_check = None;
        let index = choose_monitor(
            list,
            self.pinned
                .as_deref()
                .or(self.strict.then_some(&self.monitor.name)),
            self.selection,
            &self.monitor.name,
        )?;
        self.selection = None;
        self.position = index;
        self.count = list.len();
        if self.monitor != list[index] {
            let area = list[index].area;
            if self.monitor.area.width != area.width || self.monitor.area.height != area.height {
                self.encoder = None;
            }
            self.monitor = list[index].clone();
            self.surfaces = Surfaces::default();
            self.force_keyframe();
        }
        self.last_check = Some(now);
        Ok(())
    }

    // A topology change invalidates DXGI and any saved GDI bounds. Resolve the
    // original selection again before trying either backend on the next tick.
    fn retry(&mut self, failure: io::Error, delay_ms: u64) -> io::Result<Option<Frame>> {
        self.last_check = None;
        self.failures += 1;
        if self.failures > 50 || failure.kind() == io::ErrorKind::Unsupported {
            return Err(failure);
        }
        // A WGC session may open successfully but never deliver a texture.
        // Retry this output with duplication until the monitor or HDR mode changes.
        self.surfaces = Surfaces {
            wgc_failed: self.surfaces.wgc_failed,
            ..Default::default()
        };
        self.next = Instant::now() + Duration::from_millis(delay_ms);
        self.force_keyframe();
        Ok(None)
    }

    pub fn next_frame(&mut self) -> io::Result<Option<Frame>> {
        let now = Instant::now();
        if now < self.next {
            return Ok(None);
        }
        if !desktop_active() {
            return self.retry(
                io::Error::new(io::ErrorKind::PermissionDenied, "inactive desktop"),
                100,
            );
        }
        if (self.selection.is_some()
            || self
                .last_check
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(500)))
            && let Err(e) = self.inspect(now)
        {
            return self.retry(e, 120);
        }
        let area = self.monitor.area;
        let config = self.config;
        let (w, h) = config.dimensions(area)?;
        // Accumulate deadlines to avoid losing the scheduler's rounding error
        // every frame. An overload can catch up by at most one frame.
        let period = Duration::from_secs_f64(1. / f64::from(config.fps));
        self.next = (self.next + period).max(now);
        let repeat = config.remote_pointer
            || self.encoder.is_none()
            || self
                .last_sent
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        let image = match self.surfaces.read(
            &self.monitor,
            config,
            repeat,
            self.pinned.is_some() || self.strict,
        ) {
            Ok(Some(image)) => image,
            Ok(None) => return Ok(None),
            Err(e) => return self.retry(e, 100),
        };
        self.failures = 0;
        if self.encoder.is_none() {
            self.encoder = Some(VideoEncoder::new(
                w,
                h,
                config.fps,
                config.kbps,
                config.hdr,
                config.full,
            )?);
        }
        let Some(mut frame) =
            self.encoder
                .as_mut()
                .unwrap()
                .encode(image, area.width, area.height)?
        else {
            return Ok(None);
        };
        self.last_sent = Some(Instant::now());
        frame.b = ((self.count as i32) << 8) | (self.position as i32 + 1);
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stream_dimensions_follow_the_selected_display_across_mode_changes() {
        let area = Area {
            x: -1600,
            y: 0,
            width: 1600,
            height: 1200,
        };
        let config = VideoConfig::default();
        assert_eq!((config.fps, config.kbps), (60, 20000));
        assert!(!config.remote_pointer);
        assert_eq!(config.dimensions(area).unwrap(), (1600, 1200));
        for (width, height) in [(1024, 640), (3840, 2160), (1440, 2560), (1365, 769)] {
            let selected = Area {
                width,
                height,
                ..area
            };
            let changed = VideoConfig {
                kbps: 8000,
                ..config
            };
            let expected = (width & !1, height & !1);
            assert_eq!(config.dimensions(selected).unwrap(), expected);
            assert_eq!(changed.dimensions(selected).unwrap(), expected);
        }
    }

    #[test]
    fn decoder_tracks_new_native_size_on_the_same_stream() -> io::Result<()> {
        let config = VideoConfig::default();
        let mut decoder = crate::Decoder::new();
        // A synthetic desktop exercises codec reconfiguration without changing
        // the running system's display mode or capturing its contents.
        for (width, height) in [(1024, 640), (2048, 1152), (720, 1280)] {
            let area = Area {
                width,
                height,
                ..Default::default()
            };
            let (w, h) = config.dimensions(area)?;
            let mut encoder = VideoEncoder::new(w, h, config.fps, config.kbps, false, false)?;
            let pixels = vec![80; raw_size(width, height)? + PADDING];
            let mut decoded = None;
            for _ in 0..8 {
                if let Some(frame) = encoder.encode(&pixels, width, height)?
                    && let Some(pic) = decoder.decode(&frame)?
                {
                    decoded = Some((pic.width, pic.height));
                    break;
                }
            }
            assert_eq!(decoded, Some((width, height)));
        }
        Ok(())
    }

    #[test]
    fn invalid_capture_size_and_rate_are_rejected() {
        let mut config = VideoConfig::default();
        let area = Area {
            width: 1600,
            height: 1200,
            ..Default::default()
        };
        assert!(config.dimensions(Area::default()).is_err());
        let huge = Area {
            width: 8192,
            height: 8192,
            ..area
        };
        assert!(config.dimensions(huge).is_err());
        config.kbps = u32::MAX;
        assert!(config.dimensions(area).is_err());
        config.kbps = 20000;
        config.fps = 0;
        assert!(config.dimensions(area).is_err());
    }

    #[test]
    fn pin_never_falls_back_to_primary() {
        let named = |name: &str, primary| Monitor {
            name: name.into(),
            area: Area::default(),
            primary,
        };
        let list = [named("DisplayA", true), named("DisplayB", false)];
        assert_eq!(
            choose_monitor(&list, Some("displayb"), Some(0), "DisplayA").unwrap(),
            1
        );
        assert!(choose_monitor(&list[..1], Some("DisplayB"), None, "DisplayB").is_err());
        assert_eq!(
            choose_monitor(&list[..1], None, None, "DisplayB").unwrap(),
            0
        );
        assert_eq!(choose_monitor(&list, None, Some(1), "DisplayA").unwrap(), 1);
    }

    fn pair() -> [Monitor; 2] {
        ["DisplayA", "DisplayB"].map(|name| {
            let primary = name == "DisplayA";
            Monitor {
                name: name.into(),
                area: Area {
                    x: if primary { 0 } else { -1920 },
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                primary,
            }
        })
    }

    #[test]
    fn pinned_stream_starts_on_secondary_and_survives_index_changes() -> io::Result<()> {
        let [mut a, b] = pair();
        a.area.width = 0; // Unsupported primary must not prevent a secondary stream.
        let mut capture = Capture::from_displays(
            VideoConfig::default(),
            Some("displayb".into()),
            &[a.clone(), b.clone()],
        )?;
        assert_eq!(capture.current_gdi(), Some("DisplayB"));
        assert_eq!(capture.area(), b.area);
        assert_eq!(capture.position, 1);
        capture.set_strict(true);
        capture.set_strict(false);
        capture.select(0);
        assert!(
            capture
                .resolve(std::slice::from_ref(&a), Instant::now())
                .is_err()
        );
        assert_eq!(capture.current_gdi(), None);
        assert_eq!(capture.area(), Area::default());
        capture.resolve(&[b.clone(), a], Instant::now())?;
        assert_eq!(capture.position, 0);
        assert_eq!(capture.area(), b.area);
        Ok(())
    }

    #[test]
    fn concurrent_capture_cancels_pending_switch_and_disallows_fallback() -> io::Result<()> {
        let list = pair();
        let mut capture = Capture::from_displays(VideoConfig::default(), None, &list)?;
        capture.select(1);
        assert_eq!(capture.current_gdi(), None);
        assert_eq!(capture.area(), Area::default());
        capture.set_strict(true);
        capture.select(1);
        capture.resolve(&list, Instant::now())?;
        assert_eq!(capture.current_gdi(), Some("DisplayA"));
        assert!(capture.resolve(&list[1..], Instant::now()).is_err());
        assert_eq!(capture.current_gdi(), None);
        capture.set_strict(false);
        capture.resolve(&list[1..], Instant::now())?;
        assert_eq!(capture.current_gdi(), Some("DisplayB"));
        Ok(())
    }
}
