//! Tab hit-testing across independent winit viewports. Use physical desktop
//! pixels between windows, converting to egui points only within a viewport.
use super::*;
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    },
    UI::{
        Input::KeyboardAndMouse::{GetCapture, GetKeyState, VK_LBUTTON},
        WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, IsIconic, WindowFromPoint},
    },
};

pub(super) struct Drag {
    source: u64,
    pub tab: u64,
    pub point: Pos2,
    pub released: bool,
    label: String,
}

const BASE: f32 = TITLE_HEIGHT;
const TAB_TOP: f32 = 6.;
const TAB_WIDTH: f32 = 174.;

// Clamp against the work area containing the drop, including displays left
// of the desktop origin. Keep the window controls reachable near the edges.
pub(super) fn placement(drop: Pos2, size: Vec2, scale: f32) -> Pos2 {
    let pos = drop - vec2(90., TITLE_MID) * scale;
    let point = POINT {
        x: drop.x.round() as i32,
        y: drop.y.round() as i32,
    };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST), &mut info) } == 0
    {
        return pos;
    }
    let r = info.rcWork;
    let min = pos2(r.left as f32, r.top as f32);
    let max = pos2(r.right as f32, r.bottom as f32) - size * scale;
    pos.clamp(min, max.max(min))
}

// Cut the outside curves into the surrounding strip. The tab meets the
// picture directly, with no border or extra band under the title bar.
fn chrome(ui: &Ui, t: Theme, bounds: Rect, selected: Rect) {
    let strip = t.paper;
    let page = t.hover;
    let painter = ui.painter();
    painter.rect_filled(bounds, 0, strip);
    painter.rect_filled(
        selected
            .expand2(vec2(10., 0.))
            .with_min_y(bounds.bottom() - 11.),
        0,
        page,
    );
    painter.rect_filled(
        bounds.with_max_x(selected.left()),
        CornerRadius {
            se: 10,
            ..CornerRadius::ZERO
        },
        strip,
    );
    painter.rect_filled(
        bounds.with_min_x(selected.right()),
        CornerRadius {
            sw: 10,
            ..CornerRadius::ZERO
        },
        strip,
    );
    painter.rect_filled(
        selected,
        CornerRadius {
            nw: 11,
            ne: 11,
            ..CornerRadius::ZERO
        },
        page,
    );
}

impl Drag {
    pub fn preview(&self, ctx: &Context, t: Theme) {
        if ctx.embed_viewports() {
            return;
        }
        let builder = ViewportBuilder::default()
            .with_title("MIXR · Tab")
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size([TAB_WIDTH + 20., TITLE_HEIGHT])
            .with_taskbar(false)
            .with_active(false)
            .with_mouse_passthrough(true)
            .with_window_level(WindowLevel::AlwaysOnTop);
        ctx.show_viewport_immediate(ViewportId::from_hash_of("video-drag"), builder, |ctx, _| {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(
                self.point / ctx.pixels_per_point() + vec2(12., 15.),
            ));
            CentralPanel::default()
                .frame(Frame::NONE.fill(t.elev))
                .show(ctx, |ui| {
                    let r = ui.max_rect();
                    let tab = r
                        .shrink2(vec2(10., 0.))
                        .with_min_y(TAB_TOP)
                        .with_max_y(BASE);
                    chrome(ui, t, r, tab);
                    t.icon(
                        ui,
                        "Monitor",
                        tab.left_center() + vec2(20., -1.),
                        17.,
                        t.primary,
                    );
                    clipped(
                        ui,
                        tab.shrink2(vec2(8., 0.))
                            .with_min_x(tab.left() + 36.)
                            .translate(vec2(0., -1.)),
                        &self.label,
                        14.,
                        t.ink,
                        false,
                    );
                });
        });
    }
}

#[derive(Default)]
pub(super) struct Strip {
    hwnd: usize,
    origin: Pos2,
    scale: f32,
    pub size: Vec2,
    first: usize,
    visible: usize,
    left: f32,
    step: f32,
    right: f32,
    pub tooltip: bool,
    pub captures: bool,
    pressed: Option<(u64, Pos2)>,
}

impl Tab {
    pub(super) fn add_issue(&self, t: Theme) -> Option<&'static str> {
        if !self.live || self.size.min_elem() < 1. {
            Some(t.t("请先连接显示器", "Connect a display first"))
        } else if self.rights & rights::DISPLAY == 0 {
            Some(t.t(
                "被控端未允许控制显示器",
                "Display control is disabled by the host",
            ))
        } else if self
            .session
            .as_ref()
            .is_some_and(|s| !s.supports_display_tabs())
        {
            Some(t.t(
                "请先更新被控端 MIXR 以支持多显示器。",
                "Update MIXR on the host to add displays.",
            ))
        } else if self.screen_busy() {
            Some(t.t("正在更新显示设置", "Updating display settings"))
        } else {
            None
        }
    }
}

impl Strip {
    fn measure(&mut self, ui: &Ui, count: usize, active: usize) {
        self.size = ui.max_rect().size();
        self.scale = ui.ctx().pixels_per_point();
        self.hwnd = surface::parent().map_or(0, |h| h as usize);
        let mut origin = POINT::default();
        self.origin =
            if self.hwnd != 0 && unsafe { ClientToScreen(self.hwnd as HWND, &mut origin) } != 0 {
                pos2(origin.x as f32, origin.y as f32)
            } else {
                ui.input(|i| {
                    i.viewport()
                        .inner_rect
                        .map_or(Pos2::ZERO, |r| r.min * self.scale)
                })
            };

        self.right = self.size.x - if self.size.x < 640. { 196. } else { 338. };
        self.left = 44.;
        let space = (self.right - self.left - 40.).max(1.);
        let overflow = space < count as f32 * 104. && count > 1;
        let available = if overflow {
            self.left += 23.;
            (space - 46.).max(1.)
        } else {
            space
        };
        self.visible = ((available / 104.) as usize).clamp(1, count);
        self.step = (available / self.visible as f32).min(TAB_WIDTH);
        self.first = self
            .first
            .min(active)
            .max((active + 1).saturating_sub(self.visible))
            .min(count - self.visible);
    }

    fn pointer(&self, ui: &Ui) -> Option<Pos2> {
        let mut p = POINT::default();
        if self.hwnd != 0 && unsafe { GetCursorPos(&mut p) } != 0 {
            Some(pos2(p.x as f32, p.y as f32))
        } else {
            ui.input(|i| {
                i.pointer
                    .interact_pos()
                    .map(|p| self.origin + p.to_vec2() * self.scale)
            })
        }
    }

    pub fn drop_index(&self, point: Pos2) -> Option<usize> {
        if self.visible == 0 {
            return None;
        }
        let p = (point - self.origin) / self.scale;
        if !(0. ..=self.right).contains(&p.x) || !(0. ..=TITLE_HEIGHT).contains(&p.y) {
            return None;
        }
        if self.hwnd != 0 {
            let hwnd = self.hwnd as HWND;
            let at = POINT {
                x: point.x.round() as i32,
                y: point.y.round() as i32,
            };
            if unsafe { IsIconic(hwnd) != 0 || WindowFromPoint(at) != hwnd } {
                return None;
            }
        }
        Some(self.first + (((p.x - self.left) / self.step).round() as usize).min(self.visible))
    }

    fn tip(&mut self, hit: Response, label: &str) {
        self.tooltip |= Tooltip::should_show_tooltip(&hit, false);
        hit.on_hover_text(label);
    }

    pub fn paint(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        window: u64,
        tabs: &[Tab],
        active: usize,
        drag: &mut Option<Drag>,
        action: &mut Action,
    ) {
        self.measure(ui, tabs.len(), active);
        self.tooltip = false;
        // Winit can deliver the press and the first large movement in one
        // batch. Identify the tab from the press, never from the final hover.
        let (press, down, released, escape) = ui.input(|i| {
            let press = i.events.iter().find_map(|event| match event {
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    ..
                } => Some(*pos),
                _ => None,
            });
            (
                press,
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.key_pressed(Key::Escape),
            )
        });
        let press = press.filter(|&p| ui.ctx().layer_id_at(p) == Some(ui.layer_id()));
        let (mut up, mut cancelled) = (released, escape);
        if self.hwnd != 0 && (self.captures || drag.as_ref().is_some_and(|d| d.source == window)) {
            // egui-winit may lose MouseInput after WM_MOUSELEAVE clears its
            // pointer. Finish on the native release or cancel on focus loss.
            let hwnd = self.hwnd as HWND;
            unsafe {
                let capture = GetCapture();
                up |= GetKeyState(VK_LBUTTON as i32) >= 0;
                cancelled |=
                    GetForegroundWindow() != hwnd || (!capture.is_null() && capture != hwnd);
            }
        }
        if press.is_some() || cancelled {
            self.pressed = None;
        }
        self.captures = self.captures && down
            || press.is_some_and(|p| p.y < TITLE_HEIGHT)
            || drag.as_ref().is_some_and(|d| d.source == window);
        let end = self.left + self.step * self.visible as f32;
        let overflow = self.visible < tabs.len();
        let plus = end + if overflow { 43. } else { 21. };
        let title = rect(0., 0., self.size.x, TITLE_HEIGHT);
        let (left, first, step) = (self.left, self.first, self.step);
        let slot = |i: usize| {
            let x = left + step * (i - first) as f32;
            rect(x + 2., TAB_TOP, (step - 4.).max(1.), BASE - TAB_TOP)
        };
        chrome(ui, t, title, slot(active));
        // Don't let the draggable caption claim a press on a tab or its X.
        caption(ui, t, title.with_min_x(plus + 17.).with_max_y(BASE));
        t.icon(ui, "Mark", pos2(23., TITLE_MID), 21., WHITE);
        let multi_host = tabs.iter().any(|v| !same(&v.device, &tabs[active].device));
        if overflow {
            for (direction, x) in [(-1, self.left - 13.), (1, end + 11.)] {
                let r = rect(x - 11., 6., 22., 30.);
                let enabled = if direction < 0 {
                    active > 0
                } else {
                    active + 1 < tabs.len()
                };
                if enabled {
                    let hit = touch(ui, r);
                    if hit.hovered() {
                        fill(ui, r, 5, t.hover);
                    }
                    if hit.clicked() {
                        *action = Action::Select(active.saturating_add_signed(direction));
                    }
                }
                let p = r.center();
                let d = direction as f32 * 2.5;
                ui.painter().add(Shape::line(
                    vec![p - vec2(d, 5.), p + vec2(d, 0.), p + vec2(-d, 5.)],
                    Stroke::new(1.5, if enabled { t.text } else { t.hint }),
                ));
            }
        }
        for (i, tab) in tabs.iter().enumerate().skip(self.first).take(self.visible) {
            let r = slot(i);
            let x = r.left() - 2.;
            let row = r.translate(vec2(0., TITLE_MID - r.center().y));
            let close_rect =
                Rect::from_center_size(row.right_center() - vec2(17., 0.), Vec2::splat(22.));
            let hit = ui.interact(
                r.with_max_x(close_rect.left()),
                Id::new(("display-tab", tab.id)),
                Sense::click_and_drag(),
            );
            let close = ui
                .interact(
                    close_rect,
                    Id::new(("close-display", tab.id)),
                    Sense::click(),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            let hover = hit.hovered() || close.hovered();
            let selected = i == active;
            let name = format!("{}{}", t.t("显示器", "Display "), tab.number);
            let label = if multi_host {
                format!("{name} · {}", tab.device.name)
            } else {
                name.clone()
            };
            if hover && !selected {
                fill(
                    ui,
                    row.shrink2(vec2(1., 2.)),
                    9,
                    t.shade(0xf6f7f9, 0x25282f),
                );
            } else if !selected && i != self.first && i != active + 1 {
                fill(ui, rect(x - 0.5, TITLE_MID - 8., 1., 16.), 1, t.outline);
            }
            let color = if selected { t.ink } else { t.text };
            let show_icon = r.width() >= 128.;
            if show_icon {
                t.icon(
                    ui,
                    "Monitor",
                    row.left_center() + vec2(20., 0.),
                    17.,
                    if selected { t.primary } else { t.muted },
                );
            }
            let text = row
                .with_min_x(r.left() + if show_icon { 36. } else { 9. })
                .with_max_x(close_rect.left() - 5.);
            clipped(
                ui,
                text,
                &label,
                if show_icon { 14. } else { 13. },
                color,
                false,
            );
            if close.hovered() {
                dot(
                    ui,
                    close_rect.center(),
                    10.,
                    if t.dark {
                        Color32::from_white_alpha(34)
                    } else {
                        Color32::from_black_alpha(24)
                    },
                );
            }
            t.icon(
                ui,
                "X",
                close_rect.center(),
                14.,
                if close.hovered() { t.ink } else { color },
            );
            if hit.clicked() {
                *action = Action::Select(i);
            }
            if close.clicked() || close.middle_clicked() || hit.middle_clicked() {
                *action = Action::Close(i);
            }
            if let Some(pos) = press.filter(|p| hit.rect.contains(*p)) {
                self.pressed = Some((tab.id, pos));
            }
            if !cancelled
                && drag.is_none()
                && let Some((id, start)) = self.pressed
                && id == tab.id
                && let Some(point) = self.pointer(ui)
                && ((point - self.origin) / self.scale - start.to_vec2()).length() > 5.
            {
                *drag = Some(Drag {
                    source: window,
                    tab: tab.id,
                    point,
                    released: false,
                    label: name.clone(),
                });
                *action = Action::Select(i);
            }
            if drag.is_none() {
                self.tip(
                    hit.on_hover_cursor(CursorIcon::PointingHand),
                    &format!("{}  ·  {name}", tab.device.name),
                );
                self.tip(close, t.t("关闭显示器", "Close display"));
            }
        }
        let issue = tabs[active].add_issue(t);
        let add = Rect::from_center_size(pos2(plus, TITLE_MID), Vec2::splat(30.));
        let hit = ui.interact(add, Id::new("add-display"), Sense::click());
        let enabled = issue.is_none();
        if enabled && hit.hovered() {
            dot(
                ui,
                add.center(),
                14.,
                if t.dark {
                    Color32::from_white_alpha(28)
                } else {
                    Color32::from_black_alpha(18)
                },
            );
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        t.icon(
            ui,
            "Plus",
            add.center(),
            18.,
            if enabled { t.ink } else { t.hint },
        );
        if hit.clicked() && enabled {
            *action = Action::Add;
        }
        self.tip(hit, issue.unwrap_or(t.t("新建显示器", "New display")));

        if !down || up {
            self.pressed = None;
            self.captures = false;
        }
        if let Some(d) = drag {
            if d.source == window {
                if cancelled || (!down && !up) {
                    ui.ctx().stop_dragging();
                    *drag = None;
                    return;
                }
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                d.released = up;
                if up && !released {
                    ui.ctx().stop_dragging();
                }
                if let Some(point) = self.pointer(ui) {
                    d.point = point;
                }
            }
            if let Some(slot) = self.drop_index(d.point) {
                let x = self.left + (slot - self.first) as f32 * self.step;
                fill(ui, rect(x - 1., 6., 2., 30.), 1, t.primary);
                dot(ui, pos2(x, 7.), 2.5, t.primary);
            }
        } else if tabs.len() > 1 {
            let switch = ui.input(|i| {
                if i.modifiers.ctrl && i.key_pressed(Key::Tab) {
                    return if i.modifiers.shift { -1 } else { 1 };
                }
                if i.pointer
                    .hover_pos()
                    .is_some_and(|p| p.y < TITLE_HEIGHT && p.x < self.right)
                {
                    let delta = i.raw_scroll_delta.y + i.raw_scroll_delta.x;
                    if delta.abs() > 1. {
                        return if delta > 0. { -1 } else { 1 };
                    }
                }
                0
            });
            if switch != 0 {
                *action = Action::Select(
                    (active as isize + switch).rem_euclid(tabs.len() as isize) as usize,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_use_the_destination_scale_and_slot_centers_on_negative_desktops() {
        let strip = Strip {
            origin: pos2(-2100., -120.),
            scale: 1.5,
            left: 44.,
            right: 700.,
            first: 2,
            visible: 3,
            step: TAB_WIDTH,
            ..Default::default()
        };
        let at = |x, y| strip.drop_index(strip.origin + vec2(x, y) * strip.scale);
        assert_eq!(at(12., 20.), Some(2));
        assert_eq!(at(130., 20.), Some(2));
        assert_eq!(at(132., 20.), Some(3));
        assert_eq!(at(699., 20.), Some(5));
        assert_eq!(at(701., 20.), None);
        assert_eq!(at(130., TITLE_HEIGHT + 1.), None);
    }
}
