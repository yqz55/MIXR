use super::*;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Devices::Display::*,
    Foundation::*,
    Graphics::Gdi::*,
    System::{RemoteDesktop::*, StationsAndDesktops::*, SystemInformation::*},
    UI::{
        Shell::GetScaleFactorForMonitor,
        WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION},
    },
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
}

#[derive(Clone, Copy, Debug)]
pub struct Platform {
    pub server: bool,
    pub remote: bool,
    pub local_display: bool,
    pub build: u32,
}

/// Use the product type: desktop and Server can have the same build number.
pub fn platform() -> Platform {
    let mut os = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        ..Default::default()
    };
    // RtlGetVersion selects the extended structure from dwOSVersionInfoSize.
    let known = unsafe { RtlGetVersion((&raw mut os).cast()) } == 0;
    let mut session = 0;
    let remote = unsafe {
        let console = WTSGetActiveConsoleSessionId();
        GetSystemMetrics(SM_REMOTESESSION) != 0
            || (ProcessIdToSessionId(std::process::id(), &mut session) != 0
                && session != 0
                && console != u32::MAX
                && session != console)
    };
    Platform {
        server: known && matches!(os.wProductType, 2 | 3), // domain controller or server
        remote,
        local_display: local(),
        build: if known { os.dwBuildNumber } else { 0 },
    }
}

#[repr(C)]
struct Query {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min: i32,
    current: i32,
    max: i32,
}
#[repr(C)]
struct Set {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    level: i32,
}
const _: () = assert!(size_of::<Query>() == 32 && size_of::<Set>() == 24);

pub(super) fn local() -> bool {
    unsafe {
        let mut session = 0;
        if GetSystemMetrics(SM_REMOTESESSION) != 0
            || ProcessIdToSessionId(std::process::id(), &mut session) == 0
            || session == 0
            || session != WTSGetActiveConsoleSessionId()
        {
            return false;
        }
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desktop.is_null() {
            return false;
        }
        let mut name = [0u16; 64];
        let ok =
            GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr().cast(), 128, null_mut())
                != 0;
        CloseDesktop(desktop);
        ok && text(&name).eq_ignore_ascii_case("Default")
    }
}
#[derive(Clone)]
struct Readback {
    plan: ScreenPlan,
    identity: (String, i32, u32, u32, i32, u32, u32),
    scale: ScreenScale,
    effective: i32,
}
impl Readback {
    fn read(plan: &ScreenPlan) -> Result<Self> {
        // Private source-level packets must never be tried on an unrecognized OS.
        let mut os = OSVERSIONINFOW {
            dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as _,
            ..Default::default()
        };
        ensure!(
            size_of::<usize>() == 8
                && unsafe { RtlGetVersion(&mut os) } == 0
                && os.dwMajorVersion == 10
                && os.dwMinorVersion == 0
                && matches!(
                    os.dwBuildNumber,
                    17763 | 18362 | 18363 | 19041
                        ..=19045 | 20348 | 22000 | 22621 | 22631 | 26100 | 26200 | 26300
                )
                && local(),
            "当前系统不支持按屏缩放"
        );
        let layout = Layout::read()?;
        let o = layout.verified_output(plan)?;
        let monitor = unsafe {
            MonitorFromPoint(
                POINT {
                    x: o.position.0,
                    y: o.position.1,
                },
                0,
            )
        };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as _;
        ensure!(
            !o.path.is_empty()
                && !monitor.is_null()
                && unsafe { GetMonitorInfoW(monitor, &raw mut info.monitorInfo) } != 0
                && text(&info.szDevice).eq_ignore_ascii_case(&o.gdi),
            "无法确认所选屏幕"
        );
        let s = o.route.sourceInfo;
        let t = o.route.targetInfo;
        let mut query = Query {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: -3,
                size: size_of::<Query>() as _,
                adapterId: s.adapterId,
                id: s.id,
            },
            min: 0,
            current: 0,
            max: 0,
        };
        let mut effective = 0;
        ensure!(
            unsafe { DisplayConfigGetDeviceInfo(&raw mut query.header) } == 0
                && unsafe { GetScaleFactorForMonitor(monitor, &mut effective) } == 0,
            "无法读取缩放"
        );
        Ok(Self {
            plan: plan.clone(),
            identity: (
                o.gdi.clone(),
                s.adapterId.HighPart,
                s.adapterId.LowPart,
                s.id,
                t.adapterId.HighPart,
                t.adapterId.LowPart,
                t.id,
            ),
            scale: ScreenScale::decode(query.min, query.current, query.max)?,
            effective,
        })
    }
    fn verified(&self) -> bool {
        self.effective == self.scale.current
    }
    fn same(&self, other: &Self) -> bool {
        self.plan == other.plan
            && self.identity == other.identity
            && self.scale.values == other.scale.values
            && self.scale.recommended == other.scale.recommended
    }
    fn write(&self, percent: i32) -> Result<()> {
        let packet = Set {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: -4,
                size: size_of::<Set>() as _,
                adapterId: LUID {
                    HighPart: self.identity.1,
                    LowPart: self.identity.2,
                },
                id: self.identity.3,
            },
            level: self.scale.offset(percent)?,
        };
        ensure!(
            unsafe { DisplayConfigSetDeviceInfo(&raw const packet.header) } == 0,
            "Windows 拒绝按屏缩放"
        );
        Ok(())
    }
    fn settle(&self, target: i32) -> Result<ScreenScale> {
        for _ in 0..20 {
            let current = Self::read(&self.plan)?;
            ensure!(self.same(&current), "缩放来源发生变化");
            if current.verified() && current.scale.current == target {
                return Ok(current.scale);
            }
            if current.scale.current != self.scale.current && current.scale.current != target {
                break;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        bail!("Windows 未确认所选缩放")
    }
    fn undo(&self, expected: i32) -> Result<()> {
        let now = Self::read(&self.plan)?;
        ensure!(now.same(self), "缩放来源发生变化");
        if now.scale.current != expected || now.scale.current == self.scale.current {
            ensure!(now.verified(), "Windows 未确认本地缩放");
            return Ok(());
        }
        now.write(self.scale.current)?;
        now.settle(self.scale.current)?;
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Dpi(Option<(Readback, i32)>);
impl Dpi {
    pub fn apply(&mut self, plan: &ScreenPlan, req: Option<&ScaleRequest>) -> Result<ScreenScale> {
        let from = Readback::read(plan)?;
        ensure!(
            from.verified() && self.0.as_ref().is_none_or(|(o, _)| from.same(o)),
            "缩放来源未确认"
        );
        let Some(req) = req else {
            return Ok(from.scale);
        };
        ensure!(req.expected == from.scale.current, "Windows 缩放已变化");
        if req.percent == req.expected {
            return Ok(from.scale);
        }
        if self.0.as_ref().is_some_and(|(_, a)| *a != req.expected) {
            self.0 = None;
        }
        let previous = self.0.clone();
        let original = self.0.as_ref().map_or(&from, |(o, _)| o).clone();
        self.0 = Some((original, req.percent));
        let result = from
            .write(req.percent)
            .and_then(|_| from.settle(req.percent));
        if result.is_err() {
            from.undo(req.percent)?;
            self.0 = previous;
        }
        result
    }
    pub fn restore(&mut self) -> Result<()> {
        if let Some((o, p)) = &self.0 {
            o.undo(*p)?;
        }
        self.0 = None;
        Ok(())
    }
}
