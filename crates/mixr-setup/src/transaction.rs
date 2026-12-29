//! Replace only regular files on the same volume. Keep backups beside the old
//! files until the service has reported a fresh healthy startup.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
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
    pub fn capture(&mut self, dest: &Path) -> Result<()> {
        let backup = if regular(dest)? {
            let dir = tempfile::Builder::new()
                .prefix(".mixr-backup-")
                .tempdir_in(dest.parent().context("未知目录")?)?;
            let path = dir.path().join("old");
            fs::copy(dest, &path)?;
            fs::File::open(&path)?.metadata()?;
            Some(dir)
        } else {
            None
        };
        self.changes.push((dest.to_owned(), backup));
        Ok(())
    }
    pub fn displace(&mut self, dest: &Path) -> Result<()> {
        let backup = if regular(dest)? {
            let dir = tempfile::Builder::new()
                .prefix(".mixr-backup-")
                .tempdir_in(dest.parent().context("未知目录")?)?;
            fs::rename(dest, dir.path().join("old"))
                .context("无法移动原文件，请先退出正在运行的程序。")?;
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
                if fs::rename(&old, &dest).is_err() {
                    failures.push(format!("{} ← {}", dest.display(), folder.keep().display()));
                }
            } else if let Err(err) = fs::remove_file(&dest)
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
