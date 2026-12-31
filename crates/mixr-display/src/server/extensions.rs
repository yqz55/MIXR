//! Each additional playback gets its own fixed output and renewable lease.
//! Only that output is restored by its owner's drop, even when other streams
//! have been opened or closed since the original grant.
use super::*;

pub(crate) trait AdditionalOutput: Send {
    fn original(&self) -> &ScreenPlan;
    fn gdi(&self) -> &str;
    fn index(&self) -> Result<usize>;
    fn choice(&self) -> Result<VirtualChoice>;
    fn resize(&mut self, plan: &ScreenPlan) -> Result<()>;
    fn scale(&mut self, change: Option<&ScaleRequest>) -> Result<ScreenScale>;
    fn pulse(&mut self) -> bool;
}

pub(super) struct Extension {
    address: String,
    fingerprint: String,
    token: String,
    output: Box<dyn AdditionalOutput>,
    pending: Option<(ScreenPlan, Instant)>,
    deadline: Instant,
    pub(super) lost: Option<Instant>,
}

impl Extension {
    pub(super) fn owner(&self) -> (&str, &str) {
        (&self.address, &self.fingerprint)
    }
    pub(super) fn owns(&self, ip: &str, fp: &str, token: &str) -> bool {
        self.owner() == (ip, fp) && token == self.token
    }
    pub(super) fn output_id(&self) -> &str {
        &self.output.original().id
    }
    pub(super) fn observe_media(&mut self, connected: bool) {
        if connected {
            self.lost = None;
        } else {
            self.lost.get_or_insert_with(Instant::now);
        }
    }
    pub(super) fn pulse(&mut self, now: Instant) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, until)| now >= *until)
        {
            self.pending = None;
        }
        now < self.deadline
            && !self
                .lost
                .is_some_and(|at| at.elapsed() >= Duration::from_millis(3500))
            && self.output.pulse()
    }
    fn choices(&mut self) -> Result<String> {
        let VirtualChoice { output, modes } = self.output.choice()?;
        let (windows_scale, scale_issue) = if output.approved {
            match self.output.scale(None) {
                Ok(scale) => (Some(scale), None),
                Err(_) => (None, Some("unsupported".into())),
            }
        } else {
            (None, Some("denied".into()))
        };
        let offer = QuickOffer {
            before: self.output.original().mode(),
            output,
            modes,
            display_count: 0,
            alternatives: None,
            restore_before: false,
            windows_scale,
            scale_issue,
            guidance: None,
        };
        offer.resolutions()?;
        Ok(serde_json::to_string(&offer)?)
    }
}

impl Server {
    pub fn has_extensions(&self) -> bool {
        !self.extensions.is_empty()
    }

    fn extension(&self, address: &str, fingerprint: &str, token: &str) -> Option<&Extension> {
        self.extensions
            .iter()
            .find(|e| e.owns(address, fingerprint, token) && Instant::now() < e.deadline)
    }

    /// Distinguish a revoked grant from a temporarily unreadable topology.
    /// Never use this alone to authorize capture.
    pub fn extension_alive(&self, address: &str, fingerprint: &str, token: &str) -> bool {
        self.extension(address, fingerprint, token).is_some()
    }

    /// Never let a missing or expired extension silently capture the primary.
    pub fn extension_gdi(&self, address: &str, fingerprint: &str, token: &str) -> Result<String> {
        let e = self
            .extension(address, fingerprint, token)
            .context("扩展显示器授权已过期")?;
        e.output.index()?;
        Ok(e.output.gdi().to_owned())
    }

    pub(super) fn extend(&mut self, ip: &str, fp: &str, data: &str) -> Result<String> {
        ensure!(
            self.owner().is_none_or(|owner| owner == (ip, fp)),
            "显示器已由其他设备使用"
        );
        ensure!(self.pending.is_none(), "请等待上一次显示设置完成");
        ensure!(
            self.active.as_ref().is_none_or(|l| l.in_place),
            "当前使用独占超级屏，请先在显示设置中选择跟随被控端"
        );
        let mut req: ExtendRequest = serde_json::from_str(data)?;
        ScreenPlan::parse(&demand_key(), &format!("{}@0", req.resolution))?;
        ensure!(
            !req.occupied.is_empty()
                && req.occupied.len() < 128
                && req
                    .occupied
                    .iter()
                    .all(|name| !name.is_empty() && name.len() <= 128)
                && req.scale.is_none_or(|v| SCALES.contains(&v)),
            "无法确认当前采集显示器或缩放设置"
        );
        // Include reservations which have not yet opened their video stream.
        for e in &self.extensions {
            let gdi = e.output.gdi();
            if !req.occupied.iter().any(|s| s.eq_ignore_ascii_case(gdi)) {
                req.occupied.push(gdi.to_owned());
            }
        }
        let token = new_token()?;
        let output = self.host.extend(fp, &token, &req)?;
        let choice = output.choice()?;
        let plan = ScreenPlan::parse(
            &choice.output.id,
            choice.modes.first().context("没有可用显示模式")?,
        )?;
        ensure!(
            output.original().id == plan.id
                && !req
                    .occupied
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(output.gdi()))
                && !self.extensions.iter().any(|e| e.output_id() == plan.id),
            "该显示器已被使用"
        );
        let grant = ExtensionGrant {
            token: token.clone(),
            plan,
            index: output.index()?,
        };
        let reply = serde_json::to_string(&grant)?;
        self.extensions.push(Extension {
            address: ip.to_owned(),
            fingerprint: fp.to_owned(),
            token,
            output,
            pending: None,
            deadline: Instant::now() + Duration::from_secs(65),
            lost: None,
        });
        Ok(reply)
    }

    pub(super) fn extension_command(
        &mut self,
        ip: &str,
        fp: &str,
        action: &str,
        data: &str,
    ) -> Result<Option<String>> {
        let find = |token: &str| self.extensions.iter().position(|e| e.owns(ip, fp, token));
        let reply = match action {
            "super-direct" => {
                let change: QuickChange = serde_json::from_str(data)?;
                let Some(i) = change.previous.as_deref().and_then(find) else {
                    return Ok(None);
                };
                let e = &mut self.extensions[i];
                let current = e.output.choice()?;
                let plan = change.plan;
                plan.size()?;
                ensure!(
                    current.output.approved
                        && plan.id == e.output_id()
                        && current.modes.contains(&plan.mode()),
                    "无权修改该显示器或模式不可用"
                );
                ensure!(e.pending.is_none(), "已有待提交的请求");
                e.pending = Some((plan, Instant::now() + Duration::from_secs(15)));
                serde_json::to_string(&QuickGrant {
                    token: e.token.clone(),
                    in_place: true,
                })?
            }
            "super-dpi" => {
                ensure!(data.len() <= 768, "无效的缩放请求");
                let req: ScaleRequest = serde_json::from_str(data)?;
                let Some(i) = find(&req.token) else {
                    return Ok(None);
                };
                let e = &mut self.extensions[i];
                let current = e.output.choice()?;
                ensure!(
                    e.pending.is_none()
                        && current.output.approved
                        && req.output == e.output_id()
                        && current.modes.first() == Some(&req.mode)
                        && SCALES.contains(&req.expected)
                        && SCALES.contains(&req.percent),
                    "缩放授权或屏幕发生变化"
                );
                serde_json::to_string(&e.output.scale(Some(&req))?)?
            }
            "super-choices" | "super-live" | "super-pulse" | "super-capture" => {
                let Some(i) = find(data) else { return Ok(None) };
                let e = &mut self.extensions[i];
                match action {
                    "super-choices" => e.choices()?,
                    "super-live" => {
                        let (plan, _) = e.pending.take().context("没有待提交的扩展屏模式")?;
                        e.output.resize(&plan)?;
                        "ok".to_owned()
                    }
                    _ => {
                        e.output.index()?;
                        if action == "super-pulse" {
                            e.deadline = Instant::now() + Duration::from_secs(32);
                        }
                        "ok".to_owned()
                    }
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(reply))
    }
}
