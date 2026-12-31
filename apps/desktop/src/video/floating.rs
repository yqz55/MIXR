//! The draggable full-screen controls share a single clip in the native video window.
use super::*;

const SIDE: f32 = 44.;
const WING: f32 = 28.;
pub(super) const CORNER: u8 = 12;
const EDGE: f32 = 8.;
const IDLE: f64 = 2.;
const SLIDE: f32 = 0.18;

#[derive(Default)]
pub(super) struct Launcher {
    position: Option<Pos2>,
    grab_offset: Option<Vec2>,
    pressed: bool,
    last_use: Option<f64>,
    slide: f32,
}

pub(super) struct ButtonState {
    pub rect: Rect,
    pub bounds: Rect,
    pub captures: bool,
    pub clicked: bool,
    pub step: i32,
    pub tooltip: bool,
    dragging: bool,
    hovered: Option<(i32, Response)>,
}

fn bounded(bounds: Rect, size: Vec2, pos: Pos2) -> Pos2 {
    let min = bounds.min + Vec2::splat(EDGE);
    pos.clamp(min, (bounds.max - Vec2::splat(EDGE) - size).max(min))
}

// Leave a fifth of the whole control visible along its nearest edge.
fn tuck_offset(bounds: Rect, bar: Rect) -> Vec2 {
    let x = bar.width() * 0.8;
    let y = bar.height() * 0.8;
    let top = bar.top() - bounds.top();
    let bottom = bounds.bottom() - bar.bottom();
    let left = bar.left() - bounds.left();
    let right = bounds.right() - bar.right();
    if top.min(bottom) <= left.min(right) {
        vec2(0., if top <= bottom { -top - y } else { bottom + y })
    } else {
        vec2(if left <= right { -left - x } else { right + x }, 0.)
    }
}

impl Launcher {
    pub fn interact(
        &mut self,
        ui: &mut Ui,
        bounds: Rect,
        remote_drag: bool,
        open: bool,
        previous: bool,
        next: bool,
    ) -> ButtonState {
        // Reserve both sides even at the end of the tab list. The logo and
        // remaining arrow stay under the pointer when switching displays.
        let space = if previous || next { WING } else { 0. };
        let limits = bounds.shrink2(vec2(space, 0.));
        let size = Vec2::splat(SIDE);
        let mut pos = bounded(
            limits,
            size,
            self.position
                .unwrap_or(limits.right_top() + vec2(-SIDE - 16., 16.)),
        );
        let group = |p: Pos2| {
            Rect::from_min_max(
                p - vec2(if previous { WING } else { 0. }, 0.),
                p + size + vec2(if next { WING } else { 0. }, 0.),
            )
        };
        let bar = group(pos);
        let offset = tuck_offset(bounds, bar);
        let visible = bar.translate(offset * self.slide);

        // egui hit-tests at the last position in the input batch. Remember a
        // local press until release, even after a fast move off an arrow.
        let (now, press, pointer, down, moved) = ui.input(|i| {
            let press = i.events.iter().find_map(|event| match event {
                Event::PointerButton {
                    pos,
                    button,
                    pressed: true,
                    ..
                } => Some((*pos, *button)),
                _ => None,
            });
            (
                i.time,
                press,
                i.pointer.interact_pos(),
                i.pointer.any_down(),
                i.pointer.is_decidedly_dragging(),
            )
        });
        if remote_drag {
            self.pressed = false;
            self.grab_offset = None;
        } else if let Some((start, button)) = press
            && visible.contains(start)
            && ui.ctx().layer_id_at(start) == Some(ui.layer_id())
        {
            self.pressed = true;
            if button == PointerButton::Primary
                && self.slide == 0.
                && Rect::from_min_size(pos, size).contains(start)
            {
                self.grab_offset = Some(start - pos);
            }
        }

        let near = !remote_drag
            && pointer.is_some_and(|p| {
                // Keep the controls out while the pointer rests on the exposed lip.
                visible.expand(6.).contains(p) || bar.translate(offset).expand(6.).contains(p)
            });
        if open || near || self.pressed {
            self.last_use = Some(now);
        }
        let remaining = *self.last_use.get_or_insert(now) + IDLE - now;
        if remaining > 0. && !open && !near && !self.pressed {
            ui.ctx().request_repaint_after_secs(remaining as f32);
        }
        self.slide = ui.ctx().animate_bool_with_time(
            Id::new(("session-launcher-slide", ui.ctx().viewport_id())),
            remaining <= 0.,
            SLIDE,
        );
        pos += offset * self.slide;

        let mut state = ButtonState {
            rect: Rect::from_min_size(pos, size),
            bounds: group(pos),
            captures: !remote_drag
                && (self.pressed
                    || pointer.is_some_and(|p| visible.contains(p) || group(pos).contains(p))),
            clicked: false,
            step: 0,
            tooltip: false,
            dragging: false,
            hovered: None,
        };
        if !remote_drag && self.slide == 0. {
            let response = ui.interact(
                state.rect,
                Id::new("session-launcher"),
                Sense::click_and_drag(),
            );
            state.dragging = self.grab_offset.is_some()
                && (moved || response.drag_stopped_by(PointerButton::Primary));
            if state.dragging
                && let (Some(pointer), Some(offset)) = (pointer, self.grab_offset)
            {
                let new = bounded(limits, size, pointer - offset);
                self.position = Some(new);
                state.rect = Rect::from_min_size(new, size);
                state.bounds = group(new);
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            } else if response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            state.clicked = response.clicked() && !state.dragging;
            for (step, target) in state.arrows() {
                let hit = ui
                    .interact(target, Id::new(("session-monitor", step)), Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);
                if hit.clicked() {
                    state.step = step;
                }
                if hit.hovered() {
                    state.tooltip = Tooltip::should_show_tooltip(&hit, false);
                    state.hovered = Some((step, hit));
                }
            }
        }
        if !down {
            self.pressed = false;
            self.grab_offset = None;
        }
        state
    }
}

impl ButtonState {
    fn arrows(&self) -> impl Iterator<Item = (i32, Rect)> + use<> {
        [
            (
                -1,
                Rect::from_min_max(self.bounds.min, self.rect.left_bottom()),
            ),
            (
                1,
                Rect::from_min_max(self.rect.right_top(), self.bounds.max),
            ),
        ]
        .into_iter()
        .filter(|(_, r)| r.is_positive())
    }

    pub fn paint(&self, ui: &Ui, t: Theme, open: bool) {
        let active = open || self.captures;
        let opacity = if active { 200 } else { 97 };
        let border = if active { 106 } else { 46 };
        let glass = Color32::from_rgba_unmultiplied(24, 29, 39, opacity);
        let stroke = Color32::from_white_alpha(border);
        let ink = Color32::from_white_alpha(if active { 255 } else { 174 });
        if active {
            shadow(ui, self.rect, CORNER, 3);
        }
        panel(ui, self.rect, CORNER, glass, stroke);
        t.icon(
            ui,
            "FloatingMark",
            self.rect.center(),
            if self.dragging { 21. } else { 24. },
            ink,
        );

        for (step, target) in self.arrows() {
            let hover = self.hovered.as_ref().filter(|(dir, _)| *dir == step);
            let r = target.shrink2(vec2(2., 5.));
            panel(
                ui,
                r,
                CORNER,
                if hover.is_some() { t.primary } else { glass },
                stroke,
            );
            let at = |x: f32, y: f32| r.center() + vec2(x * step as f32, y);
            let pen = Stroke::new(1.8, if hover.is_some() { t.on } else { ink });
            ui.painter()
                .add(epaint::QuadraticBezierShape::from_points_stroke(
                    [at(-6., 6.), at(-6., -2.), at(6., -2.)],
                    false,
                    Color32::TRANSPARENT,
                    pen,
                ));
            ui.painter()
                .add(Shape::line(vec![at(1., -7.), at(6., -2.), at(1., 3.)], pen));
            if self.tooltip
                && let Some((_, hit)) = hover
            {
                let label = if step < 0 {
                    t.t("切换到上一个显示器", "Switch to previous display")
                } else {
                    t.t("切换到下一个显示器", "Switch to next display")
                };
                Tooltip::for_widget(hit).show(|ui| {
                    ui.label(label);
                });
            }
        }
    }
}

pub(super) fn popup(bounds: Rect, size: Vec2, anchor: Rect) -> Pos2 {
    let below = anchor.bottom() + EDGE;
    let above = anchor.top() - EDGE - size.y;
    let centered = anchor.center() - size / 2.;
    let pos = if below + size.y <= bounds.bottom() - EDGE {
        pos2(centered.x, below)
    } else if above >= bounds.top() + EDGE {
        pos2(centered.x, above)
    } else if anchor.center().x <= bounds.center().x {
        pos2(anchor.right() + EDGE, centered.y)
    } else {
        pos2(anchor.left() - EDGE - size.x, centered.y)
    };
    bounded(bounds, size, pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn drag_stays_local_and_clamps_but_does_not_interrupt_remote_drags() {
        let ctx = Context::default();
        let bounds = rect(0., 0., 780., 480.);
        let mut launcher = Launcher::default();
        let mut frame = |events, remote| {
            let mut result = None;
            let _ = ctx.run(
                RawInput {
                    screen_rect: Some(bounds),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        result = Some(launcher.interact(ui, bounds, remote, false, false, false));
                    });
                },
            );
            result.unwrap()
        };
        let start = frame(vec![], false).rect.center();
        assert_eq!(start, pos2(742., 38.));
        let movement = Event::PointerMoved(start);
        assert!(!frame(vec![movement.clone()], true).captures);
        assert!(frame(vec![movement], false).captures);
        let end = pos2(1., 478.);
        let dragged = frame(vec![press(start, true), Event::PointerMoved(end)], false);
        assert!(dragged.captures);
        let released = frame(vec![press(end, false)], false);
        assert!(released.captures && !released.clicked);
        assert_eq!(released.rect.min, pos2(8., 428.));
        assert!(!frame(vec![Event::PointerMoved(start)], false).captures);
        for size in [vec2(318., 416.), vec2(430., 400.)] {
            let panel = Rect::from_min_size(popup(bounds, size, released.rect), size);
            assert!(bounds.contains_rect(panel));
            assert!(!panel.intersects(released.rect));
        }
    }

    #[test]
    fn tucks_eighty_percent_across_each_edge() {
        let screen = rect(0., 0., 800., 600.);
        for pos in [
            pos2(8., 230.),
            pos2(692., 230.),
            pos2(270., 8.),
            pos2(270., 548.),
        ] {
            let bar = Rect::from_min_size(pos, vec2(SIDE + 2. * WING, SIDE));
            let tucked = bar.translate(tuck_offset(screen, bar));
            assert!((screen.intersect(tucked).area() / bar.area() - 0.2).abs() < 0.001);
        }
    }

    #[test]
    fn idle_launcher_only_wakes_near_exposed_edge_or_with_menu_open() {
        let ctx = Context::default();
        let bounds = rect(0., 0., 780., 480.);
        let mut launcher = Launcher::default();
        let mut frame = |time, events, remote, open| {
            let mut result = None;
            let _ = ctx.run(
                RawInput {
                    time: Some(time),
                    screen_rect: Some(bounds),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        result = Some(launcher.interact(ui, bounds, remote, open, true, true));
                    });
                },
            );
            result.unwrap()
        };
        let start = frame(0., vec![], false, false);
        let idle = IDLE + 0.25;
        for i in 0..20 {
            frame(idle + i as f64 * 0.02, vec![], false, false);
        }
        let hidden = frame(
            idle + 0.5,
            vec![Event::PointerMoved(start.rect.center())],
            false,
            false,
        );
        assert!(!hidden.captures);
        assert!((hidden.bounds.bottom() - SIDE * 0.2).abs() < 0.01);
        let lip = pos2(start.rect.center().x, 4.);
        let remote = frame(idle + 0.6, vec![Event::PointerMoved(lip)], true, false);
        assert_eq!(remote.bounds, hidden.bounds);
        assert!(!remote.captures);
        let waking = frame(idle + 0.62, vec![], false, false);
        assert!(waking.captures && waking.rect.bottom() > hidden.rect.bottom());
        for i in 0..20 {
            frame(idle + 0.64 + i as f64 * 0.02, vec![], false, false);
        }
        assert_eq!(frame(idle + 2., vec![], false, false).bounds, start.bounds);
        assert_eq!(
            frame(idle + 5., vec![Event::PointerGone], false, true).bounds,
            start.bounds
        );
    }

    #[test]
    fn arrows_switch_only_to_available_neighbours_and_show_their_names() {
        let ctx = Context::default();
        ctx.style_mut(|style| {
            style.interaction.tooltip_delay = 0.;
            style.interaction.show_tooltips_only_when_still = false;
        });
        let art = Art::new(&ctx);
        let bounds = rect(0., 0., 780., 480.);
        let mut launcher = Launcher::default();
        let mut frame = |events, prev, next, english| {
            let mut result = None;
            let output = ctx.run(
                RawInput {
                    predicted_dt: 0.2,
                    screen_rect: Some(bounds),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default().show(ctx, |ui| {
                        let state = launcher.interact(ui, bounds, false, false, prev, next);
                        state.paint(ui, Theme::new(&art, false, english), false);
                        result = Some(state);
                    });
                },
            );
            (result.unwrap(), output)
        };
        assert_eq!(frame(vec![], false, false, false).0.arrows().count(), 0);
        let first = frame(vec![], false, true, false).0;
        assert_eq!(first.arrows().count(), 1);
        assert_eq!(first.arrows().next().unwrap().0, 1);
        let last = frame(vec![], true, false, false).0;
        assert_eq!(last.arrows().count(), 1);
        assert_eq!(last.arrows().next().unwrap().0, -1);
        assert_eq!(first.rect, last.rect);
        let middle = frame(vec![], true, true, false).0;
        assert_eq!(middle.arrows().count(), 2);
        assert_eq!(first.rect, middle.rect);
        for (step, target) in middle.arrows() {
            let p = target.center();
            frame(vec![Event::PointerMoved(p)], true, true, false);
            for english in [false, true] {
                let (state, output) = frame(vec![], true, true, english);
                let title = match (step, english) {
                    (-1, false) => "切换到上一个显示器",
                    (-1, true) => "Switch to previous display",
                    (_, false) => "切换到下一个显示器",
                    (_, true) => "Switch to next display",
                };
                assert!(state.captures && state.tooltip);
                assert!(output.shapes.iter().any(|s| matches!(
                    &s.shape, Shape::Text(text) if text.galley.text() == title)));
            }
            assert!(frame(vec![press(p, true)], true, true, false).0.captures);
            let release = frame(vec![press(p, false)], true, true, false).0;
            assert!(release.captures && !release.clicked && !release.dragging);
            assert_eq!(release.step, step);
        }
    }

    #[test]
    fn launcher_opens_full_controls_and_returns_from_subpages() {
        let ctx = Context::default();
        fonts(&ctx);
        let art = Art::new(&ctx);
        let mut store = Store::new(true);
        let mut work = Workbench::default();
        preview::setup(&mut store, &mut work, "fullscreen");
        let mut frame = |events| {
            let input = RawInput {
                screen_rect: Some(rect(0., 0., 780., 480.)),
                max_texture_side: Some(8192),
                focused: true,
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                work.video
                    .show(ctx, Theme::new(&art, false, false), &mut store);
            });
            work.video.windows[0].tabs[0].menu
        };
        let mut click = |pos| {
            frame(vec![]);
            frame(vec![Event::PointerMoved(pos)]);
            frame(vec![press(pos, true)]);
            frame(vec![press(pos, false)]);
            frame(vec![])
        };
        let launcher = pos2(742. - WING, 38.);
        let anchor = Rect::from_center_size(launcher, Vec2::splat(SIDE));
        let bounds = rect(0., 0., 780., 480.);
        let menu = popup(bounds, controls::MAIN, anchor);
        assert!(click(launcher) == Some(Menu::Control));
        for (index, page) in [
            (0., Menu::Screen),
            (1., Menu::Quality),
            (2., Menu::Sound),
            (3., Menu::Pointer),
        ] {
            let at = menu
                + vec2(
                    88.,
                    24. + index * controls::ROW + if index >= 2. { 9. } else { 0. },
                );
            assert_eq!(click(at), Some(page));
            assert_eq!(click(at), Some(Menu::Control));
        }
        assert!(click(launcher).is_none());
        assert!(click(launcher) == Some(Menu::Control));
        assert!(click(pos2(100., 100.)).is_none());
    }
}
