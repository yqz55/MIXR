use super::*;

// Keep the file extension outside the initial selection, as Explorer does.
pub(super) fn select_name(edit: &Response, name: &str, folder: bool) {
    use egui::text::{CCursor, CCursorRange};
    edit.request_focus();
    if let Some(mut state) = TextEdit::load_state(&edit.ctx, edit.id) {
        let stem = name
            .rsplit_once('.')
            .filter(|(s, _)| !folder && !s.is_empty())
            .map_or(name, |(s, _)| s);
        state.cursor.set_char_range(Some(CCursorRange::two(
            CCursor::new(0),
            CCursor::new(stem.chars().count()),
        )));
        state.store(&edit.ctx, edit.id);
    }
}

pub(super) enum Action {
    Rename {
        entry: Entry,
        name: String,
        focus: bool,
    },
    Delete(Entry),
}

impl Action {
    pub fn menu(ui: &mut Ui, t: Theme, entry: &Entry) -> Option<Self> {
        ui.set_min_width(120.);
        let spacing = ui.spacing_mut();
        spacing.interact_size.y = 33.;
        spacing.item_spacing.y = 2.;
        spacing.button_padding.x = 10.;
        spacing.icon_spacing = 10.;

        let mut item = |icon: &str, name: &str, color| {
            let id = Id::new(icon);
            let slot = Atom::custom(id, Vec2::splat(17.));
            let text = RichText::new(name).size(14.).color(color);
            let button = Button::new((slot, text)).corner_radius(5).atom_ui(ui);
            if let Some(r) = button.rect(id) {
                t.icon(ui, icon, r.center(), r.width(), color);
            }
            button.response.clicked()
        };
        if item("PencilLine", t.t("重命名", "Rename"), t.ink) {
            return Some(Self::Rename {
                entry: entry.clone(),
                name: entry.name.clone(),
                focus: true,
            });
        }
        item("Trash2", t.t("删除", "Delete"), t.danger).then(|| Self::Delete(entry.clone()))
    }

    pub fn show(&mut self, ctx: &Context, t: Theme, model: &mut Model) -> bool {
        let mut submit = false;
        let mut cancel = false;
        let deleting = matches!(self, Self::Delete(_));
        let modal = Modal::new(Id::new("remote-file-action"))
            .frame(
                Frame::window(&ctx.style())
                    .corner_radius(10)
                    .inner_margin(22)
                    .fill(t.elev),
            )
            .show(ctx, |ui| {
                ui.set_width(410.);
                ui.spacing_mut().item_spacing = vec2(8., 12.);
                let mut valid = true;
                match self {
                    Self::Rename { entry, name, focus } => {
                        ui.heading(t.t("重命名", "Rename"));
                        let edit = ui.add(
                            TextEdit::singleline(name)
                                .desired_width(f32::INFINITY)
                                .font(FontId::proportional(15.)),
                        );
                        if std::mem::take(focus) {
                            select_name(&edit, name, entry.folder);
                        }
                        valid = model.can_rename(entry, name);
                        if !valid {
                            ui.colored_label(
                                t.danger,
                                t.t("名称无效或已存在", "Invalid or duplicate name"),
                            );
                        }
                        if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            if valid {
                                submit = true;
                            } else {
                                edit.request_focus();
                            }
                        }
                    }
                    Self::Delete(entry) => {
                        ui.heading(t.t("从被控端永久删除？", "Delete from the remote PC?"));
                        ui.add(Label::new(RichText::new(&entry.name).color(t.ink)).wrap());
                        let warning = if entry.folder {
                            t.t(
                                "文件夹和其中的所有内容都将被删除，无法撤销。",
                                "This permanently deletes the folder and everything in it.",
                            )
                        } else {
                            t.t(
                                "文件不会进入回收站，此操作无法撤销。",
                                "This file will bypass the Recycle Bin. This cannot be undone.",
                            )
                        };
                        ui.colored_label(t.text, warning);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (caption, color) = if deleting {
                        (t.t("永久删除", "Delete permanently"), t.danger)
                    } else {
                        (t.t("确定", "OK"), t.blue)
                    };
                    let button = Button::new(RichText::new(caption).color(t.on))
                        .min_size(vec2(86., 34.))
                        .fill(color);
                    submit |= ui.add_enabled(valid, button).clicked();
                    cancel = ui
                        .add(Button::new(t.t("取消", "Cancel")).min_size(vec2(86., 34.)))
                        .clicked();
                });
            });
        if cancel || modal.should_close() {
            return true;
        }
        if submit {
            match self {
                Self::Rename { entry, name, .. } => model.rename(entry, name),
                Self::Delete(entry) => model.delete(entry),
            }
        }
        submit
    }
}
