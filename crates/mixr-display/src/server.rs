use crate::*;
use anyhow::{Context, Result, bail, ensure};
use base64::prelude::*;
use std::time::{Duration, Instant};

mod extensions;
pub(crate) use extensions::AdditionalOutput;
use extensions::Extension;

#[derive(Clone)]
pub(crate) struct Inventory {
    pub outputs: Vec<VirtualChoice>,
    pub preferred: String,
    pub can_create: bool,
    pub capture_pinned: bool,
    pub count: usize,
}
impl Inventory {
    pub(crate) fn find(&self, id: &str) -> Result<&VirtualChoice> {
        let mut hits = self.outputs.iter().filter(|o| o.output.id == id);
        let found = hits.next().context("显示输出已变化")?;
        ensure!(hits.next().is_none(), "无法确认显示输出");
        Ok(found)
    }
    fn choices(&self, active: Option<&Lease>) -> Result<QuickOffer> {
        let key = active.map(|l| &l.plan.id).unwrap_or(&self.preferred);
        let selected = self.find(key)?;
        let mut extra = vec![];
        if active.is_none() {
            if self.can_create {
                extra.push(VirtualChoice {
                    output: ScreenOffer {
                        id: demand_key(),
                        label: "MIXR 按需虚拟屏 · 连接后验证".into(),
                        approved: true,
                        virtual_output: true,
                        temporary: false,
                    },
                    modes: SIZES.map(|s| format!("{s}@0")).to_vec(),
                });
            }
            for out in self
                .outputs
                .iter()
                .filter(|o| o.output.id != *key && o.output.virtual_output)
                .take(6)
            {
                let mut alt = out.clone();
                let mut sizes = std::collections::HashSet::new();
                alt.modes
                    .retain(|m| sizes.insert(m.split('@').next().unwrap().to_owned()));
                alt.modes.truncate(96);
                extra.push(alt);
            }
        }
        Ok(QuickOffer {
            output: selected.output.clone(),
            modes: selected.modes.clone(),
            display_count: if self.capture_pinned { 0 } else { self.count },
            before: active
                .map(|l| l.before.clone())
                .unwrap_or_else(|| selected.modes[0].clone()),
            restore_before: active.is_some_and(|l| l.restore_before),
            alternatives: Some(extra),
            scale_issue: None,
            windows_scale: None,
            guidance: if self.can_create {
                Some("按需虚拟屏仅在开启后创建，实际模式以 Windows 验证为准。".into())
            } else {
                None
            },
        })
    }
}

/// All effects are serialized by the owner of Server. The backend keeps the
/// *initial* rollback point across every mode adjustment and commit failure.
pub(crate) trait Backend: Send {
    fn inspect(&self) -> Result<Inventory>;
    /// Resolve the stream's EnumDisplayMonitors index, not the position in QueryDisplayConfig.
    fn capture_output(&self, index: usize) -> Result<String>;
    fn read_scale(&self, plan: &ScreenPlan) -> Result<ScreenScale>;
    fn apply(&mut self, lease: &Lease, live: bool) -> Result<String>;
    fn scale(&mut self, lease: &Lease, change: Option<&ScaleRequest>) -> Result<ScreenScale>;
    fn permitted(&self, lease: &Lease) -> bool;
    fn pulse(&mut self) -> bool;
    fn restore(&mut self) -> Result<bool>;
    fn extend(
        &self,
        fingerprint: &str,
        token: &str,
        request: &ExtendRequest,
    ) -> Result<Box<dyn AdditionalOutput>>;
}

fn new_token() -> Result<String> {
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("无法获取随机数 {e}"))?;
    Ok(BASE64_STANDARD.encode(random))
}

pub(crate) struct Lease {
    address: String,
    pub fingerprint: String,
    pub token: String,
    pub plan: ScreenPlan,
    pub in_place: bool,
    pub scale_only: bool,
    adjustable: bool,
    pub original: String,
    before: String,
    restore_before: bool,
    previous: Option<String>,
    pub deadline: Instant,
    confirmed: bool,
    lost: Option<Instant>,
}
impl Lease {
    fn owns(&self, ip: &str, fp: &str, token: &str) -> bool {
        self.address == ip && self.fingerprint == fp && self.token == token
    }
    fn check(&self, ip: &str, fp: &str, token: &str) -> Result<()> {
        ensure!(
            self.owns(ip, fp, token) && Instant::now() < self.deadline,
            "超级屏授权已过期或设备已更改"
        );
        Ok(())
    }
    fn renew(&mut self, swap: bool) {
        self.deadline = Instant::now() + Duration::from_secs(if swap { 65 } else { 32 });
        self.confirmed = !swap;
        self.lost = None;
    }
}
pub struct Server {
    host: Box<dyn Backend>,
    pending: Option<Lease>,
    active: Option<Lease>,
    extensions: Vec<Extension>,
    restoring: bool,
    pub last_error: Option<String>,
}
#[cfg(windows)]
impl Default for Server {
    fn default() -> Self {
        Self::with(Box::new(crate::win::Host::default()))
    }
}
impl Server {
    fn with(host: Box<dyn Backend>) -> Self {
        Self {
            host,
            pending: None,
            active: None,
            extensions: Vec::new(),
            restoring: false,
            last_error: None,
        }
    }
    pub fn busy(&self) -> bool {
        self.active.is_some() || self.pending.is_some() || self.restoring || self.has_extensions()
    }
    pub fn owner(&self) -> Option<(&str, &str)> {
        self.active
            .as_ref()
            .or(self.pending.as_ref())
            .map(|l| (l.address.as_str(), l.fingerprint.as_str()))
            .or_else(|| self.extensions.first().map(Extension::owner))
    }
    /// Call alongside tick when media liveness is available. Brief decoder
    /// handoffs are not disconnects. Roster revocation should use release().
    pub fn observe_media(&mut self, connected: bool) {
        for e in &mut self.extensions {
            e.observe_media(connected);
        }
        if let Some(l) = &mut self.active {
            if connected || !l.confirmed || self.pending.is_some() {
                l.lost = None;
            } else {
                l.lost.get_or_insert_with(Instant::now);
            }
        }
    }
    pub fn tick(&mut self) {
        let now = Instant::now();
        self.extensions.retain_mut(|e| e.pulse(now));
        if self.pending.as_ref().is_some_and(|l| now >= l.deadline) {
            self.pending = None;
        }
        if self.restoring
            || self.active.as_ref().is_some_and(|l| {
                now >= l.deadline
                    || l.lost
                        .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(3500))
                    || !self.host.pulse()
            })
        {
            if let Err(e) = self.release_primary() {
                self.last_error = Some(e.to_string());
            }
        }
    }
    pub fn release(&mut self) -> Result<String> {
        self.extensions.clear();
        self.release_primary()
    }
    pub fn release_primary(&mut self) -> Result<String> {
        self.pending = None;
        if self.active.take().is_some() || self.restoring {
            self.restoring = true;
            let restored = self.host.restore()?;
            self.restoring = false;
            self.last_error = None;
            if !restored {
                return Ok("dpi-unverified".into());
            }
        }
        Ok("ok".into())
    }

    /// can_control must represent a current authorized media session for this
    /// exact authenticated device, including any server-approved handoff.
    pub fn handle(
        &mut self,
        address: &str,
        fingerprint: &str,
        action: &str,
        data: &str,
        can_control: bool,
    ) -> Result<String> {
        self.tick();
        let (ip, fp) = (address, fingerprint);
        ensure!(
            !ip.is_empty() && !fp.is_empty() && data.len() <= 65536,
            "无效的显示请求"
        );
        if action == "super-end" {
            self.extensions.retain(|e| !e.owns(ip, fp, data));
            if self.pending.as_ref().is_some_and(|l| l.owns(ip, fp, data)) {
                self.pending = None;
            }
            if self.active.as_ref().is_some_and(|l| l.owns(ip, fp, data)) {
                return self.release_primary();
            }
            return Ok("ok".into());
        }
        ensure!(
            can_control && !self.restoring,
            "没有可控制的活动视频会话，或显示恢复仍在进行"
        );
        if action == "super-extend" {
            return self.extend(ip, fp, data);
        }
        if self.has_extensions() {
            ensure!(self.owner() == Some((ip, fp)), "显示器已由其他设备使用");
            if let Some(reply) = self.extension_command(ip, fp, action, data)? {
                return Ok(reply);
            }
        }
        match action {
            "super-list" | "super-modes" => {
                ensure!(self.active.is_none(), "已有活动超级屏");
                let view = self.host.inspect()?;
                if action == "super-modes" {
                    return Ok(serde_json::to_string(&view.find(data)?.modes)?);
                }
                ensure!(data == "2", "不支持的显示协议版本");
                Ok(serde_json::to_string(
                    &view
                        .outputs
                        .into_iter()
                        .map(|o| o.output)
                        .collect::<Vec<_>>(),
                )?)
            }
            "super-choices" => {
                let active = self.active.as_ref();
                let selection = if let Some(l) = active {
                    l.check(ip, fp, data)?;
                    None
                } else if let Some(index) = data.strip_prefix("display:") {
                    let index = index.parse::<usize>()?;
                    ensure!(index < 128, "显示器编号无效");
                    Some(index)
                } else {
                    ensure!(data.is_empty(), "超级屏已结束");
                    None
                };
                let mut inventory = self.host.inspect()?;
                if let Some(index) = selection
                    && !inventory.capture_pinned
                {
                    ensure!(index < inventory.count, "显示器列表已变化");
                    let id = self.host.capture_output(index)?;
                    inventory.find(&id)?;
                    inventory.preferred = id;
                }
                let mut offer = inventory.choices(active)?;
                if self.has_extensions() {
                    // Secondary captures own their output. Do not offer an
                    // exclusive projection or an index switch behind their backs.
                    offer.alternatives = None;
                    offer.guidance = None;
                    offer.display_count = 0;
                }
                if let Some(l) = active {
                    if l.adjustable && self.host.permitted(l) {
                        match self.host.scale(l, None) {
                            Ok(s) => offer.windows_scale = Some(s),
                            Err(_) => offer.scale_issue = Some("unsupported".into()),
                        }
                    } else {
                        offer.scale_issue = Some("denied".into());
                    }
                } else if !offer.output.approved || offer.output.temporary {
                    offer.scale_issue = Some("denied".into());
                } else {
                    // Reading does not acquire a lease or mutate the host. The
                    // first write still requires a grant for this exact mode.
                    let plan = ScreenPlan::parse(&offer.output.id, &offer.before)?;
                    match self.host.read_scale(&plan) {
                        Ok(scale) => offer.windows_scale = Some(scale),
                        Err(_) => offer.scale_issue = Some("unsupported".into()),
                    }
                }
                Ok(serde_json::to_string(&offer)?)
            }
            "super-pulse" | "super-swap" | "super-capture" => {
                let l = self.active.as_mut().context("超级屏已结束")?;
                l.check(ip, fp, data)?;
                if !self.host.permitted(l) {
                    self.release_primary()?;
                    bail!("显示许可或输出已变化");
                }
                if action != "super-capture" {
                    l.renew(action == "super-swap");
                } else {
                    ensure!(
                        self.host.inspect()?.preferred == l.plan.id,
                        "主机固定了其他显示器"
                    );
                }
                Ok("ok".into())
            }
            "super-reserve" | "super-quick" | "super-direct" | "super-scale" => {
                self.reserve(ip, fp, action, data)
            }
            "super-commit" | "super-live" => {
                let live = action == "super-live";
                let lease = self.pending.as_ref().context("没有待提交的超级屏")?;
                lease.check(ip, fp, data)?;
                ensure!(
                    live || !self.has_extensions(),
                    "多屏串流期间不能切换独占显示模式"
                );
                ensure!(!lease.scale_only || live, "缩放不能切换显示器");
                if live {
                    ensure!(lease.in_place, "该输出需要重新建立画面");
                }
                if let Some(parent) = &self.active {
                    parent.check(
                        ip,
                        fp,
                        lease.previous.as_deref().context("上一次授权已变化")?,
                    )?;
                } else {
                    ensure!(lease.previous.is_none(), "上一次授权已结束");
                }
                let mut lease = self.pending.take().unwrap();
                let result = self.host.apply(&lease, live).and_then(|message| {
                    lease.check(ip, fp, data)?;
                    Ok(message)
                });
                lease.in_place = live;
                lease.renew(!live);
                self.active = Some(lease);
                if result.is_err() {
                    self.release_primary()?;
                }
                result
            }
            "super-dpi" => {
                ensure!(
                    data.len() <= 768 && self.pending.is_none(),
                    "无效的缩放请求"
                );
                let req: ScaleRequest = serde_json::from_str(data)?;
                let l = self.active.as_ref().context("超级屏已结束")?;
                l.check(ip, fp, &req.token)?;
                ensure!(
                    l.adjustable
                        && l.plan.id == req.output
                        && l.plan.mode() == req.mode
                        && SCALES.contains(&req.expected)
                        && SCALES.contains(&req.percent)
                        && self.host.permitted(l),
                    "缩放授权或屏幕发生变化"
                );
                Ok(serde_json::to_string(&self.host.scale(l, Some(&req))?)?)
            }
            _ => bail!("未知的显示请求"),
        }
    }
    fn reserve(&mut self, ip: &str, fp: &str, action: &str, data: &str) -> Result<String> {
        ensure!(self.pending.is_none(), "已有待提交的请求");
        let adjustable = action != "super-reserve";
        let QuickChange { plan, previous } = if adjustable {
            serde_json::from_str(data)?
        } else {
            QuickChange {
                plan: serde_json::from_str(data)?,
                previous: None,
            }
        };
        plan.size()?;
        let previous = previous.filter(|s| !s.is_empty());
        let multiple = self.has_extensions();
        let parent = self.active.as_mut();
        if let Some(l) = parent.as_deref() {
            l.check(ip, fp, previous.as_deref().context("缺少上一次授权")?)?;
            ensure!(
                adjustable && l.adjustable && l.plan.id == plan.id && self.host.permitted(l),
                "不能扩大显示授权"
            );
        } else {
            ensure!(previous.is_none(), "上一次授权已结束");
        }
        let inventory = self.host.inspect()?;
        let original = inventory.find(&inventory.preferred)?;
        let demand = plan.id == demand_key() && parent.is_none();
        ensure!(
            !multiple || (!demand && !self.extensions.iter().any(|e| e.output_id() == plan.id)),
            "请先关闭扩展屏，再切换独占显示模式"
        );
        if demand {
            ensure!(
                action == "super-direct"
                    && inventory.can_create
                    && plan.rate == 0
                    && SIZES.contains(&plan.resolution.as_str()),
                "虚拟屏请求无效"
            );
        } else {
            let output = inventory.find(&plan.id)?;
            ensure!(
                output.output.approved
                    && !output.output.temporary
                    && output.modes.contains(&plan.mode()),
                "未授权或不可用的显示模式"
            );
        }
        let in_place = adjustable && !demand && parent.as_ref().is_none_or(|p| p.in_place);
        ensure!(!multiple || in_place, "多屏串流期间不能切换独占显示模式");
        let scale_only = action == "super-scale";
        if scale_only {
            ensure!(
                parent.is_none()
                    && in_place
                    && inventory.find(&plan.id)?.modes.first() == Some(&plan.mode()),
                "被控端显示模式已变化，请重新选择缩放"
            );
        }
        let token = new_token()?;
        let response = if adjustable {
            serde_json::to_string(&QuickGrant {
                token: token.clone(),
                in_place,
            })?
        } else {
            token.clone()
        };
        let restore_before = parent
            .as_ref()
            .map_or(plan.id != inventory.preferred, |l| l.restore_before);
        let before = if let Some(l) = &parent {
            l.before.clone()
        } else if in_place {
            inventory.find(&plan.id)?.modes[0].clone()
        } else {
            original.modes[0].clone()
        };
        if let Some(l) = parent {
            l.renew(true);
        }
        self.pending = Some(Lease {
            address: ip.into(),
            fingerprint: fp.into(),
            token,
            plan,
            in_place,
            scale_only,
            adjustable,
            original: inventory.preferred,
            before,
            restore_before,
            previous,
            deadline: Instant::now() + Duration::from_secs(35),
            confirmed: false,
            lost: None,
        });
        Ok(response)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
