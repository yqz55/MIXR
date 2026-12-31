//! Import the user-owned, DPAPI-protected MIXR v1 records without changing the old installation.
use super::{
    identity::{Identity, LEGACY_RELAY, RELAY, Registration},
    vault,
};
use anyhow::{Context, Result, ensure};
use mixr_core::Profile;
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

/// Read a CurrentUser-protected device PFX without requiring a receipt.
/// Authentication of this identity against the installation is the caller's job.
pub fn read_legacy_device(path: &Path) -> Result<Identity> {
    let mut file = fs::File::options()
        .read(true)
        .share_mode(1)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && (1..=65536).contains(&meta.len()),
        "旧版设备证书文件无效"
    );
    let mut blob = vec![0; meta.len() as usize];
    file.read_exact(&mut blob)?;
    let pfx =
        vault::protect(&blob, true, false).context("当前 Windows 用户无法解密旧版设备证书")?;
    read_pfx(&pfx)
}

fn read_pfx(blob: &[u8]) -> Result<Identity> {
    use p12_keystore::{KeyStore, Pkcs12ImportPolicy};
    // The v1 writer stores one self-signed leaf and its PKCS#8 identity
    // in a PFX with no additional passphrase inside the DPAPI record.
    let store = KeyStore::from_pkcs12(blob, "", Pkcs12ImportPolicy::Strict)
        .context("无法读取旧版 MIXR 证书")?;
    let (_, pair) = store.private_key_chain().context("设备身份与证书不匹配")?;
    ensure!(
        store.entries_len() == 1 && pair.certs().len() == 1,
        "设备证书数量异常"
    );
    Identity::from_der(pair.certs()[0].as_der(), pair.key().as_der())
}
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Receipt {
    fingerprint: String,
    registration: Registration,
}
pub fn import_legacy() -> Result<bool> {
    let home = vault::home()?;
    let old = home.parent().context("应用目录无效")?.join("MIXR");
    migrate(&old, &home)
}
fn migrate(old: &Path, new: &Path) -> Result<bool> {
    if new.join("membership.v1").try_exists()? || !old.join("membership.v1").try_exists()? {
        return Ok(false);
    }
    let mut receipt: Receipt = vault::load(&old.join("membership.v1"))?;
    if receipt.registration.membership.server == LEGACY_RELAY {
        receipt.registration.membership.server = RELAY.into();
    }
    receipt
        .registration
        .validate()
        .context("旧版登记记录无效")?;
    let identity = read_legacy_device(&old.join("identity.v1"))?;
    ensure!(
        identity
            .fingerprint()
            .eq_ignore_ascii_case(&receipt.fingerprint),
        "登记资料与设备证书不匹配"
    );
    let lease = Identity::read(&old.join("network-identity.v1"))?;
    let mut p = if old.join("profile.v1").try_exists()? {
        vault::load::<Profile>(&old.join("profile.v1"))?
    } else {
        Profile {
            local_address: receipt.registration.address.clone(),
            ..Profile::default()
        }
    };
    p.membership = Some(receipt.registration.membership);
    p.validate()?;
    // Never overwrite a partially registered different device.
    let target = new.join("identity.v2");
    if target.try_exists()? {
        ensure!(
            Identity::read(&target)?.fingerprint() == identity.fingerprint(),
            "新版设备身份与旧版不符"
        )
    }
    vault::save(&target, &identity)?;
    vault::save(&new.join("network-identity.v1"), &lease)?;
    vault::save(&new.join("profile.v1"), &p)?;
    for name in ["applications.json", "capture-display", "super-output.v3"] {
        let f = old.join(name);
        if f.is_file() && !new.join(name).exists() && f.metadata()?.len() <= 256 * 1024 {
            vault::atomic(&new.join(name), &fs::read(f)?)?
        }
    }
    // Receipt is the commit marker, written only after validating both identities.
    vault::save(
        &new.join("membership.v1"),
        &serde_json::json!({"Fingerprint":identity.fingerprint(),"Registration":{"Membership":p.membership,"Address":receipt.registration.address}}),
    )?;
    Ok(true)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_profile_never_creates_files() -> Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let d = tmp.path();
        assert!(!migrate(&d.join("old"), &d.join("new"))?);
        assert_eq!(fs::read_dir(d)?.count(), 0);
        assert!(read_pfx(b"invalid").is_err());
        let path = d.join("identity.v1");
        fs::write(&path, vec![0; 65537])?;
        assert!(read_legacy_device(&path).is_err());
        fs::write(&path, b"not DPAPI")?;
        assert!(read_legacy_device(&path).is_err());
        Ok(())
    }
}
#[cfg(test)]
#[test]
fn import_dotnet_fixture() -> Result<()> {
    use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
    let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let old = match std::env::var_os("MIXR_TEST_SYNTHETIC_V1") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => {
            let dir = temp.path();
            let id = Identity::create()?;
            let pair = PrivateKeyChain::new(
                "device",
                PrivateKey::from_der(&id.key()?)?,
                [Certificate::from_der(&id.der()?)?],
            );
            let mut ks = KeyStore::new();
            ks.add_entry("device", KeyStoreEntry::PrivateKeyChain(pair));
            vault::atomic(
                &dir.join("identity.v1"),
                &vault::protect(&ks.writer("").write()?, false, false)?,
            )?;
            // The original installer retained keys but could roll back a receipt.
            let recovered = read_legacy_device(&dir.join("identity.v1"))?;
            assert_eq!(recovered.fingerprint(), id.fingerprint());
            assert!(!dir.join("membership.v1").exists());
            vault::save(&dir.join("network-identity.v1"), &Identity::create()?)?;
            vault::save(
                &dir.join("membership.v1"),
                &serde_json::json!({"Fingerprint":id.fingerprint(),"Registration":{"Address":"10.77.84.2","Membership":{"network":"test","secret":"s".repeat(32),"server":LEGACY_RELAY}}}),
            )?;
            dir.to_owned()
        }
    };
    let dest = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    assert!(migrate(Path::new(&old), dest.path())?);
    assert!(!migrate(Path::new(&old), dest.path())?);
    let p: Profile = vault::load(&dest.path().join("profile.v1"))?;
    p.validate()?;
    assert_eq!(p.membership.unwrap().server, RELAY);
    let migrated: Receipt = vault::load(&dest.path().join("membership.v1"))?;
    migrated.registration.validate()?;
    let id = Identity::read(&dest.path().join("identity.v2"))?;
    let lease = Identity::read(&dest.path().join("network-identity.v1"))?;
    assert_ne!(id.fingerprint(), lease.fingerprint());
    Ok(())
}
