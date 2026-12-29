//! Opus multistream, 48 kHz interleaved float, 10 ms per packet.
use super::{Frame, Op, invalid};
use rusty_opus::{
    Application,
    multistream::{ChannelLayout, OpusMSDecoder, OpusMSEncoder},
};
use std::io;

pub(crate) const SAMPLES: usize = 480;

fn layout(channels: u32) -> io::Result<ChannelLayout> {
    if !matches!(channels, 2 | 6 | 8) {
        return Err(invalid("unsupported speaker layout"));
    }
    ChannelLayout::surround(channels as usize, 1).map_err(io::Error::other)
}

pub struct OpusSource {
    codec: OpusMSEncoder,
    reorder: Vec<u8>,
    scratch: Vec<f32>,
}
impl OpusSource {
    pub fn new(channels: u32) -> io::Result<Self> {
        let layout = layout(channels)?;
        let mut codec =
            OpusMSEncoder::new(48000, channels as usize, 1, Application::RestrictedLowDelay)
                .map_err(io::Error::other)?;
        codec.set_bitrate(match channels {
            2 => 96000,
            6 => 256000,
            _ => 450000,
        });
        Ok(Self {
            codec,
            reorder: layout.mapping,
            scratch: vec![0.; SAMPLES * channels as usize],
        })
    }
    pub fn encode(&mut self, pcm: &[f32]) -> io::Result<Frame> {
        let n = self.reorder.len();
        if pcm.len() != SAMPLES * n {
            return Err(invalid("expected 10 ms of PCM"));
        }
        // The session uses the discrete Windows channel order. Undo the encoder's
        // Vorbis mapping so the payload matches the original identity map.
        for (out, input) in self.scratch.chunks_exact_mut(n).zip(pcm.chunks_exact(n)) {
            for (slot, &mapped) in out.iter_mut().zip(&self.reorder) {
                *slot = input[mapped as usize];
            }
        }
        let data = self
            .codec
            .encode(&self.scratch, SAMPLES)
            .map_err(io::Error::other)?;
        if data.is_empty() || data.len() > Op::Audio.max_len() {
            return Err(invalid("invalid audio packet"));
        }
        Ok(Frame::new(Op::Audio, n as i32, 0, data))
    }
}

pub struct OpusSink {
    codec: OpusMSDecoder,
    channels: usize,
    pcm: Vec<f32>,
}
impl OpusSink {
    pub fn new(channels: u32) -> io::Result<Self> {
        let mut layout = layout(channels)?;
        layout.mapping = (0..channels as u8).collect();
        let codec = OpusMSDecoder::with_layout(48000, layout).map_err(io::Error::other)?;
        Ok(Self {
            codec,
            channels: channels as usize,
            pcm: vec![0.; SAMPLES * channels as usize],
        })
    }
    pub fn decode(&mut self, packet: &Frame) -> io::Result<&[f32]> {
        if packet.op != Op::Audio
            || packet.a as usize != self.channels
            || packet.data.is_empty()
            || packet.data.len() > Op::Audio.max_len()
        {
            return Err(invalid("invalid audio packet"));
        }
        let n = self
            .codec
            .decode(&packet.data, SAMPLES, &mut self.pcm)
            .map_err(io::Error::other)?;
        if n != SAMPLES {
            return Err(invalid("unexpected Opus sample count"));
        }
        Ok(&self.pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multichannel_roundtrip() {
        for n in [2, 6, 8] {
            let mut source = OpusSource::new(n).unwrap();
            let mut sink = OpusSink::new(n).unwrap();
            let pcm = (0..SAMPLES * n as usize)
                .map(|i| ((i / (n as usize)) as f32 * 0.06283185).sin() * 0.25)
                .collect::<Vec<_>>();
            assert!(source.encode(&pcm[1..]).is_err());
            let packet = source.encode(&pcm).unwrap();
            let result = sink.decode(&packet).unwrap();
            for i in 0..n as usize {
                assert!(
                    result[i..]
                        .iter()
                        .step_by(n as usize)
                        .any(|x| x.abs() > 0.02)
                );
            }
        }
        assert!(OpusSource::new(7).is_err());
    }
}
