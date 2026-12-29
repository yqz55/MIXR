//! Packed Moonlight input records. Sizes and coordinates are network order,
//! event identifiers are little endian. See third party protocol notices.
use super::{Frame, Op, invalid};
use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Absolute(i16, i16),
    Relative(i16, i16),
    /// Left, middle, right, X1, X2 are 1 through 5. True for a press.
    Button(u8, bool),
    /// Signed scroll units, horizontal flag.
    Wheel(i16, bool),
    /// Virtual key, extended key flag, press.
    Key(u8, bool, bool),
}

impl Input {
    pub fn frame(self) -> io::Result<Frame> {
        let mut data = vec![0u8; 8];
        let mut short = |n: i16| data.extend_from_slice(&n.to_be_bytes());
        let code: u32 = match self {
            Self::Absolute(x, y) if x >= 0 && y >= 0 => {
                for n in [x, y, 0, 32767, 32767] {
                    short(n);
                }
                5
            }
            Self::Relative(x, y) if x.unsigned_abs() <= 10000 && y.unsigned_abs() <= 10000 => {
                short(x);
                short(y);
                7
            }
            Self::Button(n @ 1..=5, pressed) => {
                data.push(n);
                if pressed { 8 } else { 9 }
            }
            Self::Wheel(n, horizontal) => {
                short(n);
                if horizontal {
                    0x55000001
                } else {
                    short(n);
                    short(0);
                    10
                }
            }
            Self::Key(k @ 8..=254, extended, pressed) => {
                data.extend_from_slice(&[extended as u8, k, 0x80, 0, 0, 0]);
                if pressed { 3 } else { 4 }
            }
            _ => return Err(invalid("invalid input event")),
        };
        let len = data.len() as u32 - 4;
        data[..4].copy_from_slice(&len.to_be_bytes());
        data[4..8].copy_from_slice(&code.to_le_bytes());
        Ok(Frame::new(Op::Input, 0, 0, data))
    }

    pub fn parse(data: &[u8]) -> io::Result<Self> {
        if !(8..=32).contains(&data.len())
            || u32::from_be_bytes(data[..4].try_into().unwrap()) != data.len() as u32 - 4
        {
            return Err(invalid("invalid input size"));
        }
        let code = u32::from_le_bytes(data[4..8].try_into().unwrap());
        let short = |i| i16::from_be_bytes([data[i], data[i + 1]]);
        let event = match (code, data.len()) {
            (5, 18)
                if short(8) >= 0 && short(10) >= 0 && short(14) == 32767 && short(16) == 32767 =>
            {
                Self::Absolute(short(8), short(10))
            }
            (7, 12) if short(8).unsigned_abs() <= 10000 && short(10).unsigned_abs() <= 10000 => {
                Self::Relative(short(8), short(10))
            }
            (8 | 9, 9) if (1..=5).contains(&data[8]) => Self::Button(data[8], code == 8),
            (10, 14) | (0x55000001, 10) => Self::Wheel(short(8), code != 10),
            (3 | 4, 14) if data[10] == 128 && data[8] <= 1 && (8..=254).contains(&data[9]) => {
                Self::Key(data[9], data[8] != 0, code == 3)
            }
            _ => return Err(invalid("invalid input record")),
        };
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_roundtrip() {
        for event in [
            Input::Key(65, true, true),
            Input::Key(65, false, false),
            Input::Relative(51, -10000),
            Input::Absolute(32767, 0),
            Input::Button(1, true),
            Input::Button(5, false),
            Input::Wheel(-120, false),
            Input::Wheel(120, true),
        ] {
            let data = event.frame().unwrap().data;
            assert_eq!(event, Input::parse(&data).unwrap());
            for n in 0..data.len() {
                assert!(Input::parse(&data[..n]).is_err());
            }
        }
        assert_eq!(
            Input::Key(65, true, true).frame().unwrap().data,
            [0, 0, 0, 10, 3, 0, 0, 0, 1, 65, 128, 0, 0, 0]
        );
        for event in [
            Input::Relative(i16::MIN, 0),
            Input::Absolute(0, -1),
            Input::Key(255, false, true),
            Input::Button(0, true),
        ] {
            assert!(event.frame().is_err());
        }
    }
}
