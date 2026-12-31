//! Read-only browser embedded in the location editor. The installer validates
//! the resulting path separately, including paths entered with the keyboard.
use crate::win::*;
use std::{
    fs::{self, File},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
    sync::mpsc::{self, Receiver, TryRecvError},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetLogicalDrives,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

fn fixed_drive(letter: u8) -> bool {
    const DRIVE_FIXED: u32 = 3;
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
}

fn target(dir: &Path) -> PathBuf {
    if dir
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("MIXR"))
    {
        dir.to_owned()
    } else {
        dir.join("MIXR")
    }
}

#[derive(Default)]
struct Listing {
    folder: Option<PathBuf>,
    children: Vec<PathBuf>,
    failed: bool,
}

fn drives() -> Listing {
    let mask = unsafe { GetLogicalDrives() };
    let children = (b'A'..=b'Z')
        .filter(|&d| mask & (1 << (d - b'A')) != 0 && fixed_drive(d))
        .map(|d| PathBuf::from(format!("{}:\\", d as char)))
        .collect();
    Listing {
        children,
        ..Default::default()
    }
}

fn browse(path: &Path, nearest: bool) -> io::Result<Listing> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Ok(drives());
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return Ok(drives());
    };
    if parts.next() != Some(Component::RootDir) || !fixed_drive(letter) {
        return Ok(drives());
    }
    let mut folder = PathBuf::from(format!("{}:\\", letter as char));
    // Pin ancestors until enumeration finishes so a junction cannot be swapped
    // in between checking a parent and reading one of its children.
    let mut pins = Vec::new();
    for part in parts {
        let Component::Normal(name) = part else {
            return Ok(drives());
        };
        if name.to_string_lossy().contains(':') {
            return Ok(drives());
        }
        let candidate = folder.join(name);
        let file = match File::options()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&candidate)
        {
            Ok(file) => file,
            Err(err) if nearest && err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err),
        };
        let m = file.metadata()?;
        if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        pins.push(file);
        folder = candidate;
    }

    let mut children = Vec::new();
    for entry in fs::read_dir(&folder)? {
        let entry = entry?;
        // DirEntry::metadata on Windows reads the find record, without following links.
        let meta = entry.metadata()?;
        if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            children.push(entry.path());
        }
    }
    drop(pins);
    children.sort_by_cached_key(|p| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
    Ok(Listing {
        folder: Some(folder),
        children,
        failed: false,
    })
}

#[derive(Default)]
pub struct Folders {
    listing: Listing,
    pending: Option<Receiver<Listing>>,
}

impl Folders {
    pub fn open(&mut self, value: &str) {
        self.load(PathBuf::from(value.trim()), true);
    }

    fn load(&mut self, path: PathBuf, nearest: bool) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.listing = Listing::default();
        // Navigating again replaces the receiver, so stale results never replace
        // the current page, even if a drive wakes up late.
        let _ = std::thread::Builder::new()
            .name("mixr-folders".into())
            .spawn(move || {
                let result = browse(&path, nearest).unwrap_or_else(|_| Listing {
                    folder: Some(path),
                    failed: true,
                    ..Default::default()
                });
                let _ = tx.send(result);
            });
    }

    pub fn update(&mut self, ui: &Ui, en: bool) {
        let Some(rx) = &self.pending else { return };
        let result = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(_) => Listing {
                failed: true,
                ..Default::default()
            },
            Ok(v) => v,
        };
        self.pending = None;
        self.listing = result;
        let listing = &self.listing;
        let caption = listing
            .folder
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                if en {
                    "This PC".into()
                } else {
                    "此电脑".into()
                }
            });
        ui.text(CURRENT, &caption);
        ui.enable(UP, listing.folder.is_some());
        ui.enable(SELECT, listing.folder.is_some() && !listing.failed);
        ui.enable(NEXT, !listing.children.is_empty());
        ui.send(FOLDERS, LB_RESETCONTENT, 0, 0);
        for dir in &listing.children {
            ui.add_string(
                FOLDERS,
                LB_ADDSTRING,
                &dir.file_name().unwrap_or(dir.as_os_str()).to_string_lossy(),
            );
        }
        ui.send(FOLDERS, LB_SETCURSEL, 0, 0);
        ui.send(FOLDERS, LB_SETHORIZONTALEXTENT, 2200, 0);
        if listing.failed {
            ui.text(
                ERROR_TEXT,
                if en {
                    "Cannot open this folder."
                } else {
                    "无法读取此文件夹。"
                },
            )
        }
        ui.focus(FOLDERS);
    }
    pub fn enter(&mut self, ui: &Ui, up: bool) -> bool {
        let path = if up {
            self.listing
                .folder
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or(Path::new(""))
                .to_owned()
        } else {
            let index = ui.send(FOLDERS, LB_GETCURSEL, 0, 0);
            let Some(item) = self.listing.children.get(index as usize) else {
                return false;
            };
            item.clone()
        };
        self.load(path, false);
        true
    }
    pub fn selected(&self) -> Option<PathBuf> {
        self.listing
            .folder
            .as_deref()
            .filter(|_| !self.listing.failed)
            .map(target)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_application_folder_once() {
        for (dir, expected) in [
            (r"D:\", r"D:\MIXR"),
            (r"D:\工作目录", r"D:\工作目录\MIXR"),
            (r"D:\Apps\mixr\", r"D:\Apps\mixr"),
            (r"D:\MyMixr", r"D:\MyMixr\MIXR"),
        ] {
            assert_eq!(target(Path::new(dir)), Path::new(expected));
        }
    }
}
