use crate::*;
use dialogs::Dialog;
mod network;
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Page {
    #[default]
    Devices,
    Host,
    Network,
    Settings,
}
impl Page {
    fn label(self, t: Theme) -> &'static str {
        match self {
            Self::Devices => t.t("我的设备", "My devices"),
            Self::Host => t.t("这台电脑", "This PC"),
            Self::Network => t.t("连接详情", "Connections"),
            Self::Settings => t.t("设置", "Settings"),
        }
    }
}
pub fn laptop(d: &Device) -> bool {
    d.fingerprint.bytes().last().is_some_and(|n| n & 1 == 1)
}
fn copy(ui: &mut Ui, t: Theme, p: Pos2, ip: &str, size: f32) {
    mono(ui, p, ip, size, t.muted);
    let w = ui
        .painter()
        .layout_no_wrap(ip.to_owned(), FontId::monospace(size), WHITE)
        .size()
        .x;
    if t.quiet(
        ui,
        p + vec2(w + 13., 0.),
        "Copy",
        14.,
        t.t("复制 IP 地址", "Copy IP address"),
    ) {
        ui.ctx().copy_text(ip.into());
    }
}
fn gradient(ui: &Ui, r: Rect, a: Color32, b: Color32) {
    let mut mesh = epaint::Mesh::default();
    let n = 24;
    for i in 0..=n {
        let y = r.top() + r.height() * i as f32 / n as f32;
        let c = a.lerp_to_gamma(b, i as f32 / n as f32);
        let d = (15. - (y - r.top())).max(0.);
        let x = 15. - (225. - d * d).sqrt();
        mesh.colored_vertex(pos2(r.left() + x, y), c);
        mesh.colored_vertex(pos2(r.right() - x, y), c);
        let j = i * 2;
        if i > 0 {
            mesh.add_triangle(j - 2, j - 1, j);
            mesh.add_triangle(j - 1, j + 1, j);
        }
    }
    ui.painter().add(mesh);
}
impl Workbench {
    pub fn show(&mut self, ctx: &Context, t: Theme, store: &mut Store) {
        if self.dialog.is_none() && ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
            self.page = Page::Devices;
            self.menu = None;
            self.focus_search = true;
        }
        if self.dialog.is_none()
            && ctx.input(|i| i.key_pressed(Key::Escape))
            && self.menu.take().is_none()
        {
            self.search.clear();
        }
        CentralPanel::default()
            .frame(Frame::NONE.fill(t.paper))
            .show(ctx, |ui| {
                let bounds = ui.max_rect();
                let (w, h) = (bounds.width(), bounds.height());
                let compact = w < 895.;
                let narrow = w < 1010.;
                let rail = if compact {
                    68.
                } else if narrow {
                    168.
                } else {
                    200.
                };
                let margin = if compact {
                    24.
                } else if narrow {
                    22.
                } else {
                    36.
                };
                let space = if narrow { 12. } else { 14. };
                let top = if compact { 72. } else { 92. };
                let online = store.snapshot.status.ready();
                let state = if online {
                    t.t("私网已连接", "Network connected")
                } else {
                    t.t("私网未连接", "Network offline")
                };
                fill(ui, rect(0., 0., rail, h), 0, t.rail);
                t.logo(
                    ui,
                    pos2(
                        if compact { 34. } else { 78. },
                        if compact { 37. } else { 46. },
                    ),
                    compact,
                );
                for (page, glyph, y) in [
                    (Page::Devices, "LayoutGrid", top),
                    (Page::Host, "Monitor", top + 49.),
                    (Page::Network, "Network", top + 98.),
                    (Page::Settings, "Settings", h - 141.),
                ] {
                    let r = rect(space, y, rail - 2. * space, 44.);
                    let res = touch(ui, r).on_hover_text(page.label(t));
                    let on = self.page == page;
                    if on {
                        shadow(ui, r, 9, 2);
                        panel(ui, r, 9, t.elev, t.line);
                    } else if res.hovered() || res.has_focus() {
                        fill(ui, r, 9, t.hover);
                    }
                    t.icon(
                        ui,
                        glyph,
                        r.left_center() + vec2(if compact { 22. } else { 25. }, 0.),
                        20.,
                        if on { t.primary } else { t.muted },
                    );
                    if !compact {
                        let p = r.left_center() + vec2(47., 0.);
                        if on {
                            bold(ui, p, page.label(t), 15., t.ink);
                        } else {
                            label(ui, p, page.label(t), 15., t.text);
                        }
                    }
                    if res.clicked() {
                        self.page = page;
                        self.menu = None;
                    }
                }
                line(
                    ui,
                    pos2(space, h - 83.),
                    pos2(rail - space, h - 83.),
                    t.line,
                );
                let p = pos2(if compact { 34. } else { 39. }, h - 41.);
                panel(
                    ui,
                    Rect::from_center_size(p, Vec2::splat(36.)),
                    9,
                    t.elev,
                    t.line,
                );
                t.icon(ui, "Laptop", p, 20., t.text);
                dot(ui, p + vec2(14., 14.), 5.5, t.rail);
                dot(
                    ui,
                    p + vec2(14., 14.),
                    3.5,
                    if online { t.dot } else { t.hint },
                );
                let profile = &store.snapshot.profile;
                if !compact {
                    clipped(
                        ui,
                        rect(67., h - 64., rail - 75., 24.),
                        &profile.local_name,
                        14.,
                        t.ink,
                        false,
                    );
                    clipped(
                        ui,
                        rect(67., h - 42., rail - 72., 22.),
                        &profile.local_address,
                        13.,
                        t.muted,
                        false,
                    );
                }
                caption(ui, t, rect(rail, 0., w - rail, 44.));
                let end = w - 166.;
                let text_width = width(ui, state, 12.5);
                t.icon(
                    ui,
                    "ShieldCheck",
                    pos2(end - text_width - 16., 22.),
                    15.,
                    if online { t.green } else { t.hint },
                );
                right(ui, pos2(end, 22.), state, 12.5, t.muted);
                line(ui, pos2(w - 141., 15.), pos2(w - 141., 29.), t.line);
                let msg = if !store.notice.is_empty() {
                    store.notice.clone()
                } else if store.snapshot.message != store.hidden_message {
                    store.snapshot.message.clone()
                } else {
                    String::new()
                };
                let bottom = if msg.is_empty() {
                    h
                } else {
                    let r = rect(rail + 24., h - 46., w - rail - 48., 36.);
                    fill(ui, r, 8, t.rail);
                    t.icon(ui, "Info", r.left_center() + vec2(19., 0.), 16., t.muted);
                    clipped(ui, r.shrink2(vec2(35., 3.)), &msg, 13., t.text, false);
                    if t.quiet(
                        ui,
                        r.right_center() - vec2(17., 0.),
                        "X",
                        14.,
                        t.t("隐藏提示", "Dismiss"),
                    ) {
                        store.notice.clear();
                        store.hidden_message = store.snapshot.message.clone();
                    }
                    h - 52.
                };
                let body_width = (w - rail - 2. * margin).min(1360.);
                let area = rect(
                    rail + (w - rail - body_width) / 2.,
                    44.,
                    body_width,
                    bottom - 44.,
                );
                ui.scope_builder(UiBuilder::new().max_rect(area), |ui| {
                    ScrollArea::vertical()
                        .id_salt(("content", self.page as u8))
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                        .show(ui, |ui| {
                            let mut p = ui.next_widget_position()
                                + vec2(0., if compact { 3. } else { 13. });
                            let start = p.y;
                            p.y += self.visitors(ui, t, store, p, body_width);
                            bold(
                                ui,
                                p + vec2(0., if compact { 20. } else { 23. }),
                                self.page.label(t),
                                if compact { 23. } else { 28. },
                                t.ink,
                            );
                            let used = match self.page {
                                Page::Devices => self.devices(ui, t, store, p, body_width, w),
                                Page::Host => self.host(ui, t, store, p, body_width),
                                Page::Network => self.network(ui, t, store, p, body_width),
                                Page::Settings => self.settings(ui, t, store, p, body_width),
                            };
                            ui.expand_to_include_rect(rect(
                                p.x,
                                start,
                                body_width,
                                p.y - start + used + 24.,
                            ));
                        });
                });
                resize(ui);
            });
        self.dialogs(ctx, t, store);
    }
    fn visitors(&mut self, ui: &mut Ui, t: Theme, store: &mut Store, p: Pos2, w: f32) -> f32 {
        let mut y = p.y;
        let columns = if w >= (if t.en { 775. } else { 610. }) {
            5
        } else {
            3
        };
        for v in &mut store.snapshot.visitors {
            let open = self.expanded == Some(v.id);
            let r = rect(
                p.x,
                y,
                w,
                if !open {
                    62.
                } else if columns == 5 {
                    104.
                } else {
                    136.
                },
            );
            fill(ui, r, 10, t.shade(0xfff6e6, 0x3a2a19));
            let a = pos2(p.x + 30., y + 31.);
            t.icon(ui, "Monitor", a, 20., t.text);
            clipped(
                ui,
                rect(a.x + 32., y + 8., w - 420., 24.),
                &v.name,
                15.,
                t.ink,
                true,
            );
            mono(ui, a + vec2(32., 11.), &v.address, 13., t.muted);
            let kind = match v.kind {
                Kind::Playback => t.t("正在串流桌面", "Streaming desktop"),
                Kind::Files => t.t("正在传输文件", "File transfer"),
            };
            right(ui, pos2(r.right() - 258., a.y), kind, 13., t.text);
            mono(
                ui,
                pos2(r.right() - 246., a.y),
                elapsed(v.seconds),
                13.,
                t.muted,
            );
            if v.caps != 0
                && t.button(
                    ui,
                    rect(r.right() - 175., y + 14., 86., 34.),
                    "",
                    if open {
                        t.t("收起权限", "Collapse")
                    } else {
                        t.t("访问权限", "Access")
                    },
                    false,
                )
            {
                self.expanded = if open { None } else { Some(v.id) };
            }
            if t.button(
                ui,
                rect(r.right() - 81., y + 14., 69., 34.),
                "",
                t.t("断开", "End"),
                false,
            ) {
                if let Some(rt) = &store.runtime {
                    rt.visitor(v.id, None);
                }
            }
            if open {
                for (i, (flag, title)) in [
                    (rights::KEYBOARD, t.t("键盘与鼠标", "Keyboard & mouse")),
                    (rights::CLIPBOARD, t.t("剪贴板", "Clipboard")),
                    (rights::AUDIO, t.t("声音与麦克风", "Audio & mic")),
                    (rights::GAMEPAD, t.t("手柄", "Gamepad")),
                    (rights::DISPLAY, t.t("显示器管理", "Display control")),
                ]
                .into_iter()
                .enumerate()
                {
                    if v.caps & flag == 0 {
                        continue;
                    }
                    let mut on = v.rights & flag != 0;
                    let step = (w - 48.) / columns as f32;
                    let grant = ui.put(
                        rect(
                            p.x + 24. + (i % columns) as f32 * step,
                            y + 62. + (i / columns) as f32 * 32.,
                            step,
                            32.,
                        ),
                        Checkbox::new(&mut on, title),
                    );
                    if flag == rights::AUDIO {
                        grant.clone().on_hover_text(t.t(
                            "允许对方收听系统声音、调节或静音本机输出，并将对方的麦克风用作本机默认输入。",
                            "Allow the visitor to hear system audio, adjust or mute this PC's output and use their microphone as this PC's default input.",
                        ));
                    }
                    if grant.changed() {
                        v.rights ^= flag;
                        if let Some(rt) = &store.runtime {
                            rt.visitor(v.id, Some(v.rights));
                        }
                    }
                }
            }
            y = r.bottom() + 8.;
        }
        y - p.y
    }
    fn devices(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        s: &mut Store,
        p: Pos2,
        w: f32,
        total: f32,
    ) -> f32 {
        let compact = total < 895.;
        let mut end = p.x + w;
        let middle = p.y + if compact { 20. } else { 23. };
        if !s.snapshot.profile.removed_devices.is_empty() {
            end -= 36.;
            if t.button(ui, rect(end, middle - 18., 36., 36.), "Trash2", "", false) {
                self.dialog = Some(Dialog::Restore(0));
            }
            end -= 10.;
        }
        end -= 36.;
        if t.button(
            ui,
            rect(end, middle - 18., 36., 36.),
            "RefreshCw",
            "",
            false,
        ) {
            s.refresh();
        }
        let search_width = if total < 1010. { 198. } else { 236. };
        let r = rect(end - search_width - 10., middle - 18., search_width, 36.);
        panel(ui, r, 8, t.elev, t.line);
        t.icon(ui, "Search", r.left_center() + vec2(19., 0.), 16., t.muted);
        if self.search.is_empty() {
            fill(ui, rect(r.right() - 50., middle - 10., 39., 20.), 4, t.rail);
            center(ui, pos2(r.right() - 30., middle), "Ctrl F", 11., t.muted);
        } else if t.quiet(
            ui,
            r.right_center() - vec2(17., 0.),
            "X",
            14.,
            t.t("清除搜索", "Clear search"),
        ) {
            self.search.clear();
            self.focus_search = true;
        }
        let edit = ui.put(
            rect(
                r.left() + 36.,
                middle - 11.,
                r.width() - if self.search.is_empty() { 90. } else { 70. },
                22.,
            ),
            TextEdit::singleline(&mut self.search)
                .font(FontId::proportional(13.))
                .char_limit(64)
                .frame(false)
                .hint_text(t.t("搜索设备或 IP", "Search name or IP")),
        );
        if self.focus_search {
            edit.request_focus();
            self.focus_search = false;
        }
        if edit.changed() {
            self.menu = None;
        }
        let mut y = p.y + if compact { 52. } else { 70. };
        if let Some(active) = self.video.active_name() {
            let r = rect(p.x, y, w, 54.);
            panel(ui, r, 10, t.elev, t.line);
            clipped(
                ui,
                rect(p.x + 16., y + 10., w - 250., 34.),
                &active,
                14.,
                t.text,
                true,
            );
            if t.button(
                ui,
                rect(r.right() - 219., y + 10., 86., 34.),
                "",
                t.t("断开", "End"),
                false,
            ) {
                self.video.close_active();
            }
            if t.button(
                ui,
                rect(r.right() - 125., y + 10., 110., 34.),
                "",
                t.t("返回会话", "Return"),
                true,
            ) {
                self.video.focus = true;
            }
            y += 70.;
        }
        let query = self.search.trim().to_lowercase();
        let (mut online, mut offline): (Vec<_>, Vec<_>) = s
            .snapshot
            .profile
            .devices
            .iter()
            .filter(|d| d.name.to_lowercase().contains(&query) || d.address.contains(&query))
            .cloned()
            .partition(|d| s.route(d).is_some());
        for group in [&mut online, &mut offline] {
            group.sort_by(|a, b| {
                s.can_use(b)
                    .cmp(&s.can_use(a))
                    .then_with(|| b.last_used.cmp(&a.last_used))
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        if online.is_empty() && offline.is_empty() {
            let mid = pos2(p.x + w / 2., y + 130.);
            if !s.snapshot.profile.devices.is_empty() {
                center(
                    ui,
                    mid,
                    t.t("没有符合条件的设备", "No matching devices"),
                    16.,
                    t.muted,
                );
            } else {
                t.art.image(
                    ui,
                    "notebook",
                    mid - vec2(105., 0.),
                    vec2(174., 116.),
                    WHITE,
                );
                t.art
                    .image(ui, "desktop", mid + vec2(105., 0.), vec2(145., 110.), WHITE);
                for dx in [-11., 0., 11.] {
                    dot(
                        ui,
                        mid + vec2(dx, 0.),
                        3.,
                        if dx == 0. { t.primary } else { t.outline },
                    );
                }
                center(
                    ui,
                    mid + vec2(0., 97.),
                    t.t("等待其他设备上线", "Waiting for other devices"),
                    20.,
                    t.ink,
                );
                center(
                    ui,
                    mid + vec2(0., 131.),
                    t.t(
                        "另一台电脑完成安装后会自动出现在这里。",
                        "Your other PCs will appear here after setup.",
                    ),
                    14.,
                    t.muted,
                );
            }
            return 360.;
        }
        let cols = if total >= 1460. { 3 } else { 2 };
        let gap = if compact { 16. } else { 20. };
        let card_w = (w - (cols - 1) as f32 * gap) / cols as f32;
        let height = if compact { 226. } else { 296. };
        if !online.is_empty() {
            section(
                ui,
                pos2(p.x, y + 13.),
                t,
                t.t("在线设备", "Online"),
                online.len(),
            );
            y += if compact { 30. } else { 39. };
            for (i, device) in online.iter().enumerate() {
                let x = p.x + (i % cols) as f32 * (card_w + gap);
                self.card(ui, t, s, rect(x, y, card_w, height), device, compact);
                if i % cols == cols - 1 || i + 1 == online.len() {
                    y += height + 16.;
                }
            }
            y += if compact { 0. } else { 12. };
        }
        if !offline.is_empty() {
            section(
                ui,
                pos2(p.x, y + 13.),
                t,
                t.t("离线设备", "Offline"),
                offline.len(),
            );
            right(
                ui,
                pos2(p.x + w, y + 13.),
                t.t("上线后可连接", "Available when online"),
                12.,
                t.hint,
            );
            y += if compact { 30. } else { 39. };
            let rh = if compact { 52. } else { 70. };
            panel(
                ui,
                rect(p.x, y, w, rh * offline.len() as f32 + 1.),
                13,
                t.paper,
                t.line,
            );
            for (i, d) in offline.iter().enumerate() {
                let q = pos2(p.x + 39., y + rh / 2.);
                if i != 0 {
                    line(ui, pos2(p.x + 20., y), pos2(p.x + w - 20., y), t.line);
                }
                fill(
                    ui,
                    Rect::from_center_size(q, Vec2::splat(if compact { 32. } else { 38. })),
                    10,
                    t.rail,
                );
                t.icon(
                    ui,
                    if laptop(d) { "Laptop" } else { "Monitor" },
                    q,
                    19.,
                    t.muted,
                );
                clipped(
                    ui,
                    rect(p.x + 72., q.y - 13., w * 0.34 - 82., 26.),
                    &d.name,
                    14.,
                    t.text,
                    false,
                );
                mono(ui, pos2(p.x + w * 0.343, q.y), &d.address, 14., t.muted);
                dot(ui, pos2(p.x + w - 137., q.y), 3., t.outline);
                label(
                    ui,
                    pos2(p.x + w - 120., q.y),
                    t.t("离线", "Offline"),
                    13.,
                    t.muted,
                );
                let at = pos2(p.x + w - 34., q.y);
                if t.quiet(ui, at, "Ellipsis", 16., t.t("更多操作", "More actions")) {
                    self.menu = Some((d.clone(), at));
                }
                y += rh;
            }
        }
        y - p.y
    }
    fn card(&mut self, ui: &mut Ui, t: Theme, s: &mut Store, r: Rect, d: &Device, compact: bool) {
        let mobile = laptop(d);
        let ready = s.can_use(d);
        shadow(ui, r, 15, 2);
        fill(ui, r, 15, t.elev);
        let color = if mobile {
            t.shade(0xe4f1fd, 0x1e354b)
        } else {
            t.shade(0xffe9dd, 0x462b24)
        };
        gradient(ui, r.with_max_y(r.top() + r.height() * 0.69), color, t.elev);
        ui.painter()
            .rect_stroke(r, 15, Stroke::new(1., t.line), StrokeKind::Inside);
        let p = r.min + vec2(25., 29.);
        let route = s.route(d).unwrap();
        let direct = route.path == "direct";
        t.icon(
            ui,
            if direct { "Signal" } else { "Route" },
            p,
            15.,
            if !ready {
                t.hint
            } else if direct {
                t.green
            } else {
                t.purple
            },
        );
        let mut title = if !ready {
            t.t("等待设备登记", "Awaiting enrollment")
        } else if direct {
            t.t("P2P 直连", "P2P direct")
        } else {
            t.t("中继", "Relay")
        }
        .to_owned();
        if let Some(ms) = route.latency_ms {
            title += &format!("  |  {ms:.1} ms");
        }
        label(ui, p + vec2(14., 0.), title, 12.5, t.text);
        let at = pos2(r.right() - 30., p.y);
        if t.quiet(ui, at, "Ellipsis", 16., t.t("更多操作", "More actions")) {
            self.menu = Some((d.clone(), at));
        }
        t.art.image(
            ui,
            if mobile { "notebook" } else { "desktop" },
            pos2(r.center().x, r.top() + if compact { 88. } else { 117. }),
            vec2(239., if compact { 99. } else { 148. }),
            if ready {
                WHITE
            } else {
                Color32::from_white_alpha(120)
            },
        );
        let pad = if compact { 14. } else { 21. };
        let q = pos2(r.left() + pad, r.bottom() - if compact { 41. } else { 52. });
        let button_w = if compact {
            62.
        } else if t.en {
            102.
        } else {
            81.
        };
        let button = rect(r.right() - pad - button_w, q.y - 19., button_w, 38.);
        let folder = button
            .translate(vec2(-46., 0.))
            .with_max_x(button.left() - 8.);
        clipped(
            ui,
            rect(q.x, q.y - 26., folder.left() - q.x - 6., 28.),
            &d.name,
            if compact { 16. } else { 18. },
            t.ink,
            true,
        );
        copy(ui, t, q + vec2(0., 15.), &d.address, 14.);
        if t.button(ui, folder, "Folder", "", false) && ready {
            self.open(s, d.clone(), Kind::Files);
        }
        let connect = touch(ui, button);
        fill(
            ui,
            button,
            8,
            if !ready {
                t.hover
            } else if connect.hovered() {
                rgb(0xf44317)
            } else {
                t.primary
            },
        );
        let fg = if ready { t.on } else { t.hint };
        center(
            ui,
            button.center() - vec2(if compact { 0. } else { 11. }, 0.),
            t.t("连接", "Connect"),
            14.,
            fg,
        );
        if !compact {
            t.icon(
                ui,
                "ArrowUpRight",
                button.right_center() - vec2(23., 0.),
                16.,
                fg,
            );
        }
        if connect.clicked() && ready {
            self.open(s, d.clone(), Kind::Playback);
        }
    }
    fn host(&mut self, ui: &mut Ui, t: Theme, s: &mut Store, p: Pos2, w: f32) -> f32 {
        let profile = s.snapshot.profile.clone();
        let online = s.snapshot.status.ready();
        let r = rect(p.x, p.y + 71., w, 132.);
        panel(ui, r, 13, t.panel, t.line);
        t.art.image(
            ui,
            "notebook",
            r.left_center() + vec2(93., 0.),
            vec2(132., 88.),
            WHITE,
        );
        clipped(
            ui,
            rect(r.left() + 181., r.center().y - 29., w - 390., 30.),
            &profile.local_name,
            21.,
            t.ink,
            true,
        );
        copy(
            ui,
            t,
            r.left_center() + vec2(181., 18.),
            &profile.local_address,
            15.,
        );
        let badge = Rect::from_center_size(
            r.right_center() - vec2(if t.en { 109. } else { 76. }, 0.),
            vec2(if t.en { 165. } else { 98. }, 25.),
        );
        fill(
            ui,
            badge,
            6,
            if online {
                t.shade(0xe4f7ef, 0x14382f)
            } else {
                t.hover
            },
        );
        let state = if online { t.green } else { t.muted };
        t.icon(
            ui,
            "ShieldCheck",
            badge.left_center() + vec2(16., 0.),
            14.,
            state,
        );
        label(
            ui,
            badge.left_center() + vec2(29., 0.),
            if online {
                t.t("私网已连接", "Network connected")
            } else {
                t.t("私网未连接", "Network offline")
            },
            12.,
            state,
        );
        let r = rect(p.x, p.y + 223., w, 88.);
        panel(ui, r, 13, t.paper, t.line);
        let q = r.left_center() + vec2(43., 0.);
        fill(
            ui,
            Rect::from_center_size(q, Vec2::splat(40.)),
            10,
            if profile.block_incoming {
                t.hover
            } else {
                t.shade(0xe4f7ef, 0x14382f)
            },
        );
        t.icon(
            ui,
            "ShieldCheck",
            q,
            20.,
            if profile.block_incoming {
                t.muted
            } else {
                t.green
            },
        );
        label(
            ui,
            q + vec2(36., -13.),
            t.t("允许访问此电脑", "Allow access to this PC"),
            15.,
            t.ink,
        );
        clipped(
            ui,
            rect(q.x + 36., q.y + 1., w - 170., 25.),
            if profile.block_incoming {
                t.t(
                    "已暂停来访，仍可连接其他电脑。",
                    "Incoming access paused. You can still connect to other PCs.",
                )
            } else {
                t.t(
                    "已授权的设备可以串流桌面和传输文件。",
                    "Authorized PCs can stream this desktop and transfer files.",
                )
            },
            13.,
            t.muted,
            false,
        );
        if t.switch(
            ui,
            r.right_center() - vec2(43., 0.),
            !profile.block_incoming,
        ) {
            if !profile.block_incoming && !s.snapshot.visitors.is_empty() {
                self.dialog = Some(Dialog::Disable);
            } else {
                s.save(Profile {
                    block_incoming: !profile.block_incoming,
                    ..profile.clone()
                });
            }
        }
        label(
            ui,
            p + vec2(0., 350.),
            t.t("服务与管理", "Services"),
            15.,
            t.ink,
        );
        let r = rect(p.x, p.y + 375., w, 232.);
        panel(ui, r, 13, t.paper, t.line);
        for (i, (glyph, name)) in [
            ("ScreenShare", t.t("桌面串流", "Desktop streaming")),
            ("Folder", t.t("文件传输", "File transfer")),
            ("LockKeyhole", t.t("离开后锁屏", "Lock on disconnect")),
        ]
        .into_iter()
        .enumerate()
        {
            let p = r.min + vec2(33., 39. + i as f32 * 77.);
            if i > 0 {
                line(
                    ui,
                    p - vec2(10., 39.),
                    pos2(r.right() - 23., p.y - 39.),
                    t.line,
                );
            }
            t.icon(ui, glyph, p, 20., t.muted);
            label(ui, p + vec2(25., 0.), name, 15., t.ink);
            if i == 2 {
                if t.switch(ui, pos2(r.right() - 43., p.y), profile.lock_on_leave) {
                    if !profile.lock_on_leave {
                        self.dialog = Some(Dialog::Lock);
                    } else {
                        s.save(Profile {
                            lock_on_leave: false,
                            ..profile.clone()
                        });
                    }
                }
            } else {
                let q = p + vec2(59. + width(ui, name, 15.), 0.);
                let running = online && !profile.block_incoming;
                dot(ui, q, 3., if running { t.dot } else { t.outline });
                label(
                    ui,
                    q + vec2(18., 0.),
                    if !running {
                        t.t("未启用", "Inactive")
                    } else {
                        t.t("就绪", "Ready")
                    },
                    13.,
                    if running { t.green } else { t.hint },
                );
            }
        }
        607.
    }
    fn settings(&mut self, ui: &mut Ui, t: Theme, s: &mut Store, p: Pos2, w: f32) -> f32 {
        label(
            ui,
            p + vec2(0., 89.),
            t.t("外观与语言", "Appearance and language"),
            15.,
            t.ink,
        );
        let r = rect(p.x, p.y + 115., w, 162.);
        panel(ui, r, 13, t.paper, t.line);
        let a = r.min + vec2(33., 39.);
        t.icon(ui, "Languages", a, 20., t.text);
        label(
            ui,
            a + vec2(26., 0.),
            t.t("显示语言", "Display language"),
            15.,
            t.ink,
        );
        let mut en = t.en;
        let pick = rect(r.right() - 198., a.y - 17., 176., 34.);
        ui.scope_builder(UiBuilder::new().max_rect(pick), |ui| {
            ui.spacing_mut().interact_size.y = 34.;
            ComboBox::from_id_salt("language")
                .width(176.)
                .selected_text(t.t("简体中文", "English"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut en, false, "简体中文");
                    ui.selectable_value(&mut en, true, "English");
                });
        });
        if en != t.en {
            s.save(Profile {
                english: en,
                ..s.snapshot.profile.clone()
            });
        }
        line(
            ui,
            r.min + vec2(23., 78.),
            r.right_top() + vec2(-23., 78.),
            t.line,
        );
        let b = a + vec2(0., 81.);
        t.icon(ui, "Moon", b, 20., t.muted);
        label(
            ui,
            b + vec2(26., -12.),
            t.t("夜间模式", "Dark mode"),
            15.,
            t.ink,
        );
        label(
            ui,
            b + vec2(26., 13.),
            t.t(
                "工作台和已打开的会话窗口将同步切换。",
                "Changes apply to this window and open sessions.",
            ),
            13.,
            t.muted,
        );
        if t.switch(ui, pos2(r.right() - 43., b.y), t.dark) {
            s.save(Profile {
                dark_mode: !t.dark,
                ..s.snapshot.profile.clone()
            });
        }
        label(ui, p + vec2(0., 322.), t.t("声音", "Sound"), 15., t.ink);
        let r = rect(p.x, p.y + 348., w, 106.);
        panel(ui, r, 13, t.paper, t.line);
        let mic = r.left_center() + vec2(33., -24.);
        t.icon(ui, "Mic", mic, 20., t.muted);
        label(
            ui,
            mic + vec2(26., 0.),
            t.t("Mixr 虚拟设备", "Mixr Virtual Device"),
            15.,
            t.ink,
        );
        label(
            ui,
            mic + vec2(26., 25.),
            t.t(
                "麦克风转发默认关闭。开启后自动切换本机默认输入，停止后恢复。",
                "Mic forwarding is off by default. It temporarily switches this PC's default input.",
            ),
            13.,
            t.muted,
        );
        label(
            ui,
            mic + vec2(26., 46.),
            t.t(
                "VB-CABLE 由 VB-Audio 提供 · www.vb-cable.com · 捐赠软件，欢迎捐赠",
                "VB-CABLE by VB-Audio · www.vb-cable.com · Donationware. Donations welcome.",
            ),
            12.,
            t.muted,
        );
        label(ui, p + vec2(0., 499.), t.t("关于", "About"), 15., t.ink);
        let r = rect(p.x, p.y + 525., w, 104.);
        panel(ui, r, 13, t.panel, t.line);
        t.logo(ui, r.left_center() + vec2(74., 0.), false);
        label(
            ui,
            r.left_center() + vec2(162., 0.),
            concat!(env!("CARGO_PKG_VERSION"), "   /   Windows x64"),
            14.,
            t.muted,
        );
        if t.button(
            ui,
            rect(r.right() - 200., r.center().y - 18., 177., 36.),
            "Info",
            t.t("第三方许可", "Third-party licenses"),
            false,
        ) {
            self.dialog = Some(Dialog::About);
        }
        629.
    }
}
fn section(ui: &Ui, p: Pos2, t: Theme, name: &str, n: usize) {
    label(ui, p, name, 15., t.ink);
    label(
        ui,
        p + vec2(width(ui, name, 15.) + 10., 0.),
        n,
        15.,
        t.muted,
    );
}
pub fn elapsed(s: u64) -> String {
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
