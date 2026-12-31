use super::*;

const PLACE_HEIGHT: f32 = 30.;
const ADDRESS: &str = "file-address";
const MAX_FAVORITES: usize = 512;

#[derive(Default)]
pub(super) struct Navigation {
    current: Option<String>,
    history: Vec<String>,
    going_back: bool,
    edit: String,
    menu: bool,
    favorites: Vec<String>,
}
impl Navigation {
    pub fn set_favorites(&mut self, favorites: Vec<String>) {
        let mut seen = std::collections::HashSet::new();
        self.favorites = favorites
            .into_iter()
            .filter(|path| !path.is_empty() && seen.insert(path.to_ascii_lowercase()))
            .take(MAX_FAVORITES)
            .collect();
    }

    pub fn favorites(&self) -> &[String] {
        &self.favorites
    }

    pub fn sync(&mut self, path: &str) {
        if let Some(last) = self.current.replace(path.to_owned())
            && last != path
        {
            if self.going_back && self.history.last().is_some_and(|p| p == path) {
                self.history.pop();
            } else {
                if self.history.len() == 100 {
                    self.history.remove(0);
                }
                self.history.push(last);
            }
        }
        self.going_back = false;
        self.edit = path.to_owned();
        self.menu = false;
    }

    pub fn active(&self, ctx: &Context) -> bool {
        self.menu || ctx.memory(|m| m.has_focus(Id::new(ADDRESS)))
    }

    pub fn dismiss(&mut self, ctx: &Context) {
        self.menu = false;
        ctx.memory_mut(|m| m.surrender_focus(Id::new(ADDRESS)));
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        r: Rect,
        model: &mut Model,
        blocked: bool,
    ) -> bool {
        fill(ui, r, 0, t.shade(0xf8fafc, 0x282b2f));
        line(ui, r.left_bottom(), r.right_bottom(), t.line);
        let allow = model.connected && !model.busy() && !blocked;
        if !allow || !ui.input(|i| i.focused) {
            self.menu = false
        }
        if !model.busy() {
            self.going_back = false
        }
        let p = r.left_center();
        let mut action = None;
        let mut new = false;
        let (back, up, refresh, focus) = ui.input(|i| {
            (
                i.modifiers.alt && i.key_pressed(Key::ArrowLeft),
                i.modifiers.alt && i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::F5),
                i.modifiers.command && i.key_pressed(Key::L),
            )
        });
        let folder = allow && !model.path.is_empty();
        let has_back = allow && !self.history.is_empty();
        for (x, icon, tip, enabled) in [
            (
                28.,
                "ArrowLeft",
                t.t("后退 (Alt + ←)", "Back (Alt + ←)"),
                has_back,
            ),
            (
                68.,
                "ArrowUp",
                t.t("上一级 (Alt + ↑)", "Up (Alt + ↑)"),
                folder,
            ),
            (108., "RefreshCw", t.t("刷新 (F5)", "Refresh (F5)"), allow),
            (160., "FolderPlus", t.t("新建文件夹", "New folder"), folder),
        ] {
            let at = p + vec2(x, 0.);
            let hit = Rect::from_center_size(at, vec2(34., 33.));
            let response = ui.interact(
                hit,
                ui.id().with(("tool", icon)),
                if enabled {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            if enabled && response.hovered() {
                fill(ui, hit, 5, t.hover)
            }
            t.icon(
                ui,
                icon,
                at,
                if icon == "FolderPlus" { 21. } else { 20. },
                if enabled {
                    t.text
                } else {
                    t.hint.gamma_multiply(0.6)
                },
            );
            if enabled && response.on_hover_text(tip).clicked() {
                match icon {
                    "ArrowLeft" => self.going_back = true,
                    "ArrowUp" => action = Some(parent(&model.path)),
                    "RefreshCw" => action = Some(model.path.clone()),
                    _ => new = true,
                }
            }
        }
        line(ui, p + vec2(134., -11.), p + vec2(134., 11.), t.line);
        if has_back && (back || self.going_back) {
            self.going_back = true;
            action = self.history.last().cloned();
        } else if folder && up {
            action = Some(parent(&model.path));
        } else if allow && refresh {
            action = Some(model.path.clone());
        }
        let bar = Rect::from_center_size(
            pos2((r.left() + 192. + r.right() - 16.) * 0.5, p.y),
            vec2(r.width() - 208., 36.),
        );
        panel(ui, bar, 5, t.elev, t.outline);
        let pc = t.t("此电脑", "This PC");
        let current = if model.path.is_empty() {
            pc
        } else {
            &model.path
        };
        let glyph = if model.path.is_empty() {
            Icon::Computer
        } else {
            model
                .places
                .iter()
                .find(|e| e.path.eq_ignore_ascii_case(&model.path))
                .map(location_icon)
                .unwrap_or(Icon::Folder)
        };
        glyph.paint(ui, bar.left_center() + vec2(21., 0.), 19.);
        let id = Id::new(ADDRESS);
        let star = bar
            .shrink(3.)
            .with_min_x(bar.right() - 70.)
            .with_max_x(bar.right() - 38.);
        let text = bar.shrink2(vec2(38., 2.)).with_max_x(star.left() - 3.);
        if !ui.memory(|m| m.has_focus(id)) {
            self.edit.clone_from(&model.path);
            if self.edit.is_empty() {
                self.edit.push_str(pc)
            }
        }
        let response = ui.put(
            text,
            TextEdit::singleline(&mut self.edit)
                .id(id)
                .interactive(allow)
                .margin(Margin::ZERO)
                .desired_width(text.width())
                .vertical_align(Align::Center)
                .font(FontId::proportional(15.))
                .text_color(t.ink)
                .frame(false),
        );
        if allow && focus {
            response.request_focus()
        }
        if response.gained_focus() || allow && focus {
            self.menu = false;
            if let Some(mut state) = TextEdit::load_state(ui.ctx(), id) {
                use egui::text::{CCursor, CCursorRange};
                state.cursor.set_char_range(Some(CCursorRange::two(
                    CCursor::new(0),
                    CCursor::new(self.edit.chars().count()),
                )));
                state.store(ui.ctx(), id);
            }
        }
        if response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && allow {
            let entered = self.edit.trim();
            action = Some(
                if entered == pc || entered.eq_ignore_ascii_case("This PC") || entered == "此电脑"
                {
                    String::new()
                } else if let Some(e) = model
                    .places
                    .iter()
                    .find(|e| location_name(t, e).eq_ignore_ascii_case(entered))
                {
                    e.path.clone()
                } else {
                    entered.to_owned()
                },
            );
            self.edit = current.to_owned();
        }
        if !response.has_focus() && width(ui, current, 15.) > text.width() {
            response.clone().on_hover_text(current);
        }
        let saved = self
            .favorites
            .iter()
            .position(|p| p.eq_ignore_ascii_case(&model.path));
        if favorite_button(ui, t, star, &model.path, saved.is_some(), folder) {
            self.dismiss(ui.ctx());
            if let Some(index) = saved {
                self.favorites.remove(index);
            } else if self.favorites.len() < MAX_FAVORITES {
                self.favorites.insert(0, model.path.clone());
            } else {
                model.message = t.t("收藏夹已满", "Favorites are full").into();
            }
        }
        let toggle = bar.shrink(3.).with_min_x(bar.right() - 36.);
        let arrow = ui.interact(
            toggle,
            ui.id().with("file-places"),
            if allow {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if allow && arrow.clicked() {
            self.menu = !self.menu
        }
        if self.menu || arrow.hovered() && allow {
            fill(ui, toggle, 4, t.hover)
        }
        chevron(ui, toggle.center(), self.menu, t.text);
        if response.has_focus() || self.menu {
            fill(ui, bar.with_min_y(bar.bottom() - 2.), 1, t.blue);
        }
        let max_height = ui.ctx().content_rect().bottom() - bar.bottom() - 24.;
        let menu_width = (r.width() * 0.52 - 12.).clamp(290., 520.);
        let popup = Popup::from_response(&arrow)
            .anchor(bar)
            .open_bool(&mut self.menu)
            .align(RectAlign::BOTTOM_END)
            .align_alternatives(&[])
            .gap(2.)
            .width(menu_width)
            .frame(
                Frame::popup(ui.style())
                    .inner_margin(5)
                    .corner_radius(7)
                    .fill(t.shade(0xfafbfc, 0x2c2e32))
                    .stroke(Stroke::new(1., t.line))
                    .shadow(epaint::Shadow {
                        offset: [0, 5],
                        blur: 17,
                        spread: 0,
                        color: Color32::from_black_alpha(42),
                    }),
            );
        let mut remove = None;
        popup.show(|ui| {
            ui.set_width(menu_width - 12.);
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let mut scroll = ScrollArea::vertical()
                .id_salt("quick-locations")
                .max_height(max_height.max(60.));
            if arrow.clicked() {
                scroll = scroll.vertical_scroll_offset(0.);
            }
            scroll.show(ui, |ui| {
                for (index, path) in self.favorites.iter().enumerate() {
                    let row = place_rect(ui);
                    if !ui.is_rect_visible(row) {
                        continue;
                    }
                    let star = row.with_min_x(row.right() - 34.);
                    if favorite_button(ui, t, star, path, true, true) {
                        remove = Some(index);
                    }
                    let place = model
                        .places
                        .iter()
                        .find(|p| p.path.eq_ignore_ascii_case(path));
                    let icon = place.map(location_icon).unwrap_or(Icon::Folder);
                    let name = place.map_or(path.as_str(), |p| location_name(t, p));
                    if place_row(
                        ui,
                        t,
                        row.with_max_x(star.left()),
                        icon,
                        name,
                        path,
                        path.eq_ignore_ascii_case(&model.path),
                    ) {
                        action = Some(path.clone());
                    }
                }
                if !self.favorites.is_empty() {
                    separator(ui, t);
                }
                let row = place_rect(ui);
                if place_row(ui, t, row, Icon::Computer, pc, "", model.path.is_empty()) {
                    action = Some(String::new());
                }
                let mut folders = false;
                for place in &model.places {
                    if self
                        .favorites
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&place.path))
                    {
                        continue;
                    }
                    if !folders && place.kind != PlaceKind::Drive {
                        folders = true;
                        separator(ui, t);
                    }
                    let row = place_rect(ui);
                    if place_row(
                        ui,
                        t,
                        row,
                        location_icon(place),
                        location_name(t, place),
                        &place.path,
                        place.path.eq_ignore_ascii_case(&model.path),
                    ) {
                        action = Some(place.path.clone());
                    }
                }
            });
        });
        if let Some(index) = remove {
            self.favorites.remove(index);
        }
        if let Some(path) = action {
            self.dismiss(ui.ctx());
            model.list(path);
        }
        new
    }
}

fn favorite_button(ui: &mut Ui, t: Theme, r: Rect, path: &str, saved: bool, enabled: bool) -> bool {
    let color = if enabled {
        t.shade(0xedae00, 0xffca33)
    } else {
        t.hint.gamma_multiply(0.6)
    };
    let response = ui.interact(
        r,
        ui.id().with(("favorite", path)),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    if enabled && (response.hovered() || response.has_focus()) {
        fill(ui, r, 4, t.hover);
    }
    t.icon(
        ui,
        if saved { "StarFilled" } else { "Star" },
        r.center(),
        19.,
        color,
    );
    let tip = if saved {
        t.t("取消收藏", "Remove from favorites")
    } else {
        t.t("收藏当前目录", "Add folder to favorites")
    };
    enabled && response.on_hover_text(tip).clicked()
}

fn separator(ui: &mut Ui, t: Theme) {
    let (gap, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.), Sense::hover());
    line(
        ui,
        gap.left_center() + vec2(6., 0.),
        gap.right_center() - vec2(6., 0.),
        t.line,
    );
}

fn place_rect(ui: &mut Ui) -> Rect {
    ui.allocate_space(vec2(ui.available_width(), PLACE_HEIGHT))
        .1
}

fn place_row(
    ui: &mut Ui,
    t: Theme,
    r: Rect,
    icon: Icon,
    name: &str,
    path: &str,
    current: bool,
) -> bool {
    let res = ui.interact(r, ui.id().with(("place", path, name)), Sense::click());
    if current || res.hovered() || res.has_focus() {
        fill(ui, r, 4, if current { highlight(t) } else { t.hover });
    }
    let p = r.left_center();
    if current {
        t.icon(ui, "Check", p + vec2(18., 0.), 16., t.blue)
    }
    icon.paint(ui, p + vec2(46., 0.), 18.);
    let text = r.with_min_x(p.x + 67.).with_max_x(r.right() - 7.);
    let short;
    let name = if name == path
        && width(ui, name, 14.) > text.width()
        && let Some((_, folder)) = path.rsplit_once('\\')
        && let Some(root) = path.get(..3)
    {
        short = format!("{root}…\\{folder}");
        &short
    } else {
        name
    };
    clipped(ui, text, name, 14., t.ink, false);
    let clicked = res.clicked();
    if !path.is_empty() {
        res.on_hover_text(path);
    }
    clicked
}

pub(super) fn chevron(ui: &Ui, p: Pos2, up: bool, c: Color32) {
    let dy = if up { 2.5 } else { -2.5 };
    ui.painter().add(Shape::line(
        vec![p + vec2(-5., dy), p + vec2(0., -dy), p + vec2(5., dy)],
        Stroke::new(1.35, c),
    ));
}
