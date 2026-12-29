//! DPAPI CurrentUser records. No cleartext key material on disk.
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    ptr::*,
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
use zeroize::Zeroizing;
pub fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("LOCALAPPDATA").context("未知用户目录")?).join("MIXR-Rust"))
}
pub fn system() -> Result<PathBuf> {
    Ok(PathBuf::from(std::env::var_os("ProgramData").context("未知系统目录")?).join("MIXR-System"))
}
pub fn protect(input: &[u8], decrypt: bool, machine: bool) -> Result<Zeroizing<Vec<u8>>> {
    let blob = CRYPT_INTEGER_BLOB {
        cbData: input.len().try_into()?,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let flags = CRYPTPROTECT_UI_FORBIDDEN
        | if machine && !decrypt {
            CRYPTPROTECT_LOCAL_MACHINE
        } else {
            0
        };
    // Both DPAPI functions return buffers allocated by LocalAlloc.
    unsafe {
        let ok = if decrypt {
            CryptUnprotectData(&blob, null_mut(), null(), null(), null(), flags, &mut out)
        } else {
            CryptProtectData(&blob, null(), null(), null(), null(), flags, &mut out)
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(!out.pbData.is_null(), "DPAPI 未返回数据");
        let slice = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let v = Zeroizing::new(slice.to_vec());
        zeroize::Zeroize::zeroize(slice);
        LocalFree(out.pbData.cast());
        Ok(v)
    }
}
pub fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("无效文件位置")?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
pub fn save(path: &Path, v: &impl Serialize) -> Result<()> {
    let b = Zeroizing::new(serde_json::to_vec(v)?);
    atomic(path, &protect(&b, false, false)?)
}
pub fn load<T: DeserializeOwned>(path: &Path) -> Result<T> {
    ensure!(path.metadata()?.len() <= 4 << 20, "本机数据过大");
    let bytes = protect(&fs::read(path)?, true, false)?;
    Ok(serde_json::from_slice(&bytes)?)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dpapi_roundtrip_and_tamper() -> Result<()> {
        let mut b = protect(b"MIXR-test", false, false)?;
        assert_eq!(&**protect(&b, true, false)?, b"MIXR-test");
        b[0] ^= 1;
        assert!(protect(&b, true, false).is_err());
        Ok(())
    }
}
