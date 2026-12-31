//! Build a single-process Windows installer. Only the hashes and expiry are
//! compiled into the wizard. The payload and grant never enter Cargo's cache.
#[path = "../../../build-support/cable.rs"]
mod cable;
mod notices;
mod version;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::Command,
};
use zeroize::Zeroizing;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};
type Manifest = BTreeMap<String, String>;
const DRIVER_FILES: [(&str, &str); 5] = [
    (
        "License.txt",
        "44C73FC4110979899DBB5054662DE581F7D4350939F19BB2D50574F613314BA2",
    ),
    (
        "usbmmidd.cat",
        "470149C4CF9970BA59070AA7C9409C9F63A15727DE99BAB53E7E51F55310779F",
    ),
    (
        "usbmmIdd.inf",
        "A8750CA15A86742F3012886C9932BB974158CD2D9779CF891C730D976A47726A",
    ),
    (
        "Win32/usbmmIdd.dll",
        "07CEEBAECF203FEF39117576D8B49D803C0FB1F6C7AA5175A6EBAB110D54FED2",
    ),
    (
        "x64/usbmmIdd.dll",
        "DC135D675127113915A7E5AA9FE57C84EDAD6BE41D0890B265EF124AB26EA9E3",
    ),
];
const WINTUN: &str = "E5DA8447DC2C320EDC0FC52FA01885C103DE8C118481F683643CACC3220DAFCE";
fn hash(bytes: &[u8]) -> String {
    format!("{:X}", Sha256::digest(bytes))
}
fn file_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut h = Sha256::new();
    std::io::copy(&mut file, &mut h)?;
    Ok(format!("{:X}", h.finalize()))
}
fn stage(
    base: &Path,
    files: &mut Manifest,
    dest: &str,
    src: &Path,
    pin: Option<&str>,
) -> Result<()> {
    ensure!(!files.contains_key(dest), "duplicate input");
    let path = base.join(dest);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::copy(src, &path).with_context(|| format!("missing {}", src.display()))?;
    let actual = file_hash(&path)?;
    if let Some(expected) = pin {
        ensure!(actual == expected, "vendor checksum mismatch: {dest}")
    }
    files.insert(dest.to_string(), actual);
    Ok(())
}
fn compile(root: &Path, packages: &[&str], release: bool, env: &Manifest) -> Result<PathBuf> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    let dir = root.join("target");
    cmd.current_dir(root)
        .arg("build")
        .arg("--locked")
        .arg("--target-dir")
        .arg(&dir)
        .env_remove("MIXR_PACKAGE_MANIFEST")
        .env_remove("MIXR_PACKAGE_ARCHIVE")
        .env_remove("MIXR_TICKET_HASH")
        .env_remove("MIXR_TICKET_EXPIRES")
        .envs(env);
    for p in packages {
        cmd.arg("-p").arg(p);
    }
    if release {
        cmd.arg("--release");
    }
    ensure!(
        cmd.status()?.success(),
        "cargo build failed for {packages:?}"
    );
    Ok(dir.join(if release { "release" } else { "debug" }))
}
fn archive(
    folder: &Path,
    manifest: &Manifest,
    ticket: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    let mut zip = ZipWriter::new(Cursor::new(&mut *bytes));
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(3));
    for name in manifest.keys() {
        zip.start_file(name, opts)?;
        if name == "ticket" {
            zip.write_all(ticket.context("missing installer grant")?)?;
        } else {
            std::io::copy(&mut File::open(folder.join(name))?, &mut zip)?;
        }
    }
    zip.finish()?;
    let mut zip = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
    ensure!(zip.len() == manifest.len());
    for (name, pin) in manifest {
        let mut input = zip.by_name(name)?;
        let mut h = Sha256::new();
        std::io::copy(&mut input, &mut h)?;
        ensure!(
            format!("{:X}", h.finalize()) == *pin,
            "archive mismatch for {name}"
        );
    }
    Ok(bytes)
}
fn receipt(value: &str) -> Result<i64> {
    let value = value.trim();
    if value == "0" {
        return Ok(0);
    }
    ensure!(
        value.bytes().all(|b| b.is_ascii_digit()),
        "invalid ticket receipt"
    );
    let deadline = value.parse::<i64>()?;
    ensure!(
        deadline
            > std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs() as i64,
        "ticket expired"
    );
    Ok(deadline)
}
// The private output inherits the input ticket's access rules, not dist's
// broader ACL. Apply them to the empty file before writing any grant bytes.
fn copy_permissions(source: &Path, dest: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::*;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let mut size = 0;
    let acl = DACL_SECURITY_INFORMATION;
    // A Windows ACL is at most 64 KiB, plus the relative descriptor.
    let mut buffer = vec![0u64; 8192 + 32];
    let descriptor = buffer.as_mut_ptr().cast();
    unsafe {
        if GetFileSecurityW(
            wide(source).as_ptr(),
            acl,
            descriptor,
            std::mem::size_of_val(buffer.as_slice()) as u32,
            &mut size,
        ) == 0
            || SetFileSecurityW(
                wide(dest).as_ptr(),
                acl | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            ) == 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}
fn assemble(stub: &Path, data: &[u8], dest: &Path, grant: Option<&Path>) -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut exe = File::options()
        .read(true)
        .write(true)
        .share_mode(0)
        .create_new(true)
        .open(dest)?;
    if let Some(path) = grant {
        copy_permissions(path, dest)?;
    }
    let stub_size = std::io::copy(&mut File::open(stub)?, &mut exe)?;
    exe.write_all(data)?;
    exe.sync_all()?;
    exe.seek(SeekFrom::Start(0))?;
    let mut h = Sha256::new();
    std::io::copy(&mut (&mut exe).take(stub_size), &mut h)?;
    ensure!(
        format!("{:X}", h.finalize()) == file_hash(stub)?,
        "wizard mismatch"
    );
    let mut h = Sha256::new();
    std::io::copy(&mut exe, &mut h)?;
    ensure!(
        format!("{:X}", h.finalize()) == hash(data),
        "payload mismatch"
    );
    Ok(())
}
fn package(root: &Path, release: bool, ticket: Option<PathBuf>) -> Result<()> {
    let dist = root.join("dist");
    fs::create_dir_all(&dist)?;
    // Hold the lock until publication so concurrent packages cannot build
    // the desktop and installer from two different workspace versions.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dist.join(".package.lock"))?;
    lock.try_lock().context("另一个打包任务正在运行")?;
    let stage_dir = tempfile::Builder::new()
        .prefix(".package-")
        .tempdir_in(&dist)?;
    let publish = stage_dir.path().join("publish");
    fs::create_dir(&publish)?;
    let dir = stage_dir.path().join("MIXR");
    let network = compile(
        &root.join("network"),
        &["mixr-network-service"],
        release,
        &Manifest::new(),
    )?;
    let version = version::prepare(root, release)?;
    let apps = compile(
        root,
        &["mixr-desktop", "mixr-display"],
        release,
        &Manifest::new(),
    )?;
    let mut files = Manifest::new();
    let mut inputs = Manifest::new();
    for (dest, src) in [
        ("MIXR.exe", apps.join("MIXR.exe")),
        (
            "MIXR.Codecs.dll",
            root.join("vendor/ffmpeg/MIXR.Codecs.dll"),
        ),
        (
            "modules/Network/MIXR.NetworkService.exe",
            network.join("mixr-network-service.exe"),
        ),
        (
            "modules/Display/MIXR.DisplayLease.exe",
            apps.join("mixr-display-lease.exe"),
        ),
        ("Notices/EasyTier-LICENSE.txt", root.join("network/LICENSE")),
        (
            "Notices/Wintun-LICENSE.txt",
            root.join("network/drivers/wintun/LICENSE.txt"),
        ),
    ] {
        stage(&dir, &mut files, dest, &src, None)?;
    }
    stage(
        &dir,
        &mut files,
        "modules/Network/wintun.dll",
        &root.join("network/drivers/wintun/amd64/wintun.dll"),
        Some(WINTUN),
    )?;
    stage(
        &dir,
        &mut files,
        cable::ARCHIVE,
        &root.join("apps/xtask/drivers/Audio/VBCABLE_Driver_Pack46.zip"),
        Some(cable::SHA256),
    )?;
    for (name, pin) in DRIVER_FILES {
        stage(
            &dir,
            &mut files,
            &format!("modules/Display/Driver/{name}"),
            &root.join("apps/xtask/drivers/Display/Driver").join(name),
            Some(pin),
        )?;
    }
    let notices = notices::collect(root)?;
    let notices = notices.as_bytes();
    fs::write(dir.join("Notices/MIXR.txt"), notices)?;
    files.insert("Notices/MIXR.txt".into(), hash(notices));
    inputs.insert(
        "MIXR_PACKAGE_MANIFEST".into(),
        serde_json::to_string(&files)?,
    );
    let mut grant = Zeroizing::new(String::new());
    if let Some(path) = &ticket {
        ensure!(path.metadata()?.len() <= 1024, "invalid ticket file");
        let mut expires = path.clone().into_os_string();
        expires.push(".expires");
        let deadline =
            receipt(&fs::read_to_string(expires).context("ticket requires its .expires receipt")?)?;
        *grant = fs::read_to_string(path)?;
        let token = grant.trim().as_bytes();
        ensure!(
            token.len() == 43
                && token
                    .iter()
                    .all(|x| x.is_ascii_alphanumeric() || matches!(*x, b'-' | b'_')),
            "invalid ticket"
        );
        files.insert("ticket".into(), hash(token));
        inputs.insert("MIXR_TICKET_HASH".into(), hash(token));
        inputs.insert("MIXR_TICKET_EXPIRES".into(), deadline.to_string());
    }
    let payload = archive(
        &dir,
        &files,
        ticket.as_ref().map(|_| grant.trim().as_bytes()),
    )?;
    inputs.insert(
        "MIXR_PACKAGE_ARCHIVE".into(),
        format!("{}:{}", payload.len(), hash(&payload)),
    );
    let wizard = compile(root, &["mixr-installer"], release, &inputs)?;
    let wizard = wizard.join("MIXR-Setup.exe");
    let stem = format!(
        "MIXR-{version}-windows-x64{}{}",
        if release { "" } else { "-debug" },
        if files.contains_key("ticket") {
            "-private"
        } else {
            ""
        }
    );
    let exe = publish.join(format!("{stem}.exe"));
    assemble(&wizard, &payload, &exe, ticket.as_deref())?;
    let digest = file_hash(&exe)?;
    fs::write(
        exe.with_extension("exe.sha256"),
        format!("{digest}  {stem}.exe\n"),
    )?;
    // Preserve the original unpacked, inspectable public upgrade package.
    // Do not fan out a personal grant into additional files or archives.
    if ticket.is_none() {
        stage(&dir, &mut files, "MIXR-Setup.exe", &wizard, None)?;
        let zip = publish.join(format!("{stem}.zip"));
        let bytes = archive(&dir, &files, None)?;
        fs::write(&zip, bytes.as_slice())?;
        let zip_digest = file_hash(&zip)?;
        ensure!(zip_digest == hash(&bytes), "zip mismatch");
        fs::write(
            zip.with_extension("zip.sha256"),
            format!("{zip_digest}  {stem}.zip\n"),
        )?;
        fs::write(
            publish.join("checksums.json"),
            serde_json::to_vec_pretty(&files)?,
        )?;
        fs::rename(&dir, publish.join("MIXR"))?;
    }
    let target = dist.join(format!("{stem}-{}", &digest[..12]));
    ensure!(
        !target.try_exists()?,
        "package already exists at {}",
        target.display()
    );
    fs::rename(&publish, &target)?;
    println!("{}", target.join(format!("{stem}.exe")).display());
    Ok(())
}
fn main() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut args = std::env::args().skip(1);
    ensure!(
        args.next().as_deref() == Some("package"),
        "cargo run -p xtask -- package [--release] [--ticket PATH]"
    );
    let mut release = false;
    let mut ticket = None;
    while let Some(opt) = args.next() {
        match opt.as_str() {
            "--release" => release = true,
            "--ticket" => ticket = Some(PathBuf::from(args.next().context("missing ticket path")?)),
            _ => bail!("unknown option: {opt}"),
        }
    }
    package(root, release, ticket)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verify_archive() -> Result<()> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test");
        fs::create_dir_all(&base)?;
        let tmp = tempfile::tempdir_in(&base)?;
        let root = tmp.path();
        let input = root.join("a");
        fs::write(&input, b"test")?;
        let mut m = Manifest::new();
        stage(root, &mut m, "dir/test", &input, Some(&hash(b"test")))?;
        let data = archive(root, &m, None)?;
        let setup = root.join("setup.exe");
        assemble(&input, &data, &setup, Some(&input))?;
        assert_eq!(fs::read(setup)?, [b"test".as_slice(), &data].concat());
        let token = b"synthetic";
        m.insert("ticket".into(), hash(token));
        archive(root, &m, Some(token))?;
        assert!(!root.join("ticket").exists());
        fs::write(root.join("dir/test"), b"changed")?;
        assert!(archive(root, &m, Some(token)).is_err());
        Ok(())
    }
    #[test]
    fn permanent_grants_require_an_explicit_zero() {
        assert_eq!(receipt("0").unwrap(), 0);
        for invalid in ["", "-1", "00", "+0", "1", "expired"] {
            assert!(receipt(invalid).is_err());
        }
        assert!(receipt("4102444800").is_ok());
    }
}
