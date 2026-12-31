//! Replace only regular files on the same volume. Keep backups beside the old
//! files until the service has reported a fresh healthy startup.
use anyhow::{Context, Result, ensure};
use std::{
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_USER_MAPPED_FILE,
};

// Windows can still have an image section or a scanner handle open briefly
// after the owning process has exited. Never retry a whole install/enrollment.
pub(super) fn release<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match operation() {
            Err(e)
                if matches!(
                    e.raw_os_error().map(|code| code as u32),
                    Some(
                        ERROR_SHARING_VIOLATION
                            | ERROR_LOCK_VIOLATION
                            | ERROR_USER_MAPPED_FILE
                            | ERROR_ACCESS_DENIED
                    )
                ) && Instant::now() < until =>
            {
                thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
}
pub fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) => {
            ensure!(
                m.is_file() && m.file_attributes() & 0x400 == 0,
                "不能替换链接或特殊文件 {}",
                path.display()
            );
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
pub struct Transaction {
    changes: Vec<(PathBuf, Option<TempDir>)>,
}
impl Transaction {
    pub fn new() -> Self {
        Self { changes: vec![] }
    }
    pub fn displace(&mut self, dest: &Path) -> Result<()> {
        let backup = if regular(dest)? {
            let dir = tempfile::Builder::new()
                .prefix(".mixr-backup-")
                .tempdir_in(dest.parent().context("未知目录")?)?;
            let old = dir.path().join("old");
            release(|| fs::rename(dest, &old)).with_context(|| {
                format!("无法替换文件 {}，请检查占用或访问权限。", dest.display())
            })?;
            Some(dir)
        } else {
            None
        };
        self.changes.push((dest.to_owned(), backup));
        Ok(())
    }
    #[cfg(test)]
    pub fn replace(&mut self, dest: &Path, data: &[u8]) -> Result<()> {
        let parent = dest.parent().context("缺少文件夹")?;
        self.displace(dest)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut tmp, data)?;
        tmp.as_file().sync_all()?;
        tmp.persist(dest)?;
        Ok(())
    }
    pub fn rollback(&mut self) -> Result<()> {
        let mut failures = vec![];
        while let Some((dest, backup)) = self.changes.pop() {
            if let Some(folder) = backup {
                let old = folder.path().join("old");
                if release(|| fs::rename(&old, &dest)).is_err() {
                    failures.push(format!("{} ← {}", dest.display(), folder.keep().display()));
                }
            } else if let Err(err) = release(|| fs::remove_file(&dest))
                && err.kind() != std::io::ErrorKind::NotFound
            {
                failures.push(dest.display().to_string());
            }
        }
        ensure!(
            failures.is_empty(),
            "以下文件需要手动恢复 {}",
            failures.join("，")
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    #[test]
    fn short_locks_clear_on_replacement_and_recovery() -> Result<()> {
        let temp = crate::test_dir()?;
        let file = temp.path().join("MIXR.exe");
        fs::write(&file, b"original")?;
        let lock = || -> io::Result<_> {
            let handle = fs::File::options().read(true).share_mode(0).open(&file)?;
            Ok(thread::spawn(move || {
                thread::sleep(Duration::from_millis(230));
                drop(handle);
            }))
        };
        let mut tx = Transaction::new();
        let scanner = lock()?;
        tx.replace(&file, b"upgrade")?;
        scanner.join().unwrap();
        assert_eq!(fs::read(&file)?, b"upgrade");
        let scanner = lock()?;
        tx.rollback()?;
        scanner.join().unwrap();
        assert_eq!(fs::read(file)?, b"original");
        Ok(())
    }
    #[test]
    fn permanent_errors_do_not_repeat() {
        let mut attempts = 0;
        let result: io::Result<()> = release(|| {
            attempts += 1;
            Err(io::ErrorKind::InvalidInput.into())
        });
        assert!(result.is_err());
        assert_eq!(attempts, 1);
    }
    #[test]
    fn rollback_and_commit() -> Result<()> {
        let temp = super::super::test_dir()?;
        let a = temp.path().join("state");
        let b = temp.path().join("new");
        fs::write(&a, b"v1")?;
        let mut tx = Transaction::new();
        tx.replace(&a, b"v2")?;
        tx.replace(&b, b"new")?;
        assert!(tx.replace(temp.path(), b"invalid").is_err());
        tx.rollback()?;
        assert_eq!(fs::read(&a)?, b"v1");
        assert!(!b.exists());
        let mut tx = Transaction::new();
        tx.replace(&a, b"v3")?;
        drop(tx);
        assert_eq!(fs::read(a)?, b"v3");
        Ok(())
    }
}
