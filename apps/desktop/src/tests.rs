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
fn virtual_microphone_settings_show_usage_without_a_second_installer() {
    let mut demo = Demo::new();
    demo.ui.page = Page::Settings;
    for english in [false, true] {
        let input = RawInput {
            screen_rect: Some(rect(0., 0., 800., 540.)),
            ..Default::default()
        };
        let t = Theme::new(&demo.art, false, english);
        let result = demo
            .ctx
            .run(input, |ctx| demo.ui.show(ctx, t, &mut demo.state));
        let mut found = false;
        let mut attributed = false;
        for item in &result.shapes {
            if let Shape::Text(text) = &item.shape {
                let label = text.galley.text();
                assert!(!matches!(label, "安装 VB-CABLE" | "Install VB-CABLE"));
                assert!(!label.contains("CABLE Output"));
                if label == t.t("Mixr 虚拟设备", "Mixr Virtual Device") {
                    found = true;
                }
                if label.contains("VB-Audio") && label.contains("www.vb-cable.com") {
                    attributed = true;
                }
                if label.contains("VB-Audio") || label.contains(t.t("默认输入", "default input"))
                {
                    assert!(text.visual_bounding_rect().right() <= item.clip_rect.right());
                }
            }
        }
        assert!(found && attributed);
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
impl Demo {
    fn session_frame(&mut self, fullscreen: bool, events: Vec<Event>) -> FullOutput {
        let mut input = RawInput {
            max_texture_side: Some(8192),
            screen_rect: Some(rect(0., 0., 1120., 720.)),
            focused: true,
            events,
            ..Default::default()
        };
        input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .fullscreen = Some(fullscreen);
        self.ctx.run(input, |ctx| {
            let profile = &self.state.snapshot.profile;
            let t = Theme::new(&self.art, profile.dark_mode, profile.english);
            self.ui.video.show(ctx, t, &mut self.state);
        })
    }
    fn session_click(&mut self, fullscreen: bool, label: &str) {
        // Locate the labelled row after the pop-up's initial sizing pass.
        self.session_frame(fullscreen, vec![]);
        let output = self.session_frame(fullscreen, vec![]);
        let pos = if fullscreen && label == "控制中心" {
            self.ctx
                .read_response(Id::new("session-launcher"))
                .unwrap()
                .rect
                .center()
        } else {
            output
                .shapes
                .iter()
                .rev()
                .find_map(|s| match &s.shape {
                    Shape::Text(text) if text.galley.text() == label => {
                        Some(text.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing session control {label}"))
        };
        self.session_frame(fullscreen, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.session_frame(
                fullscreen,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
    }
    fn drag_bitrate(&mut self, fullscreen: bool, fraction: f32) {
        self.session_frame(fullscreen, vec![]);
        let output = self.session_frame(fullscreen, vec![]);
        assert!(!output.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Text(text)
                if matches!(text.galley.text(), "自动调节码率" | "Adaptive bitrate"))
        }));
        let track = self
            .ctx
            .read_response(Id::new(("bitrate-slider", ViewportId::ROOT)))
            .expect("bitrate slider")
            .rect
            .shrink2(vec2(8., 0.));
        let start = track.center();
        let end = pos2(lerp(track.x_range(), fraction), start.y);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for event in [
            Event::PointerMoved(start),
            button(start, true),
            Event::PointerMoved(end),
            button(end, false),
        ] {
            self.session_frame(fullscreen, vec![event]);
        }
    }
}
#[test]
fn disconnect_closes_only_the_selected_session_and_then_the_window() {
    let mut demo = Demo::new();
    demo.ui.video.preview(&demo.state, "session");
    let remaining = demo.state.snapshot.profile.devices[0].clone();
    demo.session_click(false, "断开连接");
    let first = demo
        .ui
        .video
        .active_name()
        .expect("other session must remain open");
    assert!(first.contains(&remaining.address));
    demo.session_click(true, "控制中心");
    demo.session_click(true, "断开连接");
    assert_eq!(demo.ui.video.active_name(), None);
    assert!(!demo.ui.video.is_open());
}
#[test]
fn fullscreen_bitrate_and_pointer_modes_are_saved_per_device() {
    let mut demo = Demo::new();
    demo.ui.video.preview(&demo.state, "fullscreen");
    let other = demo.state.snapshot.profile.devices[0].clone();
    for (label, kbps) in [
        ("省流", 5_000),
        ("流畅", 10_000),
        ("高清", 20_000),
        ("超清", 40_000),
        ("极清", 80_000),
    ] {
        let previous = demo.state.snapshot.profile.devices[1].bitrate;
        for button in ["控制中心", "串流画质", label] {
            demo.session_click(true, button);
        }
        assert_eq!(demo.state.snapshot.profile.devices[1].bitrate, previous);
        demo.session_click(true, "应用");
        assert_eq!(demo.state.snapshot.profile.devices[1].bitrate, kbps);
    }
    for button in ["控制中心", "串流画质"] {
        demo.session_click(true, button);
    }
    demo.drag_bitrate(true, 0.25);
    assert_eq!(demo.state.snapshot.profile.devices[1].bitrate, 80_000);
    for button in ["120", "5.1", "应用"] {
        demo.session_click(true, button);
    }
    let saved = &demo.state.snapshot.profile.devices[1];
    assert_eq!(dialogs::quality_summary(saved), "8.1 Mbps · 120 FPS");
    assert_eq!(saved.audio, "5.1");
    assert!(!saved.remote_pointer);
    for button in ["控制中心", "鼠标指针", "被控端模式"] {
        demo.session_click(true, button);
    }
    assert!(demo.state.snapshot.profile.devices[1].remote_pointer);
    assert_eq!(demo.state.snapshot.profile.devices[0], other);
    demo.session_click(true, "主控端模式");
    assert!(!demo.state.snapshot.profile.devices[1].remote_pointer);
    assert_eq!(demo.state.snapshot.profile.devices[1].bitrate, 8_100);
    assert_eq!(demo.state.snapshot.profile.devices[0], other);
}
#[test]
fn windowed_custom_bitrate_respects_stream_limits() {
    let mut demo = Demo::new();
    demo.state.snapshot.profile.english = true;
    demo.ui.video.preview(&demo.state, "session");
    for (fraction, expected) in [(1., 500_000), (0., 500)] {
        demo.session_click(false, "Stream quality");
        demo.drag_bitrate(false, fraction);
        demo.session_click(false, "Apply");
        assert_eq!(demo.state.snapshot.profile.devices[1].bitrate, expected);
        demo.session_click(false, "Controls");
    }
}
#[test]
fn sound_preview_shows_temporary_host_mute_and_locks_volume_while_active() {
    for english in [false, true] {
        let mut demo = Demo::new();
        demo.state.snapshot.profile.english = english;
        demo.ui.video.preview(&demo.state, "sound");
        let has = |output: &FullOutput, label: &str| {
            output.shapes.iter().any(|item| {
                matches!(&item.shape, Shape::Text(text)
                    if text.galley.text().contains(label)
                        && text.visual_bounding_rect().right() <= item.clip_rect.right()
                        && text.visual_bounding_rect().bottom() <= item.clip_rect.bottom())
            })
        };
        let (switch, device, muted) = if english {
            ("Play only on this PC", "Mixr Virtual Device", "Muted")
        } else {
            ("仅在主控端播放", "Mixr 虚拟设备", "已静音")
        };
        demo.session_frame(false, vec![]);
        let before = demo.session_frame(false, vec![]);
        assert!(has(&before, device) && has(&before, "68%"));
        demo.session_click(false, switch);
        assert!(has(&demo.session_frame(false, vec![]), muted));
        demo.session_click(false, switch);
        assert!(has(&demo.session_frame(false, vec![]), "68%"));
    }
}

#[test]
fn session_controls_keep_audio_available_without_window_chrome() {
    let mut demo = Demo::new();
    demo.ui.video.preview(&demo.state, "session");
    let press = |demo: &mut Demo, at: Pos2| {
        demo.session_frame(false, vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            demo.session_frame(
                false,
                vec![Event::PointerButton {
                    pos: at,
                    pressed,
                    button: PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
    };
    demo.session_frame(false, vec![]);
    let screen = demo.session_frame(false, vec![]);
    let labels = |output: &FullOutput| {
        output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let initial = labels(&screen);
    for not in [
        "切换会话",
        "自动调节码率",
        "铺满窗口",
        "指针预览",
        "窗口",
        "性能指标",
        "超级屏",
    ] {
        assert!(!initial.iter().any(|t| t == not), "{not}");
    }
    let device_index = 1;
    let was_hidden = demo.state.snapshot.profile.devices[device_index].hide_metrics;
    demo.session_click(false, "连接与性能");
    assert_ne!(
        demo.state.snapshot.profile.devices[device_index].hide_metrics,
        was_hidden
    );
    press(&mut demo, pos2(809., 21.));
    demo.session_frame(false, vec![]);
    assert!(
        labels(&demo.session_frame(false, vec![]))
            .iter()
            .any(|t| t == "被控端输出音量")
    );
    press(&mut demo, pos2(809., 21.));
    press(&mut demo, pos2(848., 21.));
    demo.session_click(true, "控制中心");
    demo.session_click(true, "声音");
    demo.session_click(true, "转发本机麦克风");
    let before = demo.state.snapshot.profile.devices[device_index].audio_enabled;
    demo.session_click(true, "在本机播放远端声音");
    assert_ne!(
        demo.state.snapshot.profile.devices[device_index].audio_enabled,
        before
    );
    demo.session_click(true, "鼠标指针");
    let options = labels(&demo.session_frame(true, vec![]));
    assert!(!options.iter().any(|v| v == "指针预览" || v == "150%"));
}

#[test]
fn changing_quality_preserves_independent_device_preferences() {
    let mut device = Device {
        keyboard_enabled: false,
        clipboard_enabled: false,
        gamepad_enabled: false,
        remote_pointer: true,
        ..Default::default()
    };
    let settings = Device {
        fps: 120,
        bitrate: 35000,
        audio: "5.1".into(),
        ..Default::default()
    };
    dialogs::copy_quality(&mut device, &settings);
    assert_eq!(device.enabled(), rights::DISPLAY | rights::AUDIO);
    assert!(device.remote_pointer);
    assert_eq!(device.fps, 120);
    assert_eq!(device.bitrate, 35000);
    assert_eq!(device.audio, "5.1");
}
#[test]
fn preview_panels_and_assets() {
    let mut demo = Demo::new();
    let ctx = &demo.ctx;
    for page in [
        "network", "settings", "empty", "visitors", "dark", "quality", "files", "conflict",
        "session", "screen", "sound", "offline",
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
            if page == "offline" {
                assert!(work.video.is_open());
                assert!(result.shapes.iter().any(|s| {
                    matches!(&s.shape, Shape::Text(text) if text.galley.text() == "重新连接")
                }));
            }
        }
        assert!(store.runtime.is_none());
    }
    demo.state.notice = "Test".into();
    demo.run(vec![]);
}
