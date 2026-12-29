//! Local maintenance of the one v1 root-enumerated adapter. Never use a
//! hardware class, display index, EDID or v2 lease as a removal target.
use super::{Layout, Registration, consent, device, dpi, install, layout, service, text, wide};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    ptr::{null, null_mut},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Properties::*},
        Foundation::*,
        Security::*,
        Storage::FileSystem::FILE_SHARE_READ,
        System::Threading::{CreateMutexW, ReleaseMutex},
    },
    core::{GUID, w},
};

const ROOT: &str = r"ROOT\MIXRDISPLAY\0000";
const TAG: &str = "MIXR-display-v1";
const SEAL: GUID = GUID::from_u128(0x55894893_17eb_41a3_8684_f4c3c32730f4);
const OWNER: DEVPROPKEY = DEVPROPKEY {
    fmtid: SEAL,
    pid: 2,
};
const PROVISIONED: DEVPROPKEY = DEVPROPKEY {
    fmtid: SEAL,
    pid: 3,
};

fn receipt_child(tag: &str) -> Option<&str> {
    let mut parts = tag.split('|');
    if parts.next()? != TAG {
        return None;
    }
    let id = parts.next()?;
    let mut path = id.split('\\');
    if id.len() >= 200 || path.next()? != "DISPLAY" {
        return None;
    }
    for _ in 0..2 {
        let part = path.next()?;
        if part.is_empty()
            || !part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_&.-".contains(&c))
        {
            return None;
        }
    }
    if path.next().is_some() {
        return None;
    }
    let stamp = parts.next()?;
    if parts.next().is_some()
        || stamp.len() != 23
        || !stamp
            .split('-')
            .all(|s| s.len() == 2 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return None;
    }
    Some(id)
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct Snapshot {
    receipt: String,
    child: String,
    arrival: Option<[u8; 8]>,
    registration: String,
}
static PREVIEW: Mutex<Option<Snapshot>> = Mutex::new(None);

fn matches_seals(
    root: &str,
    tag: &str,
    child: &str,
    parent: &str,
    seal: &str,
    present: bool,
    live: &[String],
) -> bool {
    root.eq_ignore_ascii_case(ROOT)
        && parent.eq_ignore_ascii_case(ROOT)
        && receipt_child(tag).is_some_and(|id| id.eq_ignore_ascii_case(child))
        && tag == seal
        && match live {
            [] => !present,
            [one] => present && one.eq_ignore_ascii_case(child),
            _ => false,
        }
}

fn grant_ok(reg: &Registration, tag: &str, app_hash: &str) -> bool {
    let Some(child) = receipt_child(tag) else {
        return false;
    };
    let grant = reg.super_screen.as_deref().unwrap_or_default();
    if grant.is_empty() {
        return true;
    }
    if grant.starts_with("demand2:") {
        // Current grants authorize only SWD; never substitute one for a seal.
        return grant == reg.scope(app_hash);
    }
    let payload = [
        "super/1/usbmmidd-2.0.0.1",
        &reg.owner,
        &reg.fingerprint,
        &child.to_ascii_uppercase(),
        &tag.to_ascii_uppercase(),
    ]
    .join("\0");
    STANDARD.encode(Sha256::digest(payload.as_bytes())) == grant
}

struct InfoSet(HDEVINFO);
impl Drop for InfoSet {
    fn drop(&mut self) {
        unsafe {
            SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}
fn data() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}
impl InfoSet {
    fn new(handle: HDEVINFO) -> Result<Self> {
        if handle == -1 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self(handle))
    }
    fn open(class: &GUID, id: &str) -> Result<Option<(Self, SP_DEVINFO_DATA)>> {
        let set = Self::new(unsafe { SetupDiCreateDeviceInfoList(class, null_mut()) })?;
        let mut d = data();
        if unsafe { SetupDiOpenDeviceInfoW(set.0, wide(id).as_ptr(), null_mut(), 0, &mut d) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_SUCH_DEVINST as i32) {
                return Ok(None);
            }
            return Err(err.into());
        }
        let cls = d.ClassGuid;
        ensure!(
            (cls.data1, cls.data2, cls.data3, cls.data4)
                == (class.data1, class.data2, class.data3, class.data4)
                && set.id(&d)?.eq_ignore_ascii_case(id),
            "设备类别或实例不符"
        );
        Ok(Some((set, d)))
    }
    fn id(&self, d: &SP_DEVINFO_DATA) -> Result<String> {
        let mut value = [0u16; 256];
        ensure!(
            unsafe { SetupDiGetDeviceInstanceIdW(self.0, d, value.as_mut_ptr(), 256, null_mut()) }
                != 0
        );
        Ok(text(&value))
    }
    fn property(&self, d: &SP_DEVINFO_DATA, key: &DEVPROPKEY, expected: u32) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; 4096];
        let (mut size, mut kind) = (0, 0);
        let ok = unsafe {
            SetupDiGetDevicePropertyW(
                self.0,
                d,
                key,
                &mut kind,
                buf.as_mut_ptr(),
                4096,
                &mut size,
                0,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(Vec::new());
            }
            return Err(err.into());
        }
        ensure!(kind == expected && size <= 4096, "旧版设备属性无效");
        buf.truncate(size as usize);
        Ok(buf)
    }
    fn string(&self, d: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Result<String> {
        let kind = if key.pid == DEVPKEY_Device_HardwareIds.pid
            && key.fmtid.data1 == DEVPKEY_Device_HardwareIds.fmtid.data1
        {
            DEVPROP_TYPE_STRING_LIST
        } else {
            DEVPROP_TYPE_STRING
        };
        let raw = self.property(d, key, kind)?;
        ensure!(raw.len() % 2 == 0);
        let values = raw
            .chunks_exact(2)
            .map(|s| u16::from_le_bytes([s[0], s[1]]))
            .collect::<Vec<_>>();
        Ok(String::from_utf16(&values)?
            .trim_end_matches('\0')
            .to_owned())
    }
    fn verify_driver(&self, d: &SP_DEVINFO_DATA) -> Result<()> {
        ensure!(
            self.id(d)?.eq_ignore_ascii_case(ROOT)
                && self
                    .string(d, &DEVPKEY_Device_Parent)?
                    .eq_ignore_ascii_case(r"HTREE\ROOT\0")
                && self
                    .string(d, &DEVPKEY_Device_HardwareIds)?
                    .split('\0')
                    .any(|id| id.eq_ignore_ascii_case("usbmmidd")),
            "无法验证旧版显示设备来源"
        );
        device::installed_driver(&self.string(d, &DEVPKEY_Device_DriverInfPath)?)
    }
}

fn inspect(
    reg: &Registration,
    registration: &str,
    app_hash: &str,
) -> Result<(InfoSet, SP_DEVINFO_DATA, Snapshot)> {
    let (adapter, d) = InfoSet::open(&device::DISPLAY, ROOT)?.context("没有旧版 MIXR 显示设备")?;
    adapter.verify_driver(&d)?;
    let tag = adapter.string(&d, &OWNER)?;
    let expected = receipt_child(&tag).context("旧版设备登记标记不完整")?;
    ensure!(
        grant_ok(reg, &tag, app_hash),
        "旧版显示设备与本机登记不匹配"
    );
    // A detached child can retain the persisted parent and ownership seal.
    // Query that exact device even when it has no active display path.
    let (monitor, m) = InfoSet::open(&device::MONITOR, expected)?.context("旧版显示器记录缺失")?;
    let child = monitor.id(&m)?;
    let parent = monitor.string(&m, &DEVPKEY_Device_Parent)?;
    let seal = monitor.string(&m, &PROVISIONED)?;
    let present = device::locate(&child)?.is_some();
    let monitors = InfoSet::new(unsafe {
        SetupDiGetClassDevsW(&device::MONITOR, null(), null_mut(), DIGCF_PRESENT)
    })?;
    let mut live = Vec::new();
    let mut arrival = None;
    for i in 0..=4096 {
        ensure!(i != 4096, "显示设备数量异常");
        let mut item = data();
        if unsafe { SetupDiEnumDeviceInfo(monitors.0, i, &mut item) } == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_ITEMS as i32) {
                break;
            }
            return Err(err.into());
        }
        if !monitors
            .string(&item, &DEVPKEY_Device_Parent)?
            .eq_ignore_ascii_case(ROOT)
        {
            continue;
        }
        live.push(monitors.id(&item)?);
        let stamp = monitors.property(
            &item,
            &DEVPKEY_Device_LastArrivalDate,
            DEVPROP_TYPE_FILETIME,
        )?;
        arrival = Some(
            stamp
                .try_into()
                .map_err(|_| anyhow::anyhow!("显示器接入时间无效"))?,
        );
    }
    ensure!(
        matches_seals(
            &adapter.id(&d)?,
            &tag,
            &child,
            &parent,
            &seal,
            present,
            &live
        ),
        "旧设备标记、父设备或活动显示器已变化"
    );
    Ok((
        adapter,
        d,
        Snapshot {
            receipt: tag,
            child,
            arrival,
            registration: registration.to_owned(),
        },
    ))
}

fn physical_remains(layout: &Layout, child: &str) -> bool {
    layout.paths.len() == layout.outputs.len()
        && layout.outputs.iter().any(|o| {
            !o.path.trim().is_empty()
                && !o.indirect
                && !layout::owned(&o.path, child)
                && o.id == super::digest(o.path.to_uppercase())
        })
}

fn local_admin() -> Result<()> {
    let mut sid = [0u64; 16];
    let mut len = size_of_val(&sid) as u32;
    let mut member = 0;
    unsafe {
        ensure!(
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                null_mut(),
                sid.as_mut_ptr().cast(),
                &mut len
            ) != 0
                && CheckTokenMembership(null_mut(), sid.as_ptr() as _, &mut member) != 0
                && member != 0,
            "此操作需要管理员身份"
        );
    }
    ensure!(
        dpi::local() && cfg!(target_arch = "x86_64"),
        "请在本机控制台操作"
    );
    Ok(())
}

fn available() -> Result<()> {
    ensure!(
        service::free()? && install::broker_idle()?,
        "请先退出超级屏，等待显示设备释放"
    );
    Ok(())
}

fn validate() -> Result<(InfoSet, SP_DEVINFO_DATA, Snapshot)> {
    local_admin()?;
    available()?;
    let exe = std::env::current_exe()?;
    let reg = Registration::read()?;
    let app = std::path::PathBuf::from(&reg.application);
    ensure!(
        reg.owner == super::user_sid()?
            && app.is_absolute()
            && ["MIXR-Setup.exe", "MIXR.exe"].iter().any(|file| exe
                .to_string_lossy()
                .eq_ignore_ascii_case(&app.join(file).to_string_lossy())),
        "请从已登记的本机安装执行维护"
    );
    for path in [&app, &exe, &reg.app()] {
        consent::protected(path)?;
    }
    let record_hash = consent::hash(&consent::record()?)?;
    let actual = inspect(&reg, &record_hash, &consent::hash(&reg.app())?)?;
    ensure!(
        physical_remains(&Layout::read()?, &actual.2.child),
        "没有可确认的其他活动实体屏，已保留旧版显示器"
    );
    Ok(actual)
}

/// Snapshot immediately before local confirmation. Never expose this to
/// peer handlers. Repeating the query replaces the pending local preview.
pub fn legacy_available() -> bool {
    let preview = validate().ok().map(|(_, _, state)| state);
    let Ok(mut slot) = PREVIEW.lock() else {
        return false;
    };
    *slot = preview;
    slot.is_some()
}

struct Guard(HANDLE);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}
fn exclusive() -> Result<Guard> {
    unsafe {
        let h = CreateMutexW(null(), 1, w!("Global\\MIXR.Display.Setup"));
        ensure!(!h.is_null(), "无法锁定显示维护");
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            bail!("已有显示维护正在进行");
        }
        Ok(Guard(h))
    }
}

/// Called only by the locally confirmed maintenance action. No parameters
/// allow the caller to nominate a different adapter or override the seals.
pub fn remove_legacy() -> Result<()> {
    let _guard = exclusive()?;
    let record = consent::record()?;
    let _locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&record)?;
    let preview = PREVIEW
        .lock()
        .map_err(|_| anyhow::anyhow!("显示状态异常"))?
        .take();
    let (_, _, first) = validate()?;
    ensure!(
        preview.as_ref().is_none_or(|prior| prior == &first),
        "确认后显示设备已变化"
    );
    let (set, d, last) = validate()?;
    ensure!(
        first == last && consent::hash(&record)? == last.registration,
        "显示登记或设备已变化"
    );
    set.verify_driver(&d)?;
    ensure!(
        set.string(&d, &OWNER)? == first.receipt
            && physical_remains(&Layout::read()?, &first.child)
    );
    local_admin()?;
    available()?;
    if unsafe { SetupDiCallClassInstaller(DIF_REMOVE, set.0, &d) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    drop(set);
    let start = Instant::now();
    while InfoSet::open(&device::DISPLAY, ROOT)?.is_some() {
        ensure!(
            start.elapsed() < Duration::from_secs(5),
            "已提交移除请求，Windows 尚未确认移除"
        );
        thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const CHILD: &str = r"DISPLAY\DEFAULT_MONITOR\1&0123456&0&UID256";
    const RECEIPT: &str =
        r"MIXR-display-v1|DISPLAY\DEFAULT_MONITOR\1&0123456&0&UID256|01-02-03-04-05-06-07-08";
    #[test]
    fn detached_and_live_require_both_seals() {
        let live = vec![CHILD.to_owned()];
        assert!(matches_seals(
            ROOT,
            RECEIPT,
            CHILD,
            ROOT,
            RECEIPT,
            false,
            &[]
        ));
        assert!(matches_seals(
            ROOT, RECEIPT, CHILD, ROOT, RECEIPT, true, &live
        ));
        for (root, name, parent, seal) in [
            (r"ROOT\DISPLAY\0000", CHILD, ROOT, RECEIPT),
            (ROOT, CHILD, r"ROOT\DISPLAY\0000", RECEIPT),
            (ROOT, CHILD, ROOT, ""),
            (ROOT, "DISPLAY\\X\\1", ROOT, RECEIPT),
        ] {
            assert!(!matches_seals(
                root,
                RECEIPT,
                name,
                parent,
                seal,
                false,
                &[]
            ));
        }
        assert!(!matches_seals(
            ROOT, RECEIPT, CHILD, ROOT, RECEIPT, false, &live
        ));
        assert!(!matches_seals(
            ROOT,
            RECEIPT,
            CHILD,
            ROOT,
            RECEIPT,
            true,
            &[]
        ));
        assert!(!matches_seals(
            ROOT,
            RECEIPT,
            CHILD,
            ROOT,
            RECEIPT,
            true,
            &[CHILD.into(), CHILD.into()]
        ));
        assert!(!matches_seals(
            ROOT,
            RECEIPT,
            CHILD,
            ROOT,
            RECEIPT,
            true,
            &["OTHER".into()]
        ));
    }
    #[test]
    fn rejects_malformed_receipts() {
        for invalid in [
            RECEIPT.replace("01-02", "X1-02"),
            RECEIPT.replace("DEFAULT_MONITOR", ""),
            RECEIPT.replace("DISPLAY", "SWD"),
            RECEIPT.replace("UID256", "UID/1"),
            format!("{RECEIPT}|extra"),
            RECEIPT.replace("-08", ""),
            RECEIPT.replace("v1", "v2"),
        ] {
            assert!(receipt_child(&invalid).is_none());
        }
    }
    #[test]
    fn registration_binding() {
        let mut reg = Registration {
            owner: "S-1-5-21-1".into(),
            fingerprint: "local".into(),
            application: "MIXR".into(),
            native_screen: None,
            super_screen: None,
            display_revoked: false,
            extra: Default::default(),
        };
        assert!(grant_ok(&reg, RECEIPT, "hash"));
        reg.super_screen = Some(reg.scope("hash"));
        assert!(grant_ok(&reg, RECEIPT, "hash"));
        assert!(!grant_ok(&reg, RECEIPT, "changed"));
        let record = format!(
            "super/1/usbmmidd-2.0.0.1\0S-1-5-21-1\0local\0{CHILD}\0{}",
            RECEIPT.to_uppercase()
        );
        reg.super_screen = Some(STANDARD.encode(Sha256::digest(record.as_bytes())));
        assert!(grant_ok(&reg, RECEIPT, "hash"));
        reg.fingerprint = "other".into();
        assert!(!grant_ok(&reg, RECEIPT, "hash"));
        assert!(!physical_remains(&Layout::default(), CHILD));
    }
}
