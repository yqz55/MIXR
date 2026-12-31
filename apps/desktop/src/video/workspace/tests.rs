use super::*;

struct Preview {
    ctx: Context,
    art: Art,
    state: Store,
    workspace: Workspace,
    size: Vec2,
}

impl Preview {
    fn new(page: &str) -> Self {
        let ctx = Context::default();
        fonts(&ctx);
        let art = Art::new(&ctx);
        let mut state = Store::new(true);
        let mut work = Workbench::default();
        preview::setup(&mut state, &mut work, page);
        let mut ui = Self {
            ctx,
            art,
            state,
            workspace: work.video,
            size: vec2(1120., 672.),
        };
        ui.frame(vec![]);
        ui
    }

    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        for tab in self.workspace.windows.iter_mut().flat_map(|w| &mut w.tabs) {
            tab.texture.get_or_insert_with(|| {
                self.ctx.load_texture(
                    "sample",
                    ColorImage::filled([1, 1], WHITE),
                    TextureOptions::LINEAR,
                )
            });
        }
        let input = RawInput {
            focused: true,
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            ..Default::default()
        };
        self.ctx.run(input, |ctx| {
            self.workspace
                .show(ctx, Theme::new(&self.art, false, false), &mut self.state);
        })
    }
    fn press(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }
    fn middle(&self, id: Id) -> Pos2 {
        self.ctx
            .read_response(id)
            .expect("visible control")
            .rect
            .center()
    }
    fn click(&mut self, id: Id) {
        // read_response can still refer to the previous layout for one pass.
        self.frame(vec![]);
        self.frame(vec![]);
        let pos = self.middle(id);
        self.frame(vec![Event::PointerMoved(pos)]);
        self.frame(vec![Self::press(pos, true)]);
        self.frame(vec![Self::press(pos, false)]);
        self.frame(vec![]);
        self.frame(vec![]);
    }
    fn drag(&mut self, index: usize, to: Pos2) {
        self.frame(vec![]);
        self.frame(vec![]);
        let pos = self.middle(Id::new(("display-tab", self.window().tabs[index].id)));
        self.frame(vec![Event::PointerMoved(pos)]);
        self.frame(vec![Self::press(pos, true)]);
        self.frame(vec![Event::PointerMoved(to)]);
        assert!(self.workspace.drag.is_some());
        self.frame(vec![Self::press(to, false)]);
        assert!(self.workspace.drag.is_none());
    }
    fn window(&self) -> &Window {
        &self.workspace.windows[0]
    }
    fn numbers(&self) -> Vec<usize> {
        self.window().tabs.iter().map(|t| t.number).collect()
    }
}

#[test]
fn plus_inherits_settings_and_an_extra_display_never_overwrites_defaults() {
    let mut p = Preview::new("fullscreen-single");
    let first = &mut p.workspace.windows[0];
    first.preview_fullscreen = false;
    let source = &mut first.tabs[0];
    source.device.bitrate = 42_000;
    source.device.hdr = true;
    source.device.fps = 90;
    source.preview_screens(false);
    source.select_scale(175);
    let defaults = p.state.snapshot.profile.devices[1].clone();
    let plus = Id::new("add-display");
    p.click(plus);
    assert_eq!(p.numbers(), [1, 2]);
    assert_eq!(p.window().active, 1);
    let tabs = &mut p.workspace.windows[0].tabs;
    assert_eq!(tabs[1].device, tabs[0].device);
    assert_eq!(tabs[1].size, tabs[0].size);
    assert_eq!(tabs[1].screen_scale().unwrap().current, 175);
    assert!(tabs[1].selected && !tabs[0].selected);
    tabs[1].select_scale(125);
    tabs[1].feature(&mut p.state, rights::AUDIO, false);
    assert!(tabs[0].device.audio_enabled && !tabs[1].device.audio_enabled);
    assert_eq!(tabs[0].screen_scale().unwrap().current, 175);
    assert_eq!(p.state.snapshot.profile.devices[1], defaults);
    p.click(plus);
    assert_eq!(p.numbers(), [1, 2, 3]);
    assert_eq!(p.window().tabs[2].screen_scale().unwrap().current, 125);
    assert!(p.window().tabs[2].using_super_screen());
    let second = p.window().tabs[1].id;
    p.click(Id::new(("close-display", second)));
    assert_eq!(p.numbers(), [1, 3]);
    assert_eq!(p.window().active, 1);
    p.workspace.windows[0].tabs[1].rights &= !rights::DISPLAY;
    p.click(plus);
    assert_eq!(p.numbers(), [1, 3]);
}

#[test]
fn drag_reorders_detaches_and_reinserts_the_same_live_tab() {
    let mut p = Preview::new("displays");
    let id = p.window().tabs[1].id;
    let ticket = p.window().tabs[1].ticket.clone().unwrap();
    p.drag(1, pos2(60., 20.));
    assert_eq!(p.numbers(), [2, 1, 3]);
    assert_eq!(p.window().active, 0);
    p.drag(0, pos2(340., 240.));
    assert_eq!(p.numbers(), [1, 3]);
    assert_eq!(p.workspace.windows.len(), 2);
    let detached = &p.workspace.windows[1];
    assert_eq!(detached.tabs[0].id, id);
    assert_eq!(detached.position, Some(pos2(340., 240.)));
    assert_eq!(detached.initial_size, Some(p.size));
    p.workspace.add(&p.state, 1);
    assert_eq!(p.workspace.windows[1].tabs[1].number, 4);
    p.workspace.close_active();
    assert_eq!(p.workspace.windows.len(), 2);
    p.workspace.transfer(id, Some((0, 1)), Pos2::ZERO);
    p.workspace.cleanup();
    assert_eq!(p.workspace.windows.len(), 1);
    assert_eq!(p.numbers(), [1, 2, 3]);
    let tab = &p.window().tabs[p.window().active];
    assert!(tab.live);
    assert_eq!(tab.id, id);
    assert_eq!(tab.ticket.as_ref(), Some(&ticket));
    p.workspace.close_active();
    assert_eq!(p.numbers(), [1, 3]);
    assert_eq!(p.window().active, 1);
}

#[test]
fn arrows_follow_the_visible_tab_order_and_skip_other_hosts() {
    let mut p = Preview::new("fullscreen-displays");
    let left = Id::new(("session-monitor", -1));
    let right = Id::new(("session-monitor", 1));
    assert_eq!(p.window().active, 1);
    p.click(left);
    assert_eq!(p.window().active, 0);
    assert!(p.ctx.read_response(left).is_none());
    p.click(right);
    p.click(right);
    assert_eq!(p.window().active, 2);
    assert!(p.ctx.read_response(right).is_none());
    let win = &mut p.workspace.windows[0];
    win.tabs.swap(0, 1);
    let other = Tab::new(&p.state, p.state.snapshot.profile.devices[0].clone());
    win.tabs.insert(2, other);
    win.active = 3;
    p.click(left);
    assert_eq!(p.window().active, 1);
    assert_eq!(p.window().tabs[1].number, 1);
    p.click(left);
    assert_eq!(p.window().tabs[0].number, 2);
    assert_eq!(p.window().active, 0);
}

#[test]
fn narrow_windows_keep_the_active_label_and_add_button_reachable() {
    let mut p = Preview::new("displays");
    p.size = vec2(430., 270.);
    p.click(Id::new("add-display"));
    assert_eq!(p.window().active, 3);
    let id = p.window().tabs[3].id;
    let pos = p.middle(Id::new(("display-tab", id)));
    assert!(pos.x > 44. && pos.x < p.middle(Id::new("add-display")).x);
    p.click(Id::new(("close-display", id)));
    assert_eq!(p.numbers(), [1, 2, 3]);
    assert_eq!(p.window().active, 2);
}

#[test]
fn fast_drag_uses_press_origin_and_escape_cancels_before_detach() {
    let mut p = Preview::new("displays");
    let tab = p.window().tabs[0].id;
    let start = p.middle(Id::new(("display-tab", tab)));
    let end = pos2(320., 175.);
    p.frame(vec![Event::PointerMoved(start)]);
    p.frame(vec![Preview::press(start, true), Event::PointerMoved(end)]);
    assert_eq!(p.workspace.drag.as_ref().map(|d| d.tab), Some(tab));
    p.frame(vec![Event::Key {
        key: Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    assert!(p.workspace.drag.is_none());
    assert!(p.window().strip.captures);
    p.frame(vec![Preview::press(end, false)]);
    assert!(!p.window().strip.captures);
    assert_eq!(p.numbers(), [1, 2, 3]);
    assert_eq!(p.workspace.windows.len(), 1);
}

#[test]
fn closing_the_first_display_keeps_others_live_and_reuses_free_numbers() {
    let mut p = Preview::new("displays");
    let first = p.window().tabs[0].id;
    let second = p.window().tabs[1].id;
    p.click(Id::new(("close-display", first)));
    assert_eq!(p.numbers(), [2, 3]);
    assert_eq!(p.window().tabs[p.window().active].id, second);
    assert!(
        p.window()
            .tabs
            .iter()
            .all(|tab| tab.live && tab.ticket.is_some())
    );
    p.click(Id::new("add-display"));
    assert_eq!(p.numbers(), [2, 3, 1]);
    assert_eq!(p.window().active, 2);
    assert_ne!(p.window().tabs[2].id, first);
}
