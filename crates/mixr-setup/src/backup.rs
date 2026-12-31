//! Durable recovery snapshot. Its lifetime is independent of setup rollback.
//! Every item (including the old plain-text service config) is wrapped using
//! CurrentUser DPAPI, then read back before setup can contact enrollment.
use crate::{os, transaction::regular};
use anyhow::{Context, Result, ensure};
use mixr_display::require_protected;
use mixr_runtime::vault;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::*;
use zeroize::Zeroizing;

const MAX: u64 = 4 << 20;
const USER_FILES: &[&str] = &[
    "identity.v1",
    "identity.v2",
    "network-identity.v1",
    "membership.v1",
    "profile.v1",
    "applications.json",
    "capture-display",
    "super-output.v3",
];
const SYSTEM_FILES: &[&str] = &["registration.json", "node.json"];

// Tests run the same file and DPAPI operations in an isolated non-admin folder.
struct Access {
    directory: fn(&Path) -> Result<()>,
    seal: fn(&Path) -> Result<()>,
    check: fn(&Path) -> Result<()>,
}

pub(super) fn preserve(sys: &Path, home: &Path, stamp: &[u8; 32]) -> Result<PathBuf> {
    snapshot(
        sys,
        home,
        stamp,
        &Access {
            directory: |p| os::mkdir(p, None),
            seal: |p| os::lock_file(p, None),
            check: require_protected,
        },
    )
    .context("无法安全备份原有 MIXR 资料，未进行新设备登记。")
}

// Keep the directory in place while reading its allowlisted files. A missing
// user directory is valid for a machine with only a system installation.
fn pin(path: &Path) -> Result<Option<File>> {
    let file = match File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "备份目录不允许使用链接或挂载点。"
    );
    Ok(Some(file))
}

fn read(path: &Path, limit: u64) -> Result<Zeroizing<Vec<u8>>> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    ensure!(
        meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0
            && info.nNumberOfLinks == 1,
        "备份文件不能是链接或特殊文件。"
    );
    ensure!(meta.len() <= limit, "待备份的文件过大。");
    let mut data = Zeroizing::new(Vec::with_capacity(meta.len() as usize));
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == meta.len(),
        "备份过程中原文件发生变化。"
    );
    Ok(data)
}

fn save_or_verify(path: &Path, bytes: &[u8], complete: bool, acl: &Access) -> Result<()> {
    if !regular(path)? {
        ensure!(
            !complete,
            "原备份不完整，已保留现有内容，请先检查备份目录。"
        );
        let encrypted = vault::protect(bytes, false, false)?;
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("缺少备份目录")?)?;
        (acl.seal)(tmp.path())?;
        tmp.write_all(&encrypted)?;
        tmp.as_file().sync_all()?;
        drop(tmp.persist_noclobber(path)?);
    }
    (acl.check)(path)?;
    let encrypted = read(path, MAX + (64 << 10))?;
    let original = vault::protect(&encrypted, true, false)?;
    ensure!(
        original.as_slice() == bytes,
        "备份与原资料不一致，已保留现有内容。"
    );
    Ok(())
}

fn snapshot(sys: &Path, home: &Path, stamp: &[u8; 32], acl: &Access) -> Result<PathBuf> {
    let _sys = pin(sys)?.context("找不到受保护的 MIXR 系统目录。")?;
    (acl.check)(sys)?;
    let backups = sys.join("Backups");
    (acl.directory)(&backups)?;
    let _backups = pin(&backups)?.context("找不到备份目录。")?;
    let id = stamp.iter().map(|v| format!("{v:02x}")).collect::<String>();
    let dest = backups.join(&id);
    (acl.directory)(&dest)?;
    let _dest = pin(&dest)?.context("找不到本次备份目录。")?;
    let marker = dest.join("manifest.dpapi");
    let complete = regular(&marker)?;
    let mut manifest = format!("MIXR backup v1\n{id}\n");
    let legacy = home.with_file_name("MIXR");
    for (label, root, names) in [
        ("system", sys, SYSTEM_FILES),
        ("MIXR", legacy.as_path(), USER_FILES),
        ("MIXR-Rust", home, USER_FILES),
    ] {
        let guard = pin(root)?;
        for name in names {
            let source = root.join(name);
            let item = dest.join(format!("{label}-{name}.dpapi"));
            if guard.is_none() || !regular(&source)? {
                ensure!(!regular(&item)?, "备份期间原文件已消失，旧备份未更改。");
                continue;
            }
            if label == "system" {
                (acl.check)(&source)?;
            }
            let data = read(&source, MAX)?;
            save_or_verify(&item, &data, complete, acl)
                .with_context(|| format!("无法核对 {label} 中的 {name}。"))?;
            manifest.push_str(&format!(
                "{label}-{name} {:x}\n",
                Sha256::digest(data.as_slice())
            ));
        }
    }
    // Last write is the commit marker. Never replace a previous snapshot.
    save_or_verify(&marker, manifest.as_bytes(), complete, acl)?;
    Ok(dest)
}

#[cfg(test)]
pub(super) fn test_snapshot(sys: &Path, home: &Path, stamp: &[u8; 32]) -> Result<PathBuf> {
    snapshot(
        sys,
        home,
        stamp,
        &Access {
            directory: |p| Ok(std::fs::create_dir_all(p)?),
            seal: |_| Ok(()),
            check: |_| Ok(()),
        },
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    const LOCAL: Access = Access {
        directory: |p| Ok(fs::create_dir_all(p)?),
        seal: |_| Ok(()),
        check: |_| Ok(()),
    };
    #[test]
    fn no_user_files_and_repeated_backup_keep_protected_original() -> Result<()> {
        let tmp = crate::test_dir()?;
        let sys = tmp.path().join("system");
        let home = tmp.path().join("MIXR-Rust");
        fs::create_dir(&sys)?;
        let node = sys.join("node.json");
        let data = b"old service data for the isolated backup fixture";
        fs::write(&node, data)?;
        fs::write(sys.join("registration.json"), b"record")?;
        fs::write(sys.join("ticket"), b"not part of snapshot")?;
        let saved = snapshot(&sys, &home, &[1; 32], &LOCAL)?;
        let path = saved.join("system-node.json.dpapi");
        let cipher = fs::read(&path)?;
        assert!(!cipher.windows(data.len()).any(|w| w == data));
        assert_eq!(vault::protect(&cipher, true, false)?.as_slice(), data);
        assert_eq!(fs::read_dir(&saved)?.count(), 3);
        assert_eq!(snapshot(&sys, &home, &[1; 32], &LOCAL)?, saved);
        assert_eq!(fs::read(&path)?, cipher);
        assert!(!home.exists());
        fs::write(&node, b"changed")?;
        assert!(snapshot(&sys, &home, &[1; 32], &LOCAL).is_err());
        assert_eq!(fs::read(&path)?, cipher);
        Ok(())
    }
    #[test]
    fn partial_snapshot_resumes_without_overwriting_saved_files() -> Result<()> {
        let tmp = crate::test_dir()?;
        let sys = tmp.path().join("system");
        let home = tmp.path().join("MIXR-Rust");
        let legacy = tmp.path().join("MIXR");
        for p in [&sys, &home, &legacy] {
            fs::create_dir(p)?;
        }
        fs::write(legacy.join("identity.v1"), b"old DPAPI record")?;
        fs::write(home.join("profile.v1"), b"current DPAPI record")?;
        fs::write(home.join("ticket"), b"ignore")?;
        let dest = sys.join("Backups").join("02".repeat(32));
        fs::create_dir_all(&dest)?;
        let first = dest.join("MIXR-identity.v1.dpapi");
        save_or_verify(&first, b"old DPAPI record", false, &LOCAL)?;
        let before = fs::read(&first)?;
        assert_eq!(dest, snapshot(&sys, &home, &[2; 32], &LOCAL)?);
        assert_eq!(before, fs::read(&first)?);
        assert_eq!(fs::read_dir(&dest)?.count(), 3);
        let second = dest.join("MIXR-Rust-profile.v1.dpapi");
        assert_eq!(
            vault::protect(&fs::read(&second)?, true, false)?.as_slice(),
            b"current DPAPI record"
        );
        fs::write(&second, b"corrupt")?;
        assert!(snapshot(&sys, &home, &[2; 32], &LOCAL).is_err());
        assert_eq!(fs::read(second)?, b"corrupt");
        Ok(())
    }
    #[test]
    fn rejects_links_and_large_files_before_commit() -> Result<()> {
        let tmp = crate::test_dir()?;
        let root = tmp.path();
        let home = root.join("MIXR-Rust");
        fs::create_dir(&home)?;
        let file = root.join("sample");
        fs::write(&file, b"sample")?;
        let target = home.join("identity.v2");
        fs::hard_link(&file, &target)?;
        assert!(snapshot(root, &home, &[3; 32], &LOCAL).is_err());
        fs::remove_file(&target)?;
        File::create_new(&target)?.set_len(MAX + 1)?;
        assert!(snapshot(root, &home, &[3; 32], &LOCAL).is_err());
        assert!(
            !root
                .join("Backups")
                .join("03".repeat(32))
                .join("manifest.dpapi")
                .exists()
        );
        Ok(())
    }
}
