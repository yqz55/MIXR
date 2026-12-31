//! Compact, passive in-session statistics. Geometry also drives native video clipping.
use super::*;

pub(super) const CORNER: u8 = 3;
const PANEL: Vec2 = Vec2::new(62., 86.);
const SLOW_FRAME_MS: u32 = 100;

pub(super) fn hud_rect(area: Rect) -> Rect {
    let size = PANEL.min(area.size().max(Vec2::ZERO));
    let origin = (area.max - size - vec2(12., 44.)).max(area.min);
    Rect::from_min_size(origin, size)
}

fn transport(datagram: Option<bool>, route: Option<&Route>) -> String {
    let medium = match datagram {
        Some(true) => "UDP",
        Some(false) => "TCP",
        None => "—",
    };
    match route.map(|r| r.path.as_str()) {
        Some("direct") => format!("{medium} direct"),
        Some("relay") => format!("{medium} relay"),
        _ => medium.to_owned(),
    }
}

fn rate(mbps: Option<f64>) -> String {
    match mbps {
        Some(v) if (0.0..1.0).contains(&v) => format!("{:.1} Kbps", v * 1000.),
        Some(v) if v.is_finite() && v >= 1. => format!("{v:.1} Mbps"),
        _ => "— Mbps".into(),
    }
}

fn loss(value: Option<f64>) -> String {
    value
        .filter(|v| (0.0..=1.0).contains(v))
        .map_or_else(|| "— loss".into(), |v| format!("{:.1}% loss", v * 100.))
}

fn millis(value: Option<u32>) -> String {
    value.map_or_else(|| "— ms".into(), |v| format!("{v} ms"))
}

impl Tab {
    pub(super) fn hud(&self, ui: &Ui, _t: Theme, s: &Store, area: Rect) -> Rect {
        let r = hud_rect(area);
        let route = s.route(&self.device);
        let target = format!("{} Mbps", self.device.bitrate as f64 / 1000.);
        let lines = if s.preview {
            [
                "00:08:02".into(),
                transport(Some(true), route),
                "30 fps".into(),
                "2.0 Mbps".into(),
                "16 ms".into(),
                "33 ms frm.".into(),
                "0.0% loss".into(),
                target,
            ]
        } else {
            let drop_rate = match self.datagram {
                Some(true) => self.video_loss,
                Some(false) => route.and_then(|r| r.loss),
                None => None,
            };
            [
                workbench::elapsed(self.started.elapsed().as_secs()),
                transport(self.datagram, route),
                if self.fps == 0 && self.datagram.is_none() {
                    "— fps".to_owned()
                } else {
                    format!("{} fps", self.fps)
                },
                rate(self.bitrate),
                millis(self.latency.back().copied()),
                format!("{} frm.", millis(self.frame_ms)),
                loss(drop_rate),
                target,
            ]
        };
        fill(
            ui,
            r,
            CORNER,
            Color32::from_rgba_unmultiplied(82, 82, 82, 166),
        );
        let painter = ui.painter().with_clip_rect(r);
        for (i, value) in lines.into_iter().enumerate() {
            let color = if i == 5 && self.frame_ms.is_some_and(|ms| ms > SLOW_FRAME_MS) {
                rgb(0xff625a)
            } else {
                rgb(0xf4f4f4)
            };
            let mut size = 9.;
            let mut text = painter.layout_no_wrap(value.clone(), FontId::monospace(size), color);
            if text.size().x > PANEL.x - 6. {
                size *= (PANEL.x - 6.) / text.size().x;
                text = painter.layout_no_wrap(value, FontId::monospace(size), color);
            }
            let center = r.min + vec2(3., 8. + 10. * i as f32);
            painter.galley(center - vec2(0., text.size().y * 0.5), text, color);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_is_inset_from_visible_picture_bottom_right() {
        let area = rect(18., 42., 1280., 720.);
        let r = hud_rect(area);
        assert_eq!(r.size(), vec2(62., 86.));
        assert_eq!(area.max - r.max, vec2(12., 44.));
        for small in [rect(3., 1., 64., 89.), rect(12., 27., 51., 39.)] {
            assert!(small.contains_rect(hud_rect(small)));
        }
    }

    #[test]
    fn media_transport_and_route_are_independent() {
        let mut route = Route {
            path: "relay".into(),
            ..Default::default()
        };
        assert_eq!(transport(Some(true), Some(&route)), "UDP relay");
        route.path = "direct".into();
        assert_eq!(transport(Some(false), Some(&route)), "TCP direct");
        assert_eq!(transport(None, None), "—");
        assert_eq!(rate(Some(0.2172)), "217.2 Kbps");
        assert_eq!(rate(Some(2.)), "2.0 Mbps");
        assert_eq!(rate(None), "— Mbps");
        assert_eq!(loss(Some(0.012)), "1.2% loss");
        assert_eq!(loss(None), "— loss");
        assert_eq!(millis(Some(225)), "225 ms");
    }
}
