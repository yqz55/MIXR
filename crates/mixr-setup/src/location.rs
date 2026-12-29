//! Only the desktop payload is relocatable. Service images and the ownership
//! record always live in the machine's protected known folders.
use super::{os, ownership};
use anyhow::{Context, Result, ensure};
use mixr_display::{require_protected, user_sid};
use mixr_runtime::vault;
use std::{
    fs::{self, File},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf, Prefix},
};
use windows_sys::Win32::Storage::FileSystem::*;

pub(super) fn registration() -> Result<Option<serde_json::Value>> {
    let state = os::state()?;
    if !state.try_exists()? {
        return Ok(None);
    }
    require_protected(&state)?;
    ownership(&state.join("registration.json"), &user_sid()?)
}

/// The protected registration is authoritative. Never use a path taken from
/// legacy HKCU uninstall entries as a destination for elevated writes.
pub fn installed_directory() -> Result<Option<PathBuf>> {
    let mut registered = None;
    if let Some(record) = registration()?
        && record["rustVersion"].is_string()
    {
        registered = Some(normalize(Path::new(
            record["application"]
                .as_str()
                .context("本机安装记录缺少路径")?,
        ))?);
    }
    if let Some(path) = os::install_location()? {
        ensure!(
            registered.as_ref() == Some(&normalize(&path)?),
            "安装路径与本机登记记录不匹配。"
        );
    }
    Ok(registered)
}

pub fn directory() -> Result<PathBuf> {
    installed_directory()?.map_or_else(os::default_app, Ok)
}

/// Read-only preflight. The worker repeats this check under the install mutex.
pub fn validate_directory(path: &Path) -> Result<()> {
    Destination::open(path).map(drop)
}

fn reserved(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        base.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
    ) || base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"))
        .is_some_and(|n| n.chars().count() == 1 && "123456789¹²³".contains(n))
}

fn normalize(path: &Path) -> Result<PathBuf> {
    let text = path.to_str().context("安装路径包含无效字符。")?;
    ensure!(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && path.file_name().is_some(),
        r"请选择本地磁盘上的独立文件夹，例如 D:\Apps\MIXR。"
    );
    for part in text[3..].split(['\\', '/']).filter(|s| !s.is_empty()) {
        ensure!(
            !part.ends_with(['.', ' '])
                && !reserved(part)
                && !part.contains(['<', '>', ':', '"', '|', '?', '*'])
                && !part.chars().any(char::is_control),
            "安装路径包含无效或保留的文件夹名称。"
        );
    }
    // Keep the deepest driver and in-place backup filenames within MAX_PATH.
    ensure!(
        text.encode_utf16().count() <= 190,
        "安装路径过长，请使用较短的目录。"
    );
    Ok(path.components().collect())
}

fn check_location(path: &Path) -> Result<()> {
    let root = path.ancestors().last().context("缺少盘符")?;
    let wide: Vec<u16> = root.as_os_str().encode_wide().chain([0]).collect();
    const DRIVE_FIXED: u32 = 3;
    ensure!(
        unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED,
        "请选择可用的本地固定磁盘。"
    );
    const FILE_PERSISTENT_ACLS: u32 = 8;
    let mut features = 0;
    let null = std::ptr::null_mut();
    ensure!(
        unsafe {
            GetVolumeInformationW(
                wide.as_ptr(),
                null,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut features,
                null,
                0,
            )
        } != 0
            && features & FILE_PERSISTENT_ACLS != 0,
        "安装目录需要支持 Windows 访问权限，请选择 NTFS 等受支持的磁盘。"
    );
    let home = vault::home()?;
    let dest = PathBuf::from(path.to_string_lossy().to_uppercase());
    for other in [
        os::system_path(true)?,
        os::bin()?,
        os::state()?,
        home.with_file_name("MIXR"),
        home,
    ] {
        let fixed = PathBuf::from(other.to_string_lossy().to_uppercase());
        ensure!(
            !dest.starts_with(&fixed) && !fixed.starts_with(&dest),
            "请选择 Windows、系统服务与个人配置目录以外的独立文件夹。"
        );
    }
    Ok(())
}

// Reject links at every component and keep the ancestors open without delete
// sharing while the elevated worker writes, rolls back or removes the payload.
fn pin(dir: &Path) -> Result<Option<File>> {
    let handle = match File::options()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
    {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).context("无法访问安装目录。"),
    };
    let meta = handle.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "安装路径不能经过文件、链接或挂载点。"
    );
    Ok(Some(handle))
}

pub(super) struct Destination {
    pub path: PathBuf,
    handles: Vec<File>,
    missing: Vec<PathBuf>,
    created: usize,
    fresh: bool,
}
impl Destination {
    pub fn open(input: &Path) -> Result<Self> {
        let path = normalize(input)?;
        check_location(&path)?;
        let prior = installed_directory()?;
        Self::inspect(path, prior.as_deref())
    }
    pub fn installed() -> Result<Self> {
        let path = installed_directory()?.context("找不到已安装的 MIXR。")?;
        check_location(&path)?;
        let dest = Self::inspect(path.clone(), Some(&path))?;
        ensure!(dest.missing.is_empty(), "无法找到已登记的安装目录。");
        Ok(dest)
    }
    fn inspect(path: PathBuf, prior: Option<&Path>) -> Result<Self> {
        ensure!(
            prior.is_none_or(|dir| dir == path),
            "升级时请沿用已有安装目录。"
        );
        let mut handles = Vec::new();
        let mut missing = Vec::new();
        let mut dir = path.ancestors().last().context("无效的路径")?.to_owned();
        for c in path.components().skip(2) {
            dir.push(c);
            if missing.is_empty()
                && let Some(file) = pin(&dir)?
            {
                handles.push(file);
            } else {
                missing.push(dir.clone());
            }
        }
        if missing.is_empty() {
            ensure!(
                prior.is_some() || fs::read_dir(&path)?.next().is_none(),
                "该文件夹已有其他文件，请选择新的安装目录。"
            );
            require_protected(&path)
                .context("请指定新的子目录以保护程序文件，已有文件夹的权限不会被修改。")?;
        }
        Ok(Self {
            path,
            handles,
            missing,
            created: 0,
            fresh: prior.is_none(),
        })
    }
    pub fn prepare(&mut self, sid: &str) -> Result<()> {
        for dir in &self.missing {
            if dir == &self.path {
                os::create_directory(dir, Some(sid))
                    .context("无法创建安装文件夹，请检查磁盘和目录权限。")?;
            } else {
                // Intermediate folders belong to the user. Do not lock an
                // entire hierarchy just because the final folder is private.
                fs::create_dir(dir).context("无法创建上级文件夹。")?;
            }
            self.handles.push(pin(dir)?.context("安装目录已被更改。")?);
            self.created += 1;
        }
        require_protected(&self.path)
    }
    pub fn rollback(&mut self) {
        if (self.fresh || self.created > 0)
            && self.created == self.missing.len()
            && require_protected(&self.path).is_ok()
        {
            super::remove_folders(&self.path);
        }
        for dir in self.missing[..self.created].iter().rev() {
            self.handles.pop();
            let _ = fs::remove_dir(dir);
        }
    }
    pub fn remove_empty_app(mut self) {
        self.handles.pop();
        let _ = fs::remove_dir(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_absolute_names_only() -> Result<()> {
        assert_eq!(
            normalize(Path::new("D:/我的应用/MIXR/"))?,
            Path::new(r"D:\我的应用\MIXR")
        );
        for invalid in [
            "",
            "MIXR",
            r"D:MIXR",
            r"D:\",
            r"\MIXR",
            r"\\server\share\MIXR",
            r"\\?\D:\MIXR",
            r"D:\Apps\..\MIXR",
            r"D:\.\MIXR",
            r"D:\Apps:MIXR",
            r"D:\Apps.\MIXR",
            r"D:\Apps \MIXR",
            r"D:\Apps\aux.txt",
            r"D:\LPT2\MIXR",
            r"D:\Apps\mi*xr",
            "D:\\Apps\\MIXR\n",
        ] {
            assert!(normalize(Path::new(invalid)).is_err(), "{invalid}");
        }
        Ok(())
    }
    #[test]
    fn preflight_never_adopts_unrelated_files_or_creates_folders() -> Result<()> {
        let temp = super::super::test_dir()?;
        let root = std::path::absolute(temp.path())?;
        let file = root.join("my-file");
        fs::write(&file, "preserve")?;
        assert!(Destination::inspect(root.clone(), None).is_err());
        assert!(Destination::inspect(file.join("MIXR"), None).is_err());
        let dir = root.join("软件").join("Apps").join("MIXR");
        check_location(&dir)?;
        assert!(check_location(&os::state()?.join("MIXR")).is_err());
        assert!(check_location(&os::bin()?.join("MIXR")).is_err());
        assert!(check_location(&os::system_path(true)?.join("MIXR")).is_err());
        assert!(Destination::inspect(dir.clone(), Some(&root)).is_err());
        let dest = Destination::inspect(dir.clone(), None)?;
        assert_eq!(dest.missing.len(), 3);
        assert_eq!(dest.path, dir);
        assert!(!root.join("软件").exists());
        assert_eq!(fs::read_to_string(&file)?, "preserve");
        Ok(())
    }
    #[test]
    fn ancestors_stay_in_place_during_install() -> Result<()> {
        let temp = super::super::test_dir()?;
        let root = std::path::absolute(temp.path())?;
        let parent = root.join("Apps");
        let moved = root.join("Other");
        fs::create_dir(&parent)?;
        let guard = Destination::inspect(parent.join("MIXR"), None)?;
        assert!(fs::rename(&parent, &moved).is_err());
        drop(guard);
        fs::rename(&parent, &moved)?;
        Ok(())
    }
    #[test]
    fn rejects_junction_or_directory_symlink_in_parent() -> Result<()> {
        let temp = super::super::test_dir()?;
        let root = std::path::absolute(temp.path())?;
        let parent = root.join("Apps");
        let alternate = root.join("Elsewhere");
        fs::create_dir(&alternate)?;
        match std::os::windows::fs::symlink_dir(&alternate, &parent) {
            Ok(()) => (),
            Err(e) if e.raw_os_error() == Some(1314) => return Ok(()),
            Err(e) => return Err(e.into()),
        }
        assert!(Destination::inspect(parent.join("MIXR"), None).is_err());
        assert!(fs::read_dir(&alternate)?.next().is_none());
        Ok(())
    }
}
