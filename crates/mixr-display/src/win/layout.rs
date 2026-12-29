use super::*;
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows_sys::Win32::{Devices::Display::*, Foundation::*, Graphics::Gdi::*};
type PathInfo = DISPLAYCONFIG_PATH_INFO;
type Mode = DISPLAYCONFIG_MODE_INFO;

#[derive(Clone)]
pub(super) struct Output {
    pub id: String,
    pub name: String,
    pub gdi: String,
    pub path: String,
    pub indirect: bool,
    pub w: u32,
    pub h: u32,
    pub rate: u32,
    pub position: (i32, i32),
    pub route: PathInfo,
}
impl Output {
    pub fn mode(&self) -> String {
        format!("{}x{}@{}", self.w, self.h, self.rate)
    }
    pub fn primary(&self) -> bool {
        self.position == (0, 0)
    }
    pub fn matches(&self, p: &ScreenPlan) -> bool {
        self.id == p.id
            && p.size().ok() == Some((self.w, self.h))
            && (p.rate == 0 || p.rate.abs_diff(self.rate) <= 1)
    }
    pub fn choice(&self, approved: bool, managed: bool) -> VirtualChoice {
        let mut modes = Vec::new();
        let device = wide(&self.gdi);
        for i in 0..4096 {
            let mut m = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            if unsafe { EnumDisplaySettingsW(device.as_ptr(), i, &mut m) } == 0 {
                break;
            }
            if m.dmBitsPerPel != 32
                || !(320..=16384).contains(&m.dmPelsWidth)
                || !(200..=16384).contains(&m.dmPelsHeight)
                || !(10..=1000).contains(&m.dmDisplayFrequency)
            {
                continue;
            }
            modes.push((
                m.dmPelsWidth * m.dmPelsHeight,
                m.dmDisplayFrequency,
                m.dmPelsWidth,
                m.dmPelsHeight,
            ));
        }
        modes.sort_unstable();
        modes.dedup();
        let current = self.mode();
        let mut modes: Vec<_> = std::iter::once(current.clone())
            .chain(
                modes
                    .iter()
                    .rev()
                    .map(|(_, hz, w, h)| format!("{w}x{h}@{hz}"))
                    .filter(|s| s != &current),
            )
            .take(512)
            .collect();
        if managed {
            for size in SIZES {
                if modes.len() == 512 {
                    break;
                }
                let mode = format!("{size}@0");
                if !modes.contains(&mode)
                    && ScreenPlan::parse(&self.id, &mode)
                        .and_then(|p| single(self.route, &p, false)?.set(true))
                        .is_ok()
                {
                    modes.push(mode);
                }
            }
        }
        let output = ScreenOffer {
            id: if managed {
                demand_key()
            } else {
                self.id.clone()
            },
            label: format!("{} · {}×{} · {} Hz", self.name, self.w, self.h, self.rate),
            approved: approved && !self.path.is_empty(),
            virtual_output: self.indirect || managed,
            temporary: self.path.is_empty(),
        };
        VirtualChoice { output, modes }
    }
}
#[derive(Clone, Default)]
pub(super) struct Layout {
    pub paths: Vec<PathInfo>,
    modes: Vec<Mode>,
    pub outputs: Vec<Output>,
}
fn check(err: u32) -> Result<()> {
    if err != 0 {
        return Err(std::io::Error::from_raw_os_error(err as i32)).context("Windows 显示配置失败");
    }
    Ok(())
}
fn target(p: &PathInfo) -> Option<(String, String)> {
    let t = p.targetInfo;
    let mut name = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as _,
            adapterId: t.adapterId,
            id: t.id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut name.header) } != 0 {
        return None;
    }
    Some((
        text(&name.monitorDevicePath),
        text(&name.monitorFriendlyDeviceName)
            .chars()
            .filter(|c| !c.is_control())
            .collect(),
    ))
}
fn read_output(index: usize, p: &PathInfo, modes: &[Mode]) -> Option<Output> {
    let (s, t) = (p.sourceInfo, p.targetInfo);
    let m = modes.get(unsafe { s.Anonymous.modeInfoIdx } as usize)?;
    if m.infoType != DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE || t.targetAvailable == 0 {
        return None;
    }
    let mode = unsafe { m.Anonymous.sourceMode };
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as _,
            adapterId: s.adapterId,
            id: s.id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&raw mut source.header) } != 0 {
        return None;
    }
    let gdi = text(&source.viewGdiDeviceName);
    if gdi.is_empty() {
        return None;
    }
    let (path, label) = target(p).unwrap_or_default();
    static SALT: OnceLock<[u8; 16]> = OnceLock::new();
    let id = if path.trim().is_empty() {
        let salt = SALT.get_or_init(|| {
            getrandom::u64()
                .unwrap_or(0)
                .to_le_bytes()
                .repeat(2)
                .try_into()
                .unwrap()
        });
        digest(format!(
            "{salt:?}:{}:{}:{}",
            t.adapterId.HighPart, t.adapterId.LowPart, t.id
        ))
    } else {
        digest(path.to_uppercase())
    };
    let hz = (t.refreshRate.Numerator as f64 / t.refreshRate.Denominator as f64).round() as u32;
    let rate = if (10..=1000).contains(&hz) { hz } else { 0 };
    let indirect = matches!(t.outputTechnology, 16 | 17);
    let name = format!(
        "{} {}{}",
        if indirect {
            "虚拟/间接输出"
        } else {
            "显示器"
        },
        index + 1,
        if label.is_empty() {
            String::new()
        } else {
            format!(" · {label}")
        }
    );
    if !(320..=16384).contains(&mode.width) || !(200..=16384).contains(&mode.height) {
        return None;
    }
    Some(Output {
        id,
        name,
        gdi,
        path,
        indirect,
        w: mode.width,
        h: mode.height,
        rate,
        position: (mode.position.x, mode.position.y),
        route: *p,
    })
}
impl Layout {
    fn query(all: bool) -> Result<Self> {
        let flags = if all {
            QDC_ALL_PATHS
        } else {
            QDC_ONLY_ACTIVE_PATHS
        };
        for _ in 0..5 {
            let (mut n, mut m) = (0, 0);
            check(unsafe { GetDisplayConfigBufferSizes(flags, &mut n, &mut m) })?;
            ensure!(
                n > 0 && n <= if all { 4096 } else { 128 } && m <= if all { 8192 } else { 1024 },
                "无有效活动显示器"
            );
            let mut paths = vec![PathInfo::default(); n as usize];
            let mut modes = vec![Mode::default(); m as usize];
            let code = unsafe {
                QueryDisplayConfig(
                    flags,
                    &mut n,
                    paths.as_mut_ptr(),
                    &mut m,
                    modes.as_mut_ptr(),
                    null_mut(),
                )
            };
            if code == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            check(code)?;
            paths.truncate(n as usize);
            modes.truncate(m as usize);
            let outputs = if all {
                vec![]
            } else {
                paths
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| read_output(i, p, &modes))
                    .collect()
            };
            return Ok(Self {
                paths,
                modes,
                outputs,
            });
        }
        bail!("显示布局正在变化")
    }
    pub fn read() -> Result<Self> {
        let state = Self::query(false)?;
        ensure!(!state.outputs.is_empty(), "无有效显示器");
        Ok(state)
    }
    pub fn verified(&self, p: &ScreenPlan) -> Result<&Output> {
        ensure!(
            self.paths.len() == 1 && self.outputs.len() == 1 && self.outputs[0].matches(p),
            "Windows 没有确认所选输出或模式"
        );
        Ok(&self.outputs[0])
    }
    pub fn same(&self, other: &Self) -> bool {
        self.paths.len() == other.paths.len()
            && self.outputs.len() == other.outputs.len()
            && self.outputs.iter().all(|a| {
                other.outputs.iter().any(|b| {
                    a.id == b.id
                        && a.position == b.position
                        && a.w == b.w
                        && a.h == b.h
                        && a.rate.abs_diff(b.rate) <= 1
                })
            })
    }
    pub fn set(&self, validate: bool) -> Result<()> {
        let flags =
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | if validate { SDC_VALIDATE } else { SDC_APPLY };
        // Never SDC_SAVE_TO_DATABASE. Keep target-specific signal modes intact on restore.
        check(unsafe {
            SetDisplayConfig(
                self.paths.len() as _,
                self.paths.as_ptr(),
                self.modes.len() as _,
                self.modes.as_ptr(),
                flags,
            )
        } as u32)
    }
    pub fn restore(&self) -> Result<()> {
        if let Err(e) = self.set(false) {
            if self.outputs.len() != 1 || self.paths.len() != 1 {
                return Err(e);
            }
            let original = &self.outputs[0];
            let now = Self::read()?;
            ensure!(
                now.outputs.len() == 1 && now.paths.len() == 1 && now.outputs[0].id == original.id,
                "原始显示器已拔出"
            );
            if !self.same(&now) {
                change_gdi(
                    &now.outputs[0],
                    &ScreenPlan::parse(&original.id, &original.mode())?,
                )?;
            }
        }
        ensure!(self.same(&Self::read()?), "尚未恢复原显示布局");
        Ok(())
    }
}
fn single(mut route: PathInfo, plan: &ScreenPlan, dormant: bool) -> Result<Layout> {
    let (w, h) = plan.size()?;
    let s = &mut route.sourceInfo;
    let t = &mut route.targetInfo;
    s.Anonymous.modeInfoIdx = 0;
    t.Anonymous.modeInfoIdx = u32::MAX;
    t.refreshRate = DISPLAYCONFIG_RATIONAL {
        Numerator: plan.rate,
        Denominator: u32::from(plan.rate > 0),
    };
    if plan.rate == 0 {
        t.scanLineOrdering = 0;
    }
    if dormant {
        route.flags = 1;
        s.statusFlags = 0;
        t.statusFlags = 0;
        t.rotation = 1;
        t.scaling = 128;
    }
    let mut mode = Mode {
        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        id: s.id,
        adapterId: s.adapterId,
        ..Default::default()
    };
    mode.Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
        width: w,
        height: h,
        pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
        position: Default::default(),
    };
    Ok(Layout {
        paths: vec![route],
        modes: vec![mode],
        outputs: vec![],
    })
}
fn change_gdi(o: &Output, p: &ScreenPlan) -> Result<()> {
    ensure!(
        o.id == p.id && p.rate >= 10 && o.choice(false, false).modes.contains(&p.mode()),
        "未验证的 GDI 显示模式"
    );
    let (w, h) = p.size()?;
    let mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as _,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY,
        dmPelsWidth: w,
        dmPelsHeight: h,
        dmDisplayFrequency: p.rate,
        ..Default::default()
    };
    let name = wide(&o.gdi);
    for flags in [CDS_TEST, 0] {
        ensure!(
            unsafe {
                ChangeDisplaySettingsExW(name.as_ptr(), &mode, null_mut(), flags, null_mut())
            } == DISP_CHANGE_SUCCESSFUL,
            "驱动拒绝临时显示模式"
        );
    }
    Ok(())
}
pub fn owned(path: &str, panel: &str) -> bool {
    panel.to_ascii_uppercase().starts_with("DISPLAY\\")
        && !panel.contains('#')
        && path.eq_ignore_ascii_case(&format!(
            r"\\?\{}#{{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}}",
            panel.replace('\\', "#")
        ))
}
pub(super) fn project(
    state: &Layout,
    p: &mut ScreenPlan,
    panel: Option<&str>,
    changed: &mut bool,
) -> Result<()> {
    let device = state
        .outputs
        .iter()
        .find(|o| panel.map_or(o.id == p.id, |id| owned(&o.path, id)));
    let dormant = device.is_none();
    let route = if let Some(o) = device {
        p.id = o.id.clone();
        if state.paths.len() == 1 && o.matches(p) {
            return Ok(());
        }
        o.route
    } else {
        let panel = panel.context("目标显示器未连接")?;
        ensure!(
            p.rate == 0 && SIZES.contains(&p.resolution.as_str()),
            "未验证的虚拟屏尺寸"
        );
        let (route, path) = Layout::query(true)?
            .paths
            .iter()
            .filter(|r| r.flags & 1 == 0 && r.targetInfo.targetAvailable != 0)
            .find_map(|r| {
                target(r)
                    .filter(|(path, _)| owned(path, panel))
                    .map(|(path, _)| (*r, path))
            })
            .context("找不到已授权的待机虚拟屏")?;
        p.id = digest(path.to_uppercase());
        route
    };
    let config = single(route, p, dormant)?;
    ensure!(state.same(&Layout::read()?), "显示布局已变化");
    if config.set(true).is_ok() {
        *changed = true;
        config.set(false)?;
    } else {
        ensure!(
            state.paths.len() == 1 && !dormant,
            "Windows 拒绝独占显示模式"
        );
        *changed = true;
        change_gdi(device.context("显示器未连接")?, p)?;
    }
    for _ in 0..10 {
        if Layout::read().is_ok_and(|s| s.verified(p).is_ok()) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Layout::read()?.verified(p)?;
    Ok(())
}
