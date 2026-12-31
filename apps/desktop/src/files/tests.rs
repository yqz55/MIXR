use super::*;

struct Desktop {
    ctx: Context,
    art: Art,
    store: Store,
    win: Window,
}
impl Desktop {
    fn new() -> Self {
        let ctx = Context::default();
        fonts(&ctx);
        let art = Art::new(&ctx);
        let mut work = Workbench::default();
        let mut store = Store::new(true);
        preview::setup(&mut store, &mut work, "files");
        let win = work.files.pop().unwrap();
        Self {
            ctx,
            art,
            store,
            win,
        }
    }

    fn frame(&mut self, mut input: RawInput) -> FullOutput {
        input.max_texture_side = Some(8192);
        input.screen_rect = Some(rect(0., 0., 960., 610.));
        let t = Theme::new(&self.art, false, false);
        self.ctx.run(input, |ctx| {
            self.win.show(ctx, t, &mut self.store);
        })
    }
    fn events(&mut self, events: Vec<Event>) -> FullOutput {
        self.frame(RawInput {
            focused: true,
            events,
            ..Default::default()
        })
    }
    fn click(&mut self, pos: Pos2) {
        self.click_with(pos, PointerButton::Primary);
    }
    fn click_with(&mut self, pos: Pos2, button: PointerButton) {
        self.events(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.events(vec![Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.events(vec![]);
    }
    fn label(&mut self, text: &str) -> Option<Pos2> {
        self.events(vec![]).shapes.iter().find_map(|shape| {
            if let Shape::Text(t) = &shape.shape
                && t.galley.text() == text
            {
                Some(t.visual_bounding_rect().center())
            } else {
                None
            }
        })
    }
    fn key(&mut self, key: Key) {
        self.events(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
        self.events(vec![Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }
}

#[test]
fn compact_directory_and_places_menu_are_independent() {
    let mut app = Desktop::new();
    assert!(app.label("Data (D:)").is_none());
    assert!(app.label("演示拖入").is_none());
    let y = app.label("工具").unwrap().y;
    assert!((app.label("重要文件").unwrap().y - y - 33.).abs() < 1.);
    let arrow = pos2(925., 69.);
    app.click(arrow);
    let data = app.label("Data (D:)").unwrap();
    let win = app.label("Win (C:)").unwrap();
    assert!((data.y - win.y - 30.).abs() < 1.);
    for name in [
        "此电脑",
        "桌面",
        "文档",
        "下载",
        "音乐",
        "图片",
        "视频",
        "work (E:)",
    ] {
        assert!(app.label(name).is_some(), "{name}");
    }
    app.click(data);
    assert_eq!(app.win.model.path, r"D:\");
    assert!(app.label("Win (C:)").is_none());
    assert_eq!(app.win.listing.count(), 0);
    let folder = app.label("共享").unwrap();
    app.click(folder);
    assert_eq!(app.win.model.path, r"D:\");
    app.click(folder);
    assert_eq!(app.win.model.path, r"D:\共享");
    app.click(pos2(68., 69.));
    assert_eq!(app.win.model.path, r"D:\");
    app.click(pos2(28., 69.));
    assert_eq!(app.win.model.path, r"D:\共享");
    app.click(arrow);
    assert!(app.label("文档").is_some());
    app.key(Key::Escape);
    assert!(app.label("文档").is_none());
}

#[test]
fn address_entry_selection_and_inline_creation() {
    let mut app = Desktop::new();
    app.events(vec![]);
    app.click(pos2(410., 70.));
    app.events(vec![Event::Text(r"D:\共享".into())]);
    app.key(Key::Enter);
    assert_eq!(app.win.model.path, r"D:\共享");
    let first = app.label("设计稿").unwrap();
    app.click(pos2(26., first.y));
    assert_eq!(app.win.listing.count(), 1);
    assert!(app.label("下载到本机").is_some());
    app.click(pos2(26., 114.));
    assert_eq!(app.win.listing.count(), 3);
    app.click(pos2(160., 69.));
    app.events(vec![Event::Text("交接".into())]);
    app.key(Key::Enter);
    assert!(app.label("交接").is_some());
    assert_eq!(app.win.listing.count(), 0);
}

#[test]
fn right_click_renames_the_target_and_confirms_folder_deletion() {
    let mut app = Desktop::new();
    let folder = app.label("项目资料").unwrap();
    app.click(folder);
    let file = app.label("使用说明.pdf").unwrap();
    app.click_with(file, PointerButton::Secondary);
    let rename = app.label("重命名").unwrap();
    assert_eq!(app.win.listing.count(), 1);
    app.click(rename);
    app.events(vec![Event::Text("新版说明".into())]);
    app.key(Key::Enter);
    assert!(app.label("新版说明.pdf").is_some());
    assert!(app.label("使用说明.pdf").is_none());
    app.click_with(folder, PointerButton::Secondary);
    let delete = app.label("删除").unwrap();
    app.click(delete);
    assert!(app.label("永久删除").is_some());
    app.key(Key::Escape);
    assert!(app.win.action.is_none());
    assert!(app.label("项目资料").is_some());
    app.click_with(folder, PointerButton::Secondary);
    let delete = app.label("删除").unwrap();
    app.click(delete);
    let confirm = app.label("永久删除").unwrap();
    app.click(confirm);
    assert!(app.label("项目资料").is_none());
    assert!(app.label("新版说明.pdf").is_some());
}

#[test]
fn right_click_rejects_drives_invalid_names_and_overwrites() {
    let mut app = Desktop::new();
    let folder = app.label("重要文件").unwrap();
    for invalid in ["..", "工具"] {
        app.click_with(folder, PointerButton::Secondary);
        let rename = app.label("重命名").unwrap();
        app.click(rename);
        app.events(vec![Event::Text(invalid.into())]);
        app.key(Key::Enter);
        assert!(app.label("名称无效或已存在").is_some());
        app.key(Key::Escape);
        assert!(app.win.action.is_none());
        assert!(app.label("重要文件").is_some());
    }
    app.win.model.list(String::new());
    let drive = app.label("Win (C:)").unwrap();
    app.click_with(drive, PointerButton::Secondary);
    assert!(app.label("删除").is_none());
    assert!(app.label("重命名").is_none());
}

#[test]
fn native_drop_uses_confirmed_address_without_pointer_or_focus() -> anyhow::Result<()> {
    let mut app = Desktop::new();
    // Keep the runtime absent; only the controller's local input handling runs.
    app.store.preview = false;
    app.win = Window::open(&app.store, app.win.device.clone());
    app.win.model.connected = true;
    app.win.model.path = r"D:\共享".into();
    app.win.model.rows = vec![Entry {
        name: "子目录".into(),
        folder: true,
        ..Default::default()
    }];
    app.win.model.revision = 1;
    app.events(vec![]);
    let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let local = dir.path().join("放到当前路径.txt");
    std::fs::write(&local, b"test")?;
    let mut drag = RawInput {
        focused: false,
        ..Default::default()
    };
    drag.hovered_files.push(HoveredFile {
        path: Some(local.clone()),
        ..Default::default()
    });
    let output = app.frame(drag);
    assert!(
        output.shapes.iter().any(
            |s| matches!(&s.shape,Shape::Text(text) if text.galley.text().ends_with(r"D:\共享"))
        )
    );
    let mut drop = RawInput {
        focused: false,
        ..Default::default()
    };
    drop.dropped_files.push(DroppedFile {
        path: Some(local),
        ..Default::default()
    });
    app.frame(drop);
    assert_eq!(app.win.model.path, r"D:\共享");
    assert_eq!(app.win.model.filename, "放到当前路径.txt");
    assert!(app.win.model.upload);
    assert_eq!(app.win.model.progress, Some((0, 4)));
    Ok(())
}

#[test]
fn column_drags_do_not_sort_and_survive_navigation() {
    let mut app = Desktop::new();
    let header = app.label("名称").unwrap();
    let first = app.win.model.rows[0].name.clone();
    let button = |pos, pressed| Event::PointerButton {
        pos,
        pressed,
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
    };
    for (i, x) in [360., 590., 750.].into_iter().enumerate() {
        let start = pos2(app.win.listing.columns()[i] * 960., header.y);
        let end = pos2(x, header.y);
        let hover = app.events(vec![Event::PointerMoved(start)]);
        assert_eq!(
            hover.platform_output.cursor_icon,
            CursorIcon::ResizeHorizontal
        );
        app.events(vec![button(start, true)]);
        app.events(vec![Event::PointerMoved(end)]);
        app.events(vec![button(end, false)]);
        assert!((app.win.listing.columns()[i] * 960. - x).abs() < 1.);
        assert_eq!(app.win.model.rows[0].name, first);
    }
    let columns = app.win.listing.columns();
    app.click(header);
    assert_ne!(app.win.model.rows[0].name, first);
    app.win.model.list(r"D:\".into());
    app.events(vec![]);
    assert_eq!(app.win.listing.columns(), columns);
    let mut restored = Listing::default();
    restored.set_columns(columns);
    assert_eq!(restored.columns(), columns);
    restored.set_columns([0.5, 0.3, f32::NAN]);
    assert_eq!(restored.columns(), [0.48, 0.70, 0.87]);
}

#[test]
fn favorites_follow_the_confirmed_folder_and_can_be_removed_from_the_menu() {
    let mut app = Desktop::new();
    let star = pos2(890., 69.);
    let arrow = pos2(925., 69.);
    app.events(vec![]);
    app.win.model.list(r"D:\共享".into());
    app.click(star);
    assert_eq!(app.win.nav.favorites(), &[r"D:\共享"]);
    app.win.model.list(String::new());
    app.click(star);
    assert_eq!(app.win.nav.favorites(), &[r"D:\共享"]);
    app.click(arrow);
    let saved = app.label(r"D:\共享").unwrap();
    app.click(saved);
    assert_eq!(app.win.model.path, r"D:\共享");
    app.click(star);
    assert!(app.win.nav.favorites().is_empty());

    app.win.nav.set_favorites(vec![
        r"E:\Missing".into(),
        r"e:\missing".into(),
        String::new(),
    ]);
    assert_eq!(app.win.nav.favorites(), &[r"E:\Missing"]);
    app.click(arrow);
    let missing = app.label(r"E:\Missing").unwrap();
    app.click(pos2(920., missing.y));
    assert!(app.win.nav.favorites().is_empty());
    assert_eq!(app.win.model.path, r"D:\共享");
}

#[test]
fn long_favorites_scroll_without_losing_quick_locations() {
    let mut app = Desktop::new();
    let arrow = pos2(925., 69.);
    let deep = format!(r"D:\{}资料", r"工作项目\".repeat(12));
    let mut favorites = vec![deep.clone()];
    favorites.extend((0..30).map(|n| format!(r"D:\共享\{n}")));
    app.win.nav.set_favorites(favorites);
    app.events(vec![]);
    app.click(arrow);
    let first = app.label(r"D:\…\资料").unwrap();
    app.events(vec![
        Event::PointerMoved(first),
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0., -1200.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..20 {
        app.events(vec![]);
    }
    let videos = app.label("视频").unwrap();
    app.click(videos);
    assert_eq!(app.win.model.path, r"C:\Users\Studio\Videos");
    app.click(arrow);
    let favorite = app.label(r"D:\…\资料").unwrap();
    app.click(favorite);
    assert_eq!(app.win.model.path, deep);
}
