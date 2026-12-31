//! The root workspace version is the last assigned desktop version. Reserve
//! a patch before compiling a release so every embedded version matches.
use anyhow::{Context, Result};
use std::{fs, path::Path, process::Command};

fn next(current: &str, previous: impl Iterator<Item = String>) -> Result<String> {
    let (series, patch) = current
        .rsplit_once('.')
        .context("expected major.minor.patch")?;
    let (major, minor) = series
        .split_once('.')
        .context("expected major.minor.patch")?;
    major.parse::<u16>()?;
    minor.parse::<u16>()?;
    let prefix = format!("MIXR-{series}.");
    let mut last = patch.parse::<u16>()?;
    for folder in previous {
        if let Some((p, suffix)) = folder
            .strip_prefix(&prefix)
            .and_then(|name| name.split_once("-windows-x64-"))
            && !suffix.starts_with("debug-")
            && let Ok(p) = p.parse::<u16>()
        {
            last = last.max(p);
        }
    }
    let patch = last
        .checked_add(1)
        .context("补丁版本已达 Windows 文件版本上限，请升级次版本")?;
    Ok(format!("{series}.{patch}"))
}

pub fn prepare(root: &Path, release: bool) -> Result<String> {
    let path = root.join("Cargo.toml");
    let original = fs::read_to_string(&path)?;
    let doc = toml_edit::Document::parse(original.as_str())?;
    let field = &doc.as_table()["workspace"]["package"]["version"];
    let current = field
        .as_str()
        .context("missing workspace.package.version")?;
    if !release {
        return Ok(current.to_owned());
    }
    let folders = fs::read_dir(root.join("dist"))?
        .map(|entry| entry.map(|f| f.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<Vec<_>>>()?;
    let version = next(current, folders.into_iter())?;
    let mut updated = original.clone();
    updated.replace_range(
        field.span().context("missing version span")?,
        &format!("\"{version}\""),
    );

    // Let Cargo update only the local workspace entries. Never regenerate
    // the lockfile from scratch or resolve new dependencies over the network.
    let lock = root.join("Cargo.lock");
    let old_lock = fs::read(&lock)?;
    fs::write(&path, updated)?;
    let synced = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args([
            "tree",
            "--color",
            "never",
            "--offline",
            "-p",
            "xtask",
            "--depth",
            "0",
            "--prefix",
            "none",
        ])
        .output();
    if !synced.as_ref().is_ok_and(|result| {
        result.status.success()
            && result
                .stdout
                .starts_with(format!("xtask v{version} ").as_bytes())
    }) {
        fs::write(&path, original)?;
        fs::write(&lock, old_lock)?;
        let result = synced?;
        anyhow::bail!(
            "无法同步桌面版本 {version}。{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    eprintln!("MIXR {current} → {version}");
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_advance_even_after_cleanup_and_across_private_packages() {
        let empty = || std::iter::empty();
        assert_eq!(next("0.6.0", empty()).unwrap(), "0.6.1");
        assert_eq!(next("0.6.1", empty()).unwrap(), "0.6.2");
        let packages = [
            "MIXR-0.6.9-windows-x64-ABC",
            "MIXR-0.6.10-windows-x64-private-DEF",
            "MIXR-0.6.12-windows-x64-debug-123",
            "MIXR-0.5.99-windows-x64-ABC",
        ];
        assert_eq!(
            next("0.6.1", packages.into_iter().map(String::from)).unwrap(),
            "0.6.11"
        );
        assert!(next("0.6.65535", empty()).is_err());
    }

    #[test]
    fn two_releases_sync_the_workspace_without_editing_other_versions() -> Result<()> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test");
        fs::create_dir_all(&base)?;
        let tmp = tempfile::tempdir_in(base)?;
        let root = tmp.path();
        fs::create_dir(root.join("dist"))?;
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/main.rs"), "fn main() {}")?;
        let manifest = "[workspace]\n[workspace.package]\nversion = \"0.6.0\" # keep\n\
                        [package]\nname = \"xtask\"\nversion.workspace = true\nedition = \"2024\"\n\
                        [package.metadata]\nversion = \"0.6.0\"\n";
        fs::write(root.join("Cargo.toml"), manifest)?;
        fs::write(root.join("Cargo.lock"), "version = 4\n")?;
        for expected in ["0.6.1", "0.6.2"] {
            assert_eq!(prepare(root, true)?, expected);
            assert_eq!(
                fs::read_to_string(root.join("Cargo.toml"))?,
                manifest.replacen("0.6.0", expected, 1)
            );
            assert!(
                fs::read_to_string(root.join("Cargo.lock"))?
                    .contains(&format!("version = \"{expected}\""))
            );
        }
        Ok(())
    }

    #[test]
    fn development_package_keeps_workspace_and_lock_untouched() -> Result<()> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test");
        fs::create_dir_all(&base)?;
        let tmp = tempfile::tempdir_in(base)?;
        let manifest = "[workspace.package]\nversion = \"0.6.1\"\n";
        fs::write(tmp.path().join("Cargo.toml"), manifest)?;
        assert_eq!(prepare(tmp.path(), false)?, "0.6.1");
        assert_eq!(fs::read_to_string(tmp.path().join("Cargo.toml"))?, manifest);
        assert!(!tmp.path().join("Cargo.lock").exists());
        Ok(())
    }
}
