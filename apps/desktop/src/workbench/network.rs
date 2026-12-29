use super::*;
impl Workbench {
    pub(super) fn network(&mut self, ui: &mut Ui, t: Theme, s: &mut Store, p: Pos2, w: f32) -> f32 {
        if t.button(
            ui,
            rect(p.x + w - 36., p.y + 5., 36., 36.),
            "RefreshCw",
            "",
            false,
        ) {
            s.refresh();
        }
        let profile = &s.snapshot.profile;
        let ip = &profile.local_address;
        let net = ip.rsplit_once('.').map_or("", |v| v.0);
        let gateway = format!("{net}.1");
        right(
            ui,
            pos2(p.x + w - 60., p.y + 23.),
            format!("{}   {net}.0 / 24", t.t("私人网络", "Private network")),
            13.,
            t.text,
        );
        let routes = if s.snapshot.status.ready() {
            s.snapshot.status.routes.as_slice()
        } else {
            &[]
        };
        let mut direct = vec![];
        let mut relay = vec![];
        let mut idle = vec![];
        let mut peers = profile.devices.clone();
        for peer in &s.snapshot.peers {
            if peer.address != *ip
                && peer.address != gateway
                && !peers.iter().any(|d| d.address == peer.address)
            {
                peers.push(Device {
                    name: peer.name.clone(),
                    address: peer.address.clone(),
                    fingerprint: peer.fingerprint.clone(),
                    ..Default::default()
                });
            }
        }
        for d in &peers {
            match routes.iter().find(|r| r.address == d.address) {
                Some(r) if r.path == "direct" => direct.push((d, r)),
                Some(r) => relay.push((d, r)),
                None => idle.push(d.name.clone()),
            }
        }
        let cloud = routes.iter().find(|r| r.address == gateway);
        let online = direct.len() + relay.len() + 1 + usize::from(cloud.is_some());
        let rows = (direct.len() + 1).max(relay.len());
        let r = rect(p.x, p.y + 69., w, 410.);
        panel(ui, r, 13, t.paper, t.line);
        bold(
            ui,
            r.min + vec2(19., 30.),
            t.t("网络拓扑", "Network topology"),
            16.,
            t.ink,
        );
        label(
            ui,
            r.min + vec2(if t.en { 181. } else { 104. }, 30.),
            if t.en {
                format!("{online} online, {} offline", idle.len())
            } else {
                format!("{online} 台在线，{} 台离线", idle.len())
            },
            13.,
            t.muted,
        );
        let top = r.right_top() + vec2(-136., 16.);
        if t.button(
            ui,
            Rect::from_min_size(top, Vec2::splat(28.)),
            "Minus",
            "",
            false,
        ) {
            self.zoom = (self.zoom - 1).max(-2);
        }
        if t.button(
            ui,
            Rect::from_min_size(top + vec2(34., 0.), vec2(50., 28.)),
            "",
            t.t("复位", "Reset"),
            false,
        ) {
            self.zoom = 0;
            self.selected.clear();
        }
        if t.button(
            ui,
            Rect::from_min_size(top + vec2(90., 0.), Vec2::splat(28.)),
            "Plus",
            "",
            false,
        ) {
            self.zoom = (self.zoom + 1).min(5);
        }
        let board = rect(p.x + 1., r.top() + 59., w - 2., 278.);
        fill(ui, board, 0, t.panel);
        line(ui, board.left_top(), board.right_top(), t.line);
        line(ui, board.left_bottom(), board.right_bottom(), t.line);
        let z = 1. + self.zoom as f32 * 0.15;
        ui.scope_builder(UiBuilder::new().max_rect(board), |ui| {
            ScrollArea::both().id_salt("mesh").show(ui, |ui| {
                let origin = ui.next_widget_position();
                let width = (w - 2.) * z;
                let nw = ((w * 0.24).min(188.)) * z;
                let h = 64. * z;
                let distance = (width - nw - 60. * z) * 0.5;
                let local = origin + vec2(30. * z + nw * 0.5, 77. * z);
                let server = local + vec2(distance, 0.);
                let badge = |p: Pos2, title: String, color: Color32, bg: Color32| {
                    let size = vec2((title.chars().count() as f32 * 7. + 19.) * z, 25. * z);
                    fill(ui, Rect::from_center_size(p, size), 6, bg);
                    center(ui, p, title, 12. * z, color);
                };
                let ms = |r: &Route| {
                    r.latency_ms
                        .map_or_else(|| "—".to_owned(), |n| format!("{n:.1} ms"))
                };
                let mut nodes = vec![
                    (
                        local,
                        t.t("这台电脑", "This PC"),
                        ip.as_str(),
                        "Laptop",
                        true,
                    ),
                    (
                        server,
                        t.t("云入口", "Gateway"),
                        gateway.as_str(),
                        "Cloud",
                        cloud.is_some(),
                    ),
                ];
                let painter = ui.painter().clone();
                let edge = |a, b, c| {
                    painter.line_segment([a, b], Stroke::new(1.6, c));
                };
                if let Some(route) = cloud {
                    edge(local, server, t.blue);
                    badge(
                        local + vec2(distance * 0.5, 0.),
                        ms(route),
                        t.blue,
                        t.shade(0xebf4ff, 0x1a324a),
                    );
                }
                for (i, (d, route)) in direct.iter().enumerate() {
                    let at = server + vec2(0., 124. * z * (i + 1) as f32);
                    let corner = pos2(local.x, at.y);
                    edge(local, corner, t.dot);
                    edge(corner, at, t.dot);
                    badge(
                        corner + vec2(distance / 3., 0.),
                        ms(route),
                        t.green,
                        t.shade(0xe4f7ef, 0x14382f),
                    );
                    nodes.push((
                        at,
                        &d.name,
                        &d.address,
                        if laptop(d) { "Laptop" } else { "Monitor" },
                        true,
                    ));
                }
                for (i, (d, _)) in relay.iter().enumerate() {
                    let at = server + vec2(distance, 124. * z * i as f32);
                    let mid = server + vec2(distance / 2., 0.);
                    for (a, b) in [
                        (server, mid),
                        (mid, pos2(mid.x, at.y)),
                        (pos2(mid.x, at.y), at),
                    ] {
                        if a != b {
                            ui.painter().extend(Shape::dashed_line(
                                &[a, b],
                                Stroke::new(1.6, t.purple),
                                6.,
                                5.,
                            ));
                        }
                    }
                    badge(
                        pos2(mid.x, at.y),
                        t.t("中继", "Relay").into(),
                        t.purple,
                        t.shade(0xf1edfc, 0x34294b),
                    );
                    nodes.push((
                        at,
                        &d.name,
                        &d.address,
                        if laptop(d) { "Laptop" } else { "Monitor" },
                        true,
                    ));
                }
                for (at, name, addr, icon, online) in nodes {
                    let box_r = Rect::from_center_size(at, vec2(nw, h));
                    let res = touch(ui, box_r);
                    if res.clicked() {
                        self.selected = addr.to_owned();
                    }
                    shadow(ui, box_r, 10, 2);
                    panel(
                        ui,
                        box_r,
                        10,
                        t.elev,
                        if self.selected == addr || res.hovered() {
                            t.primary
                        } else {
                            t.outline
                        },
                    );
                    let q = box_r.left_center() + vec2(31. * z, 0.);
                    let cloud = icon == "Cloud";
                    fill(
                        ui,
                        Rect::from_center_size(q, Vec2::splat(32. * z)),
                        8,
                        if cloud {
                            t.shade(0xebf4ff, 0x1a324a)
                        } else {
                            t.rail
                        },
                    );
                    t.icon(ui, icon, q, 18. * z, if cloud { t.blue } else { t.text });
                    clipped(
                        ui,
                        rect(q.x + 25. * z, q.y - 22. * z, nw - 78. * z, 23. * z),
                        name,
                        13. * z,
                        t.ink,
                        false,
                    );
                    mono(ui, q + vec2(25. * z, 11. * z), addr, 12.5 * z, t.muted);
                    dot(
                        ui,
                        box_r.right_center() - vec2(18. * z, 0.),
                        3. * z,
                        if online { t.dot } else { t.outline },
                    );
                }
                let height = (153. + (rows - 1) as f32 * 124.).max(277.) * z;
                let mut x = origin.x + width - 24. * z;
                for (name, color) in [
                    (t.t("中继路径", "Relay"), t.purple),
                    (t.t("云入口", "Gateway"), t.blue),
                    (t.t("P2P 直连", "Direct"), t.dot),
                ] {
                    let y = origin.y + height - 31. * z;
                    right(ui, pos2(x, y), name, 12. * z, t.muted);
                    x -= 60. * z;
                    edge(pos2(x, y), pos2(x - 16. * z, y), color);
                    x -= 34. * z;
                }
                ui.allocate_space(vec2(width, height));
            });
        });
        let q = r.left_bottom() + vec2(30., -37.);
        t.icon(ui, "MousePointer2", q, 17., t.muted);
        let summary = if let Some(route) = routes.iter().find(|r| r.address == self.selected) {
            format!(
                "{}  ·  {}   {} ms",
                route.address,
                route.path,
                route.latency_ms.map_or("—".into(), |n| format!("{n:.1}"))
            )
        } else {
            t.t(
                "选择设备，查看从本机到它的路径",
                "Select a device to see its route",
            )
            .to_string()
        };
        clipped(
            ui,
            rect(q.x + 20., q.y - 13., w * 0.5, 26.),
            &summary,
            13.,
            t.muted,
            false,
        );
        if !idle.is_empty() {
            let names = format!("{}    {}", t.t("离线", "Offline"), idle.join("  ·  "));
            let len = width(ui, &names, 13.).min(w * 0.4);
            let start = r.right() - 22. - len;
            dot(ui, pos2(start - 14., q.y), 3.5, t.outline);
            clipped(
                ui,
                rect(start, q.y - 13., len + 1., 26.),
                &names,
                13.,
                t.text,
                false,
            );
        }
        let r = rect(p.x, p.y + 501., w, 88.);
        panel(ui, r, 13, t.paper, t.line);
        let q = r.left_center() + vec2(40., 0.);
        fill(ui, Rect::from_center_size(q, Vec2::splat(38.)), 10, t.hover);
        t.icon(ui, "Network", q, 20., t.text);
        label(
            ui,
            q + vec2(41., -13.),
            t.t("本机组网 IPv4", "Local IPv4"),
            13.,
            t.muted,
        );
        mono(ui, q + vec2(41., 12.), ip, 16., t.ink);
        let mode = s
            .snapshot
            .peers
            .iter()
            .find(|v| v.address == *ip)
            .map(|v| v.address_mode.as_str());
        let badge = if mode == Some("manual") {
            t.t("手动指定", "Manual")
        } else {
            t.t("自动分配", "Automatic")
        };
        let badge_p = q + vec2(56. + ip.len() as f32 * 9. + 36., 12.);
        fill(
            ui,
            Rect::from_center_size(badge_p, vec2(78., 25.)),
            6,
            t.hover,
        );
        center(ui, badge_p, badge, 12., t.muted);
        if t.button(
            ui,
            rect(r.right() - 252., q.y - 18., 116., 36.),
            "",
            t.t("整网地址规划", "Address plan"),
            false,
        ) {
            self.dialog = Some(Dialog::Plan);
        }
        if t.button(
            ui,
            rect(r.right() - 126., q.y - 18., 105., 36.),
            "",
            t.t("修改本机 IP", "Change IP"),
            false,
        ) {
            self.dialog = Some(Dialog::Address(ip.clone(), false));
        }
        589.
    }
}
