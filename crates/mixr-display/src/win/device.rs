//! Driver package verification and callback-owned temporary SWD.
//! Only the exact enumerated adapter may receive the fixed attach request.
use super::{consent, text, wide};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::c_void,
    fs, io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Enumeration::Pnp::*, Properties::*},
        Foundation::*,
        Storage::FileSystem::*,
        System::{IO::DeviceIoControl, SystemInformation::*},
    },
    core::{GUID, w},
};

pub(super) const ROOT: &str = r"SWD\MIXRDISPLAY\LEASE2";
// One adapter/monitor per local pipe. The peer cannot choose a PnP ID.
// Slot zero is reserved for the original exclusive projection protocol.
pub(super) const ROOTS: [&str; 5] = [
    ROOT,
    r"SWD\MIXRDISPLAY\EXTEND1",
    r"SWD\MIXRDISPLAY\EXTEND2",
    r"SWD\MIXRDISPLAY\EXTEND3",
    r"SWD\MIXRDISPLAY\EXTEND4",
];
const PARENT: &str = r"HTREE\ROOT\0";
pub(super) const DISPLAY: GUID = GUID::from_u128(0x4d36e968_e325_11ce_bfc1_08002be10318);
pub(super) const MONITOR: GUID = GUID::from_u128(0x4d36e96e_e325_11ce_bfc1_08002be10318);
const INTERFACE: GUID = GUID::from_u128(0xb5ffd75f_da40_4353_8ff8_b6daf6f1d8ca);
const FILES: [(&str, &str); 5] = [
    (
        "usbmmIdd.inf",
        "A8750CA15A86742F3012886C9932BB974158CD2D9779CF891C730D976A47726A",
    ),
    (
        "usbmmidd.cat",
        "470149C4CF9970BA59070AA7C9409C9F63A15727DE99BAB53E7E51F55310779F",
    ),
    (
        r"x64\usbmmIdd.dll",
        "DC135D675127113915A7E5AA9FE57C84EDAD6BE41D0890B265EF124AB26EA9E3",
    ),
    (
        r"Win32\usbmmIdd.dll",
        "07CEEBAECF203FEF39117576D8B49D803C0FB1F6C7AA5175A6EBAB110D54FED2",
    ),
    (
        "License.txt",
        "44C73FC4110979899DBB5054662DE581F7D4350939F19BB2D50574F613314BA2",
    ),
];
pub(super) fn valid_root(id: &str) -> bool {
    let prefix = r"SWD\MIXRDISPLAY\";
    id.len() < 200
        && id.len() > prefix.len()
        && id
            .get(..prefix.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        && id[prefix.len()..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_&.{}-".contains(&b))
}
fn published_name(name: &str) -> bool {
    name.to_ascii_lowercase()
        .strip_prefix("oem")
        .and_then(|n| n.strip_suffix(".inf"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|d| d.is_ascii_digit()))
}
fn check(path: &Path, index: usize) -> Result<()> {
    ensure!(
        consent::hash(path)? == FILES[index].1,
        "显示驱动文件校验失败"
    );
    Ok(())
}
fn system_folder(system: bool) -> Result<PathBuf> {
    let mut buf = [0u16; 1024];
    let n = unsafe {
        if system {
            GetSystemDirectoryW(buf.as_mut_ptr(), 1024)
        } else {
            GetWindowsDirectoryW(buf.as_mut_ptr(), 1024)
        }
    };
    ensure!((1..1024).contains(&n));
    Ok(PathBuf::from(text(&buf)))
}
fn verify_package(name: &str) -> Result<()> {
    ensure!(published_name(name), "驱动程序包名无效");
    let published = system_folder(false)?.join("INF").join(name);
    check(&published, 0)?;
    let mut buf = [0u16; 1024];
    ensure!(
        unsafe {
            SetupGetInfDriverStoreLocationW(
                wide(published.to_str().context("INF 路径无效")?).as_ptr(),
                null(),
                null(),
                buf.as_mut_ptr(),
                1024,
                null_mut(),
            )
        } != 0,
        "未找到驱动程序包"
    );
    let path = PathBuf::from(text(&buf));
    check(&path, 0)?;
    for i in [1, 2] {
        check(&path.with_file_name(FILES[i].0), i)?;
    }
    Ok(())
}
pub(super) fn stage(directory: &Path) -> Result<()> {
    consent::protected(directory)?;
    for sub in ["x64", "Win32"] {
        consent::protected(&directory.join(sub))?;
    }
    // Read only fixed files from the protected installation. Hold read-only
    // handles until Windows finishes copying and validating the signed INF.
    let mut held = vec![];
    for (i, (name, _)) in FILES.iter().enumerate() {
        use std::os::windows::fs::OpenOptionsExt;
        let file = directory.join(name);
        consent::protected(&file)?;
        held.push(
            fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&file)?,
        );
        check(&file, i)?;
    }
    let root = wide(directory.to_str().context("显示驱动目录无效")?);
    let inf = wide(
        directory
            .join(FILES[0].0)
            .to_str()
            .context("驱动信息文件路径无效")?,
    );
    let mut destination = [0u16; 1024];
    if unsafe {
        SetupCopyOEMInfW(
            inf.as_ptr(),
            root.as_ptr(),
            SPOST_PATH,
            0,
            destination.as_mut_ptr(),
            1024,
            null_mut(),
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    let target = text(&destination);
    verify_package(
        Path::new(&target)
            .file_name()
            .and_then(|s| s.to_str())
            .context("驱动发布失败")?,
    )
}

pub(super) fn locate(id: &str) -> Result<Option<u32>> {
    let mut node = 0;
    match unsafe { CM_Locate_DevNodeW(&mut node, wide(id).as_ptr(), 0) } {
        CR_SUCCESS => Ok(Some(node)),
        CR_NO_SUCH_DEVNODE => Ok(None),
        _ => bail!("无法读取显示设备"),
    }
}
pub(super) fn present(root: &str) -> Result<bool> {
    ensure!(valid_root(root));
    Ok(locate(root)?.is_some())
}
fn prop(node: u32, key: &DEVPROPKEY, expected: u32) -> Result<Vec<u8>> {
    let mut data = vec![0u8; 4096];
    let mut size = data.len() as u32;
    let mut kind = 0;
    ensure!(
        unsafe { CM_Get_DevNode_PropertyW(node, key, &mut kind, data.as_mut_ptr(), &mut size, 0) }
            == CR_SUCCESS
            && kind == expected
            && size <= 4096,
        "无法核实设备属性"
    );
    data.truncate(size as usize);
    Ok(data)
}
fn string(node: u32, key: &DEVPROPKEY, kind: u32) -> Result<String> {
    let data = prop(node, key, kind)?;
    ensure!(data.len() % 2 == 0);
    let words = data
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect::<Vec<_>>();
    Ok(String::from_utf16(&words)?
        .trim_end_matches('\0')
        .to_owned())
}
fn class(node: u32, guid: GUID) -> Result<bool> {
    let value = prop(node, &DEVPKEY_Device_ClassGuid, DEVPROP_TYPE_GUID)?;
    Ok(value.len() == 16
        && value[..4] == guid.data1.to_le_bytes()
        && value[4..6] == guid.data2.to_le_bytes()
        && value[6..8] == guid.data3.to_le_bytes()
        && value[8..] == guid.data4)
}
fn name(node: u32) -> Result<String> {
    let mut buf = [0u16; 200];
    ensure!(unsafe { CM_Get_Device_IDW(node, buf.as_mut_ptr(), 200, 0) } == CR_SUCCESS);
    Ok(text(&buf))
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Panel {
    pub name: String,
    pub receipt: String,
}
pub(super) fn installed_driver(published: &str) -> Result<()> {
    verify_package(published)?;
    check(&system_folder(true)?.join(r"drivers\UMDF\usbmmIdd.dll"), 2)
}
pub(super) fn inspect(root: &str) -> Result<Option<Panel>> {
    ensure!(valid_root(root));
    let node = locate(root)?.context("临时设备已移除")?;
    ensure!(
        name(node)?.eq_ignore_ascii_case(root)
            && class(node, DISPLAY)?
            && string(node, &DEVPKEY_Device_Parent, DEVPROP_TYPE_STRING)?
                .eq_ignore_ascii_case(PARENT)
            && string(node, &DEVPKEY_Device_HardwareIds, DEVPROP_TYPE_STRING_LIST)?
                .split('\0')
                .any(|id| id.eq_ignore_ascii_case("usbmmidd")),
        "显示设备身份不符"
    );
    installed_driver(&string(
        node,
        &DEVPKEY_Device_DriverInfPath,
        DEVPROP_TYPE_STRING,
    )?)?;
    let mut child = 0;
    let mut code = unsafe { CM_Get_Child(&mut child, node, 0) };
    let mut panel = None;
    for _ in 0..128 {
        if code == CR_NO_SUCH_DEVNODE {
            return Ok(panel);
        }
        ensure!(code == CR_SUCCESS);
        if class(child, MONITOR)? {
            ensure!(
                panel.is_none()
                    && string(child, &DEVPKEY_Device_Parent, DEVPROP_TYPE_STRING)?
                        .eq_ignore_ascii_case(root),
                "临时设备的显示器数量异常"
            );
            let name = name(child)?;
            ensure!(name.to_ascii_uppercase().starts_with(r"DISPLAY\") && !name.contains('|'));
            let stamp = prop(
                child,
                &DEVPKEY_Device_LastArrivalDate,
                DEVPROP_TYPE_FILETIME,
            )?;
            ensure!(stamp.len() == 8);
            let time = stamp
                .iter()
                .map(|v| format!("{v:02X}"))
                .collect::<Vec<_>>()
                .join("-");
            panel = Some(Panel {
                receipt: format!("MIXR-display-v1|{name}|{time}"),
                name,
            });
        }
        let previous = child;
        code = unsafe { CM_Get_Sibling(&mut child, previous, 0) };
    }
    bail!("设备树过深")
}
fn interface(root: &str) -> Result<Option<String>> {
    ensure!(valid_root(root));
    let mut size = 0;
    let id = wide(root);
    unsafe {
        let status = CM_Get_Device_Interface_List_SizeW(&mut size, &INTERFACE, id.as_ptr(), 0);
        if status == CR_NO_SUCH_DEVNODE || (status == CR_SUCCESS && size < 2) {
            return Ok(None);
        }
        ensure!(status == CR_SUCCESS && size <= 4096);
        let mut buf = vec![0u16; size as usize];
        match CM_Get_Device_Interface_ListW(&INTERFACE, id.as_ptr(), buf.as_mut_ptr(), size, 0) {
            CR_BUFFER_SMALL | CR_NO_SUCH_DEVNODE => return Ok(None),
            CR_SUCCESS => {}
            _ => bail!("无法读取显示接口"),
        }
        let mut entries = buf.split(|&c| c == 0).filter(|s| !s.is_empty());
        let Some(entry) = entries.next() else {
            return Ok(None);
        };
        ensure!(entries.next().is_none(), "同一显示设备有多个接口");
        let path = String::from_utf16(entry)?;
        struct List(HDEVINFO);
        impl Drop for List {
            fn drop(&mut self) {
                unsafe {
                    SetupDiDestroyDeviceInfoList(self.0);
                }
            }
        }
        let set = SetupDiCreateDeviceInfoList(&DISPLAY, null_mut());
        ensure!(set != -1);
        let set = List(set);
        let mut data = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let mut needed = 0;
        ensure!(SetupDiOpenDeviceInterfaceW(set.0, wide(&path).as_ptr(), 0, &mut data) != 0);
        ensure!(
            SetupDiGetDeviceInterfaceDetailW(set.0, &data, null_mut(), 0, &mut needed, &mut info)
                == 0
                && GetLastError() == ERROR_INSUFFICIENT_BUFFER
                && needed != 0
                && name(info.DevInst)?.eq_ignore_ascii_case(root)
                && class(info.DevInst, DISPLAY)?,
            "显示接口的所属设备验证失败"
        );
        Ok(Some(path))
    }
}

type Arrival = std::sync::OnceLock<(usize, i32, String)>;
unsafe extern "system" fn created(
    handle: HSWDEVICE,
    result: i32,
    context: *const c_void,
    id: *const u16,
) {
    if context.is_null() {
        return;
    }
    let arrival = unsafe { &*context.cast::<Arrival>() };
    let mut value = String::new();
    if result >= 0 && !id.is_null() {
        if let Some(len) = (0..200).find(|&i| unsafe { *id.add(i) } == 0) {
            value = text(unsafe { std::slice::from_raw_parts(id, len) });
        }
    }
    let _ = arrival.set((handle as usize, result, value));
}
struct Swd {
    handle: HSWDEVICE,
    arrival: Box<Arrival>,
}
impl Drop for Swd {
    fn drop(&mut self) {
        // The callback can execute inside Close. Its heap allocation must
        // remain valid until the native call returns.
        if !self.handle.is_null() {
            unsafe {
                SwDeviceClose(self.handle);
            }
        }
    }
}
pub(super) struct Temporary {
    pub root: String,
    pub panel: Panel,
    _device: Swd,
}
fn pause() {
    thread::sleep(Duration::from_millis(150));
}
pub(super) fn attach(
    slot: usize,
    mut check: impl FnMut() -> Result<()>,
    stage: &mut u8,
) -> Result<Temporary> {
    check()?;
    let target = ROOTS.get(slot).context("无效的临时显示设备")?;
    ensure!(!present(target)?, "已有临时设备");
    let mut swd = Swd {
        handle: null_mut(),
        arrival: Box::default(),
    };
    let ids = wide("usbmmidd\0");
    let instance = wide(target.rsplit_once('\\').unwrap().1);
    let info = SW_DEVICE_CREATE_INFO {
        cbSize: size_of::<SW_DEVICE_CREATE_INFO>() as u32,
        pszInstanceId: instance.as_ptr(),
        pszzHardwareIds: ids.as_ptr(),
        CapabilityFlags: (SWDeviceCapabilitiesRemovable | SWDeviceCapabilitiesDriverRequired)
            as u32,
        pszDeviceDescription: w!("MIXR Super Screen"),
        ..Default::default()
    };
    let result = unsafe {
        SwDeviceCreate(
            w!("MIXRDISPLAY"),
            w!("HTREE\\ROOT\\0"),
            &info,
            0,
            null(),
            Some(created),
            (&*swd.arrival as *const Arrival).cast(),
            &mut swd.handle,
        )
    };
    if result < 0 {
        return Err(io::Error::from_raw_os_error(result).into());
    }
    *stage = 6;
    while swd.arrival.get().is_none() {
        check()?;
        thread::sleep(Duration::from_millis(20));
    }
    let (handle, status, root) = swd.arrival.get().context("设备回调未完成")?.clone();
    ensure!(
        handle != 0 && handle == swd.handle as usize && status >= 0 && valid_root(&root),
        "设备回调身份异常"
    );
    let selected = loop {
        check()?;
        *stage = 7;
        let Some(path) = interface(&root)? else {
            pause();
            continue;
        };
        *stage = 8;
        if inspect(&root)?.is_some() {
            break path;
        }
        *stage = 9;
        if interface(&root)?.as_ref() != Some(&path) {
            pause();
            continue;
        }
        let raw = unsafe {
            CreateFileW(
                wide(&path).as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            let error = io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(2 | 21 | 32 | 433 | 1167)) {
                pause();
                continue;
            }
            return Err(error.into());
        }
        let _interface = unsafe { OwnedHandle::from_raw_handle(raw) };
        if inspect(&root)?.is_some() {
            break path;
        }
        ensure!(interface(&root)?.as_ref() == Some(&path));
        check()?;
        let (command, mut returned) = (0x10u32, 0u32);
        // Exactly one attach. Never retry after issuing the command, even
        // when a transport error leaves its completion ambiguous.
        if unsafe {
            DeviceIoControl(
                raw,
                2307084,
                (&command as *const u32).cast(),
                4,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        break path;
    };
    *stage = 10;
    let mut seen = None;
    let mut quiet = Instant::now();
    loop {
        check()?;
        let panel = inspect(&root)?;
        if panel != seen {
            seen = panel;
            quiet = Instant::now();
        }
        if quiet.elapsed() >= Duration::from_millis(800)
            && let Some(panel) = seen.take()
        {
            *stage = 11;
            ensure!(interface(&root)?.as_ref() == Some(&selected));
            return Ok(Temporary {
                root,
                panel,
                _device: swd,
            });
        }
        pause();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_roots_and_driver_names() {
        assert!(valid_root(ROOT));
        assert!(valid_root(r"SWD\MIXRDISPLAY\LEASE2&7.{A}"));
        for id in [
            r"ROOT\MIXRDISPLAY\0000",
            r"SWD\MIXRDISPLAY\",
            r"SWD\MIXRDISPLAY\FAKE\ROOT",
            r"SWD\OTHER\LEASE2",
            "SWD\\MIXRDISPLAY\\x\0",
        ] {
            assert!(!valid_root(id));
        }
        assert!(published_name("OEM23.INF"));
        for name in ["oem.inf", "oem0.inf.exe", r"..\oem1.inf", "oem-1.inf"] {
            assert!(!published_name(name));
        }
    }
    #[test]
    fn callback_copies_only_first_bounded_identity() {
        let event = Arrival::new();
        let ctx = (&event as *const Arrival).cast();
        let id = wide(ROOT);
        unsafe {
            created(42usize as _, 0, ctx, id.as_ptr());
            created(43usize as _, -1, ctx, null());
        }
        drop(id);
        assert_eq!(event.get().unwrap(), &(42, 0, ROOT.into()));
        let bad = Arrival::new();
        unsafe {
            created(
                42usize as _,
                0,
                (&bad as *const Arrival).cast(),
                [65u16; 200].as_ptr(),
            );
        }
        assert!(bad.get().unwrap().2.is_empty());
    }
}
