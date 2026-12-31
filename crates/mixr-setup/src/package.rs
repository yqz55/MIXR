//! Only files whose descriptors were compiled into the wizard can be installed.
//! Hold verified bytes in memory until a protected destination has been created.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;
use zip::ZipArchive;
pub const NETWORK: &str = "modules/Network/MIXR.NetworkService.exe";
pub const BROKER: &str = "modules/Display/MIXR.DisplayLease.exe";
pub const TUN: &str = "modules/Network/wintun.dll";
pub const DRIVERS: &str = "modules/Display/Driver";
pub(super) const FILES: [&str; 14] = [
    "MIXR.exe",
    "MIXR.Codecs.dll",
    NETWORK,
    TUN,
    BROKER,
    crate::cable_package::ARCHIVE,
    "modules/Display/Driver/usbmmIdd.inf",
    "modules/Display/Driver/usbmmidd.cat",
    "modules/Display/Driver/Win32/usbmmIdd.dll",
    "modules/Display/Driver/x64/usbmmIdd.dll",
    "modules/Display/Driver/License.txt",
    "Notices/EasyTier-LICENSE.txt",
    "Notices/Wintun-LICENSE.txt",
    "Notices/MIXR.txt",
];
pub struct Payload {
    pub files: BTreeMap<String, Vec<u8>>,
    // The installed maintenance/uninstall wizard is the original PE image.
    // A personal grant must never be copied into the installation directory.
    pub maintenance: Vec<u8>,
    pub ticket: Zeroizing<String>,
    pub expires: Option<i64>,
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:X}", Sha256::digest(bytes))
}
fn verified(source: impl Read, name: &str, pin: &str, max: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    source.take((max + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= max && digest(&bytes) == pin,
        "安装文件摘要不匹配 {name}"
    );
    Ok(bytes)
}
fn loose(path: &Path, pin: &str, max: usize) -> Result<Vec<u8>> {
    let m = path
        .symlink_metadata()
        .with_context(|| format!("缺少安装文件 {}", path.display()))?;
    ensure!(
        m.is_file() && m.file_attributes() & 0x400 == 0 && m.len() <= max as u64,
        "安装文件类型或大小无效"
    );
    let file = fs::OpenOptions::new().read(true).share_mode(1).open(path)?;
    verified(file, &path.to_string_lossy(), pin, max)
}
impl Payload {
    pub fn read() -> Result<Self> {
        let here = std::env::current_exe()?;
        let root = here.parent().context("缺少安装目录")?;
        let manifest = option_env!("MIXR_PACKAGE_MANIFEST")
            .context("这是独立的安装向导，请从完整的 MIXR 安装包启动。")?;
        let descriptor = option_env!("MIXR_PACKAGE_ARCHIVE").context("缺少安装包摘要")?;
        let grant = option_env!("MIXR_TICKET_HASH")
            .map(|pin| -> Result<_> {
                let expires = option_env!("MIXR_TICKET_EXPIRES")
                    .context("缺少授权截止时间")?
                    .parse::<i64>()?;
                ensure!(expires >= 0, "授权截止时间无效");
                Ok((pin, expires))
            })
            .transpose()?;
        let mut exe = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&here)?;
        let size = exe.metadata()?.len();
        ensure!(size <= 640 << 20, "安装包过大。");
        let mut image = Zeroizing::new(vec![0; size as usize]);
        exe.read_exact(&mut image)?;
        Self::from_image(&image, root, descriptor, manifest, grant)
    }
    fn from_image(
        image: &[u8],
        root: &Path,
        descriptor: &str,
        manifest: &str,
        grant: Option<(&str, i64)>,
    ) -> Result<Self> {
        let (size, archive_pin) = descriptor.split_once(':').context("安装包摘要格式无效")?;
        let start = image.len().checked_sub(size.parse()?);
        // The public ZIP also includes the original, unpacked wizard. Personal
        // builds *only* accept their pinned in-memory archive, never sidecars.
        if grant.is_none() && !start.is_some_and(|p| image[p..].starts_with(b"PK\x03\x04")) {
            ensure!(
                !root.join("ticket").try_exists()?,
                "此安装包没有绑定个人授权。"
            );
            return Ok(Self {
                files: Self::load(manifest, |name, pin, max| loose(&root.join(name), pin, max))?,
                maintenance: image.to_vec(),
                ticket: Zeroizing::new(String::new()),
                expires: None,
            });
        }
        let (stub, bytes) = image.split_at(start.context("安装包不完整")?);
        // Check the exact archive before allowing the ZIP parser to see it.
        ensure!(
            !stub.is_empty() && digest(bytes) == archive_pin,
            "安装包校验失败，请重新获取完整安装包。"
        );
        let mut zip = ZipArchive::new(Cursor::new(bytes))?;
        ensure!(
            zip.len() == FILES.len() + usize::from(grant.is_some()),
            "安装文件数量不匹配"
        );
        let files = Self::load(manifest, |name, pin, max| {
            verified(zip.by_name(name)?, name, pin, max)
        })?;
        let mut ticket = Zeroizing::new(String::new());
        if let Some((pin, _)) = grant {
            *ticket = String::from_utf8(verified(zip.by_name("ticket")?, "ticket", pin, 64)?)?;
            ensure!(
                ticket.len() == 43
                    && ticket
                        .bytes()
                        .all(|v| v.is_ascii_alphanumeric() || v == b'_' || v == b'-'),
                "安装授权格式无效"
            );
        }
        Ok(Self {
            files,
            maintenance: stub.to_vec(),
            ticket,
            expires: grant.map(|(_, expires)| expires),
        })
    }
    pub fn validate(&self, registered: bool) -> Result<()> {
        if registered {
            return Ok(());
        }
        let deadline = self
            .expires
            .context("首次登记需要有效的 MIXR 个人安装包。")?;
        ensure!(
            deadline == 0
                || deadline > SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64,
            "个人安装包的登记授权已过期。"
        );
        Ok(())
    }
    fn load(
        manifest: &str,
        mut read: impl FnMut(&str, &str, usize) -> Result<Vec<u8>>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let map: BTreeMap<String, String> = serde_json::from_str(manifest)?;
        ensure!(
            map.len() == FILES.len() && FILES.iter().all(|v| map.contains_key(*v)),
            "安装清单不完整"
        );
        let mut out = BTreeMap::new();
        let mut budget = 512 << 20;
        for (name, pin) in map {
            let data = read(&name, &pin, budget)?;
            budget -= data.len();
            out.insert(name, data);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_is_pinned_and_rejects_edited_or_extra_entries() -> Result<()> {
        let temp = super::super::test_dir()?;
        let mut pins = BTreeMap::new();
        for name in FILES {
            let file = temp.path().join(name);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, name)?;
            pins.insert(name, digest(name.as_bytes()));
        }
        let doc = serde_json::to_string(&pins)?;
        let load = |doc: &str| Payload::from_image(b"MZ", temp.path(), "999:unused", doc, None);
        let public = load(&doc)?;
        assert_eq!(public.files.len(), FILES.len());
        assert!(public.validate(false).is_err());
        public.validate(true)?;
        fs::write(temp.path().join(TUN), b"changed")?;
        assert!(load(&doc).is_err());
        pins.insert("../outside", String::new());
        assert!(load(&serde_json::to_string(&pins)?).is_err());
        Ok(())
    }
    #[test]
    fn embedded_package_is_pinned_and_maintenance_has_no_grant() -> Result<()> {
        use std::io::Write;
        use zip::{ZipWriter, write::SimpleFileOptions};
        let temp = super::super::test_dir()?;
        let mut pins = BTreeMap::new();
        let token = "X".repeat(43);
        let token_pin = digest(token.as_bytes());
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        for name in FILES {
            zip.start_file(name, opts)?;
            zip.write_all(name.as_bytes())?;
            pins.insert(name, digest(name.as_bytes()));
        }
        let doc = serde_json::to_string(&pins)?;
        let stub = b"MZ-wizard";
        let public = zip.finish()?.into_inner();
        let descriptor = format!("{}:{}", public.len(), digest(&public));
        let exe = [stub.as_slice(), &public].concat();
        let payload = Payload::from_image(&exe, temp.path(), &descriptor, &doc, None)?;
        assert_eq!(payload.maintenance, stub);
        assert_eq!(payload.files.len(), FILES.len());
        assert!(payload.validate(false).is_err());
        payload.validate(true)?;
        let mut zip = ZipWriter::new_append(Cursor::new(public))?;
        zip.start_file("ticket", opts)?;
        zip.write_all(token.as_bytes())?;
        let bytes = zip.finish()?.into_inner();
        let mut exe = [stub.as_slice(), &bytes].concat();
        let descriptor = format!("{}:{}", bytes.len(), digest(&bytes));
        let load =
            |exe: &[u8], grant| Payload::from_image(exe, temp.path(), &descriptor, &doc, grant);
        let payload = load(&exe, Some((&token_pin, 0)))?;
        assert_eq!(payload.maintenance, stub);
        assert_eq!(*payload.ticket, token);
        assert_eq!(payload.files.len(), FILES.len());
        assert!(!payload.files.contains_key("ticket"));
        payload.validate(false)?;
        assert!(load(&exe, None).is_err());
        assert!(load(&exe, Some(("incorrect", 0))).is_err());
        assert!(load(&exe, Some((&token_pin, 1)))?.validate(false).is_err());
        assert!(load(stub, Some((&token_pin, 0))).is_err());
        *exe.last_mut().unwrap() ^= 1;
        assert!(load(&exe, Some((&token_pin, 0))).is_err());
        Ok(())
    }
}
