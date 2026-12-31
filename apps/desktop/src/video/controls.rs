//! One menu tree for the window title bar and the draggable full-screen launcher.
use super::*;
mod audio;
mod pages;
pub(super) use audio::Sound;

pub(super) const ROW: f32 = 34.;
const RADIUS: u8 = 9;
pub(super) const MAIN: Vec2 = vec2(258., 9. * ROW + 3. * 9. + 14.);
const GAP: f32 = 5.;
const PAD: f32 = 7.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuItem {
    Open(Menu),
    Hud,
    Files,
    Full,
    Disconnect,
}

fn toggle(ui: &Ui, t: Theme, at: Pos2, on: bool) {
    fill(
        ui,
        Rect::from_center_size(at, vec2(31., 18.)),
        9,
        if on { t.primary } else { t.outline },
    );
    dot(ui, at + vec2(if on { 6.5 } else { -6.5 }, 0.), 6.5, WHITE);
}

fn popup(
    ctx: &Context,
    t: Theme,
    id: &'static str,
    r: Rect,
    page: Menu,
    show: impl FnOnce(&mut Ui),
) {
    Area::new(Id::new(id))
        .order(Order::Foreground)
        .movable(false)
        .constrain(false)
        .fixed_pos(r.min)
        .default_size(r.size())
        .show(ctx, |ui| {
            ui.set_min_size(r.size());
            ui.set_max_size(r.size());
            let frame = Rect::from_min_size(ui.min_rect().min, r.size());
            shadow(ui, frame, RADIUS, 5);
            panel(ui, frame, RADIUS, t.elev, t.line);
            ui.scope_builder(UiBuilder::new().max_rect(frame.shrink(PAD)), |ui| {
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                ui.spacing_mut().scroll.floating = true;
                ScrollArea::vertical()
                    .id_salt((id, page))
                    .auto_shrink([false; 2])
                    .max_height((r.height() - 2. * PAD).max(1.))
                    .show(ui, |ui| {
                        ui.set_min_width((r.width() - 2. * PAD).max(1.));
                        show(ui);
                    });
            });
        });
}
fn row(ui: &mut Ui, h: f32) -> Rect {
    ui.allocate_space(vec2(ui.available_width(), h)).1
}
fn rule(ui: &mut Ui, t: Theme) {
    let r = row(ui, 9.);
    line(
        ui,
        r.left_center() + vec2(3., 0.),
        r.right_center() - vec2(3., 0.),
        t.line,
    );
}
fn hover(ui: &mut Ui, t: Theme, r: Rect, selected: bool) -> Response {
    let res = touch(ui, r);
    if selected || res.hovered() || res.has_focus() {
        fill(ui, r, 6, if selected { t.soft } else { t.hover });
    }
    res
}
fn item(ui: &mut Ui, t: Theme, title: &str, note: &str, selected: bool, enabled: bool) -> Response {
    let r = row(ui, ROW);
    let res = if enabled {
        hover(ui, t, r, false)
    } else {
        ui.interact(r, ui.next_auto_id(), Sense::hover())
    };
    if selected {
        t.icon(ui, "Check", r.left_center() + vec2(14., 0.), 15., t.primary);
    }
    let right_edge = r.right() - width(ui, note, 12.5) - 16.;
    clipped(
        ui,
        Rect::from_x_y_ranges(r.left() + 29. ..=right_edge, r.y_range()),
        title,
        14.,
        if enabled { t.ink } else { t.hint },
        false,
    );
    right(
        ui,
        r.right_center() - vec2(9., 0.),
        note,
        12.5,
        if enabled { t.muted } else { t.hint },
    );
    res
}
fn switch_row(ui: &mut Ui, t: Theme, title: &str, on: bool, enabled: bool) -> bool {
    let r = row(ui, ROW);
    let clicked = enabled && hover(ui, t, r, false).clicked();
    label(
        ui,
        r.left_center() + vec2(9., 0.),
        title,
        14.,
        if enabled { t.ink } else { t.hint },
    );
    if enabled {
        toggle(ui, t, r.right_center() - vec2(25., 0.), on)
    } else {
        right(
            ui,
            r.right_center() - vec2(9., 0.),
            t.t("未授权", "Denied"),
            12.,
            t.muted,
        )
    }
    clicked
}
fn inset(ui: &mut Ui, r: Rect, show: impl FnOnce(&mut Ui)) {
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(r)
            .layout(Layout::top_down(Align::Min)),
        show,
    );
}
fn description(ui: &mut Ui, t: Theme, text: &str) {
    let galley = ui.painter().layout(
        text.to_owned(),
        FontId::proportional(12.),
        t.muted,
        (ui.available_width() - 20.).max(1.),
    );
    let r = row(ui, galley.size().y + 8.);
    ui.painter().galley(r.min + vec2(10., 1.), galley, t.muted);
}

impl Tab {
    pub(super) fn back(&mut self) {
        self.hover = None;
        self.menu = match self.menu {
            Some(Menu::Control | Menu::Volume) | None => None,
            Some(Menu::Sizes) => Some(Menu::Screen),
            _ => Some(Menu::Control),
        };
    }

    fn open_page(&mut self, page: Menu) {
        self.hover = None;
        if self.menu == Some(page) {
            return;
        }
        match page {
            Menu::Screen => self.read_screens(),
            Menu::Quality => self.draft = self.device.clone(),
            Menu::Sound | Menu::Volume if self.rights & rights::AUDIO != 0 => {
                self.send(Command::OutputVolume(None))
            }
            _ => {}
        }
        self.menu = Some(page);
    }
    pub(super) fn toolbar(&mut self, ui: &mut Ui, t: Theme, x: f32, s: &Store) {
        let y = TITLE_MID;
        let compact = ui.max_rect().width() < 640.;
        let width = if compact { 38. } else { 103. };
        let control = rect(x - width, y - 16., width, 32.);
        let open = self.menu.is_some() && self.menu != Some(Menu::Volume);
        let res = hover(ui, t, control, open);
        let fg = if open { t.primary } else { t.text };
        t.icon(
            ui,
            "SlidersHorizontal",
            control.left_center() + vec2(20., 0.),
            17.,
            fg,
        );
        if !compact {
            label(
                ui,
                control.left_center() + vec2(36., 0.),
                t.t("控制中心", "Controls"),
                14.,
                fg,
            );
        }
        if res.clicked() {
            self.hover = None;
            self.menu = (!open).then_some(Menu::Control);
        }
        line(ui, pos2(x + 10., y - 9.), pos2(x + 10., y + 9.), t.line);
        if compact {
            res.on_hover_text(t.t("控制中心", "Controls"));
            return;
        }
        let volume = Rect::from_center_size(pos2(x - 164., y), Vec2::splat(32.));
        let active = self.menu == Some(Menu::Volume);
        let v = hover(ui, t, volume, active);
        t.icon(
            ui,
            self.sound.speaker(),
            volume.center(),
            19.,
            if active { t.primary } else { t.text },
        );
        if v.on_hover_text(t.t("被控端输出音量", "Host output volume"))
            .clicked()
        {
            if active {
                self.menu = None
            } else {
                self.open_page(Menu::Volume)
            }
        }
        self.mic_button(ui, t, pos2(x - 125., y), s.preview);
    }

    fn center_rows(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        s: &mut Store,
        fullscreen: bool,
        paired: bool,
    ) -> ControlAction {
        let mut over = None;
        let dims = if self.live && self.size.x > 0. {
            format!("{} × {}", self.size.x, self.size.y)
        } else {
            "—".into()
        };
        let quality = dialogs::BITRATE_PRESETS
            .iter()
            .find(|a| a.0 == self.device.bitrate)
            .map(|(_, zh, en)| t.t(zh, en).to_string())
            .unwrap_or_else(|| format!("{} Mbps", dialogs::mbps(self.device.bitrate)));
        let enabled = (self.rights
            & self.device.enabled()
            & (rights::KEYBOARD | rights::GAMEPAD | rights::CLIPBOARD))
            .count_ones();
        use self::MenuItem::*;
        let actions = [
            ("Layers", t.t("显示屏", "Display"), Open(Menu::Screen), dims),
            (
                "Monitor",
                t.t("串流画质", "Stream quality"),
                Open(Menu::Quality),
                format!("{quality} · {} FPS", self.device.fps),
            ),
            (
                "Volume2",
                t.t("声音", "Sound"),
                Open(Menu::Sound),
                self.sound.summary(t),
            ),
            (
                "MousePointer2",
                t.t("鼠标指针", "Pointer"),
                Open(Menu::Pointer),
                if self.device.remote_pointer {
                    t.t("被控端", "Remote")
                } else {
                    t.t("主控端", "Local")
                }
                .to_owned(),
            ),
            (
                "Settings2",
                t.t("会话功能", "Session features"),
                Open(Menu::Features),
                format!("{enabled} {}", t.t("项开启", "on")),
            ),
            (
                "Activity",
                t.t("连接与性能", "Link & performance"),
                Hud,
                String::new(),
            ),
            (
                "Folder",
                t.t("传输文件", "File transfer"),
                Files,
                String::new(),
            ),
            (
                if fullscreen { "Minimize" } else { "Expand" },
                if fullscreen {
                    t.t("退出全屏", "Exit full screen")
                } else {
                    t.t("全屏", "Full screen")
                },
                Full,
                String::new(),
            ),
            (
                "Unplug",
                t.t("断开连接", "Disconnect"),
                Disconnect,
                String::new(),
            ),
        ];
        for (icon, name, target, value) in actions {
            if matches!(target, Open(Menu::Sound) | Files | Disconnect) {
                rule(ui, t);
            }
            let active = matches!(target,Open(page) if self.menu==Some(page) || (page==Menu::Screen&&self.menu==Some(Menu::Sizes)));
            let r = row(ui, ROW);
            let button = hover(ui, t, r, active);
            let c = if target == Disconnect {
                t.danger
            } else if active {
                t.primary
            } else {
                t.ink
            };
            t.icon(
                ui,
                icon,
                r.left_center() + vec2(18., 0.),
                17.,
                if active || target == Disconnect {
                    c
                } else {
                    t.text
                },
            );
            let end = r.right()
                - if target == Hud {
                    46.
                } else {
                    width(ui, &value, 12.) + 15.
                };
            clipped(
                ui,
                Rect::from_x_y_ranges(r.left() + 37. ..=end, r.y_range()),
                name,
                14.,
                c,
                false,
            );
            if target == Hud {
                toggle(
                    ui,
                    t,
                    r.right_center() - vec2(24., 0.),
                    !self.device.hide_metrics,
                )
            } else {
                right(ui, r.right_center() - vec2(9., 0.), value, 12., t.muted)
            }
            if let Open(page) = target {
                if button.clicked() {
                    if !active {
                        self.open_page(page)
                    } else {
                        self.menu = Some(Menu::Control);
                    }
                    return ControlAction::None;
                }
                if button.hovered() && !active && paired && !ui.input(|i| i.pointer.any_down()) {
                    over = Some(page);
                }
            } else if button.clicked() {
                self.menu = None;
                self.hover = None;
                match target {
                    Hud => {
                        let hidden = !self.device.hide_metrics;
                        if self.save_setting(s, |d| d.hide_metrics = hidden) {
                            self.device.hide_metrics = hidden;
                        } else {
                            self.message = s.notice.clone();
                        }
                    }
                    Files => return ControlAction::Files,
                    Full if fullscreen => return ControlAction::ExitFullscreen,
                    Full => ui
                        .ctx()
                        .send_viewport_cmd(ViewportCommand::Fullscreen(true)),
                    Disconnect => return ControlAction::Disconnect,
                    Open(_) => unreachable!(),
                }
            }
        }
        // Pause before changing the flyout so diagonal travel won't open another row.
        if let Some(next) = over
            && !(self.menu == Some(Menu::Quality) && self.draft != self.device)
        {
            let delay = Duration::from_millis(205);
            if let Some((last, since)) = self.hover
                && last == next
            {
                if since.elapsed() >= delay {
                    self.open_page(next)
                } else {
                    ui.ctx()
                        .request_repaint_after(delay.saturating_sub(since.elapsed()))
                }
            } else {
                self.hover = Some((next, Instant::now()));
                ui.ctx().request_repaint_after(delay);
            }
        } else {
            self.hover = None
        }
        ControlAction::None
    }

    pub(super) fn control_center(
        &mut self,
        ctx: &Context,
        t: Theme,
        s: &mut Store,
        anchor: Option<Rect>,
    ) -> ControlAction {
        let Some(menu) = self.menu else {
            return ControlAction::None;
        };
        let full = anchor.is_some();
        let volume = menu == Menu::Volume;
        let bounds = ctx.content_rect();
        let top = if full { 8. } else { TITLE_HEIGHT + 7. };
        let region = Rect::from_min_max(
            pos2(bounds.left() + 8., bounds.top() + top),
            bounds.max - Vec2::splat(8.),
        );
        let cap = region.size().max(Vec2::splat(1.));
        let detail = menu != Menu::Control;
        let second_w = if t.en { 318. } else { 288. };
        let paired = cap.x >= MAIN.x + second_w + GAP;
        let main_size = MAIN.min(cap);
        let origin = if let Some(r) = anchor {
            floating::popup(bounds, main_size, r)
        } else {
            pos2(
                (bounds.right() - 147. - main_size.x)
                    .max(region.left() + if paired { second_w + GAP } else { 0. }),
                region.top(),
            )
        };
        let main = Rect::from_min_size(origin, main_size);
        let paired = paired
            && (main.left() - region.left() >= second_w + GAP
                || region.right() - main.right() >= second_w + GAP);
        let mut secondary = None;
        let mut action = ControlAction::None;
        let show_main = !volume && (!detail || paired);
        if show_main {
            popup(ctx, t, "control-main", main, Menu::Control, |ui| {
                action = self.center_rows(ui, t, s, full, paired)
            });
        }
        if detail && self.menu == Some(menu) {
            let inline = !volume && !paired;
            let hint = if volume {
                vec2(276., 80.)
            } else {
                vec2(second_w, self.page_height(menu, inline, ctx))
            };
            let size = hint.min(cap);
            let x = if volume {
                bounds.right() - 311. - size.x / 2.
            } else if inline {
                main.right() - size.x
            } else if main.left() - region.left() >= size.x + GAP {
                main.left() - GAP - size.x
            } else {
                main.right() + GAP
            };
            let y = if volume {
                region.top()
            } else {
                main.top()
                    + match menu {
                        Menu::Sound => 2. * ROW + 9.,
                        Menu::Pointer => 3. * ROW + 9.,
                        Menu::Features => 4. * ROW + 9.,
                        _ => 0.,
                    }
            };
            let mut r = Rect::from_min_size(
                pos2(
                    x.clamp(region.left(), (region.right() - size.x).max(region.left())),
                    y.clamp(region.top(), (region.bottom() - size.y).max(region.top())),
                ),
                size,
            );
            if let Some(button) = anchor
                && (inline || r.intersects(button))
            {
                r = Rect::from_min_size(floating::popup(bounds, size, button), size);
            }
            secondary = Some(r);
            popup(ctx, t, "control-options", r, menu, |ui| {
                self.options(ui, t, s, menu, inline)
            });
        }
        if ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer.press_origin().is_some_and(|p| {
                    let on_button =
                        anchor.is_some_and(|r| r.contains(p)) || (!full && p.y <= TITLE_HEIGHT);
                    !on_button
                        && !(show_main && main.contains(p))
                        && !secondary.is_some_and(|r| r.contains(p))
                })
        }) {
            self.menu = None;
            self.hover = None;
        }
        action
    }
}
