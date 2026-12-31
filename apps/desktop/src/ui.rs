use crate::*;
use std::collections::HashMap;
pub fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(x, y), vec2(w, h))
}
pub fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}
pub const WHITE: Color32 = Color32::WHITE;
pub fn uv() -> Rect {
    rect(0., 0., 1., 1.)
}
pub fn fonts(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    let dir = std::path::PathBuf::from(
        std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
    )
    .join("Fonts");
    let bold = FontFamily::Name("bold".into());
    defs.families.insert(
        bold.clone(),
        defs.families[&FontFamily::Proportional].clone(),
    );
    for (group, names) in [
        (FontFamily::Proportional, ["segoeui.ttf", "msyh.ttc"]),
        (bold, ["segoeuib.ttf", "msyhbd.ttc"]),
        (FontFamily::Monospace, ["consola.ttf", "msyh.ttc"]),
    ] {
        for name in names.into_iter().rev() {
            let preferred: &[&str] = match name {
                "msyh.ttc" => &[
                    "NotoSansSC-Regular.ttf",
                    "NotoSansSC-Regular.otf",
                    "NotoSansCJKsc-Regular.otf",
                ],
                "msyhbd.ttc" => &[
                    "NotoSansSC-Bold.ttf",
                    "NotoSansSC-Bold.otf",
                    "NotoSansCJKsc-Bold.otf",
                ],
                _ => &[],
            };
            let data = preferred
                .iter()
                .find_map(|n| std::fs::read(dir.join(n)).ok())
                .map(Ok)
                .unwrap_or_else(|| std::fs::read(dir.join(name)));
            if let Ok(bytes) = data {
                defs.font_data
                    .entry(name.into())
                    .or_insert_with(|| FontData::from_owned(bytes).into());
                defs.families
                    .get_mut(&group)
                    .unwrap()
                    .insert(0, name.into());
            }
        }
    }
    ctx.set_fonts(defs);
}
pub fn icon_image() -> IconData {
    let data = include_bytes!("../../../assets/figma/51da87584a5214cc.svg");
    let map = raster(data, 128);
    let (width, height) = (map.width(), map.height());
    IconData {
        width,
        height,
        rgba: map.take(),
    }
}
pub(crate) fn raster(data: &[u8], width: u32) -> resvg::tiny_skia::Pixmap {
    use resvg::{
        tiny_skia::{Pixmap, Transform},
        usvg,
    };
    let tree = usvg::Tree::from_data(data, &usvg::Options::default()).expect("embedded MIXR SVG");
    let scale = width as f32 / tree.size().width();
    let mut pixmap = Pixmap::new(width, (tree.size().height() * scale).ceil() as u32).unwrap();
    resvg::render(
        &tree,
        Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap
}
pub struct Art {
    textures: HashMap<&'static str, TextureHandle>,
}
impl Art {
    pub fn new(ctx: &Context) -> Self {
        let mut textures = HashMap::new();
        for &(id, bytes) in catalog::GLYPHS {
            let full = id.starts_with("Lockup") || id == "Mark" || id == "Inverse";
            let mut svg = raster(bytes, if full { 412 } else { 64 });
            if !full {
                for rgba in svg.data_mut().chunks_exact_mut(4) {
                    rgba[..3].fill(255);
                }
            }
            let size = [svg.width() as usize, svg.height() as usize];
            let data = if full {
                ColorImage::from_rgba_premultiplied(size, svg.data())
            } else {
                ColorImage::from_rgba_unmultiplied(size, svg.data())
            };
            textures.insert(id, ctx.load_texture(id, data, TextureOptions::LINEAR));
        }
        for (id, data) in [
            (
                "notebook",
                include_bytes!("../../../assets/figma/ee8477bd015ade6f.png").as_slice(),
            ),
            (
                "desktop",
                include_bytes!("../../../assets/figma/3840c69c3c0deb04.png").as_slice(),
            ),
        ] {
            let img = image::load_from_memory(data)
                .unwrap()
                .thumbnail(620, 420)
                .into_rgba8();
            textures.insert(
                id,
                ctx.load_texture(
                    id,
                    ColorImage::from_rgba_unmultiplied(
                        [img.width() as usize, img.height() as usize],
                        &img,
                    ),
                    TextureOptions::LINEAR,
                ),
            );
        }
        Self { textures }
    }
    pub fn image(&self, ui: &Ui, id: &str, at: Pos2, max: Vec2, tint: Color32) {
        let Some(tex) = self.textures.get(id) else {
            debug_assert!(false, "Missing desktop glyph {id}");
            return;
        };
        let size = tex.size_vec2();
        let scale = (max.x / size.x).min(max.y / size.y);
        ui.painter().image(
            tex.id(),
            Rect::from_center_size(at, size * scale),
            uv(),
            tint,
        );
    }
}
#[derive(Clone, Copy)]
pub struct Theme<'a> {
    pub en: bool,
    pub dark: bool,
    pub art: &'a Art,
    pub paper: Color32,
    pub rail: Color32,
    pub panel: Color32,
    pub elev: Color32,
    pub ink: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub hint: Color32,
    pub line: Color32,
    pub outline: Color32,
    pub hover: Color32,
    pub soft: Color32,
    pub primary: Color32,
    pub on: Color32,
    pub green: Color32,
    pub dot: Color32,
    pub blue: Color32,
    pub purple: Color32,
    pub danger: Color32,
}
impl<'a> Theme<'a> {
    pub fn new(art: &'a Art, dark: bool, en: bool) -> Self {
        let c = |a, b| rgb(if dark { b } else { a });
        Self {
            en,
            dark,
            art,
            paper: c(0xffffff, 0x1b1d22),
            rail: c(0xf6f7f9, 0x14161a),
            panel: c(0xfafbfc, 0x22252b),
            elev: c(0xffffff, 0x25282f),
            ink: c(0x171a20, 0xf7f8fa),
            text: c(0x414854, 0xd8dce5),
            muted: c(0x677180, 0xa4adbd),
            hint: c(0x8792a2, 0x8a94a6),
            line: c(0xe3e7ed, 0x343842),
            outline: c(0xd5dae2, 0x484e59),
            hover: c(0xeff2f6, 0x2c3038),
            soft: c(0xffeee7, 0x40261e),
            primary: c(0xdf3c12, 0xff7853),
            on: c(0xffffff, 0x221814),
            green: c(0x117954, 0x5de1ac),
            dot: c(0x16af78, 0x49dba3),
            blue: c(0x2a6fc2, 0x83bbfb),
            purple: c(0x7454ba, 0xc3a5ff),
            danger: c(0xc42b38, 0xff8691),
        }
    }
    pub fn t<'s>(&self, zh: &'s str, en: &'s str) -> &'s str {
        if self.en { en } else { zh }
    }
    pub fn shade(&self, light: u32, dark: u32) -> Color32 {
        rgb(if self.dark { dark } else { light })
    }
    pub fn icon(&self, ui: &Ui, id: &str, p: Pos2, size: f32, tint: Color32) {
        self.art.image(ui, id, p, Vec2::splat(size), tint);
    }
    pub fn logo(&self, ui: &Ui, p: Pos2, compact: bool) {
        let id = if compact {
            "Mark"
        } else if self.dark {
            "Inverse"
        } else {
            "Lockup"
        };
        self.art.image(
            ui,
            id,
            p,
            vec2(if compact { 28. } else { 103. }, 28.),
            WHITE,
        );
    }
    pub fn button(&self, ui: &mut Ui, r: Rect, id: &str, label: &str, primary: bool) -> bool {
        let res = touch(ui, r);
        let bg = if primary {
            if res.hovered() {
                rgb(0xf44317)
            } else {
                self.primary
            }
        } else if res.hovered() {
            self.hover
        } else {
            self.elev
        };
        let fg = if primary { self.on } else { self.text };
        shadow(ui, r, 8, 1);
        panel(
            ui,
            r,
            8,
            bg,
            if primary {
                bg
            } else if res.has_focus() {
                self.primary
            } else {
                self.line
            },
        );
        let sign = if id == "ArrowRight" { -1. } else { 1. };
        let gap = if id.is_empty() { 0. } else { 23. * sign };
        let w = if label.is_empty() {
            0.
        } else {
            width(ui, label, 14.)
        };
        if !id.is_empty() {
            self.icon(
                ui,
                id,
                r.center()
                    - vec2(
                        if label.is_empty() {
                            0.
                        } else {
                            (w + 7.) * sign / 2.
                        },
                        0.,
                    ),
                17.,
                fg,
            );
        }
        if !label.is_empty() {
            center(ui, r.center() + vec2(gap / 2., 0.), label, 14., fg);
        }
        res.clicked()
    }
    pub fn quiet(&self, ui: &mut Ui, at: Pos2, name: &str, size: f32, tip: &str) -> bool {
        let r = Rect::from_center_size(at, Vec2::splat(size + 14.));
        let res = touch(ui, r);
        if res.hovered() || res.has_focus() {
            fill(ui, r, 6, self.hover);
        }
        self.icon(ui, name, at, size, self.text);
        res.on_hover_text(tip).clicked()
    }
    pub fn switch(&self, ui: &mut Ui, at: Pos2, on: bool) -> bool {
        let r = Rect::from_center_size(at, vec2(40., 24.));
        let res = touch(ui, r);
        fill(ui, r, 12, if on { self.primary } else { self.outline });
        dot(ui, at + vec2(if on { 8. } else { -8. }, 0.), 9., WHITE);
        res.clicked()
    }
}
pub fn touch(ui: &mut Ui, r: Rect) -> Response {
    let id = ui.next_auto_id();
    ui.skip_ahead_auto_ids(1);
    ui.interact(r, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand)
}
pub fn fill(ui: &Ui, r: Rect, round: u8, color: Color32) {
    ui.painter().rect_filled(r, round, color);
}
pub fn panel(ui: &Ui, r: Rect, round: u8, color: Color32, border: Color32) {
    ui.painter()
        .rect(r, round, color, Stroke::new(1., border), StrokeKind::Inside);
}
pub fn shadow(ui: &Ui, r: Rect, corner: u8, depth: u8) {
    let sh = epaint::Shadow {
        offset: [0, depth as i8],
        blur: depth * 3,
        spread: 0,
        color: Color32::from_black_alpha(20),
    };
    ui.painter().add(sh.as_shape(r, corner));
}
pub fn dot(ui: &Ui, p: Pos2, r: f32, c: Color32) {
    ui.painter().circle_filled(p, r, c);
}
pub fn line(ui: &Ui, a: Pos2, b: Pos2, c: Color32) {
    ui.painter().line_segment([a, b], Stroke::new(1., c));
}
pub fn label(ui: &Ui, p: Pos2, s: impl ToString, size: f32, c: Color32) {
    ui.painter()
        .text(p, Align2::LEFT_CENTER, s, FontId::proportional(size), c);
}
pub fn center(ui: &Ui, p: Pos2, s: impl ToString, size: f32, c: Color32) {
    ui.painter()
        .text(p, Align2::CENTER_CENTER, s, FontId::proportional(size), c);
}
pub fn right(ui: &Ui, p: Pos2, s: impl ToString, size: f32, c: Color32) {
    ui.painter()
        .text(p, Align2::RIGHT_CENTER, s, FontId::proportional(size), c);
}
pub fn width(ui: &Ui, s: &str, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(s.to_owned(), FontId::proportional(size), WHITE)
        .size()
        .x
}
pub fn bold(ui: &Ui, p: Pos2, s: impl ToString, size: f32, c: Color32) {
    ui.painter().text(
        p,
        Align2::LEFT_CENTER,
        s,
        FontId::new(size, FontFamily::Name("bold".into())),
        c,
    );
}
pub fn mono(ui: &Ui, p: Pos2, s: impl ToString, size: f32, c: Color32) {
    ui.painter()
        .text(p, Align2::LEFT_CENTER, s, FontId::monospace(size), c);
}
pub fn clipped(ui: &Ui, r: Rect, s: &str, size: f32, c: Color32, strong: bool) {
    let font = if strong {
        FontId::new(size, FontFamily::Name("bold".into()))
    } else {
        FontId::proportional(size)
    };
    let mut job = egui::text::LayoutJob::simple_singleline(s.replace(['\r', '\n'], " "), font, c);
    job.wrap.max_width = r.width().max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    ui.painter().with_clip_rect(r).galley(
        r.left_center() - vec2(0., galley.size().y / 2.),
        galley,
        c,
    );
}
pub fn caption(ui: &mut Ui, t: Theme, r: Rect) {
    let max = ui.input(|i| i.viewport().maximized.unwrap_or(false));
    let drag = ui.interact(
        r.shrink2(vec2(0., 3.)).with_max_x(r.right() - 132.),
        ui.id().with("drag-window"),
        Sense::click_and_drag(),
    );
    if drag.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if drag.double_clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!max));
    }
    for (i, (glyph, cmd)) in [
        ("X", ViewportCommand::Close),
        ("Square", ViewportCommand::Maximized(!max)),
        ("Minus", ViewportCommand::Minimized(true)),
    ]
    .into_iter()
    .enumerate()
    {
        let area = Rect::from_center_size(
            r.right_center() - vec2(22. + 44. * i as f32, 0.),
            vec2(44., r.height()),
        );
        let res = touch(ui, area);
        if res.hovered() {
            fill(ui, area, 0, if i == 0 { t.danger } else { t.hover });
        }
        t.icon(
            ui,
            glyph,
            area.center(),
            16.,
            if i == 0 && res.hovered() {
                WHITE
            } else {
                t.text
            },
        );
        if res.clicked() {
            ui.ctx().send_viewport_cmd(cmd);
        }
    }
}
pub fn resize(ui: &mut Ui) {
    if ui.input(|i| {
        i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)
    }) {
        return;
    }
    let bounds = ui.ctx().content_rect();
    let Some(p) = ui.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let (x, y) = (
        (p.x < 5., p.x > bounds.max.x - 5.),
        (p.y < 5., p.y > bounds.max.y - 5.),
    );
    use egui::ResizeDirection::*;
    let (dir, cursor) = match (x, y) {
        ((true, _), (true, _)) => (NorthWest, CursorIcon::ResizeNwSe),
        ((_, true), (true, _)) => (NorthEast, CursorIcon::ResizeNeSw),
        ((true, _), (_, true)) => (SouthWest, CursorIcon::ResizeNeSw),
        ((_, true), (_, true)) => (SouthEast, CursorIcon::ResizeNwSe),
        ((true, _), _) => (West, CursorIcon::ResizeHorizontal),
        ((_, true), _) => (East, CursorIcon::ResizeHorizontal),
        (_, (true, _)) => (North, CursorIcon::ResizeVertical),
        (_, (_, true)) => (South, CursorIcon::ResizeVertical),
        _ => return,
    };
    ui.ctx().set_cursor_icon(cursor);
    if ui.input(|i| i.pointer.primary_pressed()) {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::BeginResize(dir));
    }
}
