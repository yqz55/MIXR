//! Emit attribution from the Cargo graph used on Windows. Only the normal
//! dependencies of the four distributed binaries are included.
use super::hash;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    path::Path,
    process::Command,
};

fn cargo(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .current_dir(root)
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "cargo {} failed: {}",
        args[0],
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(out.stdout)
}
pub fn collect(root: &Path) -> Result<String> {
    let mut result = String::from(include_str!("../NOTICES.txt"));
    for name in [
        "Host-NOTICE.txt",
        "Lucide.txt",
        "Recovery-LICENSE.txt",
        "GPL-3.0.txt",
        "AGPL-3.0.txt",
        "LGPL-3.0.txt",
        "Amyuni.txt",
        "VB-CABLE.txt",
        "AMF.txt",
        "FFmpeg.md",
        "GCC-Runtime.txt",
        "GPL-2.0.txt",
        "LGPL-2.1.txt",
        "NVENC.txt",
        "oneVPL.txt",
        "WinPthreads.txt",
        "x264.txt",
        "x265.txt",
    ] {
        let body = fs::read_to_string(root.join("licenses").join(name))?;
        writeln!(result, "\n----- {name} -----\n{body}")?;
    }
    for name in ["NotoSansSC-OFL.txt", "Geist-OFL.txt"] {
        let body = fs::read_to_string(root.join("assets/fonts").join(name))?;
        writeln!(result, "\n----- {name} -----\n{body}")?;
    }
    let mut texts = BTreeMap::new();
    let mut packages = BTreeMap::new();
    for (workspace, targets) in [
        (
            root.to_owned(),
            &["mixr-desktop", "mixr-display", "mixr-installer"][..],
        ),
        (root.join("network"), &["mixr-network-service"][..]),
    ] {
        let mut opts = vec![
            "tree",
            "--locked",
            "--target",
            "x86_64-pc-windows-msvc",
            "--prefix",
            "none",
            "--edges",
            "normal",
            "--format",
            "{p}",
        ];
        for p in targets {
            opts.extend(["-p", p]);
        }
        let tree = String::from_utf8(cargo(&workspace, &opts)?)?;
        let active = tree
            .lines()
            .map(|line| line.trim_end_matches(" (*)"))
            .collect::<BTreeSet<_>>();
        let metadata: Value = serde_json::from_slice(&cargo(
            &workspace,
            &[
                "metadata",
                "--format-version=1",
                "--locked",
                "--filter-platform",
                "x86_64-pc-windows-msvc",
            ],
        )?)?;
        for p in metadata["packages"]
            .as_array()
            .context("missing package list")?
        {
            if !p["source"]
                .as_str()
                .is_some_and(|s| s.starts_with("registry+"))
            {
                continue;
            }
            let name = p["name"].as_str().context("package name")?;
            let version = p["version"].as_str().context("package version")?;
            let key = format!("{name} v{version}");
            if !active.contains(key.as_str()) || packages.contains_key(&key) {
                continue;
            }
            let folder = Path::new(p["manifest_path"].as_str().context("manifest")?)
                .parent()
                .context("manifest parent")?;
            let mut refs = BTreeMap::new();
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    continue;
                }
                let file = entry.file_name().to_string_lossy().into_owned();
                let label = file.to_ascii_uppercase();
                if ![
                    "LICENSE",
                    "LICENCE",
                    "COPYING",
                    "UNLICENSE",
                    "NOTICE",
                    "COPYRIGHT",
                    "PATENTS",
                ]
                .iter()
                .any(|prefix| label.starts_with(prefix))
                {
                    continue;
                }
                let content = fs::read(entry.path())?;
                if content.is_empty() || content.contains(&0) {
                    continue;
                }
                let id = hash(&content)[..16].to_owned();
                refs.insert(file, id.clone());
                texts
                    .entry(id)
                    .or_insert_with(|| String::from_utf8_lossy(&content).into_owned());
            }
            let license = p["license"].as_str().unwrap_or("See package files");
            let mut row = format!("{license}  https://crates.io/crates/{name}/{version}");
            for (file, id) in refs {
                write!(row, "\n    {file} [{id}]")?;
            }
            packages.insert(key, row);
        }
    }
    ensure!(!packages.is_empty(), "no dependency licenses collected");
    writeln!(result, "\n----- Rust packages -----")?;
    for (key, row) in packages {
        writeln!(result, "{key}  {row}")?;
    }
    for (id, text) in texts {
        writeln!(result, "\n----- [{id}] -----\n{text}")?;
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distributed_dependencies_and_legacy_notices() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let out = collect(root)?;
        for key in [
            "Lucide.txt",
            "NotoSansSC-OFL.txt",
            "Geist-OFL.txt",
            "Recovery-LICENSE.txt",
            "VB-CABLE.txt",
            "www.vb-cable.com",
            "rustls-rustcrypto v",
            "eframe v",
            "x25519-dalek v",
        ] {
            ensure!(out.contains(key), "missing {key}");
        }
        assert!(!out.contains(root.to_string_lossy().as_ref()));
        Ok(())
    }
}
