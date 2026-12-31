//! The host chooses a free desktop in capture order. An extra monitor created
//! by the service lives exactly as long as its own pipe/stream.
use super::*;

struct Output {
    original: ScreenPlan,
    applied: ScreenPlan,
    gdi: String,
    device: Option<service::Device>,
    dpi: dpi::Dpi,
}

fn available<'a>(
    state: &'a Layout,
    names: &[String],
    occupied: &[String],
) -> Result<Option<&'a layout::Output>> {
    ensure!(
        occupied
            .iter()
            .all(|gdi| names.iter().any(|s| s.eq_ignore_ascii_case(gdi))),
        "已有串流的显示器正在切换，请重试"
    );
    for name in names {
        if occupied.iter().any(|gdi| gdi.eq_ignore_ascii_case(name)) {
            continue;
        }
        if let Some(o) = state
            .outputs
            .iter()
            .find(|o| o.gdi.eq_ignore_ascii_case(name))
            && state.independent(&o.id).is_ok()
            && !service::leased_panel(&o.path)
        {
            return Ok(Some(o));
        }
    }
    Ok(None)
}

fn attach(
    state: &Layout,
    fingerprint: &str,
    token: &str,
    resolution: &str,
) -> Result<(layout::Output, service::Device)> {
    let device = service::Device::extend(fingerprint, token)?;
    let mine = |o: &layout::Output| layout::owned(&o.path, device.panel());
    ensure!(!state.outputs.iter().any(mine), "显示器已在使用");
    let mut next = Layout::read()?;
    if !next.outputs.iter().any(mine) {
        ensure!(state.same(&next), "原有显示器已变化");
        layout::activate(&next, device.panel(), resolution)?;
        next = Layout::read()?;
    }
    let o = next
        .outputs
        .iter()
        .find(|o| mine(o))
        .context("未找到扩展显示器")?;
    ensure!(
        device.alive()
            && !o.primary()
            && next.outputs.len() == state.outputs.len() + 1
            && state.same_neighbors(&next, &o.id),
        "Windows 未能在保留现有显示器的同时添加扩展屏"
    );
    let output = next.independent(&o.id)?.clone();
    Ok((output, device))
}

pub(super) fn open(
    fingerprint: &str,
    token: &str,
    req: &ExtendRequest,
) -> Result<Box<dyn AdditionalOutput>> {
    ensure!(
        preference("capture-display")?.is_empty(),
        "主机已固定采集显示器，无法添加扩展屏"
    );
    ensure!(dpi::local(), "请在已登录的本地桌面上添加显示器");
    let state = Layout::read()?;
    ensure!(state.paths.len() == state.outputs.len(), "显示布局尚未稳定");
    let names = layout::capture_names()?;
    let (o, device) = match available(&state, &names, &req.occupied)? {
        Some(o) => (o.clone(), None),
        None => {
            let (o, device) = attach(&state, fingerprint, token, &req.resolution)?;
            (o, Some(device))
        }
    };
    let original = ScreenPlan::parse(&o.id, &o.mode())?;
    let mut output = Output {
        original: original.clone(),
        applied: original,
        gdi: o.gdi,
        device,
        dpi: Default::default(),
    };
    let choice = output.choice()?;
    if choice.output.approved {
        // Inherit what Windows supports, keeping the current refresh rate
        // when possible. Never broaden a physical monitor's local grant.
        if let Some(plan) = choice
            .modes
            .iter()
            .filter_map(|s| ScreenPlan::parse(&choice.output.id, s).ok())
            .filter(|plan| plan.resolution == req.resolution)
            .min_by_key(|plan| plan.rate.abs_diff(output.original.rate))
            && plan != output.original
        {
            output.resize(&plan)?;
        }
        if output.device.is_some() {
            // A new SWD has no prior host settings to return to. Use its
            // initial negotiated mode as the "follow host" baseline.
            output.original = output.applied.clone();
        }
        if let Some(percent) = req.scale
            && let Ok(current) = output.scale(None)
            && current.current != percent
            && current.values.contains(&percent)
        {
            output.scale(Some(&ScaleRequest {
                token: token.to_owned(),
                output: output.applied.id.clone(),
                mode: output.applied.mode(),
                expected: current.current,
                percent,
            }))?;
        }
    }
    ensure!(
        preference("capture-display")?.is_empty(),
        "主机已固定采集显示器"
    );
    Ok(Box::new(output))
}

impl Output {
    fn verify<'a>(&self, state: &'a Layout) -> Result<&'a layout::Output> {
        let o = state.independent(&self.original.id)?;
        ensure!(o.gdi.eq_ignore_ascii_case(&self.gdi), "采集显示器已变化");
        if let Some(device) = &self.device {
            ensure!(
                device.alive() && layout::owned(&o.path, device.panel()),
                "扩展屏租约已失效"
            );
        }
        Ok(o)
    }
    fn approved(&self, state: &Layout) -> bool {
        self.device.is_some() || authorized(state).as_ref() == Some(&self.original.id)
    }
}

impl AdditionalOutput for Output {
    fn original(&self) -> &ScreenPlan {
        &self.original
    }
    fn gdi(&self) -> &str {
        &self.gdi
    }
    fn index(&self) -> Result<usize> {
        ensure!(
            preference("capture-display")?.is_empty(),
            "主机已固定采集显示器"
        );
        self.verify(&Layout::read()?)?;
        layout::capture_names()?
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&self.gdi))
            .context("扩展屏已断开")
    }
    fn choice(&self) -> Result<VirtualChoice> {
        let state = Layout::read()?;
        let o = self.verify(&state)?;
        let mut choice = o.choice(self.approved(&state), false);
        choice.output.virtual_output |= self.device.is_some();
        if self.device.is_some() {
            for size in SIZES {
                if choice.modes.len() >= 512 {
                    break;
                }
                let mode = format!("{size}@0");
                if !choice
                    .modes
                    .iter()
                    .any(|s| s.split_once('@').is_some_and(|(r, _)| r == size))
                    && ScreenPlan::parse(&o.id, &mode)
                        .and_then(|p| state.virtual_mode(&p))
                        .is_ok()
                {
                    choice.modes.push(mode);
                }
            }
        }
        Ok(choice)
    }
    fn resize(&mut self, plan: &ScreenPlan) -> Result<()> {
        let state = Layout::read()?;
        self.verify(&state)?;
        ensure!(
            plan.id == self.original.id && self.approved(&state),
            "该显示器未授权更改分辨率"
        );
        ensure!(plan.rate != 0 || self.device.is_some(), "无效的显示刷新率");
        self.dpi.restore()?;
        layout::resize(&state, plan)?;
        self.applied = plan.clone();
        Ok(())
    }
    fn scale(&mut self, change: Option<&ScaleRequest>) -> Result<ScreenScale> {
        let state = Layout::read()?;
        let o = self.verify(&state)?;
        ensure!(self.approved(&state), "该显示器未授权更改缩放");
        let plan = ScreenPlan::parse(&o.id, &o.mode())?;
        ensure!(
            change.is_none_or(|r| r.output == plan.id && r.mode == plan.mode()),
            "显示模式已变化"
        );
        self.dpi.apply(&plan, change)
    }
    fn pulse(&mut self) -> bool {
        dpi::local() && self.device.as_mut().is_none_or(|d| d.pulse())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.dpi.restore();
        if self.device.is_none() {
            let _ = layout::restore_output(&self.original, &self.applied);
        }
        // Dropping our unique pipe removes just the matching service-owned SWD.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(names: &[&str]) -> Layout {
        let mut state = Layout::default();
        for (i, name) in names.iter().enumerate() {
            state.paths.push(Default::default());
            state.outputs.push(layout::Output {
                id: format!("{i:064x}"),
                name: name.to_string(),
                gdi: name.to_string(),
                path: format!("monitor-{i}"),
                indirect: false,
                w: 1920,
                h: 1080,
                rate: 60,
                position: (1920 * i as i32, 0),
                route: Default::default(),
            });
        }
        state
    }

    #[test]
    fn free_desktops_are_chosen_in_capture_order_excluding_clones() -> Result<()> {
        let state = layout(&["A", "B", "C", "C", "D"]);
        let capture = ["a", "C", "d", "b"].map(str::to_string);
        let mut busy = vec!["A".to_owned()];
        assert_eq!(available(&state, &capture, &busy)?.unwrap().gdi, "D");
        busy.push("D".into());
        assert_eq!(available(&state, &capture, &busy)?.unwrap().gdi, "B");
        busy.push("B".into());
        assert!(available(&state, &capture, &busy)?.is_none());
        busy.push("disconnected".into());
        assert!(available(&state, &capture, &busy).is_err());
        Ok(())
    }

    #[test]
    fn independent_resize_requires_all_neighbors_and_their_modes() {
        let before = layout(&["A", "B", "C"]);
        let mut after = before.clone();
        let target = &before.outputs[1].id;
        after.outputs[1].w = 2560;
        after.outputs[2].position.0 += 640; // Windows may reflow neighboring displays.
        assert!(before.same_neighbors(&after, target));
        after.outputs[2].h = 900;
        assert!(!before.same_neighbors(&after, target));
        after.outputs.pop();
        assert!(!before.same_neighbors(&after, target));
        assert!(after.independent(target).is_err());
    }
}
