use super::*;
impl Tab {
    pub(super) fn hud(&self, ui: &Ui, t: Theme, s: &Store, area: Rect) {
        let route = s.route(&self.device);
        let direct = route.is_some_and(|r| r.path == "direct");
        let frame_rate = self.frames.len();
        let latency = self
            .latency
            .back()
            .map(|n| format!("{n} ms"))
            .unwrap_or("—".into());
        let loss = route
            .and_then(|r| r.loss)
            .map_or("—".to_string(), |n| format!("{:.1}%", n * 100.));
        let jitter = if self.latency.len() > 1 {
            let sum = self
                .latency
                .iter()
                .zip(self.latency.iter().skip(1))
                .map(|(x, y)| x.abs_diff(*y) as f32)
                .sum::<f32>();
            format!("{:.1} ms", sum / (self.latency.len() - 1) as f32)
        } else {
            "—".into()
        };
        let route_name = if direct {
            t.t("P2P 直连", "P2P direct")
        } else {
            t.t("中继", "Relay")
        };
        let bitrate = self
            .bitrate
            .map_or_else(|| "—".into(), |v| format!("{v:.1} Mbps"));
        let info = if s.preview {
            "P2P 直连    |    3 ms    |    59 FPS    |    8.6 Mbps    |    丢包 0%    |    抖动 < 1 ms".into()
        } else if self.device.compact_metrics {
            format!("{route_name}   |   {latency}   |   {frame_rate} FPS")
        } else {
            format!(
                "{route_name}    |    {latency}    |    {frame_rate} FPS    |    {bitrate}    |    {} {loss}    |    {} {jitter}",
                t.t("丢包", "Loss"),
                t.t("抖动", "Jitter")
            )
        };
        let r = Rect::from_min_size(
            area.min + vec2(16., 16.),
            vec2(width(ui, &info, 12.) + 57., 36.),
        );
        fill(ui, r, 8, Color32::from_black_alpha(190));
        t.icon(
            ui,
            if direct { "Signal" } else { "Route" },
            r.left_center() + vec2(22., 0.),
            16.,
            t.dot,
        );
        label(ui, r.left_center() + vec2(41., 0.), info, 12., WHITE);
    }
    pub(super) fn toolbar(&mut self, ui: &mut Ui, t: Theme, x: f32, preview: bool) -> bool {
        let mut files = false;
        let size = rect(x - 497., 9., 126., 34.);
        let res = touch(ui, size);
        if res.hovered() {
            fill(ui, size, 7, t.hover);
        }
        t.icon(
            ui,
            "Monitor",
            size.left_center() + vec2(12., 0.),
            17.,
            t.text,
        );
        label(
            ui,
            size.left_center() + vec2(28., 0.),
            format!("{} × {}", self.size.x, self.size.y),
            13.,
            t.text,
        );
        t.icon(
            ui,
            "ChevronDown",
            size.right_center() - vec2(8., 0.),
            14.,
            t.text,
        );
        if res.clicked() {
            self.menu = Some(Menu::Screen);
            self.read_screens();
        }
        mono(
            ui,
            pos2(x - 356., 26.),
            workbench::elapsed(if preview {
                1122
            } else {
                self.started.elapsed().as_secs()
            }),
            12.,
            t.muted,
        );
        if t.quiet(
            ui,
            pos2(x - 266., 26.),
            "Volume2",
            16.,
            t.t("声音", "Audio"),
        ) {
            self.audio = !self.audio;
            self.send(Command::Audio(self.audio));
        }
        if !self.audio {
            line(ui, pos2(x - 273., 33.), pos2(x - 259., 19.), t.danger);
        }
        if t.quiet(
            ui,
            pos2(x - 230., 26.),
            "Folder",
            16.,
            t.t("传输文件", "Transfer files"),
        ) {
            files = true;
        }
        if t.quiet(
            ui,
            pos2(x - 194., 26.),
            "Expand",
            16.,
            t.t("全屏", "Full screen"),
        ) {
            toggle_full(ui.ctx());
        }
        let badge = rect(x - 166., 10., 61., 32.);
        fill(ui, badge, 7, t.soft);
        center(ui, badge.center(), t.t("超级屏", "Screen"), 12., t.primary);
        if touch(ui, badge).clicked() {
            self.menu = Some(Menu::Screen);
            self.read_screens();
        }
        if t.button(
            ui,
            rect(x - 99., 10., 99., 32.),
            "SlidersHorizontal",
            t.t("控制中心", "Controls"),
            false,
        ) {
            self.menu = if self.menu.is_some() {
                None
            } else {
                Some(Menu::Control)
            };
        }
        line(ui, pos2(x + 18., 17.), pos2(x + 18., 35.), t.line);
        files
    }
    fn center_rows(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        s: &mut Store,
        r: Rect,
        span: &mut Option<span::Span>,
        show_span: bool,
    ) -> bool {
        let modes = rect(r.left() + 11., r.top() + 57., r.width() - 22., 38.);
        fill(ui, modes, 8, t.hover);
        for (index, (kind, label)) in [
            (Kind::Desktop, t.t("远程控制", "Remote control")),
            (Kind::Playback, t.t("游戏串流", "Streaming")),
        ]
        .into_iter()
        .enumerate()
        {
            let choice = rect(
                modes.left() + 3. + index as f32 * modes.width() / 2.,
                modes.top() + 3.,
                modes.width() / 2. - 6.,
                32.,
            );
            let selected = self.kind == kind;
            if selected {
                shadow(ui, choice, 7, 1);
                fill(ui, choice, 7, t.elev);
            }
            center(
                ui,
                choice.center(),
                label,
                13.,
                if selected { t.ink } else { t.muted },
            );
            if touch(ui, choice).clicked() && !selected {
                self.reconnect(s, kind);
                return false;
            }
        }
        let mut y = r.top() + 105.;
        for (i, (icon, title)) in [
            ("Monitor", t.t("画质", "Picture quality")),
            ("Settings2", t.t("远控设置", "Remote controls")),
            ("Gamepad2", t.t("串流设置", "Stream settings")),
            ("MousePointer2", t.t("鼠标指针", "Mouse pointer")),
            ("Activity", t.t("性能指标", "Performance")),
            ("Folder", t.t("传输文件", "Transfer files")),
            ("Maximize", t.t("铺满窗口", "Fill window")),
            ("AppWindow", t.t("窗口跟随画面比例", "Match aspect ratio")),
            (
                "Expand",
                if span.is_some() || ui.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
                    t.t("退出全屏", "Exit full screen")
                } else {
                    t.t("全屏", "Full screen")
                },
            ),
            (
                "Monitor",
                if span.is_some() {
                    t.t("还原窗口", "Restore window")
                } else {
                    t.t("跨本机多屏展开", "Span all local displays")
                },
            ),
            ("Unplug", t.t("断开连接", "Disconnect")),
        ]
        .into_iter()
        .enumerate()
        {
            if i == 9 && !show_span {
                continue;
            }
            if i == 5 || i == 10 {
                line(
                    ui,
                    pos2(r.left() + 11., y + 2.),
                    pos2(r.right() - 11., y + 2.),
                    t.line,
                );
                y += 4.;
            }
            let row = rect(r.left() + 11., y, r.width() - 22., 40.);
            let res = touch(ui, row);
            if res.hovered() {
                fill(ui, row, 7, t.hover);
            }
            let c = if i == 10 { t.danger } else { t.text };
            t.icon(ui, icon, row.left_center() + vec2(19., 0.), 17., c);
            label(ui, row.left_center() + vec2(39., 0.), title, 14., c);
            if matches!(i, 1..=3) {
                t.icon(
                    ui,
                    "ChevronRight",
                    row.right_center() - vec2(18., 0.),
                    15.,
                    t.muted,
                );
            }
            if (i == 6 && self.fill) || (i == 7 && self.follow && !self.fill) {
                t.icon(
                    ui,
                    "Check",
                    row.right_center() - vec2(18., 0.),
                    16.,
                    t.primary,
                );
            }
            if i == 0 {
                let quality = if self.kind == Kind::Playback {
                    format!("{} FPS", self.device.fps)
                } else {
                    let item = match self.device.remote_detail {
                        1 => t.t("流畅", "Low"),
                        3 => t.t("高清", "High"),
                        4 => t.t("极致", "Max"),
                        _ => t.t("均衡", "Balanced"),
                    };
                    format!("{item}  ·  {} FPS", self.device.remote_fps)
                };
                right(
                    ui,
                    row.right_center() - vec2(11., 0.),
                    quality,
                    12.,
                    t.muted,
                );
            }
            if i == 4 {
                right(
                    ui,
                    row.right_center() - vec2(11., 0.),
                    if self.device.hide_metrics {
                        t.t("关闭", "Off")
                    } else if self.device.compact_metrics {
                        t.t("精简", "Compact")
                    } else {
                        t.t("详细", "Details")
                    },
                    12.,
                    t.muted,
                );
            }
            if res.clicked() {
                self.draft = self.device.clone();
                self.menu = match i {
                    0 => Some(if self.kind == Kind::Playback {
                        Menu::Game
                    } else {
                        Menu::Quality
                    }),
                    1 => Some(Menu::Remote),
                    2 => Some(Menu::Game),
                    3 => Some(Menu::Pointer),
                    4 => Some(Menu::Metrics),
                    5 => {
                        self.menu = None;
                        return true;
                    }
                    6 => {
                        self.fill = !self.fill;
                        None
                    }
                    7 => {
                        self.follow = !self.follow;
                        self.fill = false;
                        if self.follow {
                            let w = ui.ctx().content_rect().width();
                            ui.ctx().send_viewport_cmd(ViewportCommand::InnerSize(vec2(
                                w,
                                w * self.size.y / self.size.x + 52.,
                            )));
                        }
                        None
                    }
                    8 => {
                        if span.is_some() {
                            *span = None;
                        } else {
                            toggle_full(ui.ctx());
                        }
                        None
                    }
                    9 => {
                        if span.is_some() {
                            *span = None;
                        } else {
                            *span = span::Span::enter();
                            if span.is_none() {
                                self.message = t
                                    .t(
                                        "无法跨屏展开，请重新选择。",
                                        "Could not span the local displays.",
                                    )
                                    .to_owned();
                            }
                        }
                        None
                    }
                    _ => {
                        self.release();
                        None
                    }
                };
                break;
            }
            y += 40.;
        }
        false
    }
    pub(super) fn control_center(
        &mut self,
        ctx: &Context,
        t: Theme,
        s: &mut Store,
        span: &mut Option<span::Span>,
    ) -> bool {
        let Some(menu) = self.menu else {
            return false;
        };
        let show_span = span.is_some()
            || (!s.preview
                && span::available()
                && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)));
        let size = match menu {
            Menu::Control => vec2(294., if show_span { 563. } else { 523. }),
            Menu::Game => vec2(430., 416.),
            Menu::Screen | Menu::Scale | Menu::Sizes => vec2(318., 390.),
            _ => vec2(318., 308.),
        };
        let x = if matches!(menu, Menu::Screen | Menu::Scale | Menu::Sizes) {
            (ctx.content_rect().width() - 784.).max(6.)
        } else {
            ctx.content_rect().width() - size.x - 14.
        };
        let pos = pos2(
            x,
            (ctx.content_rect().height() - size.y - 8.).clamp(6., 60.),
        );
        let mut files = false;
        let mut scales = None;
        let popup = Area::new(Id::new("control-center"))
            .movable(false)
            .fixed_pos(pos)
            .order(Order::Foreground)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                shadow(ui, r, 12, 5);
                panel(ui, r, 12, t.elev, t.line);
                let title = match menu {
                    Menu::Control => t.t("控制中心", "Control center"),
                    Menu::Screen | Menu::Scale => t.t("显示屏", "Displays"),
                    Menu::Sizes => t.t("其他分辨率", "Resolutions"),
                    Menu::Remote => t.t("远控设置", "Remote controls"),
                    Menu::Game => t.t("串流画质", "Stream quality"),
                    Menu::Quality => t.t("远控画质", "Remote quality"),
                    Menu::Metrics => t.t("性能指标", "Performance"),
                    Menu::Pointer => t.t("鼠标指针", "Mouse pointer"),
                };
                bold(ui, r.min + vec2(21., 29.), title, 16., t.ink);
                if t.quiet(
                    ui,
                    r.right_top() + vec2(-28., 29.),
                    "X",
                    16.,
                    t.t("关闭", "Close"),
                ) {
                    self.menu = None;
                }
                if menu == Menu::Control {
                    files = self.center_rows(ui, t, s, r, span, show_span);
                    return;
                }
                if matches!(menu, Menu::Screen | Menu::Scale)
                    && let Some(offer) = self.offer.clone()
                {
                    scales = self.screen_rows(ui, t, r, &offer);
                    return;
                }
                let inner = rect(
                    r.left() + 20.,
                    r.top() + 57.,
                    r.width() - 40.,
                    r.height() - 73.,
                );
                ui.scope_builder(UiBuilder::new().max_rect(inner), |ui| {
                    ui.spacing_mut().item_spacing = vec2(9., 12.);
                    ui.spacing_mut().interact_size.y = 30.;
                    match menu {
                        Menu::Screen | Menu::Scale | Menu::Sizes => {
                            let Some(offer) = self.offer.clone() else {
                                if self.message.is_empty() {
                                    ui.spinner();
                                } else {
                                    ui.label(&self.message);
                                }
                                if ui.button(t.t("刷新", "Refresh")).clicked() {
                                    self.read_screens();
                                }
                                return;
                            };
                            if offer.display_count > 1 {
                                ui.horizontal_wrapped(|ui| {
                                    for i in 0..offer.display_count {
                                        if ui
                                            .button(format!(
                                                "{} {}",
                                                t.t("显示屏", "Display"),
                                                i + 1
                                            ))
                                            .clicked()
                                        {
                                            self.send(Command::Display(i as _));
                                            self.menu = None;
                                        }
                                    }
                                });
                            }
                            ui.label(t.t("分辨率", "Resolution"));
                            ScrollArea::vertical().max_height(185.).show(ui, |ui| {
                                for plan in offer.resolutions().unwrap_or_default() {
                                    let approved = if plan.id == offer.output.id {
                                        offer.output.approved
                                    } else {
                                        offer.alternatives.as_ref().is_some_and(|list| {
                                            list.iter().any(|v| {
                                                v.output.id == plan.id && v.output.approved
                                            })
                                        })
                                    };
                                    let label = if plan.rate > 0 {
                                        format!("{}   ·   {} Hz", plan.resolution, plan.rate)
                                    } else {
                                        format!(
                                            "{}   ·   {}",
                                            plan.resolution,
                                            t.t("按需虚拟屏", "Virtual display")
                                        )
                                    };
                                    if ui
                                        .add_enabled(
                                            approved && self.pending.is_none(),
                                            Button::new(label)
                                                .selected(self.plan.as_ref() == Some(&plan))
                                                .min_size(vec2(248., 30.)),
                                        )
                                        .clicked()
                                    {
                                        let change = QuickChange {
                                            plan: plan.clone(),
                                            previous: self.ticket.clone(),
                                            stream: self.kind == Kind::Playback,
                                        };
                                        self.pending = Some((plan, String::new()));
                                        self.control(
                                            "super-direct",
                                            serde_json::to_string(&change).unwrap(),
                                        );
                                        self.menu = None;
                                    }
                                }
                            });
                            if let Some(scale) = offer.windows_scale {
                                if ui
                                    .button(format!(
                                        "{}      {} %    ›",
                                        t.t("Windows 缩放", "Windows scale"),
                                        scale.current
                                    ))
                                    .clicked()
                                {
                                    self.menu = Some(Menu::Scale);
                                }
                                if menu == Menu::Scale {
                                    scales = Some(scale);
                                }
                            } else if let Some(guide) = offer.guidance {
                                ui.small(guide);
                            }
                            if let Some(token) = &self.ticket {
                                if ui
                                    .button(t.t("退出超级屏", "Release Super Screen"))
                                    .clicked()
                                {
                                    self.control("super-end", token.clone());
                                    self.menu = None;
                                }
                            }
                        }
                        Menu::Metrics => {
                            for (i, label) in [
                                t.t("详细", "Detailed"),
                                t.t("精简", "Compact"),
                                t.t("关闭", "Off"),
                            ]
                            .into_iter()
                            .enumerate()
                            {
                                if ui
                                    .selectable_label(
                                        if i == 2 {
                                            self.device.hide_metrics
                                        } else {
                                            !self.device.hide_metrics
                                                && (i == 1) == self.device.compact_metrics
                                        },
                                        label,
                                    )
                                    .clicked()
                                {
                                    self.device.hide_metrics = i == 2;
                                    self.device.compact_metrics = i == 1;
                                    s.change(&self.device, |v| {
                                        v.hide_metrics = i == 2;
                                        v.compact_metrics = i == 1;
                                    });
                                    self.menu = None;
                                }
                            }
                        }
                        Menu::Game | Menu::Quality => {
                            if menu == Menu::Game {
                                dialogs::quality(ui, t, &mut self.draft);
                            } else {
                                ui.horizontal(|ui| {
                                    for (i, value) in [
                                        t.t("流畅", "Low"),
                                        t.t("均衡", "Balanced"),
                                        t.t("高清", "High"),
                                        t.t("极致", "Max"),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    {
                                        ui.selectable_value(
                                            &mut self.draft.remote_detail,
                                            i as i32 + 1,
                                            value,
                                        );
                                    }
                                });
                                ui.label(t.t("帧率", "FPS"));
                                ui.horizontal(|ui| {
                                    for i in [30, 60, 90, 120] {
                                        ui.selectable_value(
                                            &mut self.draft.remote_fps,
                                            i,
                                            i.to_string(),
                                        );
                                    }
                                });
                                ui.checkbox(
                                    &mut self.draft.remote_yuv444,
                                    t.t("4:4:4 色度采样", "4:4:4 chroma"),
                                );
                            }
                            if ui.button(t.t("应用", "Apply")).clicked() {
                                if s.change(&self.device, |v| *v = self.draft.clone()) {
                                    self.device = self.draft.clone();
                                    self.menu = None;
                                    if menu == Menu::Game && self.kind == Kind::Playback {
                                        self.reconnect(s, self.kind);
                                    } else if menu == Menu::Quality {
                                        self.send(Command::Quality(self.device.quality()));
                                    }
                                }
                            }
                        }
                        Menu::Remote => {
                            if ui
                                .checkbox(&mut self.audio, t.t("远端声音", "Remote audio"))
                                .changed()
                            {
                                self.send(Command::Audio(self.audio));
                            }
                            if ui
                                .add_enabled(
                                    self.kind == Kind::Desktop,
                                    Checkbox::new(
                                        &mut self.clipboard,
                                        t.t("剪贴板同步", "Clipboard sync"),
                                    ),
                                )
                                .changed()
                            {
                                self.send(Command::Clipboard(self.clipboard));
                            }
                        }
                        Menu::Pointer => {
                            let mut remote = self.device.remote_pointer;
                            ui.radio_value(&mut remote, false, t.t("本地映射", "Local pointer"));
                            ui.radio_value(&mut remote, true, t.t("被控端指针", "Remote pointer"));
                            if self.device.remote_pointer != remote
                                && s.change(&self.device, |v| v.remote_pointer = remote)
                            {
                                self.device.remote_pointer = remote;
                                self.send(Command::Pointer(remote));
                            }
                            ui.label(t.t(
                                "按 F8 锁定或释放游戏鼠标。",
                                "Press F8 to capture or release the mouse.",
                            ));
                        }
                        _ => {}
                    }
                });
            });
        if let Some(scale) = scales {
            let origin = pos2(
                (pos.x + 325.).min(ctx.content_rect().width() - 156.),
                (pos.y + 296.)
                    .min(ctx.content_rect().height() - scale.values.len() as f32 * 34. - 24.),
            );
            Area::new(Id::new("scale-picker"))
                .fixed_pos(origin)
                .order(Order::Foreground)
                .show(ctx, |ui| {
                    Frame::popup(ui.style()).inner_margin(8).show(ui, |ui| {
                        ui.set_width(141.);
                        ui.spacing_mut().interact_size.y = 30.;
                        for p in scale.values {
                            if ui
                                .selectable_label(
                                    p == scale.current,
                                    format!(
                                        "{p}% {}",
                                        if p == scale.recommended {
                                            t.t("（推荐）", " (recommended)")
                                        } else {
                                            ""
                                        }
                                    ),
                                )
                                .clicked()
                            {
                                if let (Some(plan), Some(token)) = (&self.plan, &self.ticket) {
                                    let req = ScaleRequest {
                                        token: token.clone(),
                                        output: plan.id.clone(),
                                        mode: plan.mode(),
                                        stream: self.kind == Kind::Playback,
                                        expected: scale.current,
                                        percent: p,
                                    };
                                    self.control("super-dpi", serde_json::to_string(&req).unwrap());
                                    self.menu = None;
                                }
                            }
                        }
                    });
                });
        } else if popup.response.clicked_elsewhere()
            && ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| p.y > 52.))
        {
            self.menu = None;
        }
        files
    }
}
fn toggle_full(ctx: &Context) {
    ctx.send_viewport_cmd(ViewportCommand::Fullscreen(
        !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)),
    ));
}
impl Tab {
    fn screen_rows(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        r: Rect,
        offer: &QuickOffer,
    ) -> Option<ScreenScale> {
        let area = rect(r.left() + 8., r.top() + 50., r.width() - 16., 78.);
        ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
            ScrollArea::vertical().id_salt("monitors").show(ui, |ui| {
                for i in 0..offer.display_count {
                    let (row, res) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 37.), Sense::click());
                    if res.hovered() || i == 0 {
                        fill(ui, row, 7, t.hover);
                    }
                    t.icon(
                        ui,
                        "Monitor",
                        row.left_center() + vec2(19., 0.),
                        17.,
                        t.text,
                    );
                    label(
                        ui,
                        row.left_center() + vec2(39., 0.),
                        format!("{} {}", t.t("显示器", "Display"), i + 1),
                        14.,
                        t.ink,
                    );
                    if i == 0 {
                        t.icon(
                            ui,
                            "Check",
                            row.right_center() - vec2(19., 0.),
                            16.,
                            t.primary,
                        );
                    }
                    if res.clicked() {
                        self.send(Command::Display(i as _));
                        self.menu = None;
                    }
                }
            });
        });
        line(
            ui,
            r.min + vec2(9., 132.),
            r.right_top() + vec2(-9., 132.),
            t.line,
        );
        t.icon(ui, "Layers", r.min + vec2(27., 155.), 17., t.primary);
        bold(
            ui,
            r.min + vec2(45., 155.),
            t.t("超级屏", "Super Screen"),
            14.,
            t.ink,
        );
        if self.ticket.is_some() {
            right(
                ui,
                r.right_top() + vec2(-20., 155.),
                t.t("使用中", "Active"),
                12.,
                t.primary,
            );
        }
        let native = offer.before.split('@').next().unwrap_or_default();
        let display = ui.input(|i| {
            i.viewport()
                .monitor_size
                .map(|v| v * i.viewport().native_pixels_per_point.unwrap_or(1.))
        });
        let current = if self.session.is_none() {
            self.size
        } else {
            display.unwrap_or(self.size)
        };
        let here = format!("{}x{}", current.x.round(), current.y.round());
        let scale = offer
            .windows_scale
            .as_ref()
            .map_or_else(|| "—".to_string(), |s| format!("{}%", s.current));
        for (index, (title, value)) in [
            (t.t("跟随当前显示屏", "Match this display"), here.as_str()),
            (t.t("跟随被控端", "Match host"), native),
            (t.t("其他分辨率", "Other resolutions"), ""),
            (t.t("Windows 缩放", "Windows scale"), scale.as_str()),
            (t.t("退出超级屏", "Release Super Screen"), ""),
        ]
        .into_iter()
        .enumerate()
        {
            let y = r.top() + 175. + index as f32 * 41.;
            if index == 3 {
                line(
                    ui,
                    pos2(r.left() + 9., y - 2.),
                    pos2(r.right() - 9., y - 2.),
                    t.line,
                );
            }
            let row = rect(r.left() + 8., y, r.width() - 16., 37.);
            let res = touch(ui, row);
            if res.hovered() || (index == 3 && self.menu == Some(Menu::Scale)) {
                fill(ui, row, 7, t.hover);
            }
            let fg = if index == 4 { t.danger } else { t.text };
            if index >= 3 {
                t.icon(
                    ui,
                    if index == 3 { "Maximize" } else { "Power" },
                    row.left_center() + vec2(19., 0.),
                    17.,
                    fg,
                );
            }
            label(
                ui,
                row.left_center() + vec2(if index >= 3 { 39. } else { 12. }, 0.),
                title,
                14.,
                fg,
            );
            if index == 2 {
                t.icon(
                    ui,
                    "ChevronRight",
                    row.right_center() - vec2(18., 0.),
                    15.,
                    t.muted,
                );
            } else {
                right(
                    ui,
                    row.right_center() - vec2(13., 0.),
                    value.replace('x', " × "),
                    12.,
                    t.muted,
                );
            }
            if res.clicked() {
                match index {
                    0 | 1 => {
                        if index == 1 && self.ticket.is_some() && offer.restore_before {
                            self.control("super-end", self.ticket.clone().unwrap());
                            self.menu = None;
                        } else if let Some(plan) = offer
                            .resolutions()
                            .unwrap_or_default()
                            .into_iter()
                            .find(|p| p.resolution == value)
                        {
                            let change = QuickChange {
                                plan: plan.clone(),
                                previous: self.ticket.clone(),
                                stream: self.kind == Kind::Playback,
                            };
                            self.pending = Some((plan, String::new()));
                            self.control("super-direct", serde_json::to_string(&change).unwrap());
                            self.menu = None;
                        } else {
                            self.message = t
                                .t("主机没有提供此分辨率。", "This mode is unavailable.")
                                .into();
                            self.menu = Some(Menu::Sizes);
                        }
                    }
                    2 => self.menu = Some(Menu::Sizes),
                    3 => {
                        if offer.windows_scale.is_some() {
                            self.menu = Some(Menu::Scale);
                        } else {
                            self.message = t
                                .t("当前无可调缩放档位。", "No scale presets available.")
                                .into();
                        }
                    }
                    _ => {
                        if let Some(token) = &self.ticket {
                            self.control("super-end", token.clone());
                            self.menu = None;
                        }
                    }
                }
            }
        }
        if self.menu == Some(Menu::Scale) {
            offer.windows_scale.clone()
        } else {
            None
        }
    }
}
