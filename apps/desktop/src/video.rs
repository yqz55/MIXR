use crate::*;
use mixr_display::{QuickOffer, ScreenPlan};
mod aspect;
mod cursor;
mod display;
mod extension;
mod native_input;
mod strip;
mod surface;
mod workspace;
use std::{collections::VecDeque, rc::Rc};
mod controls;
mod floating;
mod metrics;
mod underlay;
pub(crate) const SESSION_TITLE: &str = "MIXR · 远程会话";
pub(crate) const TITLE_HEIGHT: f32 = 42.;
const TITLE_MID: f32 = 21.;

pub(crate) const SESSION_MIN: [f32; 2] = [430., 270.];

pub use workspace::Workspace;

#[derive(Default)]
struct Window {
    id: u64,
    hwnd: usize,
    strip: strip::Strip,
    position: Option<Pos2>,
    initial_size: Option<Vec2>,
    aspect: aspect::Binding,
    tabs: Vec<Tab>,
    active: usize,
    preview_fullscreen: bool,
    square_corners: bool,
    floating: floating::Launcher,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Menu {
    Control,
    Screen,
    Sizes,
    Quality,
    Features,
    Pointer,
    Sound,
    Volume,
}
enum ControlAction {
    None,
    Files,
    ExitFullscreen,
    Disconnect,
}
struct Tab {
    id: u64,
    number: usize,
    extension: bool,
    creating: Option<extension::Request>,
    multiple: bool,
    device: Device,
    session: Option<Rc<Session>>,
    runtime: Option<Runtime>,
    live: bool,
    selected: bool,
    foreground: Option<bool>,
    focused: bool,
    rights: i32,
    message: String,
    started: Instant,
    texture: Option<TextureHandle>,
    size: Vec2,
    bitrate: Option<f64>,
    datagram: Option<bool>,
    frame_ms: Option<u32>,
    video_loss: Option<f64>,
    latency: VecDeque<u32>,
    relative: bool,
    menu: Option<Menu>,
    hover: Option<(Menu, Instant)>,
    sound: controls::Sound,
    underlay: underlay::Underlay,
    offer: Option<QuickOffer>,
    screen: display::Controller,
    plan: Option<ScreenPlan>,
    ticket: Option<String>,
    pending: Option<(ScreenPlan, String)>,
    renewal: Instant,
    binding: Option<cursor::CursorBinding>,
    pointer: cursor::Pointer,
    native: native_input::NativeInput,
    surface: surface::Surface,
    latest: Option<mixr_media::Picture>,
    fps: u32,
    display: Option<i32>,
    draft: Device,
}
impl Tab {
    fn new(s: &Store, d: Device) -> Self {
        let mut tab = Self::idle(s, d);
        tab.session = s
            .runtime
            .as_ref()
            .map(|r| Rc::new(r.connect(tab.device.clone(), Kind::Playback)));
        tab
    }
    fn idle(s: &Store, d: Device) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            number: 1,
            extension: false,
            creating: None,
            multiple: false,
            device: d.clone(),
            session: None,
            runtime: s.runtime.clone(),
            live: s.preview,
            selected: false,
            foreground: None,
            focused: false,
            rights: if s.preview { rights::ALL } else { 0 },
            message: String::new(),
            started: Instant::now(),
            texture: None,
            size: Vec2::ZERO,
            bitrate: None,
            datagram: None,
            frame_ms: None,
            video_loss: None,
            latency: VecDeque::new(),
            relative: false,
            menu: None,
            hover: None,
            sound: controls::Sound::new(s.preview),
            underlay: Default::default(),
            offer: None,
            screen: Default::default(),
            plan: None,
            ticket: None,
            pending: None,
            renewal: Instant::now(),
            binding: None,
            pointer: Default::default(),
            native: Default::default(),
            surface: Default::default(),
            latest: None,
            fps: 0,
            display: None,
            draft: d,
        }
    }
    fn send(&self, c: Command) {
        if let Some(s) = &self.session {
            s.send(c);
        }
    }
    fn control(&self, name: &str, arg: String) {
        self.send(Command::Control(name.into(), arg));
    }
    fn apply_quality(&mut self, d: &Device) {
        self.send(Command::Quality(Box::new(d.clone())));
    }
    // Only display 1 owns the device defaults. Changes on extra displays
    // stay with the tab, including when it moves to another window.
    fn save_setting(&self, s: &mut Store, edit: impl FnOnce(&mut Device)) -> bool {
        self.number != 1 || s.change(&self.device, edit)
    }
    fn feature(&mut self, s: &mut Store, flag: i32, enabled: bool) {
        let edit = |d: &mut Device| match flag {
            rights::KEYBOARD => d.keyboard_enabled = enabled,
            rights::CLIPBOARD => d.clipboard_enabled = enabled,
            rights::AUDIO => d.audio_enabled = enabled,
            rights::GAMEPAD => d.gamepad_enabled = enabled,
            _ => unreachable!(),
        };
        if self.rights & flag == 0 || !self.save_setting(s, edit) {
            return;
        }
        edit(&mut self.device);
        if flag == rights::AUDIO && !enabled {
            self.sound.listen_only(false);
        }
        if !self.device.keyboard_enabled {
            self.focus(false);
        }
        self.send(Command::Enabled(self.device.enabled()));
    }
    fn foreground(&mut self, on: bool) {
        if !on {
            self.binding = None;
            self.focus(false);
        }
        if self.foreground != Some(on) {
            self.foreground = Some(on);
            self.send(Command::Foreground(on));
        }
    }
    fn select(&mut self, selected: bool) {
        if self.selected == selected {
            return;
        }
        if !selected {
            self.foreground(false);
            self.menu = None;
            self.hover = None;
            self.sound.microphone(false);
            self.sound.listen_only(false);
        }
        self.selected = selected;
        self.send(Command::Selected(selected));
    }
    fn focus(&mut self, on: bool) {
        let on = on
            && self.foreground == Some(true)
            && self.device.keyboard_enabled
            && self.rights & rights::KEYBOARD != 0;
        if self.focused != on {
            self.focused = on;
            self.send(Command::Focus(on));
            if !on {
                self.native.reset();
                self.relative = false;
            }
        }
    }
    fn release_screen(&mut self) {
        let active = self.ticket.take();
        let pending = self.pending.take();
        if let Some(rt) = self.runtime.clone()
            && (active.is_some() || pending.is_some())
        {
            let d = self.device.clone();
            std::thread::spawn(move || {
                let pending = pending
                    .map(|(_, token)| token)
                    .filter(|t| Some(t) != active.as_ref());
                for token in [pending, active]
                    .into_iter()
                    .flatten()
                    .filter(|s| !s.is_empty())
                {
                    let _ = rt.request(&d, "super-end", Some(token));
                }
            });
        }
        self.plan = None;
        self.offer = None;
        self.screen = Default::default();
        if matches!(self.menu, Some(Menu::Screen | Menu::Sizes)) {
            self.menu = None;
        }
    }
    fn release(&mut self) {
        self.creating = None;
        self.sound.reset();
        self.underlay = Default::default();
        self.foreground(false);
        // A connected extension belongs to the host's playback visitor.
        // Let it handle the final input release / lock-on-leave before
        // unplugging. An unused grant still needs an explicit super-end.
        if self.extension && self.live {
            self.pending = None;
            self.ticket = None;
        }
        self.release_screen();
        self.live = false;
        self.surface = Default::default();
        self.latest = None;
        self.session = None;
        self.texture = None;
        self.menu = None;
    }
    fn poll(&mut self, s: &mut Store) {
        self.poll_extension();
        for _ in 0..64 {
            let Some(e) = self.session.as_ref().and_then(|s| s.poll()) else {
                break;
            };
            match e {
                SessionEvent::Ready => {
                    self.live = true;
                    self.message.clear();
                    self.started = Instant::now();
                    if self.extension {
                        self.read_screens();
                    }
                }
                SessionEvent::Picture(p) => {
                    self.size = vec2(p.width as f32, p.height as f32);
                    self.latest = Some(p);
                    break;
                }
                SessionEvent::Configured(d) => {
                    dialogs::copy_quality(&mut self.device, &d);
                    if !self.save_setting(s, |v| dialogs::copy_quality(v, &d)) {
                        self.message = s.notice.clone();
                    }
                }
                SessionEvent::Display(i) => self.display_changed(i),
                SessionEvent::FrameRate { fps, frame_ms } => {
                    self.fps = fps;
                    self.frame_ms = frame_ms;
                }
                SessionEvent::Bitrate {
                    mbps,
                    datagram,
                    loss,
                } => {
                    self.bitrate = Some(mbps);
                    self.datagram = Some(datagram);
                    self.video_loss = loss;
                }
                SessionEvent::OutputVolume { level, muted } => self.sound.report(level, muted),
                SessionEvent::Microphone(on) => self.sound.microphone(on),
                SessionEvent::ListenOnly(on) => self.sound.listen_only(on),
                SessionEvent::Latency(ms) => {
                    self.latency.push_back(ms);
                    if self.latency.len() > 6 {
                        self.latency.pop_front();
                    }
                }
                SessionEvent::Cursor(c) => {
                    self.native.signal(c.mixr_game_lock);
                    if !self.device.remote_pointer || c.mixr_image.is_some() {
                        self.pointer.update(&c);
                    }
                }
                SessionEvent::Rights(rights) => {
                    self.rights = rights;
                    if rights & rights::AUDIO == 0 {
                        self.sound.reset();
                    }
                    if rights & rights::KEYBOARD == 0 {
                        self.focus(false);
                    }
                    if rights & rights::DISPLAY == 0 {
                        self.release_screen();
                    }
                }
                SessionEvent::Reply(action, data) => {
                    if let Err(e) = self.reply(&action, &data) {
                        self.message = e.to_string();
                    }
                }
                SessionEvent::Error(e) => self.message = e,
                SessionEvent::Closed => {
                    self.release();
                    break;
                }
                _ => {}
            }
        }
        if !self.live && self.session.is_some() && self.started.elapsed() >= Duration::from_secs(20)
        {
            self.release();
            self.message = "等待串流首帧超时，请检查主机显示器和画质设置。".into();
        }
        if self.live
            && !self.screen_busy()
            && self.ticket.is_some()
            && self.renewal.elapsed() > Duration::from_secs(8)
        {
            self.renewal = Instant::now();
            self.control("super-pulse", self.ticket.clone().unwrap());
        }
    }
    fn input(&mut self, ctx: &Context, image: Rect, area: Rect, interacting: bool) {
        if self.focused
            && let Some(session) = &self.session
        {
            self.relative = self
                .native
                .process(ctx, image, area, session)
                .unwrap_or_else(|_| {
                    self.message =
                        "无法锁定游戏鼠标，已恢复普通指针。请聚焦画面后按 F8 重试。".into();
                    false
                });
        }
        // Cursor ownership is independent of permission to send keyboard/mouse events.
        if interacting && self.session.is_some() {
            let cursor = if self.relative || self.device.remote_pointer {
                0
            } else {
                let scale = cursor::picture_scale(image, self.size, ctx.pixels_per_point());
                self.pointer.scaled_handle(scale, &mut self.binding)
            };
            cursor::CursorBinding::update(&mut self.binding, cursor);
            if self.binding.is_none() && cursor == 0 {
                ctx.set_cursor_icon(CursorIcon::None);
            }
        } else {
            self.binding = None;
        }
    }
    fn upload_fallback(&mut self, ctx: &Context) {
        let Some(pic) = self.latest.take() else {
            return;
        };
        let size = [pic.width as usize, pic.height as usize];
        let img = ColorImage::from_rgba_unmultiplied(size, &pic.into_sdr());
        if let Some(texture) = &mut self.texture {
            texture.set(img, TextureOptions::LINEAR);
        } else {
            self.texture = Some(ctx.load_texture("video", img, TextureOptions::LINEAR));
        }
    }
}
impl Drop for Tab {
    fn drop(&mut self) {
        self.release();
    }
}
#[derive(Default)]
enum Action {
    #[default]
    None,
    Select(usize),
    Close(usize),
    CloseWindow,
    Add,
    Reconnect,
    Files,
}

impl Window {
    fn draw(
        &mut self,
        ctx: &Context,
        t: Theme,
        s: &mut Store,
        current: bool,
        drag: &mut Option<strip::Drag>,
    ) -> Action {
        if ctx.input(|i| i.viewport().close_requested()) {
            return Action::CloseWindow;
        }
        self.hwnd = surface::parent().map_or(0, |hwnd| hwnd as usize);
        let front = current
            && ctx.input(|i| i.focused && !i.viewport().minimized.unwrap_or(false))
            && (s.preview || native_input::video_window().is_some());
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            let selected = current && i == self.active && tab.live;
            tab.select(selected);
            if i != self.active {
                tab.surface.hide();
            }
            tab.foreground(front && selected && drag.is_none());
        }
        let mut action = Action::None;
        let fullscreen =
            self.preview_fullscreen || ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if self.square_corners != fullscreen
            && let Some(hwnd) = surface::parent()
        {
            startup::window_corners(hwnd, fullscreen);
            self.square_corners = fullscreen;
        }
        let bar = if fullscreen { 0. } else { TITLE_HEIGHT };
        let current = &self.tabs[self.active];
        self.aspect
            .sync(ctx, current.size, current.live && !fullscreen);
        CentralPanel::default()
            .frame(Frame::NONE.fill(rgb(0x11141b)))
            .show(ctx, |ui| {
                let (w, h) = (ui.max_rect().width(), ui.max_rect().height());
                let area = rect(0., bar, w, h - bar);
                let idx = self.active;
                let adjacent = |i: &usize| same(&self.tabs[*i].device, &self.tabs[idx].device);
                let previous = (0..idx).rev().find(adjacent);
                let next = (idx + 1..self.tabs.len()).find(adjacent);
                if !fullscreen {
                    self.strip
                        .paint(ui, t, self.id, &self.tabs, idx, drag, &mut action);
                } else {
                    self.strip = Default::default();
                }
                let tab = &mut self.tabs[idx];
                tab.follow_local_display(ctx);
                let launcher = fullscreen.then(|| {
                    self.floating.interact(
                        ui,
                        area,
                        tab.relative || tab.native.dragging(),
                        tab.menu.is_some(),
                        previous.is_some(),
                        next.is_some(),
                    )
                });
                let anchor = launcher.as_ref().map(|button| button.rect);
                let cover = launcher.as_ref().map(|button| button.bounds);
                if tab.live {
                    if s.preview && tab.texture.is_none() {
                        let img = image::load_from_memory(include_bytes!(
                            "../../../assets/figma/65239089ae967cc9.png"
                        ))
                        .unwrap()
                        .into_rgba8();
                        tab.texture = Some(ctx.load_texture(
                            "preview",
                            ColorImage::from_rgba_unmultiplied(
                                [img.width() as usize, img.height() as usize],
                                &img,
                            ),
                            TextureOptions::LINEAR,
                        ));
                    }
                    let image = aspect::picture(area, tab.size, ctx.pixels_per_point());
                    let toast = (!tab.message.is_empty()).then(|| {
                        Rect::from_center_size(
                            area.center_bottom() - vec2(0., 40.),
                            vec2(w.min(640.) - 40., 38.),
                        )
                    });
                    let overlay = tab.menu.is_some()
                        || self.strip.tooltip
                        || launcher
                            .as_ref()
                            .is_some_and(|button| button.clicked || button.tooltip)
                        || toast.is_some()
                        || ctx.input(|i| i.viewport().minimized.unwrap_or(false));
                    if overlay {
                        tab.surface.hide();
                    }
                    let active = ctx.input(|i| {
                        i.pointer
                            .hover_pos()
                            .is_some_and(|p| area.contains(p) && image.contains(p))
                    }) || tab.relative
                        || tab.native.engaged(ctx, image, area);
                    let on_border = !fullscreen
                        && !tab.relative
                        && !tab.native.dragging()
                        && ctx.input(|i| {
                            !i.viewport().maximized.unwrap_or(false)
                                && i.pointer
                                    .interact_pos()
                                    .is_some_and(|p| !ui.max_rect().shrink(5.).contains(p))
                        });
                    let interacting = (tab.native.lock_requested()
                        || (active
                            && !on_border
                            && !launcher.as_ref().is_some_and(|button| button.captures)
                            && (tab.relative
                                || tab.native.dragging()
                                || !toast.is_some_and(|r| {
                                    ctx.input(|i| {
                                        i.pointer.interact_pos().is_some_and(|p| r.contains(p))
                                    })
                                }))))
                        && tab.menu.is_none()
                        && front
                        && !self.strip.captures
                        && matches!(action, Action::None)
                        && drag.is_none();
                    tab.focus(interacting);
                    tab.input(ctx, image, area, interacting);
                    if !tab
                        .session
                        .as_ref()
                        .is_some_and(|session| session.presentation.active())
                    {
                        tab.upload_fallback(ctx);
                        if let Some(tex) = &tab.texture {
                            ui.painter()
                                .with_clip_rect(area)
                                .image(tex.id(), image, uv(), WHITE);
                        }
                    } else if let Some(pic) = tab.latest.as_ref() {
                        let hud = (!tab.device.hide_metrics)
                            .then(|| metrics::hud_rect(image.intersect(area)));
                        tab.underlay.paint(ui, image, pic, [hud, cover]);
                    } else if let Some(tex) = &tab.texture {
                        ui.painter()
                            .with_clip_rect(area)
                            .image(tex.id(), image, uv(), WHITE);
                    }
                    let hud = (!tab.device.hide_metrics)
                        .then(|| tab.hud(ui, t, s, image.intersect(area)));
                    if !overlay && let Some(session) = &tab.session {
                        tab.surface
                            .update(ctx, &session.presentation, image, area, [hud, cover]);
                    }
                    if let Some(toast) = toast {
                        fill(ui, toast, 8, Color32::from_black_alpha(180));
                        clipped(
                            ui,
                            toast.shrink2(vec2(16., 0.)),
                            &tab.message,
                            14.,
                            WHITE,
                            false,
                        );
                        if touch(ui, toast).clicked() {
                            tab.message.clear();
                        }
                    }
                } else {
                    fill(ui, area, 0, t.paper);
                    t.icon(ui, "Unplug", area.center() - vec2(0., 73.), 38., t.muted);
                    let status = if tab.creating.is_some() {
                        t.t("正在分配显示器…", "Preparing display…")
                    } else if tab.session.is_some() {
                        t.t("正在连接…", "Connecting…")
                    } else {
                        t.t("会话已断开", "Session disconnected")
                    };
                    center(ui, area.center() - vec2(0., 19.), status, 22., t.ink);
                    center(
                        ui,
                        area.center() + vec2(0., 14.),
                        &tab.message,
                        14.,
                        t.muted,
                    );
                    if !tab.connecting()
                        && t.button(
                            ui,
                            Rect::from_center_size(area.center() + vec2(0., 73.), vec2(139., 38.)),
                            "RefreshCw",
                            t.t("重新连接", "Reconnect"),
                            true,
                        )
                    {
                        action = Action::Reconnect;
                    }
                }
                if !tab.relative && drag.is_none() && ctx.input(|i| i.key_pressed(Key::Escape)) {
                    if tab.menu.is_some() {
                        tab.back();
                    } else if self.preview_fullscreen {
                        self.preview_fullscreen = false;
                    } else if fullscreen {
                        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                    }
                }
                if let Some(button) = &launcher {
                    if let Some(index) = match button.step {
                        -1 => previous,
                        1 => next,
                        _ => None,
                    } {
                        action = Action::Select(index);
                    }
                    if button.clicked {
                        tab.menu = tab.menu.is_none().then_some(Menu::Control);
                    }
                    button.paint(ui, t, tab.menu.is_some());
                    if tab.sound.sending() {
                        let mark = button.rect.right_top() + vec2(-9., 9.);
                        dot(ui, mark, 5., rgb(0xef4919));
                        dot(ui, mark, 2.5, WHITE);
                    }
                } else {
                    tab.toolbar(ui, t, w - 147., s);
                }
                if !fullscreen && drag.is_none() && !tab.relative && !tab.native.dragging() {
                    resize(ui);
                }
                if tab.menu.is_some() {
                    match tab.control_center(ctx, t, s, anchor) {
                        ControlAction::None => {}
                        ControlAction::Files => action = Action::Files,
                        ControlAction::ExitFullscreen => {
                            self.preview_fullscreen = false;
                            ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                        }
                        ControlAction::Disconnect => action = Action::Close(self.active),
                    }
                }
            });
        action
    }
}
