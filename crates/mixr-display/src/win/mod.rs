use crate::{
    server::{AdditionalOutput, Backend, Inventory, Lease},
    *,
};
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::PathBuf, time::Duration};
mod consent;
mod dpi;
mod extension;
pub use dpi::{Platform, platform};
mod layout;
use consent::Registration;
use layout::Layout;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn text(data: &[u16]) -> String {
    String::from_utf16_lossy(data.split(|v| *v == 0).next().unwrap_or_default())
}
fn preference(file: &str) -> Result<String> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("找不到本机应用数据目录")?)
        .join("MIXR-Rust")
        .join(file);
    match fs::read_to_string(path) {
        Ok(s) => Ok(s
            .trim_start_matches('\u{feff}')
            .trim_end_matches(":dpi1")
            .to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.into()),
    }
}
fn authorized(state: &Layout) -> Option<String> {
    let (r, scope) = Registration::current().ok()?;
    let selected = preference("super-output.v3").ok()?;
    let o = if selected.is_empty() {
        // Attaching a second screen must not revoke the original primary's
        // exact signed grant. A replacement primary still fails its ID check.
        state.outputs.iter().find(|o| o.primary() && !o.indirect)?
    } else {
        state.outputs.iter().find(|o| o.id == selected)?
    };
    if state.independent(&o.id).is_err() || o.id == demand_key() {
        return None;
    }
    (r.native_screen? == Registration::native(&scope, &o.id)).then(|| o.id.clone())
}
mod device;
mod install;
mod legacy;
mod service;
pub use install::{install, uninstall};
pub use legacy::{legacy_available, remove_legacy};
pub use service::run_service;
#[derive(Default)]
pub(crate) struct Host {
    previous: Option<Layout>,
    changed: bool,
    dpi: dpi::Dpi,
    device: Option<service::Device>,
    actual: Option<ScreenPlan>,
    in_place: Option<ScreenPlan>,
}
pub fn outputs() -> Result<Vec<VirtualChoice>> {
    // The local picker must allow changing a pin, including a disconnected one.
    Ok(Host::default().inventory("")?.outputs)
}
impl Host {
    fn inventory(&self, pin: &str) -> Result<Inventory> {
        let state = Layout::read()?;
        let allowed = authorized(&state);
        let mut outputs = vec![];
        let mut preferred = None;
        for o in &state.outputs {
            if !pin.is_empty() && (o.path.is_empty() || pin != o.id) {
                continue;
            }
            let managed = self
                .device
                .as_ref()
                .is_some_and(|d| d.alive() && layout::owned(&o.path, d.panel()));
            let choice = o.choice(managed || allowed.as_ref() == Some(&o.id), managed);
            if preferred.is_none() || o.primary() {
                preferred = Some(choice.output.id.clone());
            }
            outputs.push(choice);
        }
        Ok(Inventory {
            outputs,
            preferred: preferred.context("所选显示器已断开")?,
            can_create: pin.is_empty() && self.device.is_none() && service::available(),
            capture_pinned: !pin.is_empty(),
            count: state.paths.len(),
        })
    }
}
impl Backend for Host {
    fn extend(
        &self,
        fingerprint: &str,
        token: &str,
        request: &ExtendRequest,
    ) -> Result<Box<dyn AdditionalOutput>> {
        extension::open(fingerprint, token, request)
    }
    fn inspect(&self) -> Result<Inventory> {
        self.inventory(&preference("capture-display")?)
    }
    fn capture_output(&self, index: usize) -> Result<String> {
        let name = layout::capture_name(index)?;
        let state = Layout::read()?;
        let mut matches = state
            .outputs
            .iter()
            .filter(|o| o.gdi.eq_ignore_ascii_case(&name));
        let id = matches.next().context("当前采集显示器已断开")?.id.clone();
        ensure!(matches.next().is_none(), "无法确认当前显示器");
        Ok(id)
    }
    fn read_scale(&self, plan: &ScreenPlan) -> Result<ScreenScale> {
        dpi::Dpi::default().apply(plan, None)
    }
    fn apply(&mut self, l: &Lease, live: bool) -> Result<String> {
        let inventory = self.inspect()?;
        ensure!(inventory.preferred == l.original, "显示输出已变化");
        self.dpi.restore()?;
        let mut state = Layout::read()?;
        ensure!(state.paths.len() == state.outputs.len(), "显示拓扑已变化");
        let mut plan = l.plan.clone();
        let demand = plan.id == demand_key();
        let create = demand && self.device.is_none();
        if !create {
            let current = inventory.find(&plan.id)?;
            ensure!(
                current.output.approved && current.modes.contains(&plan.mode()),
                "显示授权或模式已变化"
            );
        }
        if !live {
            self.previous.get_or_insert_with(|| state.clone());
        }
        if create {
            ensure!(
                !live && inventory.can_create && state.outputs.iter().any(|o| o.id == l.original),
                "按需显示服务不可用"
            );
            self.device = Some(service::Device::open(&l.fingerprint, &l.token)?);
            self.changed = true;
            let next = Layout::read()?;
            let panel = self.device.as_ref().unwrap().panel();
            ensure!(
                next.paths.len() == next.outputs.len()
                    && !state.outputs.iter().any(|o| layout::owned(&o.path, panel))
                    && state.outputs.iter().all(|o| next
                        .outputs
                        .iter()
                        .filter(|v| v.id == o.id)
                        .count()
                        == 1)
                    && next
                        .outputs
                        .iter()
                        .filter(|o| layout::owned(&o.path, panel))
                        .count()
                        <= 1
                    && next
                        .outputs
                        .iter()
                        .all(|o| state.outputs.iter().any(|v| v.id == o.id)
                            || layout::owned(&o.path, panel)),
                "创建虚拟屏时发现其他显示设备发生变化"
            );
            state = next;
        }
        let panel = if demand {
            let d = self.device.as_ref().context("临时设备已丢失")?;
            ensure!(d.alive(), "临时显示租约已失效");
            Some(d.panel())
        } else {
            ensure!(
                authorized(&state).as_ref() == Some(&plan.id),
                "显示授权已更改"
            );
            None
        };
        ensure!(std::time::Instant::now() < l.deadline, "显示授权已过期");
        if live {
            ensure!(panel.is_none(), "不能独占投影正在串流的显示器");
            let current = state.independent(&plan.id)?;
            self.in_place
                .get_or_insert(ScreenPlan::parse(&current.id, &current.mode())?);
            if l.scale_only {
                // Do not undo a local resolution change between menu and commit.
                state.verified_output(&plan)?;
            } else {
                layout::resize(&state, &plan)?;
            }
            self.actual = Some(plan.clone());
        } else {
            ensure!(
                !l.scale_only && self.in_place.is_none(),
                "缩放不能切换显示器"
            );
            layout::project(&state, &mut plan, panel, &mut self.changed)?;
        }
        let next = Layout::read()?;
        let target = if live {
            next.verified_output(&plan)?
        } else {
            next.verified(&plan)?
        };
        let label = format!("{} · {}", target.name, target.mode());
        self.actual = Some(plan);
        Ok(label)
    }
    fn scale(&mut self, _: &Lease, req: Option<&ScaleRequest>) -> Result<ScreenScale> {
        self.dpi
            .apply(self.actual.as_ref().context("显示器未激活")?, req)
    }
    fn permitted(&self, l: &Lease) -> bool {
        let Some(plan) = &self.actual else {
            return false;
        };
        Layout::read().is_ok_and(|s| {
            s.verified_output(plan).is_ok_and(|o| match &self.device {
                Some(d) => {
                    l.plan.id == demand_key() && d.alive() && layout::owned(&o.path, d.panel())
                }
                None => authorized(&s).as_ref() == Some(&l.plan.id),
            })
        })
    }
    fn pulse(&mut self) -> bool {
        dpi::local() && self.device.as_mut().is_none_or(|d| d.pulse())
    }
    fn restore(&mut self) -> Result<bool> {
        let confirmed = self.dpi.restore().is_ok();
        self.dpi = dpi::Dpi::default();
        if let (Some(original), Some(actual)) = (&self.in_place, &self.actual) {
            layout::restore_output(original, actual)?;
        }
        self.in_place = None;
        self.actual = None;
        let result = if self.changed {
            self.previous
                .as_ref()
                .context("缺少原始显示布局")?
                .restore()
        } else {
            Ok(())
        };
        self.device = None;
        result?;
        self.previous = None;
        self.changed = false;
        Ok(confirmed)
    }
}
pub fn require_protected(path: &std::path::Path) -> anyhow::Result<()> {
    consent::protected(path)
}
pub fn user_sid() -> anyhow::Result<String> {
    consent::sid(unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() })
}
pub fn process_sid(process: &std::os::windows::io::OwnedHandle) -> anyhow::Result<String> {
    use std::os::windows::io::AsRawHandle;
    consent::sid(process.as_raw_handle())
}
pub fn capture_gdi() -> Result<Option<String>> {
    let id = preference("capture-display")?;
    if id.is_empty() {
        return Ok(None);
    }
    let output = Layout::read()?
        .outputs
        .into_iter()
        .find(|o| !o.path.is_empty() && o.id == id)
        .context("固定采集输出未启用")?;
    Ok(Some(output.gdi))
}
