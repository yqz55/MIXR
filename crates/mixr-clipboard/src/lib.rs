//! Per-session clipboard change tracking and cursor observations.
//! Callers gate incoming writes and outgoing observations on session rights.
mod cursor;
use arboard::ImageData;
pub use cursor::{Cursor, decode_cursor};
use image::{
    ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, Limits, codecs::png::PngEncoder,
};
use mixr_media::{Frame, Op};
use mixr_transfer::records::{Clipboard as Record, ClipboardFormat};
use prost::Message;
use std::{
    borrow::Cow,
    io,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber;

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}
fn dimensions(w: u32, h: u32) -> bool {
    (1..=8192).contains(&w) && (1..=8192).contains(&h) && w * h <= 16_000_000
}
fn text_allowed(text: &str) -> bool {
    !text.is_empty() && !text.contains('\0') && text.encode_utf16().count() <= 1024 * 1024
}

enum Content {
    Text(String),
    Image(ImageData<'static>),
}
fn parse(frame: &Frame) -> io::Result<Content> {
    if frame.op != Op::Clipboard || frame.data.len() > Op::Clipboard.max_len() {
        return Err(invalid("invalid clipboard payload"));
    }
    let record =
        Record::decode(frame.data.as_slice()).map_err(|_| invalid("invalid clipboard record"))?;
    if record.compress || !record.special_name.is_empty() || record.content.is_empty() {
        return Err(invalid("invalid clipboard fields"));
    }
    match ClipboardFormat::try_from(record.format).ok() {
        Some(ClipboardFormat::Text) => {
            let text =
                String::from_utf8(record.content).map_err(|_| invalid("invalid clipboard text"))?;
            if !text_allowed(&text) {
                return Err(invalid("invalid clipboard text"));
            }
            Ok(Content::Text(text))
        }
        Some(ClipboardFormat::ImagePng) => {
            let (w, h) = (record.width as u32, record.height as u32);
            let bytes = &record.content;
            if !dimensions(w, h)
                || bytes.len() < 32
                || &bytes[..8] != b"\x89PNG\r\n\x1a\n"
                || &bytes[12..16] != b"IHDR"
                || bytes[16..20] != w.to_be_bytes()
                || bytes[20..24] != h.to_be_bytes()
            {
                return Err(invalid("invalid clipboard PNG header"));
            }
            let mut reader = ImageReader::with_format(io::Cursor::new(bytes), ImageFormat::Png);
            let mut limits = Limits::default();
            limits.max_image_width = Some(w);
            limits.max_image_height = Some(h);
            limits.max_alloc = Some(128 * 1024 * 1024);
            reader.limits(limits);
            let rgba = reader
                .decode()
                .map_err(|_| invalid("invalid clipboard PNG"))?
                .into_rgba8();
            if rgba.dimensions() != (w, h) {
                return Err(invalid("unexpected PNG bounds"));
            }
            Ok(Content::Image(ImageData {
                width: w as usize,
                height: h as usize,
                bytes: Cow::Owned(rgba.into_raw()),
            }))
        }
        _ => Err(invalid("unsupported clipboard format")),
    }
}

fn image_record(image: ImageData<'_>) -> Option<Record> {
    let (w, h) = (
        u32::try_from(image.width).ok()?,
        u32::try_from(image.height).ok()?,
    );
    if !dimensions(w, h) || image.bytes.len() != w as usize * h as usize * 4 {
        return None;
    }
    let mut data = vec![];
    PngEncoder::new(&mut data)
        .write_image(&image.bytes, w, h, ExtendedColorType::Rgba8)
        .ok()?;
    Some(Record {
        content: data,
        width: w as i32,
        height: h as i32,
        format: ClipboardFormat::ImagePng as i32,
        ..Default::default()
    })
}
fn publish(record: Record) -> Option<Frame> {
    if record.encoded_len() > Op::Clipboard.max_len() {
        return None;
    }
    Some(Frame::new(Op::Clipboard, 0, 0, record.encode_to_vec()))
}
fn read_local() -> Option<Frame> {
    let mut board = arboard::Clipboard::new().ok()?;
    let record = if let Ok(text) = board.get_text() {
        if !text_allowed(&text) {
            return None;
        }
        Record {
            content: text.into_bytes(),
            ..Default::default()
        }
    } else {
        image_record(board.get_image().ok()?)?
    };
    publish(record)
}

#[derive(Default)]
struct Changes(Option<u32>);
impl Changes {
    fn update(&mut self, enabled: bool, now: u32) -> bool {
        if !enabled || now == 0 {
            self.0 = None;
            return false;
        }
        self.0.replace(now).is_some_and(|last| last != now)
    }
}

#[derive(Default)]
pub struct Clipboard {
    changes: Changes,
    checked: Option<Instant>,
}
impl Clipboard {
    /// Snapshot the sequence on activation, not the existing contents.
    pub fn poll(&mut self, enabled: bool) -> Option<Frame> {
        if !enabled {
            self.checked = None;
            self.changes.update(false, 0);
            return None;
        }
        if self
            .checked
            .is_some_and(|t| t.elapsed() < Duration::from_millis(200))
        {
            return None;
        }
        self.checked = Some(Instant::now());
        let id = sequence();
        if !self.changes.update(true, id) {
            return None;
        }
        let frame = read_local()?;
        (sequence() == id).then_some(frame)
    }
    pub fn apply(&mut self, frame: &Frame) -> io::Result<()> {
        let content = parse(frame)?;
        let mut board = match arboard::Clipboard::new() {
            Ok(board) => board,
            Err(arboard::Error::ClipboardOccupied) => return Ok(()),
            Err(e) => return Err(io::Error::other(e)),
        };
        let written = match content {
            Content::Text(text) => board.set_text(text),
            Content::Image(image) => board.set_image(image),
        };
        if matches!(written, Err(arboard::Error::ClipboardOccupied)) {
            return Ok(());
        }
        written.map_err(io::Error::other)?;
        drop(board);
        self.changes.update(true, sequence());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_replay_on_activation_or_permission_change() {
        let mut state = Changes::default();
        assert!(!state.update(true, 32));
        assert!(!state.update(true, 32));
        assert!(state.update(true, 33));
        assert!(!state.update(false, 34));
        assert!(!state.update(true, 35));
        assert!(state.update(true, 36));
        assert!(!state.update(true, 0));
        assert!(!state.update(true, 37));
    }
    #[test]
    fn bounded_text_and_format() {
        let record = Record {
            content: "文档".as_bytes().to_vec(),
            ..Default::default()
        };
        assert!(
            matches!(parse(&publish(record.clone()).unwrap()),Ok(Content::Text(s)) if s=="文档")
        );
        for bad in [
            Record {
                format: 1,
                ..record.clone()
            },
            Record {
                content: vec![255],
                ..record.clone()
            },
            Record {
                compress: true,
                ..record.clone()
            },
            Record {
                special_name: "html".into(),
                ..record.clone()
            },
            Record {
                content: vec![0],
                ..record.clone()
            },
            Record {
                content: vec![65; 1_048_577],
                ..record.clone()
            },
        ] {
            assert!(parse(&publish(bad).unwrap()).is_err());
        }
    }
    #[test]
    fn png_bounds_and_roundtrip() {
        let pixels = [9, 4, 18, 255, 3, 5, 0, 23];
        let mut record = image_record(ImageData {
            width: 2,
            height: 1,
            bytes: Cow::Borrowed(&pixels),
        })
        .unwrap();
        let frame = publish(record.clone()).unwrap();
        assert!(matches!(parse(&frame),Ok(Content::Image(image)) if image.bytes.as_ref()==pixels));
        record.width = 4;
        assert!(parse(&publish(record.clone()).unwrap()).is_err());
        record.width = 2;
        record.content.truncate(33);
        assert!(parse(&publish(record).unwrap()).is_err());
        assert!(!dimensions(8192, 8192));
    }
}
