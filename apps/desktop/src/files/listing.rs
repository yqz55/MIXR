use super::*;
use std::collections::HashSet;

const ROW: f32 = 33.;
const HEADER: f32 = 34.;
const HANDLE: f32 = 5.;
pub(super) const DEFAULT_COLUMNS: [f32; 3] = [0.48, 0.70, 0.87];

pub(super) fn valid_columns([a, b, c]: [f32; 3]) -> bool {
    0. < a && a < b && b < c && c < 1.
}

pub(super) enum Open {
    Folder(String),
    Download,
    Action(Action),
}

#[derive(Default)]
pub(super) struct Listing {
    selected: HashSet<String>,
    anchor: Option<usize>,
    last_click: Option<(usize, f64)>,
    sort: usize,
    reverse: bool,
    columns: Option<[f32; 3]>,
    new_folder: Option<String>,
    focus_new: bool,
}

impl Listing {
    pub fn columns(&self) -> [f32; 3] {
        self.columns.unwrap_or(DEFAULT_COLUMNS)
    }

    pub fn set_columns(&mut self, columns: [f32; 3]) {
        self.columns = valid_columns(columns).then_some(columns);
    }

    fn header_columns(&mut self, ui: &mut Ui, t: Theme, r: Rect, header: Rect) -> [f32; 5] {
        let mut cols = [header.left() + 40., 0., 0., 0., header.right() - 11.];
        // A narrower window may temporarily constrain the saved proportions.
        let min = [100., 128., 76., 84.];
        for (i, fraction) in self.columns().into_iter().enumerate() {
            let last = cols[4] - min[i + 1..].iter().sum::<f32>();
            cols[i + 1] = (r.left() + r.width() * fraction)
                .max(cols[i] + min[i])
                .min(last);
        }
        for i in 1..4 {
            let handle = header
                .with_min_x(cols[i] - HANDLE)
                .with_max_x(cols[i] + HANDLE);
            let drag = ui
                .interact(handle, ui.id().with(("column", i)), Sense::click_and_drag())
                .on_hover_and_drag_cursor(CursorIcon::ResizeHorizontal);
            if (drag.dragged_by(PointerButton::Primary)
                || drag.drag_stopped_by(PointerButton::Primary))
                && let Some(p) = drag.interact_pointer_pos()
            {
                cols[i] = p.x.max(cols[i - 1] + min[i - 1]).min(cols[i + 1] - min[i]);
                self.set_columns([cols[1], cols[2], cols[3]].map(|x| (x - r.left()) / r.width()));
            }
            let color = if drag.hovered() || drag.dragged() {
                t.blue
            } else {
                t.line
            };
            let p = pos2(cols[i], header.center().y);
            line(ui, p - vec2(0., 9.), p + vec2(0., 9.), color);
        }
        cols
    }

    pub fn reset(&mut self, rows: &mut [Entry]) {
        self.selected.clear();
        self.last_click = None;
        self.anchor = None;
        self.new_folder = None;
        self.sort_rows(rows);
    }

    pub fn count(&self) -> usize {
        self.selected.len()
    }

    pub fn selected_rows(&self, rows: &[Entry]) -> Vec<Entry> {
        rows.iter()
            .filter(|r| self.selected.contains(&r.name))
            .cloned()
            .collect()
    }

    fn sort_rows(&self, rows: &mut [Entry]) {
        // Keep folders first in both directions. Compute case-folded keys once per listing.
        rows.sort_by_cached_key(|r| {
            let number = match self.sort {
                1 => r.modified,
                3 => r.bytes,
                _ => 0,
            };
            let kind = if self.sort == 2 {
                extension(&r.name)
            } else {
                String::new()
            };
            (!r.folder, number, kind, r.name.to_lowercase())
        });
        if self.reverse {
            let mid = rows.partition_point(|r| r.folder);
            rows[..mid].reverse();
            rows[mid..].reverse();
        }
    }

    // egui counts consecutive clicks across the entire window. A click in
    // the address menu or on a different row must never open this item.
    fn double_click(&mut self, index: usize, now: f64) -> bool {
        let delay = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }
            as f64
            / 1000.;
        if let Some((prev, when)) = self.last_click.take()
            && prev == index
            && now - when <= delay
        {
            true
        } else {
            self.last_click = Some((index, now));
            false
        }
    }

    pub fn creating(&self) -> bool {
        self.new_folder.is_some()
    }

    pub fn create(&mut self, rows: &[Entry], base: &str) {
        let existing: HashSet<_> = rows.iter().map(|e| e.name.as_str()).collect();
        let mut name = base.to_owned();
        for n in 2.. {
            if !existing.contains(name.as_str()) {
                break;
            }
            name = format!("{base} ({n})");
        }
        self.selected.clear();
        self.new_folder = Some(name);
        self.focus_new = true;
    }

    fn create_row(&mut self, ui: &mut Ui, t: Theme, area: Rect, model: &mut Model) {
        let Some(mut name) = self.new_folder.take() else {
            return;
        };
        fill(ui, area, 4, highlight(t));
        Icon::Folder.paint(ui, area.left_center() + vec2(54., 0.), 21.);
        let edit = area.shrink2(vec2(72., 3.)).with_max_x(area.left() + 365.);
        let response = ui.put(
            edit,
            TextEdit::singleline(&mut name)
                .id(ui.id().with("new-folder-name"))
                .font(FontId::proportional(14.))
                .desired_width(edit.width())
                .vertical_align(Align::Center),
        );
        if std::mem::take(&mut self.focus_new) {
            actions::select_name(&response, &name, true);
        }
        let confirm = t.quiet(
            ui,
            edit.right_center() + vec2(21., 0.),
            "Check",
            16.,
            t.t("创建", "Create"),
        );
        let cancel = t.quiet(
            ui,
            edit.right_center() + vec2(56., 0.),
            "X",
            15.,
            t.t("取消", "Cancel"),
        );
        if cancel || ui.input(|i| i.key_pressed(Key::Escape)) {
            return;
        }
        if confirm || response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            if valid_name(&name)
                && !model
                    .rows
                    .iter()
                    .any(|r| r.name.eq_ignore_ascii_case(&name))
            {
                model.mkdir(&name);
                return;
            }
            model.message = t
                .t("文件夹名称无效或已存在", "Invalid or duplicate folder name")
                .into();
            self.focus_new = true;
        }
        self.new_folder = Some(name);
    }

    fn choose(&mut self, rows: &[Entry], i: usize, add: bool, range: bool) {
        if !add {
            self.selected.clear()
        }
        if range && let Some(prev) = self.anchor {
            self.selected.extend(
                rows[prev.min(i)..=prev.max(i)]
                    .iter()
                    .map(|r| r.name.clone()),
            );
        } else {
            if !self.selected.remove(&rows[i].name) {
                self.selected.insert(rows[i].name.clone());
            }
            self.anchor = Some(i);
        }
    }

    fn toggle_all(&mut self, rows: &[Entry], force: bool) {
        if force || self.selected.len() < rows.len() {
            self.selected = rows.iter().map(|r| r.name.clone()).collect();
        } else {
            self.selected.clear()
        }
        self.anchor = None;
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        t: Theme,
        r: Rect,
        model: &mut Model,
        keyboard: bool,
    ) -> Option<Open> {
        let header = r.with_max_y(r.top() + HEADER).shrink2(vec2(6., 0.));
        let cols = self.header_columns(ui, t, r, header);
        let selectable = !self.creating() && !model.conflict;
        let enabled = selectable && model.connected && !model.busy();
        let head_check = header.with_max_x(cols[0]);
        let all = !model.rows.is_empty() && self.count() == model.rows.len();
        let mark = ui.interact(head_check, ui.id().with("files-all"), Sense::click());
        checkbox(ui, t, head_check.center(), all, !all && self.count() > 0);
        if selectable && mark.on_hover_text(t.t("全选", "Select all")).clicked() {
            self.toggle_all(&model.rows, false);
        }
        for (i, name) in [
            t.t("名称", "Name"),
            t.t("修改日期", "Date modified"),
            t.t("类型", "Type"),
            t.t("大小", "Size"),
        ]
        .into_iter()
        .enumerate()
        {
            let cell = header.with_min_x(cols[i]).with_max_x(cols[i + 1]);
            let response = ui.interact(
                cell.shrink2(vec2(HANDLE, 0.)),
                ui.id().with(("sort", i)),
                Sense::click(),
            );
            if response.hovered() {
                fill(ui, cell.shrink(2.), 4, t.hover)
            }
            if selectable && response.clicked() {
                self.reverse = self.sort == i && !self.reverse;
                self.sort = i;
                self.anchor = None;
                self.sort_rows(&mut model.rows);
            }
            let p = cell.left_center();
            let x = if i == 3 {
                cell.right() - 6. - width(ui, name, 13.)
            } else {
                p.x + if i == 0 { 4. } else { 12. }
            };
            label(ui, pos2(x, p.y), name, 13., t.text);
            if self.sort == i {
                let x = if i == 3 {
                    x - 13.
                } else {
                    x + width(ui, name, 13.) + 13.
                };
                navigation::chevron(ui, pos2(x, p.y), !self.reverse, t.muted);
            }
        }
        line(
            ui,
            r.left_top() + vec2(0., HEADER),
            r.right_top() + vec2(0., HEADER),
            t.line,
        );

        let mut content = r.shrink2(vec2(6., 3.)).with_min_y(header.bottom() + 3.);
        if self.creating() {
            self.create_row(ui, t, content.with_max_y(content.top() + ROW), model);
            content.min.y += ROW;
        }
        let mut open = None;
        if keyboard && selectable {
            if ui.input(|i| i.key_pressed(Key::Escape)) {
                self.selected.clear();
                self.anchor = None;
            }
            if ui.input(|i| i.modifiers.command && i.key_pressed(Key::A)) {
                self.toggle_all(&model.rows, true)
            }
            if enabled && self.count() > 0 && ui.input(|i| i.key_pressed(Key::Enter)) {
                let row = model.rows.iter().find(|e| self.selected.contains(&e.name));
                if let Some(entry) = row.filter(|e| e.folder && self.count() == 1) {
                    open = Some(Open::Folder(child(&model.path, &entry.name)));
                } else if !model.path.is_empty() {
                    open = Some(Open::Download);
                }
            }
        }
        if model.rows.is_empty() && !self.creating() {
            let text = if !model.connected {
                if model.offline() {
                    t.t("文件会话已断开", "Disconnected")
                } else {
                    t.t("正在连接…", "Connecting…")
                }
            } else if model.busy() {
                t.t("正在读取文件夹…", "Loading folder…")
            } else if model.path.is_empty() {
                t.t("没有可用的磁盘", "No drives available")
            } else {
                t.t("此文件夹为空。", "This folder is empty.")
            };
            center(ui, content.center_top() + vec2(0., 45.), text, 14., t.muted);
        }
        let rows = &model.rows;
        let after = content.top() + rows.len() as f32 * ROW;
        if after < content.bottom()
            && selectable
            && ui
                .interact(
                    content.with_min_y(after),
                    ui.id().with("deselect-files"),
                    Sense::click(),
                )
                .clicked()
        {
            self.selected.clear();
            self.anchor = None;
        }
        ui.scope_builder(UiBuilder::new().max_rect(content), |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.set_clip_rect(content.intersect(ui.clip_rect()));
            ScrollArea::vertical()
                .id_salt(("remote-files", &model.path))
                .auto_shrink([false, true])
                .show_rows(ui, ROW, rows.len(), |ui, range| {
                    for idx in range {
                        let entry = &rows[idx];
                        let (row, res) =
                            ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                        if !ui.is_rect_visible(row) {
                            continue;
                        }
                        let on_check = res.interact_pointer_pos().is_some_and(|p| p.x < cols[0]);
                        if selectable && res.clicked() {
                            let (mods, now) = ui.input(|i| (i.modifiers, i.time));
                            self.choose(rows, idx, on_check || mods.command, mods.shift);
                            if !enabled || on_check || mods.command || mods.shift {
                                self.last_click = None;
                            } else if self.double_click(idx, now) {
                                if entry.folder && (drive(&entry.name) || valid_name(&entry.name)) {
                                    open = Some(Open::Folder(child(&model.path, &entry.name)));
                                } else if !model.path.is_empty() {
                                    open = Some(Open::Download);
                                }
                            }
                        }
                        if enabled && !model.path.is_empty() {
                            if res.secondary_clicked() {
                                self.choose(rows, idx, false, false);
                                self.last_click = None;
                            }
                            // Keep the menu tied to the item even when sorting or scrolling.
                            if self.selected.contains(&entry.name) && self.count() == 1 {
                                Popup::context_menu(&res)
                                    .id(ui.id().with(("file-menu", &model.path, &entry.name)))
                                    .show(|ui| {
                                        if let Some(action) = Action::menu(ui, t, entry) {
                                            open = Some(Open::Action(action));
                                            ui.close();
                                        }
                                    });
                            }
                        }
                        let selected = self.selected.contains(&entry.name);
                        if selected || res.hovered() {
                            fill(ui, row, 4, if selected { highlight(t) } else { t.hover });
                        }
                        let y = row.center().y;
                        checkbox(ui, t, pos2(head_check.center().x, y), selected, false);
                        let known = if entry.folder {
                            let sub = child(&model.path, &entry.name);
                            model
                                .places
                                .iter()
                                .find(|p| p.path.eq_ignore_ascii_case(&sub))
                        } else {
                            None
                        };
                        let icon = if let Some(place) = known {
                            location_icon(place)
                        } else if entry.folder {
                            Icon::Folder
                        } else {
                            Icon::file(&entry.name)
                        };
                        icon.paint(ui, pos2(cols[0] + 15., y), 21.);
                        let name = known
                            .filter(|_| model.path.is_empty())
                            .map_or(entry.name.as_str(), |p| location_name(t, p));
                        let name_rect = row.with_min_x(cols[0] + 35.).with_max_x(cols[1] - 8.);
                        clipped(ui, name_rect, name, 14., t.ink, false);
                        if res.hovered() && width(ui, name, 14.) > name_rect.width() {
                            res.on_hover_text(name);
                        }
                        if entry.modified > 0 {
                            clipped(
                                ui,
                                row.with_min_x(cols[1] + 12.).with_max_x(cols[2] - 4.),
                                &modified(entry.modified),
                                13.,
                                t.text,
                                false,
                            );
                        }
                        clipped(
                            ui,
                            row.with_min_x(cols[2] + 12.).with_max_x(cols[3] - 4.),
                            &kind(t, entry),
                            13.,
                            t.text,
                            false,
                        );
                        if !entry.folder {
                            let size = row.with_min_x(cols[3] + 4.).with_max_x(cols[4] - 6.);
                            ui.painter().with_clip_rect(size).text(
                                size.right_center(),
                                Align2::RIGHT_CENTER,
                                bytes(entry.bytes),
                                FontId::proportional(13.),
                                t.text,
                            );
                        }
                    }
                });
        });
        open
    }
}

fn checkbox(ui: &Ui, t: Theme, p: Pos2, checked: bool, partial: bool) {
    let area = Rect::from_center_size(p, Vec2::splat(15.));
    if checked || partial {
        fill(ui, area, 3, t.blue);
        t.icon(ui, if partial { "Minus" } else { "Check" }, p, 13., t.paper);
    } else {
        panel(ui, area, 3, t.panel, t.shade(0x9099a3, 0x98a2af));
    }
}

fn extension(name: &str) -> String {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}
fn kind(t: Theme, e: &Entry) -> String {
    if e.folder {
        return if drive(&e.name) {
            t.t("本地磁盘", "Local disk")
        } else {
            t.t("文件夹", "File folder")
        }
        .into();
    }
    let ext = extension(&e.name);
    match ext.as_str() {
        "exe" => t.t("应用程序", "Application"),
        "lnk" | "url" => t.t("快捷方式", "Shortcut"),
        "txt" => t.t("文本文档", "Text document"),
        "zip" => t.t("ZIP 压缩文件", "ZIP archive"),
        "pdf" => t.t("PDF 文档", "PDF document"),
        "doc" | "docx" => t.t("Word 文档", "Word document"),
        "jpg" | "png" | "bmp" | "jpeg" | "webp" | "gif" => {
            return format!("{} {}", ext.to_ascii_uppercase(), t.t("图像", "image"));
        }
        "" => t.t("文件", "File"),
        _ => return format!("{} {}", ext.to_ascii_uppercase(), t.t("文件", "file")),
    }
    .into()
}
