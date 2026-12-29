use crate::*;
use mixr_display::{QuickChange, QuickGrant, QuickOffer, ScaleRequest, ScreenPlan, ScreenScale};
use mixr_media::Input;
use std::collections::VecDeque;
mod controls;
mod span;

#[derive(Default)]
pub struct Workspace {
    tabs: Vec<Tab>,
    active: usize,
    pub focus: bool,
    preview_fullscreen: bool,
    floating: Vec2,
    span: Option<span::Span>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Control,
    Screen,
    Scale,
    Sizes,
    Quality,
    Game,
    Remote,
    Pointer,
    Metrics,
}
struct Tab {
    device: Device,
    kind: Kind,
    session: Option<Session>,
    runtime: Option<Runtime>,
    live: bool,
    focused: bool,
    rights: i32,
    message: String,
    started: Instant,
    texture: Option<TextureHandle>,
    size: Vec2,
    frames: VecDeque<Instant>,
    bitrate: Option<f64>,
    latency: VecDeque<u32>,
    audio: bool,
    clipboard: bool,
    relative: bool,
    fill: bool,
    follow: bool,
    menu: Option<Menu>,
    offer: Option<QuickOffer>,
    plan: Option<ScreenPlan>,
    ticket: Option<String>,
    pending: Option<(ScreenPlan, String)>,
    renewal: Instant,
    cursor: Option<mixr_transfer::records::CursorPosition>,
    modifiers: [bool; 3],
    draft: Device,
}
impl Tab {
    fn new(s: &Store, d: Device, k: Kind) -> Self {
        let session = s.runtime.as_ref().map(|r| r.connect(d.clone(), k));
        Self {
            device: d.clone(),
            kind: k,
            session,
            runtime: s.runtime.clone(),
            live: s.preview,
            focused: false,
            rights: 0,
            message: String::new(),
            started: Instant::now(),
            texture: None,
            size: vec2(1920., 1080.),
            frames: VecDeque::new(),
            bitrate: None,
            latency: VecDeque::new(),
            audio: true,
            clipboard: k == Kind::Desktop,
            relative: false,
            fill: false,
            follow: true,
            menu: None,
            offer: None,
            plan: None,
            ticket: None,
            pending: None,
            renewal: Instant::now(),
            cursor: None,
            modifiers: [false; 3],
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
    fn focus(&mut self, on: bool) {
        if self.focused != on {
            self.focused = on;
            self.send(Command::Focus(on));
            if !on {
                self.modifiers = [false; 3];
                self.relative = false;
            }
        }
    }
    fn release(&mut self) {
        self.focus(false);
        let active = self.ticket.take();
        let pending = self.pending.take();
        if let Some(rt) = self.runtime.clone()
            && (active.is_some() || pending.is_some())
        {
            let d = self.device.clone();
            std::thread::spawn(move || {
                for token in [pending.map(|(_, token)| token), active]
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
        self.live = false;
        self.session = None;
        self.texture = None;
        self.menu = None;
    }
    fn reconnect(&mut self, s: &Store, k: Kind) {
        self.release();
        *self = Self::new(s, self.device.clone(), k);
    }
    fn read_screens(&self) {
        let prefix = if self.kind == Kind::Playback {
            "s"
        } else {
            "d"
        };
        self.control(
            "super-choices",
            format!("{prefix}{}", self.ticket.as_deref().unwrap_or_default()),
        );
    }
    fn reply(&mut self, action: &str, body: &str) -> anyhow::Result<()> {
        match action {
            "super-choices" => {
                let offer: QuickOffer = serde_json::from_str(body)?;
                offer.resolutions()?;
                self.offer = Some(offer);
            }
            "super-direct" => {
                let grant: QuickGrant = serde_json::from_str(body)?;
                anyhow::ensure!(
                    grant.token.len() == 44 && self.pending.is_some(),
                    "无效显示授权"
                );
                self.pending.as_mut().unwrap().1 = grant.token.clone();
                self.control(
                    if grant.in_place {
                        "super-live"
                    } else {
                        "super-commit"
                    },
                    grant.token,
                );
            }
            "super-live" | "super-commit" => {
                if let Some((plan, token)) = self.pending.take() {
                    self.plan = Some(plan);
                    self.ticket = Some(token.clone());
                    self.renewal = Instant::now();
                    self.control("super-pulse", token);
                    self.read_screens();
                }
            }
            "super-end" => {
                self.ticket = None;
                self.plan = None;
                self.offer = None;
                self.read_screens();
            }
            "super-dpi" => {
                let scale: ScreenScale = serde_json::from_str(body)?;
                scale.offset(scale.current)?;
                if let Some(o) = &mut self.offer {
                    o.windows_scale = Some(scale);
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn poll(&mut self, ctx: &Context) {
        for _ in 0..64 {
            let Some(e) = self.session.as_ref().and_then(|s| s.poll()) else {
                break;
            };
            match e {
                SessionEvent::Ready => {
                    self.live = true;
                    self.message.clear();
                    self.started = Instant::now();
                }
                SessionEvent::Picture(p) => {
                    let img = ColorImage::from_rgba_unmultiplied(
                        [p.width as usize, p.height as usize],
                        &p.rgba,
                    );
                    self.size = vec2(p.width as f32, p.height as f32);
                    if let Some(texture) = &mut self.texture {
                        texture.set(img, TextureOptions::LINEAR);
                    } else {
                        self.texture = Some(ctx.load_texture("video", img, TextureOptions::LINEAR));
                    }
                    self.frames.push_back(Instant::now());
                    break;
                }
                SessionEvent::Bitrate(mbps) => self.bitrate = Some(mbps),
                SessionEvent::Latency(ms) => {
                    self.latency.push_back(ms);
                    if self.latency.len() > 6 {
                        self.latency.pop_front();
                    }
                }
                SessionEvent::Cursor(c) => {
                    self.cursor = Some(c);
                }
                SessionEvent::Rights(rights) => {
                    self.rights = rights;
                    if rights & 1 == 0 {
                        self.focus(false);
                    }
                }
                SessionEvent::Reply(action, data) => {
                    if let Err(e) = self.reply(&action, &data) {
                        self.message = e.to_string();
                    }
                }
                SessionEvent::Error(e) => {
                    self.message = e;
                    if let Some((_, token)) = self.pending.take()
                        && !token.is_empty()
                    {
                        self.control("super-end", token);
                    }
                }
                SessionEvent::Closed => {
                    self.release();
                    break;
                }
                _ => {}
            }
        }
        while self
            .frames
            .front()
            .is_some_and(|ts| ts.elapsed() > Duration::from_secs(1))
        {
            self.frames.pop_front();
        }
        if self.live && self.ticket.is_some() && self.renewal.elapsed() > Duration::from_secs(8) {
            self.renewal = Instant::now();
            self.control("super-pulse", self.ticket.clone().unwrap());
        }
    }
    fn input(&mut self, ctx: &Context, image: Rect) {
        if !self.focused || self.rights & 1 == 0 {
            return;
        }
        if self.cursor.as_ref().is_some_and(|c| c.mixr_game_lock)
            && ctx.input(|i| i.pointer.primary_pressed())
        {
            self.relative = true;
        }
        if ctx.input(|i| i.key_pressed(Key::F8)) {
            self.relative = !self.relative;
        }
        ctx.send_viewport_cmd(ViewportCommand::CursorGrab(if self.relative {
            CursorGrab::Confined
        } else {
            CursorGrab::None
        }));
        if self.relative || self.device.remote_pointer {
            ctx.set_cursor_icon(CursorIcon::None);
        }
        let (mods, events) = ctx.input(|i| (i.modifiers, i.events.clone()));
        let next = [mods.ctrl, mods.shift, mods.alt];
        for (i, key) in [17, 16, 18].into_iter().enumerate() {
            if self.modifiers[i] != next[i] {
                self.send(Command::Input(Input::Key(key, false, next[i])));
            }
        }
        self.modifiers = next;
        for e in events {
            let input = match e {
                Event::PointerMoved(p) if !self.relative && image.contains(p) => {
                    let f = (p - image.min) / image.size();
                    Input::Absolute((f.x * 32767.) as i16, (f.y * 32767.) as i16)
                }
                Event::MouseMoved(delta) if self.relative => {
                    Input::Relative(delta.x as i16, delta.y as i16)
                }
                Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } if !pressed || image.contains(pos) => {
                    let code = match button {
                        PointerButton::Primary => 1,
                        PointerButton::Middle => 2,
                        PointerButton::Secondary => 3,
                        PointerButton::Extra1 => 4,
                        PointerButton::Extra2 => 5,
                    };
                    Input::Button(code, pressed)
                }
                Event::MouseWheel { delta, unit, .. } => {
                    let horizontal = delta.x.abs() > delta.y.abs();
                    let multiplier = if unit == MouseWheelUnit::Point {
                        3.
                    } else {
                        120.
                    };
                    Input::Wheel(
                        ((if horizontal { delta.x } else { delta.y }) * multiplier) as i16,
                        horizontal,
                    )
                }
                Event::Key {
                    key,
                    physical_key,
                    pressed,
                    ..
                } if key != Key::F8 => {
                    let Some(v) = virtual_key(physical_key.unwrap_or(key)) else {
                        continue;
                    };
                    Input::Key(v, matches!(v, 33..=46), pressed)
                }
                _ => continue,
            };
            self.send(Command::Input(input));
        }
    }
}
impl Drop for Tab {
    fn drop(&mut self) {
        self.release();
    }
}
fn virtual_key(k: Key) -> Option<u8> {
    use Key::*;
    Some(match k {
        Backspace => 8,
        Tab => 9,
        Enter => 13,
        Escape => 27,
        Space => 32,
        PageUp => 33,
        PageDown => 34,
        End => 35,
        Home => 36,
        ArrowLeft => 37,
        ArrowUp => 38,
        ArrowRight => 39,
        ArrowDown => 40,
        Insert => 45,
        Delete => 46,
        Semicolon => 186,
        Plus | Equals => 187,
        Comma => 188,
        Minus => 189,
        Period => 190,
        Slash => 191,
        Backtick => 192,
        OpenBracket => 219,
        Backslash => 220,
        CloseBracket => 221,
        Quote => 222,
        _ => {
            let name = format!("{k:?}");
            if name.len() == 1 && name.as_bytes()[0].is_ascii_uppercase() {
                name.as_bytes()[0]
            } else if let Some(n) = name.strip_prefix("Num") {
                48 + n.parse::<u8>().ok()?
            } else if let Some(n) = name.strip_prefix('F') {
                111 + n.parse::<u8>().ok()?
            } else {
                return None;
            }
        }
    })
}
impl Workspace {
    pub fn has(&self, d: Option<&Device>) -> bool {
        self.tabs
            .iter()
            .any(|tab| d.is_none_or(|v| same(&tab.device, v)))
    }
    pub fn active_name(&self) -> Option<String> {
        self.tabs
            .get(self.active)
            .map(|v| format!("{}   ·   {}", v.device.name, v.device.address))
    }
    pub fn is_open(&self) -> bool {
        !self.tabs.is_empty()
    }
    pub fn close_active(&mut self) {
        if self.active < self.tabs.len() {
            self.tabs.remove(self.active);
            if self.tabs.is_empty() {
                self.span = None;
            }
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
    }
    pub fn open(&mut self, s: &Store, d: Device, k: Kind) {
        self.focus = true;
        if let Some(i) = self.tabs.iter().position(|v| same(&v.device, &d)) {
            self.active = i;
            if !self.tabs[i].live || self.tabs[i].kind != k {
                self.tabs[i].reconnect(s, k);
            }
        } else {
            self.tabs.push(Tab::new(s, d, k));
            self.active = self.tabs.len() - 1;
        }
    }
    pub fn preview(&mut self, s: &Store, page: &str) {
        self.preview_fullscreen = page == "fullscreen";
        self.tabs = vec![
            Tab::new(s, s.snapshot.profile.devices[1].clone(), Kind::Desktop),
            Tab::new(s, s.snapshot.profile.devices[0].clone(), Kind::Desktop),
        ];
        let tab = &mut self.tabs[0];
        tab.size = vec2(2560., 1440.);
        tab.menu = match page {
            "screen" => Some(Menu::Scale),
            "session" => Some(Menu::Control),
            _ => None,
        };
        tab.live = page != "offline";
        tab.device.remote_fps = 60;
        tab.device.remote_detail = 3;
        if page == "screen" {
            let id = "0".repeat(64);
            tab.offer = Some(QuickOffer {
                output: mixr_display::ScreenOffer {
                    id: id.clone(),
                    label: "Studio PC".into(),
                    approved: true,
                    virtual_output: false,
                    temporary: false,
                },
                modes: ["2560x1440@60", "1920x1080@60", "3840x2160@60"]
                    .map(str::to_owned)
                    .to_vec(),
                before: "1920x1080@60".into(),
                windows_scale: ScreenScale::decode(-2, -1, 2).ok(),
                scale_issue: None,
                display_count: 2,
                alternatives: None,
                guidance: None,
                restore_before: false,
            });
            tab.plan = ScreenPlan::parse(&id, "2560x1440@60").ok();
            tab.ticket = Some("preview".into());
        }
    }
    pub fn show(&mut self, ctx: &Context, t: Theme, s: &mut Store) -> Option<Device> {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.span = None;
            self.tabs.clear();
            return None;
        }
        if self.tabs.is_empty() {
            return None;
        }
        if self.focus {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.focus = false;
        }
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.poll(ctx);
            if i != self.active {
                tab.focus(false);
            }
            if let Some(current) = s
                .snapshot
                .profile
                .devices
                .iter()
                .find(|v| same(v, &tab.device))
            {
                tab.device.name.clone_from(&current.name);
            }
        }
        if self.span.is_some() && !span::available() {
            self.span = None;
        }
        let mut files = None;
        let mut close = None;
        let fullscreen = self.preview_fullscreen
            || self.span.is_some()
            || ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let bar = if fullscreen { 0. } else { 52. };
        CentralPanel::default()
            .frame(Frame::NONE.fill(rgb(0x11141b)))
            .show(ctx, |ui| {
                let (w, h) = (ui.max_rect().width(), ui.max_rect().height());
                let area = rect(0., bar, w, h - bar);
                let float = rect(
                    ((w - 676.) / 2. + self.floating.x).clamp(4., (w - 680.).max(4.)),
                    (14. + self.floating.y).clamp(4., (h - 56.).max(4.)),
                    676.,
                    52.,
                );
                let over_bar = fullscreen
                    && ctx.input(|i| {
                        i.pointer
                            .hover_pos()
                            .is_some_and(|p| float.expand(14.).contains(p))
                    });
                let idx = self.active;
                let tab = &mut self.tabs[idx];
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
                    if let Some(tex) = &tab.texture {
                        let size = tex.size_vec2();
                        let f = area.size() / size;
                        let scale = if tab.fill || s.preview {
                            f.x.max(f.y)
                        } else {
                            f.x.min(f.y)
                        };
                        let image = Rect::from_center_size(area.center(), size * scale);
                        ui.painter()
                            .with_clip_rect(area)
                            .image(tex.id(), image, uv(), WHITE);
                        let active = ctx.input(|i| {
                            i.focused
                                && i.pointer
                                    .hover_pos()
                                    .is_some_and(|p| area.contains(p) && image.contains(p))
                        }) || tab.relative;
                        tab.focus(
                            active && !over_bar && tab.menu.is_none() && ctx.input(|i| i.focused),
                        );
                        if !tab.focused {
                            ctx.send_viewport_cmd(ViewportCommand::CursorGrab(CursorGrab::None));
                        }
                        tab.input(ctx, image);
                        tab.paint_cursor(ui, image, area);
                    }
                    if !tab.device.hide_metrics {
                        tab.hud(
                            ui,
                            t,
                            s,
                            if fullscreen {
                                area.translate(vec2(0., h - 70.))
                            } else {
                                area
                            },
                        );
                    }
                    if !tab.message.is_empty() {
                        let toast = Rect::from_center_size(
                            area.center_bottom() - vec2(0., 40.),
                            vec2(w.min(640.) - 40., 38.),
                        );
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
                    let status = if tab.session.is_some() {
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
                    if tab.session.is_none()
                        && t.button(
                            ui,
                            Rect::from_center_size(area.center() + vec2(0., 73.), vec2(139., 38.)),
                            "RefreshCw",
                            t.t("重新连接", "Reconnect"),
                            true,
                        )
                    {
                        tab.reconnect(s, tab.kind);
                    }
                }
                if !fullscreen {
                    fill(ui, rect(0., 0., w, 52.), 0, t.paper);
                    caption(ui, t, rect(0., 0., w, 52.));
                    t.icon(ui, "Mark", pos2(26., 26.), 24., WHITE);
                    let tab_limit = (w - 645.).max(160.);
                    let tab_width = (tab_limit / self.tabs.len().max(1) as f32).clamp(108., 163.);
                    let visible = ((tab_limit / tab_width) as usize).max(1);
                    let first = self.active.saturating_sub(visible - 1);
                    for (i, tab) in self.tabs.iter().enumerate().skip(first).take(visible) {
                        let r = rect(54. + (i - first) as f32 * tab_width, 8., tab_width, 36.);
                        let select = touch(ui, r.with_max_x(r.right() - 31.));
                        if i == self.active || select.hovered() {
                            fill(ui, r, 8, t.hover);
                        }
                        dot(
                            ui,
                            r.left_center() + vec2(14., 0.),
                            3.5,
                            if tab.live { t.dot } else { t.hint },
                        );
                        clipped(
                            ui,
                            r.shrink2(vec2(25., 0.)),
                            &tab.device.name,
                            13.,
                            t.ink,
                            false,
                        );
                        if select.clicked() {
                            self.active = i;
                        }
                        if t.quiet(
                            ui,
                            r.right_center() - vec2(17., 0.),
                            "X",
                            13.,
                            t.t("关闭标签", "Close tab"),
                        ) {
                            close = Some(i);
                        }
                    }
                }
                let tab = &mut self.tabs[self.active];
                if ctx.input(|i| i.key_pressed(Key::Escape)) {
                    if tab.menu.is_some() {
                        tab.menu = None;
                    } else if self.preview_fullscreen {
                        self.preview_fullscreen = false;
                    } else if fullscreen {
                        self.span = None;
                        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                    }
                }
                if fullscreen && (self.preview_fullscreen || over_bar || tab.menu.is_some()) {
                    let dark = Theme::new(t.art, true, t.en);
                    shadow(ui, float, 13, 5);
                    fill(ui, float, 13, dark.paper);
                    let drag = ui
                        .interact(
                            rect(float.left(), float.top(), 42., 52.),
                            Id::new("floating-grip"),
                            Sense::drag(),
                        )
                        .on_hover_cursor(CursorIcon::Grab);
                    if drag.dragged() {
                        self.floating += drag.drag_delta();
                    }
                    let p = float.left_center();
                    dark.icon(ui, "Grip", p + vec2(22., 0.), 17., dark.muted);
                    dark.icon(ui, "Mark", p + vec2(53., 0.), 21., WHITE);
                    dot(ui, p + vec2(79., 0.), 3.5, dark.dot);
                    clipped(
                        ui,
                        rect(p.x + 95., p.y - 14., 131., 28.),
                        &tab.device.name,
                        14.,
                        dark.ink,
                        false,
                    );
                    dark.icon(ui, "ChevronDown", p + vec2(232., 0.), 15., dark.text);
                    let cycle = touch(ui, rect(p.x + 88., p.y - 15., 162., 30.)).clicked();
                    dark.icon(ui, "Monitor", p + vec2(274., 0.), 18., dark.text);
                    label(
                        ui,
                        p + vec2(291., 0.),
                        format!("{} × {}", tab.size.x, tab.size.y),
                        13.,
                        dark.text,
                    );
                    line(ui, p + vec2(387., -9.), p + vec2(387., 9.), dark.line);
                    if dark.quiet(ui, p + vec2(412., 0.), "Volume2", 17., t.t("声音", "Audio")) {
                        tab.audio = !tab.audio;
                        tab.send(Command::Audio(tab.audio));
                    }
                    if dark.quiet(
                        ui,
                        p + vec2(450., 0.),
                        "Folder",
                        17.,
                        t.t("传输文件", "Files"),
                    ) {
                        files = Some(tab.device.clone());
                    }
                    if dark.quiet(
                        ui,
                        p + vec2(488., 0.),
                        "Minimize",
                        17.,
                        t.t("退出全屏", "Exit full screen"),
                    ) {
                        self.span = None;
                        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(false));
                        self.preview_fullscreen = false;
                    }
                    if dark.quiet(
                        ui,
                        p + vec2(526., 0.),
                        "SlidersHorizontal",
                        17.,
                        t.t("控制中心", "Controls"),
                    ) {
                        tab.menu = Some(Menu::Control);
                    }
                    let badge = rect(p.x + 552., p.y - 16., 110., 32.);
                    fill(ui, badge, 7, dark.soft);
                    center(
                        ui,
                        badge.center(),
                        if tab.ticket.is_some() || s.preview {
                            t.t("退出超级屏", "Release screen")
                        } else {
                            t.t("超级屏", "Super Screen")
                        },
                        13.,
                        dark.primary,
                    );
                    if touch(ui, badge).clicked() {
                        if let Some(token) = &tab.ticket {
                            tab.control("super-end", token.clone());
                        } else {
                            tab.menu = Some(Menu::Screen);
                            tab.read_screens();
                        }
                    }
                    if cycle {
                        self.active = (self.active + 1) % self.tabs.len();
                        return;
                    }
                } else if !fullscreen && tab.toolbar(ui, t, w - 157., s.preview) {
                    files = Some(tab.device.clone());
                }
                if !fullscreen {
                    resize(ui);
                }
                if tab.menu.is_some() && tab.control_center(ctx, t, s, &mut self.span) {
                    files = Some(tab.device.clone());
                }
            });
        if let Some(i) = close {
            self.tabs.remove(i);
            if self.tabs.is_empty() {
                self.span = None;
            }
            if i <= self.active {
                self.active = self.active.saturating_sub(1);
            }
        }
        files
    }
}
impl Tab {
    fn paint_cursor(&self, ui: &Ui, image: Rect, clip: Rect) {
        let Some(c) = self.cursor.as_ref() else {
            return;
        };
        if self.relative {
            return;
        }
        use CursorIcon::*;
        let icons = [
            Default,
            Text,
            Wait,
            Crosshair,
            Default,
            ResizeNwSe,
            ResizeNeSw,
            ResizeHorizontal,
            ResizeVertical,
            Move,
            NotAllowed,
            PointingHand,
            Progress,
            Help,
        ];
        let local = self.focused && !self.device.remote_pointer;
        if local {
            ui.ctx().set_cursor_icon(if c.mixr_visible {
                icons.get(c.mixr_shape as usize).copied().unwrap_or(Default)
            } else {
                None
            });
            return;
        }
        if !c.mixr_visible {
            return;
        }
        let p = image.min + image.size() * vec2(c.x as f32 / 32767., c.y as f32 / 32767.);
        let painter = ui.painter().with_clip_rect(clip);
        let black = Color32::BLACK;
        let stroke = |a, b| {
            painter.line_segment([a, b], Stroke::new(3., WHITE));
            painter.line_segment([a, b], Stroke::new(1.5, black));
        };
        match c.mixr_shape {
            1 => {
                stroke(p - vec2(0., 9.), p + vec2(0., 9.));
                for y in [-9., 9.] {
                    stroke(p + vec2(-3., y), p + vec2(3., y));
                }
            }
            2 | 12 => {
                painter.circle_stroke(p, 7., Stroke::new(3., WHITE));
                painter.circle_stroke(p, 7., Stroke::new(2., rgb(0x2a6fc2)));
            }
            3 | 9 => {
                stroke(p - vec2(9., 0.), p + vec2(9., 0.));
                stroke(p - vec2(0., 9.), p + vec2(0., 9.));
            }
            5..=8 => {
                let v = [vec2(6., 6.), vec2(-6., 6.), vec2(9., 0.), vec2(0., 9.)]
                    [c.mixr_shape as usize - 5];
                stroke(p - v, p + v);
                for d in [-1., 1.] {
                    let q = p + v * d;
                    for a in [-1., 1.] {
                        stroke(q, q - v * d * 0.42 + v.rot90() * 0.4 * a);
                    }
                }
            }
            10 => {
                painter.circle_stroke(p, 8., Stroke::new(2., Color32::RED));
                stroke(p - vec2(6., 6.), p + vec2(6., 6.));
            }
            11 => {
                painter.rect(
                    Rect::from_center_size(p + vec2(3., 11.), vec2(12., 13.)),
                    4,
                    WHITE,
                    Stroke::new(1., black),
                    StrokeKind::Inside,
                );
                stroke(p, p + vec2(0., 8.));
            }
            _ => {
                painter.add(Shape::convex_polygon(
                    vec![p, p + vec2(0., 17.), p + vec2(12., 12.)],
                    WHITE,
                    Stroke::new(1., black),
                ));
                stroke(p + vec2(5., 12.), p + vec2(9., 20.));
            }
        }
    }
}
