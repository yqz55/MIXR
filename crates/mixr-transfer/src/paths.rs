use crate::Entry;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use tempfile::{Builder, NamedTempFile};

pub fn valid_name(name: &str) -> bool {
    let id = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    !name.trim().is_empty()
        && name.encode_utf16().count() <= 255
        && !name.ends_with(['.', ' '])
        && !name
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && !matches!(
            id.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !((id.starts_with("COM") || id.starts_with("LPT"))
            && id.chars().count() == 4
            && "0123456789¹²³".contains(id.chars().last().unwrap()))
}
fn hidden_temp(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with(".mixr-") && n.ends_with(".part")
}
pub(super) fn valid_part(name: &str, remote: bool) -> bool {
    valid_name(name) && (!remote || (!hidden_temp(name) && !name.contains('~')))
}
pub fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && &b[1..] == b":\\"
}
#[cfg(windows)]
fn available(d: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let w: Vec<_> = d.encode_utf16().chain([0]).collect();
    matches!(unsafe { GetDriveTypeW(w.as_ptr()) }, 2 | 3)
}
#[cfg(windows)]
fn protected(p: &Path) -> bool {
    let lower = p.to_string_lossy().to_lowercase();
    let roots = [
        "SystemRoot",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
    ];
    roots
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(
            std::env::current_exe()
                .ok()
                .and_then(|e| e.parent().map(Path::to_path_buf)),
        )
        .any(|r| Path::new(&lower).starts_with(r.to_string_lossy().to_lowercase()))
}
fn regular(path: &Path, remote: bool) -> Result<()> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    ensure!(!m.file_type().is_symlink(), "不支持符号链接");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let a = m.file_attributes();
        ensure!(
            a & 0x400 == 0 && (!remote || a & 6 == 0),
            "不支持重定向、隐藏或系统文件"
        );
    }
    Ok(())
}
pub fn check(raw: &str, remote: bool) -> Result<PathBuf> {
    ensure!(raw.encode_utf16().count() <= 1024, "路径过长");
    #[cfg(windows)]
    {
        let root = raw.get(..3).context("无效路径")?;
        ensure!(
            drive(root) && available(root) && !raw.contains('/'),
            "仅支持本地磁盘"
        );
        let mut p = PathBuf::from(root);
        if raw.len() > 3 {
            for name in raw[3..].trim_end_matches('\\').split('\\') {
                ensure!(valid_part(name, remote), "文件名无效");
                p.push(name);
                ensure!(!remote || !protected(&p), "禁止访问系统目录");
                regular(&p, remote)?;
            }
        }
        Ok(p)
    }
    #[cfg(not(windows))]
    {
        let p = PathBuf::from(raw);
        ensure!(p.is_absolute(), "路径必须为绝对路径");
        for c in p.components() {
            if let std::path::Component::Normal(n) = c {
                ensure!(valid_name(n.to_str().context("无效名称")?), "无效名称")
            } else {
                ensure!(c == std::path::Component::RootDir, "非法路径")
            }
        }
        for parent in p.ancestors() {
            regular(parent, remote)?
        }
        Ok(p)
    }
}
pub fn list(path: &str, remote: bool) -> Result<Vec<Entry>> {
    if path.is_empty() {
        #[cfg(windows)]
        return Ok(('A'..='Z')
            .map(|d| format!("{d}:\\"))
            .filter(|d| available(d) && Path::new(d).is_dir())
            .map(|name| Entry {
                name,
                folder: true,
                ..Default::default()
            })
            .collect());
        #[cfg(not(windows))]
        anyhow::bail!("非 Windows 系统没有盘符")
    }
    let mut v = vec![];
    for item in fs::read_dir(check(path, remote)?)? {
        let Ok(item) = item else { continue };
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        if !valid_name(&name)
            || hidden_temp(&name)
            || check(&item.path().to_string_lossy(), remote).is_err()
        {
            continue;
        }
        let Ok(m) = item.metadata() else { continue };
        if !m.is_dir() && !m.is_file() {
            continue;
        }
        let modified = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        v.push(Entry {
            name,
            folder: m.is_dir(),
            bytes: if m.is_file() { m.len() } else { 0 },
            modified,
        });
        ensure!(v.len() <= 50000, "目录过大");
    }
    v.sort_by_cached_key(|a| (!a.folder, a.name.to_lowercase()));
    Ok(v)
}
pub struct Pending {
    target: String,
    temp: NamedTempFile,
    expected: u64,
    pub written: u64,
    replace: bool,
    remote: bool,
    pub index: u32,
}
impl Pending {
    pub fn new(target: &str, expected: u64, replace: bool, remote: bool) -> Result<Self> {
        ensure!(expected <= 1 << 44, "文件过大");
        let path = check(target, remote)?;
        ensure!(
            !path.try_exists()? || (replace && path.is_file()),
            "目标已存在"
        );
        let temp = Builder::new()
            .prefix(".mixr-")
            .suffix(".part")
            .tempfile_in(path.parent().context("无效目标")?)?;
        Ok(Self {
            target: target.to_string(),
            temp,
            expected,
            written: 0,
            replace,
            remote,
            index: 0,
        })
    }
    pub fn append(&mut self, b: &[u8]) -> Result<()> {
        ensure!(
            !b.is_empty()
                && b.len() <= mixr_media::CHUNK_BYTES
                && self.written + b.len() as u64 <= self.expected,
            "分块长度无效"
        );
        self.temp.write_all(b)?;
        self.written += b.len() as u64;
        self.index += 1;
        Ok(())
    }
    pub fn commit(self) -> Result<()> {
        ensure!(self.expected == self.written, "传输不完整");
        self.temp.as_file().sync_all()?;
        let path = check(&self.target, self.remote)?;
        if self.replace {
            self.temp.persist(path)?;
        } else {
            self.temp.persist_noclobber(path)?;
        }
        Ok(())
    }
}
pub struct Source {
    file: fs::File,
    pub len: u64,
    pub sent: u64,
    index: u32,
}
impl Source {
    pub fn open(path: &str, remote: bool) -> Result<Self> {
        let file = fs::File::open(check(path, remote)?)?;
        let m = file.metadata()?;
        ensure!(m.is_file() && m.len() <= 1 << 44, "源文件无效");
        Ok(Self {
            file,
            len: m.len(),
            sent: 0,
            index: 0,
        })
    }
    pub fn next(&mut self, id: i32) -> Result<Option<mixr_media::Frame>> {
        use crate::records::FileTransferBlock;
        let mut data = vec![0; mixr_media::CHUNK_BYTES];
        let n = self.file.read(&mut data)?;
        if n == 0 {
            ensure!(self.sent == self.len, "源文件长度已变化");
            return Ok(None);
        }
        self.sent += n as u64;
        ensure!(self.sent <= self.len, "源文件增大");
        data.truncate(n);
        let f = crate::frame(
            mixr_media::Op::Chunk,
            id,
            FileTransferBlock {
                id,
                blk_id: self.index,
                data,
                ..Default::default()
            },
        );
        self.index += 1;
        Ok(Some(f))
    }
}
