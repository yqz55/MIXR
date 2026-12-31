use super::*;
use crate::video::display::ScreenChoice;

fn segment(ui: &mut Ui, t: Theme, r: Rect, name: &str, on: bool) -> bool {
    let hit = hover(ui, t, r, on);
    center(
        ui,
        r.center(),
        name,
        13.,
        if on { t.primary } else { t.text },
    );
    hit.clicked()
}

impl Tab {
    pub(super) fn page_height(&self, page: Menu, inline: bool, ctx: &Context) -> f32 {
        let body = match page {
            Menu::Control => MAIN.y,
            Menu::Volume => 64.,
            Menu::Quality => 170. + 54. + 51. + 34. + 34. + 41.,
            Menu::Features => 3. * ROW,
            Menu::Pointer => 185.,
            Menu::Sound => 64. + 2. * 9. + 3. * ROW + 2. * 40.,
            Menu::Screen | Menu::Sizes => {
                if self.offer.is_none() {
                    2. * ROW
                } else {
                    let count = self.screen_scale().map_or(1, |v| v.values.len());
                    let more = if page == Menu::Sizes {
                        let n = self.screen_choices(self.local_resolution(ctx)).others.len();
                        8. + 32. * n.div_ceil(2).max(1) as f32 + 32. * count.div_ceil(3) as f32
                    } else {
                        count as f32 * ROW
                    };
                    let displays = self.offer.as_ref().map_or(0, |v| v.display_count);
                    3. * ROW
                        + 35.
                        + more
                        + if displays > 1 && self.ticket.is_none() && !self.fixed_output() {
                            9. + 34. * displays.div_ceil(3) as f32
                        } else {
                            0.
                        }
                }
            }
        };
        body + 2. * PAD
            + if !inline && matches!(page, Menu::Screen | Menu::Sizes) || page == Menu::Volume {
                0.
            } else {
                ROW
            }
    }
    pub(super) fn options(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        s: &mut Store,
        page: Menu,
        inline: bool,
    ) {
        if page == Menu::Volume {
            self.volume_row(ui, t, s.preview);
            return;
        }
        if inline || !matches!(page, Menu::Screen | Menu::Sizes) {
            let r = row(ui, ROW);
            let title = match page {
                Menu::Screen | Menu::Sizes => t.t("显示屏", "Display"),
                Menu::Quality => t.t("串流画质", "Stream quality"),
                Menu::Sound => t.t("声音", "Sound"),
                Menu::Features => t.t("会话功能", "Session features"),
                Menu::Pointer => t.t("鼠标指针", "Pointer"),
                _ => "",
            };
            if inline {
                if t.quiet(
                    ui,
                    r.left_center() + vec2(17., 0.),
                    "ArrowLeft",
                    15.,
                    t.t("返回", "Back"),
                ) {
                    self.menu = Some(Menu::Control);
                    self.hover = None;
                    return;
                }
            }
            bold(
                ui,
                r.left_center() + vec2(if inline { 39. } else { 9. }, 0.),
                title,
                15.,
                t.ink,
            );
        }
        match page {
            Menu::Screen | Menu::Sizes => self.display_options(ui, t, page == Menu::Sizes),
            Menu::Quality => self.quality_options(ui, t, s),
            Menu::Sound => self.sound_options(ui, t, s),
            Menu::Features => {
                for (flag, name) in [
                    (rights::KEYBOARD, t.t("键盘与鼠标", "Keyboard & mouse")),
                    (rights::CLIPBOARD, t.t("剪贴板同步", "Clipboard sync")),
                    (rights::GAMEPAD, t.t("手柄", "Gamepad")),
                ] {
                    let enabled = self.rights & flag != 0;
                    let on = enabled && self.device.enabled() & flag != 0;
                    if switch_row(ui, t, name, on, enabled) {
                        self.feature(s, flag, !on)
                    }
                }
            }
            Menu::Pointer => {
                for (remote, title, caption) in [
                    (
                        false,
                        t.t("主控端模式", "Local pointer"),
                        t.t(
                            "本机显示被控端指针，大小跟随画面缩放，同步样式和显隐。",
                            "Mirror the host pointer locally and scale it with the video.",
                        ),
                    ),
                    (
                        true,
                        t.t("被控端模式", "Remote pointer"),
                        t.t(
                            "只显示视频里的被控端指针。",
                            "Show only the pointer in the video.",
                        ),
                    ),
                ] {
                    let selected = self.device.remote_pointer == remote;
                    if item(ui, t, title, "", selected, true).clicked() && !selected {
                        if self.save_setting(s, |d| d.remote_pointer = remote) {
                            self.device.remote_pointer = remote;
                            self.binding = None;
                            self.send(Command::Pointer(remote));
                        } else {
                            self.message = s.notice.clone();
                        }
                    }
                    description(ui, t, caption);
                }
                rule(ui, t);
                // Opening the menu releases an existing grab. Only arm this
                // tab, and only after the menu click has finished.
                let allowed = self.device.keyboard_enabled && self.rights & rights::KEYBOARD != 0;
                if item(
                    ui,
                    t,
                    t.t("锁定游戏鼠标", "Capture mouse"),
                    "F8",
                    false,
                    allowed,
                )
                .on_hover_text(t.t(
                    "按 F8 锁定或释放游戏鼠标",
                    "Press F8 to capture or release the mouse",
                ))
                .clicked()
                    && allowed
                    && self.session.is_some()
                {
                    self.native.request_lock();
                    self.menu = None;
                    self.hover = None;
                    ui.ctx().request_repaint();
                }
            }
            _ => {}
        }
    }
    fn display_options(&mut self, ui: &mut Ui, t: Theme, more: bool) {
        if self.rights & rights::DISPLAY == 0 {
            description(
                ui,
                t,
                t.t(
                    "被控端未授权显示控制。",
                    "Display control is disabled by the host.",
                ),
            );
            return;
        }
        let Some(offer) = &self.offer else {
            let busy = self.screen_busy();
            if item(
                ui,
                t,
                if busy {
                    t.t("正在读取显示设置…", "Reading display settings…")
                } else {
                    t.t("重新读取显示设置", "Reload display settings")
                },
                "",
                false,
                !busy,
            )
            .clicked()
            {
                self.read_screens();
            }
            return;
        };
        let n = offer.display_count;
        let can_switch = self.can_switch_display(offer);
        let virtual_hint = if self.extension {
            t.t("调整当前虚拟扩展屏", "Resize this virtual display")
        } else {
            t.t("将自动使用超级屏", "Uses a virtual screen automatically")
        };
        let choices = self.screen_choices(self.local_resolution(ui.ctx()));
        let for_choice = |ui: &mut Ui, title: &str, ch: &ScreenChoice| {
            let hit = item(ui, t, title, &ch.resolution, ch.selected, ch.enabled);
            let yes = hit.clicked() && ch.enabled;
            if let Some(reason) = &ch.reason {
                hit.on_hover_text(reason);
            } else if ch.virtual_screen {
                hit.on_hover_text(virtual_hint);
            }
            yes
        };
        if for_choice(ui, t.t("跟随主控端", "Match this display"), &choices.local) {
            self.select_screen(&choices.local);
            return;
        }
        if for_choice(ui, t.t("跟随被控端", "Match host"), &choices.host) {
            self.select_screen(&choices.host);
            return;
        }
        let fixed = choices.others.iter().find(|v| v.selected);
        let r = row(ui, ROW);
        let more_hit = hover(ui, t, r, more);
        if fixed.is_some() {
            t.icon(ui, "Check", r.left_center() + vec2(14., 0.), 15., t.primary)
        }
        label(
            ui,
            r.left_center() + vec2(29., 0.),
            t.t("更多分辨率", "More resolutions"),
            14.,
            t.ink,
        );
        if let Some(f) = fixed {
            right(
                ui,
                r.right_center() - vec2(30., 0.),
                &f.resolution,
                12.,
                t.muted,
            )
        }
        t.icon(
            ui,
            if more { "ChevronDown" } else { "ChevronRight" },
            r.right_center() - vec2(14., 0.),
            14.,
            t.muted,
        );
        if more_hit.clicked() {
            self.menu = Some(if more { Menu::Screen } else { Menu::Sizes });
            return;
        }
        if more {
            let current = format!("{} × {}", self.size.x, self.size.y);
            if choices.others.is_empty() {
                description(
                    ui,
                    t,
                    t.t("暂无其他可用分辨率", "No other resolutions available"),
                );
            }
            for pair in choices.others.chunks(2) {
                let line = row(ui, 32.);
                for (i, ch) in pair.iter().enumerate() {
                    let w = line.width() / 2.;
                    let slot = rect(
                        line.left() + i as f32 * w + 2.,
                        line.top() + 1.,
                        w - 4.,
                        30.,
                    );
                    let selected = ch.selected || fixed.is_none() && ch.resolution == current;
                    let response = hover(ui, t, slot, selected);
                    center(
                        ui,
                        slot.center(),
                        &ch.resolution,
                        13.,
                        if !ch.enabled {
                            t.hint
                        } else if selected {
                            t.primary
                        } else {
                            t.text
                        },
                    );
                    if response.clicked() && ch.enabled {
                        self.select_screen(ch);
                        self.menu = Some(Menu::Screen);
                        return;
                    }
                    if let Some(reason) = &ch.reason {
                        response.on_hover_text(reason);
                    } else if ch.virtual_screen {
                        response.on_hover_text(virtual_hint);
                    }
                }
            }
            row(ui, 8.);
        }
        rule(ui, t);
        let header = row(ui, 26.);
        label(
            ui,
            header.left_center() + vec2(10., 0.),
            t.t("Windows 缩放", "Windows scale"),
            12.,
            t.muted,
        );
        if let Some(scale) = self.screen_scale() {
            let enabled = !self.screen_busy();
            if more {
                right(
                    ui,
                    header.right_center() - vec2(8., 0.),
                    format!("{} {}%", t.t("推荐", "Suggested"), scale.recommended),
                    12.,
                    t.muted,
                );
                for group in scale.values.chunks(3) {
                    let r = row(ui, 32.);
                    for (i, &v) in group.iter().enumerate() {
                        let w = r.width() / 3.;
                        let cell = rect(r.left() + i as f32 * w + 1., r.top() + 1., w - 2., 30.);
                        if segment(ui, t, cell, &format!("{v}%"), v == scale.current) && enabled {
                            self.select_scale(v);
                            return;
                        }
                    }
                }
            } else {
                for v in scale.values {
                    let tag = if v == scale.recommended {
                        t.t("推荐", "Recommended")
                    } else {
                        ""
                    };
                    if item(ui, t, &format!("{v}%"), tag, v == scale.current, enabled).clicked()
                        && enabled
                    {
                        self.select_scale(v);
                        return;
                    }
                }
            }
        } else {
            description(
                ui,
                t,
                t.t(self.scale_issue(), "Scale unavailable for this display."),
            );
        }
        if n > 1 && self.ticket.is_none() && !self.fixed_output() {
            rule(ui, t);
            for group in (0..n).step_by(3) {
                let r = row(ui, ROW);
                for i in group..(group + 3).min(n) {
                    let w = r.width() / 3.;
                    let cell = rect(r.left() + (i - group) as f32 * w, r.top() + 1., w, ROW - 2.);
                    let name = format!("{} {}", t.t("显示屏", "Display"), i + 1);
                    if segment(ui, t, cell, &name, self.display == Some(i as i32)) && can_switch {
                        self.switch_display(i);
                        return;
                    }
                }
            }
        }
    }
    fn quality_options(&mut self, ui: &mut Ui, t: Theme, s: &mut Store) {
        let d = &mut self.draft;
        for (kbps, zh, en) in dialogs::BITRATE_PRESETS {
            if item(
                ui,
                t,
                t.t(zh, en),
                &format!("{} Mbps", dialogs::mbps(kbps)),
                d.bitrate == kbps,
                true,
            )
            .clicked()
            {
                d.bitrate = kbps;
            }
        }
        let title = row(ui, 24.);
        label(
            ui,
            title.left_center() + vec2(9., 0.),
            t.t("自定义码率", "Custom bitrate"),
            13.,
            t.text,
        );
        let slider = row(ui, 30.).shrink2(vec2(8., 0.));
        inset(ui, slider, |ui| {
            dialogs::bitrate_slider(ui, t, &mut d.bitrate);
        });
        let title = row(ui, 21.);
        label(
            ui,
            title.left_center() + vec2(9., 0.),
            t.t("帧率 (FPS)", "Frame rate (FPS)"),
            12.,
            t.muted,
        );
        let slots = row(ui, 30.);
        for (i, fps) in [30, 60, 90, 120, 144, 165, 240].into_iter().enumerate() {
            let w = slots.width() / 7.;
            let cell = rect(slots.left() + i as f32 * w, slots.top(), w, 29.);
            if segment(ui, t, cell, &fps.to_string(), d.fps == fps) {
                d.fps = fps;
            }
        }
        let r = row(ui, ROW);
        label(
            ui,
            r.left_center() + vec2(9., 0.),
            t.t("声道", "Channels"),
            13.,
            t.text,
        );
        for (i, v) in ["stereo", "5.1", "7.1"].into_iter().enumerate() {
            let w = 60.;
            let name = if i == 0 {
                t.t("立体声", "Stereo")
            } else {
                v
            };
            let cell = rect(r.right() - (3 - i) as f32 * w, r.top() + 3., w, 28.);
            if segment(ui, t, cell, name, d.audio == v) {
                d.audio = v.into();
            }
        }
        let r = row(ui, ROW);
        let width = r.width();
        for (index, (name, value)) in [
            ("HDR", &mut d.hdr),
            (t.t("4:4:4 色度采样", "4:4:4 chroma"), &mut d.yuv444),
        ]
        .into_iter()
        .enumerate()
        {
            let start = if index == 0 { 0. } else { width * 0.39 };
            let end = if index == 0 { width * 0.39 } else { width };
            let slot = rect(r.left() + start, r.top(), end - start, ROW);
            if hover(ui, t, slot, false).clicked() {
                *value = !*value;
            }
            label(ui, slot.left_center() + vec2(9., 0.), name, 13., t.text);
            toggle(ui, t, slot.right_center() - vec2(22., 0.), *value);
        }
        let footer = row(ui, 41.);
        let apply = rect(footer.right() - 76., footer.top() + 6., 70., 31.);
        if t.button(ui, apply, "", t.t("应用", "Apply"), true) {
            let d = d.clone();
            if self.session.is_some() {
                self.apply_quality(&d)
            } else if self.save_setting(s, |v| dialogs::copy_quality(v, &d)) {
                dialogs::copy_quality(&mut self.device, &d);
            }
            self.menu = None;
            self.hover = None;
        }
    }
}
