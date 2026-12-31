use crate::{
    paths,
    records::{FileEdit, file_edit::Action},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

// Check the whole tree before changing it. A filtered directory listing would
// silently omit protected entries. Work in batches so the host can recheck
// authorization and process cancellation between batches.
pub(super) struct Edit {
    entries: Vec<(PathBuf, bool)>,
    scanned: usize,
    children: Option<fs::ReadDir>,
    new_name: Option<String>,
}

fn checked(path: &Path, folder: bool) -> Result<PathBuf> {
    let p = paths::check(path.to_str().context("无效路径")?, true)?;
    let name = p
        .file_name()
        .and_then(|s| s.to_str())
        .context("禁止修改磁盘")?;
    ensure!(crate::valid_remote_name(name), "文件名无效");
    let m = fs::symlink_metadata(&p)?;
    ensure!(
        if folder { m.is_dir() } else { m.is_file() },
        "项目类型已变化"
    );
    Ok(p)
}

impl Edit {
    pub fn new(req: FileEdit) -> Result<Self> {
        let folder = req.folder.context("缺少项目类型")?;
        let new_name = match req.action {
            Some(Action::Rename(name)) if crate::valid_remote_name(&name) => Some(name),
            Some(Action::Delete(true)) => None,
            _ => bail!("无效的文件操作"),
        };
        Ok(Self {
            entries: vec![(req.path.into(), folder)],
            scanned: 0,
            children: None,
            new_name,
        })
    }

    pub fn advance(&mut self) -> Result<bool> {
        for _ in 0..64 {
            if let Some(children) = &mut self.children {
                if let Some(entry) = children.next() {
                    let entry = entry?;
                    ensure!(self.entries.len() < 50_000, "文件夹过大");
                    self.entries
                        .push((entry.path(), entry.file_type()?.is_dir()));
                } else {
                    self.children = None;
                }
            } else if let Some((path, folder)) = self.entries.get(self.scanned) {
                let p = checked(path, *folder)?;
                if *folder {
                    self.children = Some(fs::read_dir(p)?);
                }
                self.scanned += 1;
            } else if let Some(name) = &self.new_name {
                let (path, folder) = &self.entries[0];
                let source = checked(path, *folder)?;
                let dest = source.with_file_name(name);
                paths::check(dest.to_str().context("无效路径")?, true)?;
                rename(&source, &dest)?;
                return Ok(true);
            } else {
                // Reverse traversal removes children first. Never recursively
                // delete unexamined entries that appeared after the scan.
                let (path, folder) = self.entries.pop().unwrap();
                let path = checked(&path, folder)?;
                if folder {
                    fs::remove_dir(path)?;
                } else {
                    fs::remove_file(path)?;
                }
                if self.entries.is_empty() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

#[cfg(windows)]
fn rename(from: &Path, to: &Path) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| {
        format!(r"\\?\{}", p.display())
            .encode_utf16()
            .chain([0])
            .collect::<Vec<_>>()
    };
    // std::fs::rename overwrites existing files. Ask Windows to enforce
    // no-replace at the time of the move, including a race with another writer.
    if unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(not(windows))]
fn rename(_from: &Path, _to: &Path) -> Result<()> {
    bail!("仅支持 Windows 文件会话")
}

#[cfg(windows)]
#[test]
fn source_must_be_an_ordinary_item() {
    assert!(checked(Path::new(r"C:\"), true).is_err());
    assert!(checked(Path::new(r"C:\Windows"), true).is_err());
    assert!(checked(Path::new(r"C:\..\data"), true).is_err());
    assert!(checked(Path::new(r"\\Server\Share"), true).is_err());
}
