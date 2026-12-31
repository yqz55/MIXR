use std::io::{self, ErrorKind::InvalidData, Read, Write};

const MAGIC: u32 = 0x0158_4D00;
pub const CHUNK_BYTES: usize = 128 * 1024;
pub const MAX_CURSOR_EDGE: usize = 256;

macro_rules! operations {
    ($($variant:ident = $id:literal => $max:expr),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub enum Op { $($variant = $id),+ }

        impl Op {
            pub const fn max_len(self) -> usize {
                match self { $(Self::$variant => $max),+ }
            }
        }

        impl TryFrom<u8> for Op {
            type Error = io::Error;
            fn try_from(id: u8) -> io::Result<Self> {
                match id {
                    $($id => Ok(Self::$variant)),+,
                    _ => Err(io::Error::new(InvalidData, "unknown MIXR frame")),
                }
            }
        }
    };
}

operations! {
    Ping = 1 => 0, Pong = 2 => 0, Rights = 3 => 0, Failure = 4 => 16384,
    Video = 10 => 16 * 1024 * 1024, Audio = 11 => 8192,
    Cursor = 12 => 5 * MAX_CURSOR_EDGE * MAX_CURSOR_EDGE + 128,
    Encoding = 13 => 512, Display = 14 => 0, DatagramOffer = 15 => 48,
    DatagramControl = 16 => 0, Reliable = 17 => 0, Notice = 18 => 2048,
    Input = 20 => 64, Gamepad = 21 => 64, Feedback = 22 => 64,
    Command = 23 => 0, Clipboard = 24 => 4 * 1024 * 1024, ReleaseInput = 25 => 0,
    List = 30 => 16384, Items = 31 => 512 * 1024, Fetch = 32 => 16384,
    Put = 33 => 16384, Chunk = 34 => CHUNK_BYTES + 64, Finish = 35 => 64,
    Receipt = 36 => 16384, Cancel = 37 => 64, MakeDirectory = 38 => 16384,
    FileEdit = 39 => 16384,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct Frame {
    pub op: Op,
    pub a: i32,
    pub b: i32,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new(op: Op, a: i32, b: i32, data: Vec<u8>) -> Self {
        Self { op, a, b, data }
    }
    pub fn control(op: Op, a: i32, b: i32) -> Self {
        Self::new(op, a, b, vec![])
    }
    pub fn read(source: &mut (impl Read + ?Sized)) -> io::Result<Self> {
        let mut header = [0u8; 16];
        source.read_exact(&mut header)?;
        let word = |i| i32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        if word(0) as u32 & !255 != MAGIC {
            return Err(io::Error::new(InvalidData, "unsupported MIXR framing"));
        }
        let op = Op::try_from(header[0])?;
        let length = word(12) as usize;
        if length > op.max_len() {
            return Err(io::Error::new(InvalidData, "oversized MIXR frame"));
        }
        let mut data = vec![0; length];
        source.read_exact(&mut data)?;
        Ok(Self::new(op, word(4), word(8), data))
    }
    /// Validated framing shared by the blocking file transport and the
    /// streaming writer, which keeps the payload in its original allocation.
    pub fn header(&self) -> io::Result<[u8; 16]> {
        if self.data.len() > self.op.max_len() {
            return Err(io::Error::new(InvalidData, "oversized MIXR frame"));
        }
        let mut header = [0; 16];
        for (chunk, word) in header.chunks_exact_mut(4).zip([
            MAGIC | self.op as u32,
            self.a as u32,
            self.b as u32,
            self.data.len() as u32,
        ]) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        Ok(header)
    }
    pub fn write(&self, dest: &mut (impl Write + ?Sized)) -> io::Result<()> {
        dest.write_all(&self.header()?)?;
        dest.write_all(&self.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_header_and_limits() {
        let frame = Frame::new(Op::Chunk, -1, 123, vec![1, 2]);
        let mut bytes = Vec::new();
        frame.write(&mut bytes).unwrap();
        assert_eq!(
            bytes,
            [
                34, 77, 88, 1, 255, 255, 255, 255, 123, 0, 0, 0, 2, 0, 0, 0, 1, 2
            ]
        );
        assert_eq!(Frame::read(&mut &bytes[..]).unwrap(), frame);
        for i in 0..bytes.len() {
            assert!(Frame::read(&mut &bytes[..i]).is_err());
        }
        for (i, byte) in [(0, 0), (0, 1), (1, 0), (3, 2), (15, 255)] {
            let mut bad = bytes.clone();
            bad[i] = byte;
            assert_eq!(Frame::read(&mut &bad[..]).unwrap_err().kind(), InvalidData);
        }
        let mut out = vec![];
        assert!(
            Frame::new(Op::Input, 0, 0, vec![0; 65])
                .write(&mut out)
                .is_err()
        );
        assert!(out.is_empty());
    }
}
