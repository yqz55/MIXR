//! A root listing keeps drive entries intact for older clients. Its optional
//! metadata names those drives and links to folders resolved by the host.
pub use crate::records::file_place::Kind as PlaceKind;
use crate::{Entry, paths, records::FilePlace};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub kind: PlaceKind,
    pub path: String,
    pub label: String,
}

#[cfg(windows)]
pub(super) fn enumerate(drives: &[Entry]) -> Vec<FilePlace> {
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
        FOLDERID_Pictures, FOLDERID_Videos,
    };
    let mut places = Vec::new();
    for d in drives {
        if let Some(label) = volume_label(&d.name) {
            places.push(FilePlace {
                kind: PlaceKind::Drive as i32,
                path: d.name.clone(),
                volume_label: label,
            });
        }
    }
    for (kind, id) in [
        (PlaceKind::Desktop, FOLDERID_Desktop),
        (PlaceKind::Documents, FOLDERID_Documents),
        (PlaceKind::Pictures, FOLDERID_Pictures),
        (PlaceKind::Videos, FOLDERID_Videos),
        (PlaceKind::Music, FOLDERID_Music),
        (PlaceKind::Downloads, FOLDERID_Downloads),
    ] {
        let Some(path) = known_folder(&id) else {
            continue;
        };
        // The shell may point at a network share, a reparse point, or a
        // protected directory. Apply the same policy as a real List request.
        let Ok(dir) = paths::check(&path, true) else {
            continue;
        };
        if std::fs::read_dir(dir).is_ok() {
            places.push(FilePlace {
                kind: kind as i32,
                path,
                volume_label: String::new(),
            });
        }
    }
    places
}

#[cfg(not(windows))]
pub(super) fn enumerate(_: &[Entry]) -> Vec<FilePlace> {
    Vec::new()
}

#[cfg(windows)]
fn known_folder(id: &windows_sys::core::GUID) -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
    };
    let mut ptr = null_mut();
    // Query the interactive host user's configured paths, without creating or
    // contacting redirected folders before our local-drive check.
    unsafe {
        let hr = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut ptr);
        let value = if hr >= 0 && !ptr.is_null() {
            (0..=1024)
                .find(|&n| *ptr.add(n) == 0)
                .and_then(|n| String::from_utf16(std::slice::from_raw_parts(ptr, n)).ok())
        } else {
            None
        };
        CoTaskMemFree(ptr.cast());
        value
    }
}

#[cfg(windows)]
fn volume_label(root: &str) -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;
    let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
    let mut label = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            wide.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        )
    };
    let len = label.iter().position(|&c| c == 0)?;
    if ok == 0 || len == 0 {
        return None;
    }
    String::from_utf16(&label[..len]).ok()
}

/// Interpret metadata only for drives actually returned in this listing.
/// Never probe the controller's local filesystem for a remote path.
pub(super) fn resolve(drives: &[Entry], metadata: Vec<FilePlace>) -> Vec<Place> {
    let mut places = Vec::new();
    for drive in drives {
        let name = &drive.name;
        let label = metadata
            .iter()
            .find(|m| m.kind == PlaceKind::Drive as i32 && m.path.eq_ignore_ascii_case(name))
            .map(|m| m.volume_label.trim())
            .filter(|s| {
                !s.is_empty() && s.encode_utf16().count() <= 260 && !s.chars().any(char::is_control)
            })
            .unwrap_or("本地磁盘");
        places.push(Place {
            kind: PlaceKind::Drive,
            path: name.clone(),
            label: format!("{} ({})", label, &name[..2]),
        });
    }
    for item in metadata {
        let Ok(kind) = PlaceKind::try_from(item.kind) else {
            continue;
        };
        let label = match kind {
            PlaceKind::Drive => continue,
            PlaceKind::Desktop => "桌面",
            PlaceKind::Documents => "文档",
            PlaceKind::Pictures => "图片",
            PlaceKind::Videos => "视频",
            PlaceKind::Music => "音乐",
            PlaceKind::Downloads => "下载",
        };
        let path = item.path;
        let Some(root) = path.get(..3) else { continue };
        if !drives.iter().any(|d| d.name.eq_ignore_ascii_case(root))
            || path.encode_utf16().count() > 1024
            || (path.len() > 3 && !path[3..].split('\\').all(|s| paths::valid_part(s, true)))
            || places.iter().any(|p| p.kind == kind)
        {
            continue;
        }
        places.push(Place {
            kind,
            path,
            label: label.into(),
        });
    }
    places
}
