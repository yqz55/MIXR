use crate::*;
struct Demo {
    ctx: Context,
    art: Art,
    ui: Workbench,
    state: Store,
}
impl Demo {
    fn new() -> Self {
        let ctx = Context::default();
        fonts(&ctx);
        let art = Art::new(&ctx);
        let mut ui = Workbench::default();
        let mut state = Store::new(true);
        preview::setup(&mut state, &mut ui, "devices");
        Self {
            ctx,
            art,
            ui,
            state,
        }
    }
    fn run(&mut self, events: Vec<Event>) {
        let input = RawInput {
            max_texture_side: Some(8192),
            screen_rect: Some(rect(0., 0., 1120., 720.)),
            focused: true,
            events,
            ..Default::default()
        };
        let t = Theme::new(
            &self.art,
            self.state.snapshot.profile.dark_mode,
            self.state.snapshot.profile.english,
        );
        let result = self
            .ctx
            .run(input, |ctx| self.ui.show(ctx, t, &mut self.state));
        assert!(!result.shapes.is_empty());
    }
    fn click(&mut self, x: f32, y: f32) {
        let p = pos2(x, y);
        self.run(vec![Event::PointerMoved(p)]);
        for pressed in [true, false] {
            self.run(vec![Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.run(vec![]);
    }
}
#[test]
fn design_navigation_and_device_access() {
    let mut demo = Demo::new();
    assert!(demo.state.runtime.is_none());
    demo.run(vec![]);
    demo.click(60., 164.);
    assert_eq!(demo.ui.page, Page::Host);
    demo.click(60., 214.);
    assert_eq!(demo.ui.page, Page::Network);
    demo.click(60., 602.);
    assert_eq!(demo.ui.page, Page::Settings);
    demo.click(1041., 292.);
    assert!(demo.state.snapshot.profile.dark_mode);
    demo.click(60., 113.);
    assert_eq!(demo.ui.page, Page::Devices);
    demo.click(1054., 195.);
    assert_eq!(
        demo.ui.menu.as_ref().map(|(d, _)| d.name.as_str()),
        Some("书房 Windows")
    );
    demo.click(820., 322.);
    assert!(matches!(demo.ui.dialog, Some(dialogs::Dialog::Rename(..))));
    demo.ui.dialog = None;
    demo.ui.menu = None;
    demo.click(588., 410.);
    assert!(demo.ui.video.is_open());
    let offline = demo.state.snapshot.profile.devices[2].clone();
    demo.ui.open(&mut demo.state, offline, Kind::Files);
    assert!(demo.ui.files.is_empty());
}
#[test]
fn preview_panels_and_assets() {
    let mut demo = Demo::new();
    let ctx = &demo.ctx;
    for page in [
        "network", "settings", "empty", "visitors", "dark", "quality", "files", "conflict",
        "session", "screen", "offline",
    ] {
        let mut store = Store::new(true);
        let mut work = Workbench::default();
        preview::setup(&mut store, &mut work, page);
        let t = Theme::new(
            &demo.art,
            store.snapshot.profile.dark_mode,
            store.snapshot.profile.english,
        );
        for _ in 0..2 {
            let input = RawInput {
                max_texture_side: Some(8192),
                screen_rect: Some(rect(0., 0., 1120., 720.)),
                ..Default::default()
            };
            let result = ctx.run(input, |ctx| {
                if !work.files.is_empty() {
                    work.files[0].show(ctx, t, &mut store);
                } else if work.video.is_open() {
                    work.video.show(ctx, t, &mut store);
                } else {
                    work.show(ctx, t, &mut store);
                }
            });
            assert!(!result.shapes.is_empty(), "{page}");
        }
        assert!(store.runtime.is_none());
    }
    demo.state.notice = "Test".into();
    demo.run(vec![]);
}
