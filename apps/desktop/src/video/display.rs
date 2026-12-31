//! Display controls. UI choices refer to the original capture output even
//! while Windows has temporarily switched to an on-demand monitor.
use super::*;
use anyhow::{Context as _, ensure};
use mixr_display::{
    QuickChange, QuickGrant, SIZES, ScaleRequest, ScreenOffer, ScreenScale, VirtualChoice,
    demand_key,
};

#[derive(Default, Clone, Debug, PartialEq, Eq)]
enum Source {
    #[default]
    Host,
    Local((u32, u32)),
    Fixed(String),
}

#[derive(Default)]
pub(super) struct Controller {
    source: Source,
    baseline: Option<QuickOffer>,
    capture: Option<usize>,
    switching: Option<Instant>,
    applying: Option<Source>,
    restoring: Option<Source>,
    // (expected, requested) for the first DPI change on an unleased desktop.
    after_grant: Option<(i32, i32)>,
    reading: bool,
    writing_scale: bool,
    monitor_change: Option<((u32, u32), Instant)>,
}

pub(super) struct ScreenChoices {
    pub local: ScreenChoice,
    pub host: ScreenChoice,
    pub others: Vec<ScreenChoice>,
}

pub(super) struct ScreenChoice {
    pub resolution: String,
    pub selected: bool,
    pub enabled: bool,
    pub virtual_screen: bool,
    pub reason: Option<String>,
    source: Source,
    plan: Option<ScreenPlan>,
}

fn dimensions(mode: &str) -> &str {
    mode.split('@').next().unwrap_or_default()
}

impl Tab {
    /// Keep each live stream on its own output, including when the first
    /// display closes and a leased extension is the last remaining tab.
    pub(super) fn fixed_output(&self) -> bool {
        self.extension || self.multiple
    }

    pub(super) fn screen_busy(&self) -> bool {
        self.pending.is_some()
            || self.screen.switching.is_some()
            || self.screen.reading
            || self.screen.writing_scale
            || self.screen.restoring.is_some()
    }

    pub(super) fn local_resolution(&self, ctx: &Context) -> (u32, u32) {
        let size = ctx
            .input(|i| {
                let v = i.viewport();
                v.monitor_size
                    .map(|s| s * v.native_pixels_per_point.unwrap_or(1.))
            })
            .unwrap_or(self.size);
        (size.x.round() as u32, size.y.round() as u32)
    }

    pub(super) fn follow_local_display(&mut self, ctx: &Context) {
        if self
            .screen
            .switching
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(6))
        {
            self.screen.switching = None;
            self.screen.capture = self.display.map(|v| v as usize);
            self.message = "被控端未确认切换显示器，已重新读取。".into();
            self.read_screens();
        }
        let Source::Local(current) = &self.screen.source else {
            return;
        };
        if !self.live || self.screen_busy() || self.offer.is_none() {
            return;
        }
        let local = self.local_resolution(ctx);
        if &local == current {
            self.screen.monitor_change = None;
            return;
        }
        // A dragged window can cross several monitors before settling.
        if self
            .screen
            .monitor_change
            .as_ref()
            .is_none_or(|(r, _)| r != &local)
        {
            self.screen.monitor_change = Some((local, Instant::now()));
            ctx.request_repaint_after(Duration::from_millis(400));
            return;
        }
        if self
            .screen
            .monitor_change
            .as_ref()
            .is_some_and(|(_, t)| t.elapsed() >= Duration::from_millis(400))
        {
            let choice = self.screen_choices(local).local;
            if !choice.enabled {
                self.screen.source = Source::Fixed(format!("{}x{}", current.0, current.1));
            }
            self.select_screen(&choice);
        }
    }

    pub(super) fn screen_choices(&self, local: (u32, u32)) -> ScreenChoices {
        // Use the original physical modes when a virtual screen is active.
        // The live list only contains that virtual screen and would otherwise
        // mask the opportunity to return to a supported physical mode.
        let offer = if self.extension {
            self.offer.as_ref()
        } else {
            self.screen.baseline.as_ref().or(self.offer.as_ref())
        };
        let mut plans = offer.and_then(|o| o.resolutions().ok()).unwrap_or_default();
        if self.fixed_output() {
            // The first screen may still have a pre-extension offer cached.
            plans.retain(|p| self.offer.as_ref().is_some_and(|o| o.output.id == p.id));
        }
        let host = offer.map_or("—", |o| dimensions(&o.before));
        let choice = |source: Source| {
            let local_size;
            let size = match &source {
                Source::Host => host,
                Source::Local((w, h)) => {
                    local_size = format!("{w}x{h}");
                    local_size.as_str()
                }
                Source::Fixed(s) => s.as_str(),
            };
            let keep_host = size == host && offer.is_some();
            let plan = plans.iter().find(|p| p.resolution == size);
            let output = plan.and_then(|p| offer?.output_for(p));
            let reason = if self.rights & rights::DISPLAY == 0 {
                Some("被控端未允许控制显示器")
            } else if self.screen_busy() {
                Some("正在更新显示设置")
            } else if self.offer.is_none() {
                Some("尚未读取显示器信息")
            } else if keep_host && !self.extension {
                None
            } else if let Some(o) = output {
                (!o.approved || o.temporary).then_some("被控端未授权调整此显示器")
            } else if self.fixed_output() {
                Some("当前显示器不支持此分辨率")
            } else {
                Some("被控端不支持此分辨率，且没有可用的超级屏模式")
            };
            ScreenChoice {
                resolution: size.replace('x', " × "),
                selected: source == self.screen.source,
                enabled: reason.is_none(),
                reason: reason.map(str::to_owned),
                virtual_screen: (!keep_host || self.extension)
                    && output.is_some_and(|o| o.virtual_output),
                source,
                // Returning an extension to its original mode must resize the
                // same output. Releasing its lease would close the stream.
                plan: if keep_host && !self.extension {
                    None
                } else {
                    plan.cloned()
                },
            }
        };
        let others = plans
            .iter()
            .filter(|p| {
                let s = p.resolution.as_str();
                s == host
                    || SIZES.contains(&s)
                    || matches!(
                        s,
                        "5120x2880"
                            | "3440x1440"
                            | "2560x1080"
                            | "2048x1152"
                            | "1920x1440"
                            | "1680x1050"
                            | "1536x864"
                            | "1280x1024"
                    )
                    || self.plan.as_ref().is_some_and(|v| v.resolution == s)
            })
            .map(|p| choice(Source::Fixed(p.resolution.clone())))
            .collect();
        ScreenChoices {
            local: choice(Source::Local(local)),
            host: choice(Source::Host),
            others,
        }
    }

    pub(super) fn using_super_screen(&self) -> bool {
        self.plan.as_ref().is_some_and(|p| {
            p.id == demand_key()
                || self
                    .offer
                    .as_ref()
                    .is_some_and(|o| o.output.id == p.id && o.output.virtual_output)
        })
    }

    pub(super) fn screen_scale(&self) -> Option<ScreenScale> {
        let offer = self.offer.as_ref()?;
        if self.rights & rights::DISPLAY == 0 || !offer.output.approved || offer.output.temporary {
            return None;
        }
        offer.windows_scale.clone()
    }

    pub(super) fn scale_issue(&self) -> &'static str {
        if self.screen_busy() {
            return "正在更新缩放比例";
        }
        match self.offer.as_ref().and_then(|o| o.scale_issue.as_deref()) {
            Some("denied") => "被控端未授权调整缩放",
            Some("multiple") => "当前多屏布局不支持调整缩放",
            Some("unsupported") => "当前显示模式不支持调整缩放",
            _ => "被控端未提供缩放档位",
        }
    }

    pub(super) fn can_switch_display(&self, offer: &QuickOffer) -> bool {
        self.rights & rights::DISPLAY != 0
            && !self.fixed_output()
            && self.ticket.is_none()
            && !self.screen_busy()
            && offer.display_count > 0
    }

    pub(super) fn switch_display(&mut self, index: usize) {
        if !self
            .offer
            .as_ref()
            .is_some_and(|o| self.can_switch_display(o) && index < o.display_count)
            || self.display == Some(index as i32)
        {
            return;
        }
        self.screen = Controller {
            capture: Some(index),
            ..Default::default()
        };
        self.offer = None;
        if self.session.is_none() {
            self.display = Some(index as i32);
            self.preview_screens(false);
        } else {
            self.screen.switching = Some(Instant::now());
            self.send(Command::Display(index as i32));
        }
    }

    pub(super) fn display_changed(&mut self, index: i32) {
        self.display = Some(index);
        if self.screen.switching.take().is_some() {
            self.screen.capture = Some(index as usize);
            self.read_screens();
            return;
        }
        if self.ticket.is_none()
            && !self.screen_busy()
            && self.screen.capture.is_some_and(|i| i != index as usize)
        {
            self.screen = Controller {
                capture: Some(index as usize),
                ..Default::default()
            };
            self.offer = None;
            if matches!(self.menu, Some(Menu::Screen | Menu::Sizes)) {
                self.read_screens();
            }
        }
    }

    pub(super) fn read_screens(&mut self) {
        if self.rights & rights::DISPLAY == 0
            || self.screen_busy()
            || (self.extension && self.ticket.is_none())
        {
            return;
        }
        if self.session.is_none() {
            if self.live && self.offer.is_none() {
                self.preview_screens(false);
            }
            return;
        }
        self.screen.reading = true;
        let query = self.ticket.clone().unwrap_or_else(|| {
            self.screen
                .capture
                .or_else(|| self.display.map(|i| i as usize))
                .map(|i| format!("display:{i}"))
                .unwrap_or_default()
        });
        self.control("super-choices", query);
    }

    pub(super) fn select_screen(&mut self, choice: &ScreenChoice) {
        if !choice.enabled || self.screen_busy() || self.rights & rights::DISPLAY == 0 {
            if let Some(reason) = &choice.reason {
                self.message.clone_from(reason);
            }
            return;
        }
        if self.fixed_output()
            && choice.plan.as_ref().is_some_and(|p| {
                self.offer
                    .as_ref()
                    .is_none_or(|o| p.id != o.output.id || !o.output.approved || o.output.temporary)
            })
        {
            return;
        }
        let same_output = self
            .plan
            .as_ref()
            .zip(choice.plan.as_ref())
            .filter(|(current, next)| current.id == next.id);
        if self.extension && (self.ticket.is_none() || same_output.is_none()) {
            return;
        }
        self.screen.monitor_change = None;
        // A virtual screen is requested at @0 and can later report a concrete
        // refresh rate. Re-selecting its size must not reset a custom DPI.
        if self.plan == choice.plan
            || ((self.extension || self.using_super_screen())
                && same_output.is_some_and(|(old, new)| old.resolution == new.resolution))
        {
            self.screen.source = choice.source.clone();
            return;
        }
        if self.session.is_none() {
            self.preview_select(choice);
            return;
        }
        if let Some(token) = self.ticket.as_ref()
            && same_output.is_none()
        {
            // Never broaden an existing grant. Restore the original layout
            // and re-read its permissions before acquiring another output.
            self.screen.restoring = Some(choice.source.clone());
            self.control("super-end", token.clone());
            return;
        }
        if let Some(plan) = &choice.plan {
            // On creation a virtual mode is advertised at @0. The active
            // Windows monitor may expose the same size at a concrete rate.
            let current = self
                .offer
                .as_ref()
                .filter(|o| o.output.id == plan.id)
                .and_then(|o| o.resolutions().ok())
                .and_then(|plans| {
                    plans
                        .into_iter()
                        .find(|p| p.id == plan.id && p.resolution == plan.resolution)
                });
            self.reserve_screen(
                current.unwrap_or_else(|| plan.clone()),
                choice.source.clone(),
            );
        }
    }

    fn reserve_screen(&mut self, plan: ScreenPlan, source: Source) {
        let change = QuickChange {
            plan: plan.clone(),
            previous: self.ticket.clone(),
        };
        self.screen.applying = Some(source);
        self.pending = Some((plan, String::new()));
        let action = if self.screen.after_grant.is_some() {
            "super-scale"
        } else {
            "super-direct"
        };
        self.control(action, serde_json::to_string(&change).unwrap());
    }

    pub(super) fn select_scale(&mut self, percent: i32) {
        let Some(scale) = self.screen_scale() else {
            return;
        };
        if self.screen_busy() || scale.current == percent || scale.offset(percent).is_err() {
            return;
        }
        if self.session.is_none() {
            if let Some(o) = &mut self.offer {
                o.windows_scale = Some(ScreenScale {
                    current: percent,
                    ..scale
                });
            }
            return;
        }
        if let (Some(plan), Some(token)) = (&self.plan, &self.ticket) {
            let req = ScaleRequest {
                token: token.clone(),
                output: plan.id.clone(),
                mode: plan.mode(),
                expected: scale.current,
                percent,
            };
            self.screen.writing_scale = true;
            self.control("super-dpi", serde_json::to_string(&req).unwrap());
        } else if let Some(offer) = &self.offer
            && offer.output.approved
            && !offer.output.temporary
            && let Ok(plan) = ScreenPlan::parse(&offer.output.id, &offer.before)
        {
            // Keep the resolution fixed. A temporary lease lets the host undo
            // only our DPI change when the stream or display permission ends.
            self.screen.after_grant = Some((scale.current, percent));
            self.reserve_screen(plan, self.screen.source.clone());
        }
    }

    fn cancel_reservation(&mut self) {
        self.pending = None;
        self.screen.applying = None;
        self.screen.after_grant = None;
    }

    fn update_extension_mode(&mut self, offer: &QuickOffer) -> anyhow::Result<()> {
        ensure!(
            self.ticket.is_some() && self.plan.as_ref().is_some_and(|p| p.id == offer.output.id),
            "扩展显示器已变化，请重新连接"
        );
        // A request can specify @0, or Windows may have kept the old mode.
        // DPI changes require the actual mode reported by this output.
        let current = ScreenPlan::parse(&offer.output.id, &offer.modes[0])?;
        let selected = match &self.screen.source {
            Source::Host => dimensions(&offer.before) == current.resolution,
            Source::Local(size) => current.size()? == *size,
            Source::Fixed(size) => *size == current.resolution,
        };
        if !selected {
            self.screen.source = Source::Fixed(current.resolution.clone());
        }
        self.plan = Some(current);
        Ok(())
    }

    pub(super) fn reply(&mut self, action: &str, body: &str) -> anyhow::Result<()> {
        if let Some(failed) = action.strip_suffix(":error") {
            match failed {
                "super-choices" => {
                    self.screen.reading = false;
                    self.screen.applying = None;
                    self.screen.after_grant = None;
                    self.offer = None;
                }
                "super-dpi" => {
                    self.screen.writing_scale = false;
                    self.read_screens();
                }
                // The original host may have rolled back. End both grants,
                // including a commit whose reply was lost.
                "super-live" | "super-commit" | "super-pulse" | "super-end" if !self.extension => {
                    self.release_screen()
                }
                // An extension uses one token for its entire stream. A failed
                // in-place resize must never end the display itself.
                "super-direct" | "super-scale" | "super-live" | "super-commit" => {
                    if matches!(self.screen.applying, Some(Source::Local(_)))
                        && let Source::Local(last) = &self.screen.source
                    {
                        self.screen.source = Source::Fixed(format!("{}x{}", last.0, last.1));
                    }
                    self.cancel_reservation();
                    self.read_screens();
                }
                _ => {}
            }
            anyhow::bail!("{body}");
        }
        if self.rights & rights::DISPLAY == 0 && !matches!(action, "super-direct" | "super-scale") {
            return Ok(());
        }
        match action {
            "super-choices" => {
                self.screen.reading = false;
                let after_grant = self.screen.after_grant.take();
                let resume = self.screen.applying.take();
                self.offer = None;
                let offer: QuickOffer = serde_json::from_str(body)?;
                offer.resolutions()?;
                if self.extension {
                    self.update_extension_mode(&offer)?;
                } else if self.ticket.is_none() {
                    self.screen.baseline = Some(offer.clone());
                }
                self.offer = Some(offer);
                if let Some((expected, percent)) = after_grant {
                    ensure!(
                        self.screen_scale()
                            .is_some_and(|s| s.current == expected && s.values.contains(&percent)),
                        "Windows 缩放已变化，请重新选择"
                    );
                    self.select_scale(percent);
                } else if let Some(source) = resume {
                    // Returning from a virtual display can change both the
                    // available modes and the monitor identity. Resolve anew.
                    let size = match &source {
                        Source::Local(size) => *size,
                        _ => (0, 0),
                    };
                    let choices = self.screen_choices(size);
                    let choice = match source {
                        Source::Host => choices.host,
                        Source::Local(_) => choices.local,
                        Source::Fixed(_) => choices
                            .others
                            .into_iter()
                            .find(|c| c.source == source)
                            .context("屏幕已变化，请重新选择分辨率")?,
                    };
                    self.select_screen(&choice);
                }
            }
            "super-direct" | "super-scale" => {
                let grant: QuickGrant = match serde_json::from_str::<QuickGrant>(body) {
                    Ok(grant) if grant.token.len() == 44 => grant,
                    _ => {
                        self.cancel_reservation();
                        anyhow::bail!("无效显示授权");
                    }
                };
                if self.pending.is_none() || self.rights & rights::DISPLAY == 0 {
                    if !self.extension {
                        self.control("super-end", grant.token);
                    }
                    return Ok(());
                }
                if self.extension && self.ticket.as_ref() != Some(&grant.token) {
                    self.cancel_reservation();
                    anyhow::bail!("扩展显示器授权已变化");
                }
                if (self.fixed_output() || self.screen.after_grant.is_some()) && !grant.in_place {
                    self.cancel_reservation();
                    if !self.extension {
                        self.control("super-end", grant.token);
                    }
                    self.read_screens();
                    anyhow::bail!("显示布局发生变化，未应用显示设置");
                }
                self.pending.as_mut().unwrap().1 = grant.token.clone();
                self.control(
                    if grant.in_place {
                        "super-live"
                    } else {
                        "super-commit"
                    },
                    grant.token,
                );
            }
            "super-live" | "super-commit" => {
                if let Some((plan, token)) = self.pending.take() {
                    self.screen.source = self.screen.applying.take().unwrap_or_default();
                    self.plan = Some(plan);
                    self.ticket = Some(token.clone());
                    self.renewal = Instant::now();
                    self.control("super-pulse", token);
                    self.read_screens();
                }
            }
            "super-end" if !self.extension => {
                if let Some(source) = self.screen.restoring.take() {
                    self.ticket = None;
                    self.plan = None;
                    self.offer = None;
                    let capture = self.screen.capture;
                    self.screen = Controller {
                        capture,
                        ..Default::default()
                    };
                    if !self.multiple
                        && let Some(i) = capture
                    {
                        self.send(Command::Display(i as i32));
                    }
                    if body == "dpi-unverified" {
                        self.message = "已恢复分辨率，Windows 未确认原缩放比例。".into();
                    } else if source != Source::Host {
                        self.screen.applying = Some(source);
                    }
                    self.read_screens();
                }
            }
            "super-dpi" => {
                self.screen.writing_scale = false;
                let scale: ScreenScale = serde_json::from_str(body)?;
                scale.offset(scale.current)?;
                if let Some(o) = &mut self.offer {
                    o.windows_scale = Some(scale);
                }
            }
            _ => {}
        }
        Ok(())
    }

    // In --preview the display controller uses fixtures only. Never enumerate
    // monitors, acquire a service lease, or change Windows settings here.
    pub(super) fn preview_extension(&mut self, scale: Option<i32>) {
        let index = *self.display.get_or_insert(1);
        let output = ScreenOffer {
            id: format!("{index:064x}"),
            label: format!("显示器 {}", index + 1),
            approved: true,
            virtual_output: index >= 2,
            temporary: false,
        };
        let mode = format!("{}x{}@60", self.size.x as u32, self.size.y as u32);
        let Ok(plan) = ScreenPlan::parse(&output.id, &mode) else {
            return;
        };
        let mut modes = vec![mode.clone()];
        for size in SIZES {
            if size != plan.resolution {
                modes.push(format!("{size}@60"));
            }
        }
        self.screen = Controller::default();
        self.offer = Some(QuickOffer {
            output,
            modes,
            before: mode,
            windows_scale: preview_scale(&plan.resolution),
            scale_issue: None,
            display_count: 0,
            alternatives: None,
            guidance: None,
            restore_before: false,
        });
        self.ticket = Some(format!("{index:044x}"));
        self.plan = Some(plan);
        if let Some(percent) = scale {
            self.select_scale(percent);
        }
    }

    pub(super) fn preview_screens(&mut self, expanded: bool) {
        if self.extension {
            self.preview_extension(None);
            return;
        }
        let index = *self.display.get_or_insert(0);
        let host = if expanded || index == 1 || self.size.x == 1920. {
            "1920x1080"
        } else {
            "2560x1440"
        };
        let output = ScreenOffer {
            id: format!("{index:064x}"),
            label: format!("显示器 {}", index + 1),
            approved: true,
            virtual_output: false,
            temporary: false,
        };
        let mut modes = vec![format!("{host}@60")];
        for size in ["2560x1440", "1920x1080", "3840x2160", "1280x720"] {
            if size != host {
                modes.push(format!("{size}@60"));
            }
        }
        let extra = VirtualChoice {
            output: ScreenOffer {
                id: demand_key(),
                label: "MIXR 超级屏".into(),
                virtual_output: true,
                ..output.clone()
            },
            modes: SIZES.map(|s| format!("{s}@0")).to_vec(),
        };
        let offer = QuickOffer {
            output,
            modes,
            before: format!("{host}@60"),
            windows_scale: preview_scale(host),
            scale_issue: None,
            display_count: 2,
            alternatives: Some(vec![extra]),
            guidance: None,
            restore_before: false,
        };
        self.screen.baseline = Some(offer.clone());
        self.offer = Some(offer);
        let choices = self.screen_choices((2560, 1440));
        let choice = if expanded {
            choices
                .others
                .iter()
                .find(|v| v.resolution == "2560 × 1440")
                .unwrap()
        } else {
            &choices.host
        };
        self.preview_select(choice);
    }

    fn preview_select(&mut self, choice: &ScreenChoice) {
        if self.extension {
            if let (Some(offer), Some(plan)) = (&mut self.offer, &choice.plan)
                && let Ok((w, h)) = plan.size()
                && let Some(index) = offer.modes.iter().position(|v| v == &plan.mode())
            {
                offer.modes.swap(0, index);
                offer.windows_scale = preview_scale(&plan.resolution);
                self.screen.source = choice.source.clone();
                self.plan = Some(plan.clone());
                self.size = vec2(w as f32, h as f32);
            }
            return;
        }
        let Some(mut offer) = self.screen.baseline.clone() else {
            return;
        };
        self.screen.source = choice.source.clone();
        self.plan = choice.plan.clone();
        self.ticket = self.plan.as_ref().map(|_| "preview".to_owned());
        if let Some(plan) = &self.plan {
            if let Some(output) = offer.output_for(plan) {
                offer.output = output.clone();
            }
            offer.modes = vec![plan.mode()];
            offer.alternatives = None;
            offer.windows_scale = preview_scale(&plan.resolution);
        }
        if let Ok(plan) = ScreenPlan::parse(&offer.output.id, &offer.modes[0])
            && let Ok((w, h)) = plan.size()
        {
            self.size = vec2(w as f32, h as f32);
        }
        self.offer = Some(offer);
    }
}

fn preview_scale(resolution: &str) -> Option<ScreenScale> {
    match resolution {
        "3840x2160" => ScreenScale::decode(-3, -1, 3),
        "2560x1440" => ScreenScale::decode(-2, -1, 2),
        "1920x1080" | "1920x1200" => ScreenScale::decode(-1, -1, 2),
        _ => ScreenScale::decode(0, 0, 1),
    }
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Tab {
        let mut tab = Tab::new(&Store::new(true), Device::default());
        tab.size = vec2(1920., 1080.);
        tab.read_screens();
        tab
    }

    fn extension(index: i32) -> Tab {
        let mut tab = Tab::new(&Store::new(true), Device::default());
        tab.extension = true;
        tab.multiple = true;
        tab.display = Some(index);
        tab.size = vec2(2560., 1440.);
        tab.preview_extension(Some(175));
        tab
    }

    #[test]
    fn extensions_keep_their_lease_on_resize_and_match_host() {
        for i in [1, 2] {
            let mut tab = extension(i);
            let ticket = tab.ticket.clone().unwrap();
            let initial = tab.plan.clone().unwrap();
            assert_eq!(tab.using_super_screen(), i >= 2);
            assert_eq!(tab.screen_scale().unwrap().current, 175);
            let local = tab.screen_choices((1920, 1080)).local;
            assert!(local.enabled);
            tab.select_screen(&local);
            assert_eq!(tab.size, vec2(1920., 1080.));
            assert_eq!(tab.ticket.as_ref(), Some(&ticket));
            tab.select_scale(150);
            assert_eq!(tab.screen_scale().unwrap().current, 150);
            // The original tab can be closed first.
            tab.multiple = false;
            tab.switch_display(0);
            assert_eq!(tab.display, Some(i));
            let host = tab.screen_choices((1920, 1080)).host;
            assert_eq!(host.plan.as_ref(), Some(&initial));
            tab.select_screen(&host);
            assert_eq!(tab.size, vec2(2560., 1440.));
            assert_eq!(tab.ticket, Some(ticket));
            assert_eq!(tab.plan, Some(initial));
            assert!(tab.screen.restoring.is_none());
        }
    }

    #[test]
    fn primary_cannot_switch_or_project_exclusively_while_another_tab_is_live() {
        let mut tab = fixture();
        let stale = tab.screen_choices((1600, 900)).local;
        assert!(stale.enabled && stale.virtual_screen);
        tab.multiple = true;
        assert!(!tab.screen_choices((1600, 900)).local.enabled);
        tab.select_screen(&stale);
        tab.switch_display(1);
        assert_eq!(tab.display, Some(0));
        assert_eq!(tab.size, vec2(1920., 1080.));
        let local = tab.screen_choices((2560, 1440)).local;
        assert!(local.enabled);
        tab.select_screen(&local);
        assert_eq!(tab.size, vec2(2560., 1440.));
        assert!(!tab.using_super_screen());
    }

    #[test]
    fn unapproved_secondary_remains_view_only() {
        let mut tab = extension(1);
        let stale = tab.screen_choices((1920, 1080)).local;
        tab.offer.as_mut().unwrap().output.approved = false;
        assert!(!tab.screen_choices((1920, 1080)).local.enabled);
        assert!(tab.screen_scale().is_none());
        tab.select_screen(&stale);
        assert_eq!(tab.size, vec2(2560., 1440.));
    }

    #[test]
    fn failed_or_unexpected_grants_never_end_an_extension() {
        let mut tab = extension(2);
        let ticket = tab.ticket.clone().unwrap();
        let initial = tab.plan.clone();
        let local = tab.screen_choices((1920, 1080)).local;
        for (token, in_place) in [
            (ticket.clone(), false),
            ("f".repeat(44), true),
            (ticket.clone(), true),
        ] {
            tab.reserve_screen(local.plan.clone().unwrap(), local.source.clone());
            let grant = QuickGrant { token, in_place };
            let result = tab.reply("super-direct", &serde_json::to_string(&grant).unwrap());
            if grant.in_place && grant.token == ticket {
                result.unwrap();
                assert!(tab.reply("super-live:error", "模式不可用").is_err());
            } else {
                assert!(result.is_err());
            }
            assert_eq!(tab.ticket.as_ref(), Some(&ticket));
            assert_eq!(tab.plan, initial);
            assert!(!tab.screen_busy());
        }
    }

    #[test]
    fn extension_uses_confirmed_mode_for_subsequent_scale_requests() {
        let mut tab = extension(1);
        let mut offer = tab.offer.clone().unwrap();
        offer.modes[0] = "1920x1080@59".into();
        tab.reply("super-choices", &serde_json::to_string(&offer).unwrap())
            .unwrap();
        assert_eq!(tab.plan.as_ref().unwrap().mode(), "1920x1080@59");
        assert!(!tab.screen_choices((1920, 1080)).host.selected);
        offer.output.id = "a".repeat(64);
        assert!(
            tab.reply("super-choices", &serde_json::to_string(&offer).unwrap())
                .is_err()
        );
        assert!(tab.offer.is_none());
        assert!(tab.ticket.is_some());
    }

    #[test]
    fn resolution_choices_restore_original_size_and_scale_after_virtual_mode() {
        let mut tab = fixture();
        let choices = tab.screen_choices((2560, 1440));
        assert!(choices.host.selected);
        assert_eq!(choices.host.resolution, "1920 × 1080");
        assert!(!choices.local.virtual_screen);
        tab.select_screen(&choices.local);
        assert!(!tab.using_super_screen());
        assert_eq!(tab.size, vec2(2560., 1440.));
        assert_eq!(tab.screen_scale().unwrap().recommended, 150);
        tab.select_scale(175);
        assert_eq!(tab.screen_scale().unwrap().current, 175);
        tab.select_scale(500);
        assert_eq!(tab.screen_scale().unwrap().current, 175);
        let virtual_mode = choices
            .others
            .iter()
            .find(|v| v.resolution == "1600 × 900")
            .unwrap();
        assert!(virtual_mode.virtual_screen);
        tab.select_screen(virtual_mode);
        assert!(tab.using_super_screen());
        assert_eq!(tab.screen_scale().unwrap().values, [100, 125]);
        tab.select_scale(125);
        tab.select_screen(virtual_mode);
        assert_eq!(tab.screen_scale().unwrap().current, 125);
        let after = tab.screen_choices((2560, 1440));
        assert!(!after.local.virtual_screen);
        assert!(after.others.iter().any(|c| c.selected && c.virtual_screen));
        tab.select_screen(&after.host);
        assert!(!tab.using_super_screen());
        assert_eq!(tab.size, vec2(1920., 1080.));
        assert_eq!(tab.screen_scale().unwrap().current, 100);
        assert!(tab.ticket.is_none());
    }

    #[test]
    fn no_screen_permission_or_unsupported_mode_does_not_change_the_host() {
        let mut tab = fixture();
        let unavailable = tab.screen_choices((1234, 987)).local;
        assert!(!unavailable.enabled && unavailable.reason.is_some());
        tab.select_screen(&unavailable);
        assert!(!tab.using_super_screen());
        let choice = tab.screen_choices((1600, 900)).local;
        assert!(choice.enabled && choice.virtual_screen);
        tab.rights &= !rights::DISPLAY;
        tab.select_screen(&choice);
        tab.select_scale(125);
        assert!(tab.screen_scale().is_none());
        assert_eq!(tab.size, vec2(1920., 1080.));
        assert!(!tab.screen_choices((1600, 900)).local.enabled);
    }

    #[test]
    fn explicit_host_choice_is_distinct_from_matching_local_size() {
        let mut tab = fixture();
        let choices = tab.screen_choices((1920, 1080));
        tab.select_screen(&choices.local);
        assert!(tab.ticket.is_none());
        let after = tab.screen_choices((1920, 1080));
        assert!(!after.host.selected && after.local.selected);
        tab.switch_display(1);
        assert_eq!(tab.display, Some(1));
        assert!(tab.screen_choices((1920, 1080)).host.selected);
    }

    #[test]
    fn dpi_only_grant_must_not_rearrange_multiple_displays() {
        let mut tab = fixture();
        let mode = tab.offer.as_ref().unwrap();
        let plan = ScreenPlan::parse(&mode.output.id, &mode.before).unwrap();
        tab.screen.after_grant = Some((100, 125));
        tab.reserve_screen(plan, Source::Host);
        let response = QuickGrant {
            token: "1".repeat(44),
            in_place: false,
        };
        assert!(
            tab.reply("super-scale", &serde_json::to_string(&response).unwrap())
                .is_err()
        );
        assert!(tab.screen.after_grant.is_none());
        assert!(tab.ticket.is_none() && tab.pending.is_none());
        assert!(!tab.screen_busy());
        assert_eq!(tab.screen_scale().unwrap().current, 100);
    }

    #[test]
    fn invalid_grant_does_not_leave_the_menu_permanently_disabled() {
        let mut tab = fixture();
        let choice = tab.screen_choices((2560, 1440)).local;
        tab.reserve_screen(choice.plan.unwrap(), choice.source);
        assert!(tab.screen_busy());
        assert!(tab.reply("super-direct", "{}").is_err());
        assert!(!tab.screen_busy());
        assert!(tab.ticket.is_none());
        assert!(tab.screen_choices((2560, 1440)).host.selected);
    }
}
