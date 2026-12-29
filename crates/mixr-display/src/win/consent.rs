use super::*;
use std::path::Path;
use std::{
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    System::Threading::*,
};

pub(super) struct Local(pub *mut std::ffi::c_void);
impl Drop for Local {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
pub(super) fn plain(path: &Path) -> Result<std::fs::Metadata> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.file_attributes() & 0x400 == 0, "不允许重解析点");
    Ok(meta)
}
pub(super) fn protected(path: &Path) -> Result<()> {
    plain(path)?;
    let name = wide(path.to_str().context("无效的路径")?);
    let (mut owner, mut acl, mut desc) = (null_mut(), null_mut(), null_mut());
    unsafe {
        ensure!(
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut desc
            ) == 0,
            "读取访问控制列表失败"
        );
        let _guard = Local(desc);
        let admin = |sid| {
            IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        };
        ensure!(
            !owner.is_null() && admin(owner) && !acl.is_null() && IsValidAcl(acl) != 0,
            "路径所有者无效"
        );
        for i in 0..(*acl).AceCount {
            let mut ace = null_mut();
            ensure!(
                GetAce(acl, i as _, &mut ace) != 0 && !ace.is_null(),
                "读取访问权限失败"
            );
            let head = ace.cast::<ACE_HEADER>();
            if (*head).AceType == 1 {
                continue;
            }
            ensure!(
                (*head).AceType == 0 && (*head).AceSize as usize >= size_of::<ACCESS_ALLOWED_ACE>(),
                "无法验证访问权限"
            );
            let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
            let sid = (&raw mut (*allow).SidStart).cast();
            ensure!(
                (*allow).Mask & 0x500d0156 == 0 || (IsValidSid(sid) != 0 && admin(sid)),
                "系统目录存在非管理员写权限"
            );
        }
    }
    Ok(())
}
pub(super) fn sid(process: HANDLE) -> Result<String> {
    unsafe {
        let mut token = null_mut();
        ensure!(
            OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0,
            "读取用户令牌失败"
        );
        let mut data = [0u64; 128];
        let mut needed = 0;
        let ok = GetTokenInformation(
            token,
            TokenUser,
            data.as_mut_ptr().cast(),
            size_of_val(&data) as u32,
            &mut needed,
        );
        CloseHandle(token);
        let mut ptr = null_mut();
        ensure!(
            ok != 0
                && ConvertSidToStringSidW((*data.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut ptr)
                    != 0,
            "读取用户 SID 失败"
        );
        let _buffer = Local(ptr.cast());
        let n = (0..256)
            .find(|i| *ptr.add(*i) == 0)
            .context("用户 SID 过长")?;
        Ok(text(std::slice::from_raw_parts(ptr, n)))
    }
}
pub(super) fn hash(path: &Path) -> Result<String> {
    plain(path)?;
    let mut file = fs::OpenOptions::new().read(true).share_mode(1).open(path)?;
    let mut sha = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Ok(format!("{:X}", sha.finalize()))
}
pub(super) fn record() -> Result<PathBuf> {
    let folder = super::install::folder(&windows_sys::Win32::UI::Shell::FOLDERID_ProgramData)?
        .join("MIXR-System");
    protected(&folder)?;
    let file = folder.join("registration.json");
    ensure!(plain(&file)?.len() <= 32768, "本机登记文件过大");
    protected(&file)?;
    Ok(file)
}
#[derive(serde::Deserialize, serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Registration {
    pub owner: String,
    pub fingerprint: String,
    pub application: String,
    pub native_screen: Option<String>,
    pub super_screen: Option<String>,
    #[serde(default)]
    pub display_revoked: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
impl Registration {
    pub fn read() -> Result<Self> {
        let raw = fs::read_to_string(record()?)?;
        let r: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        ensure!(
            !r.application.is_empty()
                && !r.fingerprint.is_empty()
                && r.owner.starts_with("S-1-")
                && r.owner
                    .chars()
                    .skip(2)
                    .all(|c| c == '-' || c.is_ascii_digit()),
            "本机登记无效"
        );
        Ok(r)
    }
    pub fn app(&self) -> PathBuf {
        PathBuf::from(&self.application).join("MIXR.exe")
    }
    pub fn scope(&self, hash: &str) -> String {
        format!(
            "demand2:{}",
            digest(
                [
                    "MIXR/display/swd2/usbmmidd/2.0.0.1",
                    &self.owner,
                    &self.fingerprint,
                    &self.application.to_uppercase(),
                    hash
                ]
                .join("\0")
            )
        )
    }
    pub fn native(scope: &str, key: &str) -> String {
        format!("desktop3:{}", digest([scope, key].join("\0")))
    }
    pub fn current() -> Result<(Self, String)> {
        ensure!(dpi::local(), "请在本机控制台启用显示许可");
        let r = Self::read()?;
        let exe = std::env::current_exe()?;
        ensure!(
            !r.display_revoked
                && r.app()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&exe.to_string_lossy())
                && r.owner == sid(unsafe { GetCurrentProcess() })?,
            "未授权的桌面进程"
        );
        let scope = r.scope(&hash(&exe)?);
        Ok((r, scope))
    }
}
