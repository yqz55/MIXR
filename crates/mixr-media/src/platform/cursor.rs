//! Snapshot an HCURSOR without changing the desktop or taking ownership of the
//! cursor. Only the temporary bitmaps returned by GetIconInfo belong to us.
use crate::MAX_CURSOR_EDGE;
use windows::{
    Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    core::PCWSTR,
};

// The order is part of the v2 wire format. Share it between the observer
// and the renderer, including peers without bitmap support.
const SYSTEM_CURSORS: [PCWSTR; 14] = [
    IDC_ARROW,
    IDC_IBEAM,
    IDC_WAIT,
    IDC_CROSS,
    IDC_UPARROW,
    IDC_SIZENWSE,
    IDC_SIZENESW,
    IDC_SIZEWE,
    IDC_SIZENS,
    IDC_SIZEALL,
    IDC_NO,
    IDC_HAND,
    IDC_APPSTARTING,
    IDC_HELP,
];
pub const CURSOR_COUNT: usize = SYSTEM_CURSORS.len();

/// Shared cursor handles must never be destroyed by the caller.
pub fn stock_cursor(shape: u32) -> usize {
    let name = SYSTEM_CURSORS
        .get(shape as usize)
        .copied()
        .unwrap_or(IDC_ARROW);
    unsafe { LoadCursorW(None, name) }.map_or(0, |handle| handle.0 as usize)
}

#[derive(Debug, PartialEq, Eq)]
pub struct CursorBitmap {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    /// Top-down straight-alpha BGRA. For masked cursors this contains the XOR plane.
    pub bgra: Vec<u8>,
    /// Empty for alpha cursors. Otherwise one AND byte (0 or 255) per pixel.
    pub mask: Vec<u8>,
}

fn pixels(bitmap: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    let mut info = BITMAPINFO {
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
    let mut result = vec![0u8; (width * height * 4) as usize];
    unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            return None;
        }
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height,
            Some(result.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        (lines == height as i32).then_some(result)
    }
}

fn snapshot(icon: &ICONINFO) -> Option<CursorBitmap> {
    let mono = icon.hbmColor.is_invalid();
    let source = if mono { icon.hbmMask } else { icon.hbmColor };
    let size = size_of::<BITMAP>() as i32;
    let mut bitmap = BITMAP::default();
    if unsafe { GetObjectW(source.into(), size, Some((&raw mut bitmap).cast())) } != size {
        return None;
    }
    let width = u32::try_from(bitmap.bmWidth).ok()?;
    let rows = u32::try_from(bitmap.bmHeight).ok()?;
    // Monochrome masks store the AND plane over the XOR plane.
    let height = if mono { rows / 2 } else { rows };
    if !(1..=MAX_CURSOR_EDGE as u32).contains(&width)
        || !(1..=MAX_CURSOR_EDGE as u32).contains(&height)
        || icon.xHotspot >= width
        || icon.yHotspot >= height
        || (mono && rows % 2 != 0)
    {
        return None;
    }
    let mut bgra = pixels(source, width, rows)?;
    let and = if mono {
        let xor = bgra.split_off(bgra.len() / 2);
        std::mem::replace(&mut bgra, xor)
    } else if bitmap.bmBitsPixel == 32 && bgra.chunks_exact(4).any(|p| p[3] != 0) {
        Vec::new()
    } else {
        pixels(icon.hbmMask, width, height)?
    };
    if !and.is_empty() {
        for pixel in bgra.chunks_exact_mut(4) {
            pixel[3] = 0;
        }
    }
    Some(CursorBitmap {
        width,
        height,
        hot_x: icon.xHotspot,
        hot_y: icon.yHotspot,
        bgra,
        mask: and
            .chunks_exact(4)
            .map(|p| if p[0] == 0 { 0 } else { 255 })
            .collect(),
    })
}

pub fn cursor_bitmap(cursor: usize) -> Option<CursorBitmap> {
    let mut icon = ICONINFO::default();
    unsafe {
        GetIconInfo(HICON(cursor as *mut _), &mut icon).ok()?;
        let image = snapshot(&icon);
        for handle in [icon.hbmMask, icon.hbmColor] {
            if !handle.is_invalid() {
                let _ = DeleteObject(handle.into());
            }
        }
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_system_cursor_planes_and_hotspots() {
        assert!(cursor_bitmap(0).is_none());
        for name in [IDC_ARROW, IDC_IBEAM, IDC_CROSS, IDC_HAND, IDC_SIZENWSE] {
            let handle = unsafe { LoadCursorW(None, name).unwrap() };
            let image = cursor_bitmap(handle.0 as usize).unwrap();
            let pixels = (image.width * image.height) as usize;
            assert!(image.hot_x < image.width && image.hot_y < image.height);
            assert_eq!(image.bgra.len(), pixels * 4);
            assert!(image.mask.is_empty() || image.mask.len() == pixels);
            assert!(image.mask.iter().all(|&m| m == 0 || m == 255));
            assert_eq!(cursor_bitmap(handle.0 as usize).unwrap(), image);
        }
    }
}
