//! WASAPI shared mode. Desktop audio and opt-in microphone forwarding use
//! separate devices, clients and codecs. Only desktop capture uses loopback.
mod cable;
mod names;
mod routing;
pub use cable::ensure_cable_endpoints;
pub use names::{localize_virtual_audio, reset_virtual_audio_names};
pub use routing::{AudioInstallGuard, AudioRouting};

use super::Apartment;
use crate::{Frame, OpusSink, OpusSource, audio::SAMPLES, invalid};
use std::{
    io, ptr, slice,
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::{
        Audio::*, KernelStreaming::WAVE_FORMAT_EXTENSIBLE,
        Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    },
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
};

/// Read or adjust the current default output. Muting leaves the device's
/// previous scalar intact. The caller may revoke a queued request while COM
/// is resolving the device, so recheck permission before touching its level.
pub fn output_volume(
    requested: Option<u8>,
    authorized: impl Fn() -> bool,
) -> io::Result<(u8, bool)> {
    if requested.is_some_and(|v| v > 100) {
        return Err(invalid("output volume outside 0–100"));
    }
    let check = || {
        if authorized() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        }
    };
    check()?;
    let _com = Apartment::init()?;
    // Keep a late slider command from unmuting an output leased by a stream.
    let _gate = requested.map(|_| routing::volume_write()).transpose()?;
    unsafe {
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
                .map_err(io::Error::other)?;
        let device = devices
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(io::Error::other)?;
        let volume: Endpoints::IAudioEndpointVolume = device
            .Activate(CLSCTX_INPROC_SERVER, None)
            .map_err(io::Error::other)?;
        check()?;
        if let Some(level) = requested {
            if level != 0 {
                volume
                    .SetMasterVolumeLevelScalar(f32::from(level) / 100., ptr::null())
                    .map_err(io::Error::other)?;
                check()?;
            }
            volume
                .SetMute(level == 0, ptr::null())
                .map_err(io::Error::other)?;
        }
        check()?;
        let scalar = volume
            .GetMasterVolumeLevelScalar()
            .map_err(io::Error::other)?;
        let muted = volume.GetMute().map_err(io::Error::other)?.as_bool();
        Ok(((scalar.clamp(0., 1.) * 100.).round() as u8, muted))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Desktop,
    Speakers,
    Microphone,
    Cable,
}

impl Route {
    fn flags(self) -> u32 {
        let shared = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if self == Self::Desktop {
            shared | AUDCLNT_STREAMFLAGS_LOOPBACK
        } else {
            shared
        }
    }
}

struct Endpoint {
    client: IAudioClient,
    capacity: u32,
    cable: Option<cable::Monitor>,
    device_id: String,
    devices: IMMDeviceEnumerator,
    lease: Option<routing::Lease>,
    last_check: Instant,
    _com: Apartment,
}

impl Endpoint {
    fn open(channels: u32, route: Route) -> io::Result<Self> {
        let mask = match channels {
            2 => 0x3,
            6 => 0x3f,
            8 => 0x63f,
            _ => return Err(invalid("unsupported speaker layout")),
        };
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                nChannels: channels as u16,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 48000 * channels * 4,
                nBlockAlign: channels as u16 * 4,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 32,
            },
            dwChannelMask: mask,
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        };
        let com = Apartment::init()?;
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
                    .map_err(io::Error::other)?;
            let (device, cable) = match route {
                Route::Cable => {
                    let (device, monitor) = cable::Monitor::open(devices.clone())?;
                    (device, Some(monitor))
                }
                Route::Microphone => (cable::microphone(&devices)?, None),
                Route::Desktop | Route::Speakers => {
                    let device = devices
                        .GetDefaultAudioEndpoint(eRender, eConsole)
                        .map_err(io::Error::other)?;
                    if cable::is_cable(&device)? {
                        return Err(invalid(
                            "请将默认播放设备改为扬声器或耳机，避免回传麦克风声音",
                        ));
                    }
                    (device, None)
                }
            };
            let client: IAudioClient = device
                .Activate(CLSCTX_INPROC_SERVER, None)
                .map_err(io::Error::other)?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    route.flags(),
                    600000,
                    0,
                    &raw const format.Format,
                    None,
                )
                .map_err(io::Error::other)?;
            let capacity = client.GetBufferSize().map_err(io::Error::other)?;
            Ok(Self {
                client,
                capacity,
                cable,
                device_id: cable::device_id(&device)?,
                devices,
                lease: None,
                last_check: Instant::now(),
                _com: com,
            })
        }
    }

    fn check(&mut self, desktop: bool) -> io::Result<()> {
        if self.last_check.elapsed() < Duration::from_millis(300) {
            return Ok(());
        }
        self.last_check = Instant::now();
        if let Some(cable) = &mut self.cable {
            cable.check()?;
        }
        if let Some(lease) = &self.lease {
            lease.check(&self.devices)?;
        } else if desktop {
            // WASAPI clients stay bound to the device they originally opened.
            let current = unsafe { self.devices.GetDefaultAudioEndpoint(eRender, eConsole) }
                .map_err(io::Error::other)?;
            if cable::device_id(&current)? != self.device_id {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "默认播放设备已切换",
                ));
            }
        }
        Ok(())
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

pub struct AudioCapture {
    capture: IAudioCaptureClient,
    endpoint: Endpoint,
    channels: usize,
    source: OpusSource,
    pending: Vec<f32>,
    desktop: bool,
}
impl AudioCapture {
    pub fn new(channels: u32) -> io::Result<Self> {
        Self::open(channels, Route::Desktop)
    }

    /// The default shared-mode loopback taps the mix before endpoint mute.
    /// Start capture first, so a codec or WASAPI failure cannot silence the PC.
    pub fn listen_only(channels: u32, authorized: impl Fn() -> bool) -> io::Result<Self> {
        let mut stream = Self::new(channels)?;
        let endpoint = &mut stream.endpoint;
        endpoint.lease = Some(routing::Lease::mute(
            &endpoint.devices,
            &endpoint.device_id,
            authorized,
        )?);
        Ok(stream)
    }

    /// Open only after the current local session explicitly opted in.
    pub fn microphone() -> io::Result<Self> {
        Self::open(2, Route::Microphone)
    }

    fn open(channels: u32, route: Route) -> io::Result<Self> {
        let source = OpusSource::new(channels)?;
        let endpoint = Endpoint::open(channels, route)?;
        let capture = unsafe { endpoint.client.GetService() }.map_err(io::Error::other)?;
        unsafe { endpoint.client.Start() }.map_err(io::Error::other)?;
        Ok(Self {
            capture,
            endpoint,
            channels: channels as usize,
            source,
            pending: vec![],
            desktop: route == Route::Desktop,
        })
    }
    pub fn next_frame(&mut self) -> io::Result<Option<Frame>> {
        self.endpoint.check(self.desktop)?;
        let needed = SAMPLES * self.channels;
        while self.pending.len() < needed {
            unsafe {
                if self.capture.GetNextPacketSize().map_err(io::Error::other)? == 0 {
                    return Ok(None);
                }
                let (mut data, mut frames, mut flags) = (ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(io::Error::other)?;
                if frames == 0 {
                    return Ok(None);
                }
                if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                    self.pending.clear();
                }
                if frames <= self.endpoint.capacity && frames <= 48000 {
                    let n = frames as usize * self.channels;
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        self.pending.resize(self.pending.len() + n, 0.);
                    } else {
                        // The shared endpoint was initialized with 32-bit IEEE float samples.
                        self.pending
                            .extend_from_slice(slice::from_raw_parts(data.cast::<f32>(), n));
                    }
                }
                self.capture
                    .ReleaseBuffer(frames)
                    .map_err(io::Error::other)?;
            }
        }
        let packet = self.source.encode(&self.pending[..needed])?;
        self.pending.drain(..needed);
        Ok(Some(packet))
    }
}

pub struct AudioPlayer {
    render: IAudioRenderClient,
    endpoint: Endpoint,
    sink: OpusSink,
}
impl AudioPlayer {
    pub fn new(channels: u32) -> io::Result<Self> {
        Self::open(channels, Route::Speakers)
    }

    /// No fallback to an audible playback device on failure.
    pub fn virtual_microphone(authorized: impl Fn() -> bool) -> io::Result<Self> {
        let mut stream = Self::open(2, Route::Cable)?;
        let endpoint = &mut stream.endpoint;
        let target = endpoint
            .cable
            .as_ref()
            .expect("virtual microphone pair")
            .target()?;
        endpoint.lease = Some(routing::Lease::microphone(
            &endpoint.devices,
            &target,
            authorized,
        )?);
        Ok(stream)
    }

    fn open(channels: u32, route: Route) -> io::Result<Self> {
        let sink = OpusSink::new(channels)?;
        let endpoint = Endpoint::open(channels, route)?;
        let render = unsafe { endpoint.client.GetService() }.map_err(io::Error::other)?;
        unsafe { endpoint.client.Start() }.map_err(io::Error::other)?;
        Ok(Self {
            render,
            endpoint,
            sink,
        })
    }
    pub fn check(&mut self) -> io::Result<()> {
        self.endpoint.check(false)
    }
    pub fn play(&mut self, packet: &Frame) -> io::Result<()> {
        self.check()?;
        let pcm = self.sink.decode(packet)?;
        unsafe {
            let queued = self
                .endpoint
                .client
                .GetCurrentPadding()
                .map_err(io::Error::other)?;
            if queued > 4 * SAMPLES as u32
                || self.endpoint.capacity.saturating_sub(queued) < SAMPLES as u32
            {
                return Ok(());
            }
            let dest = self
                .render
                .GetBuffer(SAMPLES as u32)
                .map_err(io::Error::other)?;
            ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), dest, size_of_val(pcm));
            self.render
                .ReleaseBuffer(SAMPLES as u32, 0)
                .map_err(io::Error::other)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod volume_tests {
    use super::*;

    #[test]
    fn only_desktop_capture_uses_loopback() {
        for route in [
            Route::Microphone,
            Route::Cable,
            Route::Speakers,
            Route::Desktop,
        ] {
            assert_eq!(
                route.flags() & AUDCLNT_STREAMFLAGS_LOOPBACK != 0,
                route == Route::Desktop
            );
            assert_ne!(route.flags() & AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, 0);
        }
    }

    #[test]
    fn invalid_and_unauthorized_requests_stop_before_opening_audio() {
        assert_eq!(
            output_volume(Some(101), || panic!(
                "invalid levels must be rejected first"
            ))
            .unwrap_err()
            .kind(),
            io::ErrorKind::InvalidData
        );
        for level in [None, Some(0), Some(100)] {
            assert_eq!(
                output_volume(level, || false).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}
