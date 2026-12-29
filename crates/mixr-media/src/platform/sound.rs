//! WASAPI shared-mode loopback only. The microphone is never opened.
use super::Apartment;
use crate::{Frame, OpusSink, OpusSource, audio::SAMPLES, invalid};
use std::{io, ptr, slice};
use windows::Win32::{
    Media::{
        Audio::*, KernelStreaming::WAVE_FORMAT_EXTENSIBLE,
        Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    },
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
};

struct Endpoint {
    client: IAudioClient,
    capacity: u32,
    _com: Apartment,
}

impl Endpoint {
    fn open(channels: u32, capture: bool) -> io::Result<Self> {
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
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
            | if capture {
                AUDCLNT_STREAMFLAGS_LOOPBACK
            } else {
                0
            };
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)
                    .map_err(io::Error::other)?;
            let device = devices
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(io::Error::other)?;
            let client: IAudioClient = device
                .Activate(CLSCTX_INPROC_SERVER, None)
                .map_err(io::Error::other)?;
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    flags,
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
                _com: com,
            })
        }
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
}
impl AudioCapture {
    pub fn new(channels: u32) -> io::Result<Self> {
        let source = OpusSource::new(channels)?;
        let endpoint = Endpoint::open(channels, true)?;
        let capture = unsafe { endpoint.client.GetService() }.map_err(io::Error::other)?;
        unsafe { endpoint.client.Start() }.map_err(io::Error::other)?;
        Ok(Self {
            capture,
            endpoint,
            channels: channels as usize,
            source,
            pending: vec![],
        })
    }
    pub fn next_frame(&mut self) -> io::Result<Option<Frame>> {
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
        let sink = OpusSink::new(channels)?;
        let endpoint = Endpoint::open(channels, false)?;
        let render = unsafe { endpoint.client.GetService() }.map_err(io::Error::other)?;
        unsafe { endpoint.client.Start() }.map_err(io::Error::other)?;
        Ok(Self {
            render,
            endpoint,
            sink,
        })
    }
    pub fn play(&mut self, packet: &Frame) -> io::Result<()> {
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
