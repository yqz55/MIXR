//! Import the user-owned, DPAPI-protected MIXR v1 records without changing the old installation.
use super::{
    identity::{Identity, LEGACY_RELAY, RELAY, Registration},
    vault,
};
use anyhow::{Context, Result, ensure};
use mixr_core::Profile;
use serde::Deserialize;
use std::{fs, path::Path};
fn read_pfx(blob: &[u8], fp: &str) -> Result<Identity> {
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
    let leaf = pair.certs()[0].as_der();
    ensure!(
        mixr_auth::digest(leaf).eq_ignore_ascii_case(fp),
        "登记资料与设备证书不匹配"
    );
    Identity::from_der(leaf, pair.key().as_der())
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
    let key = old.join("identity.v1");
    ensure!(key.metadata()?.len() <= 65536, "设备身份过大");
    let pfx = vault::protect(&fs::read(key)?, true, false)?;
    let identity = read_pfx(&pfx, &receipt.fingerprint)?;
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
        assert!(read_pfx(b"invalid", "").is_err());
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
