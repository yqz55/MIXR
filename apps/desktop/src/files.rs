//! File transfer is a single remote directory. The current directory only changes
//! after the peer acknowledges a listing, never on a speculative address edit.
use crate::*;
use actions::Action;
use icons::Icon;
use listing::{Listing, Open};
use mixr_transfer::{Place, PlaceKind, drive, valid_name};
use model::Model;
use navigation::Navigation;
use preferences::Preferences;
pub(crate) use preferences::forget;

mod actions;
mod icons;
mod listing;
mod model;
mod navigation;
mod picker;
mod preferences;
#[cfg(test)]
mod tests;

const TITLE: f32 = 42.;
const TOOLS: f32 = 55.;
const STATUS: f32 = 36.;

pub fn viewport(title: &str) -> ViewportBuilder {
    crate::viewport(title, preferences::DEFAULT_SIZE, preferences::MIN_SIZE)
        .with_drag_and_drop(true)
}

fn child(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_owned()
    } else {
        format!("{}\\{}", base.trim_end_matches('\\'), name)
    }
}
fn parent(path: &str) -> String {
    PathBuf::from(path)
        .parent()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}
fn bytes(n: u64) -> String {
    let mut v = n as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if v < 1024. {
            break;
        }
        v /= 1024.;
        unit = next;
    }
    if v.fract() < 0.05 {
        format!("{v:.0} {unit}")
    } else {
        format!("{v:.1} {unit}")
    }
}
fn modified(epoch: u64) -> String {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
    };
    if epoch == 0 {
        return "—".into();
    }
    let ticks = epoch.saturating_add(11644473600).saturating_mul(10_000_000);
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&file, &mut utc) } == 0
        || unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) } == 0
    {
        return "—".into();
    }
    format!(
        "{:04}/{:02}/{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

fn location_icon(p: &Place) -> Icon {
    match p.kind {
        PlaceKind::Drive if p.path.eq_ignore_ascii_case(r"C:\") => Icon::SystemDrive,
        PlaceKind::Drive => Icon::Drive,
        PlaceKind::Desktop => Icon::Desktop,
        PlaceKind::Documents => Icon::Documents,
        PlaceKind::Downloads => Icon::Downloads,
        PlaceKind::Pictures => Icon::Pictures,
        PlaceKind::Videos => Icon::Videos,
        PlaceKind::Music => Icon::Music,
    }
}
fn location_name<'a>(t: Theme, p: &'a Place) -> &'a str {
    match p.kind {
        PlaceKind::Drive => &p.label,
        PlaceKind::Desktop => t.t("桌面", "Desktop"),
        PlaceKind::Documents => t.t("文档", "Documents"),
        PlaceKind::Downloads => t.t("下载", "Downloads"),
        PlaceKind::Pictures => t.t("图片", "Pictures"),
        PlaceKind::Videos => t.t("视频", "Videos"),
        PlaceKind::Music => t.t("音乐", "Music"),
    }
}
fn highlight(t: Theme) -> Color32 {
    t.shade(0xe1f0ff, 0x193e5b)
}
pub struct Window {
    pub device: Device,
    pub focus: bool,
    pub model: Model,
    nav: Navigation,
    listing: Listing,
    prefs: Preferences,
    action: Option<Action>,
    revision: Option<u64>,
}

impl Window {
    pub fn open(s: &Store, device: Device) -> Self {
        let prefs = Preferences::load(&device, s.preview || s.runtime.is_none());
        let mut nav = Navigation::default();
        nav.set_favorites(prefs.favorites.clone());
        let mut listing = Listing::default();
        listing.set_columns(prefs.columns);
        Self {
            model: Model::open(s, &device, prefs.directory.clone()),
            device,
            focus: true,
            nav,
            listing,
            prefs,
            action: None,
            revision: None,
        }
    }

    pub fn initial_size(&self) -> [f32; 2] {
        self.prefs.initial_size()
    }

    fn download(&mut self, t: Theme, preview: bool) {
        if preview || self.model.busy() || self.model.path.is_empty() || !self.model.connected {
            return;
        }
        let rows = self.listing.selected_rows(&self.model.rows);
        if rows.is_empty() {
            return;
        }
        match picker::destination(t.en) {
            Ok(Some(dest)) => self.model.download(rows, dest),
            Ok(None) => {}
            Err(e) => self.model.message = e.to_string(),
        }
    }

    fn drop_blocked(&self, t: Theme, preview: bool) -> Option<&'static str> {
        if preview {
            Some(t.t("预览模式不传输文件", "Transfers are disabled in preview"))
        } else if !self.model.connected {
            Some(t.t("尚未连接到被控端", "Not connected to the remote PC"))
        } else if self.model.path.is_empty() {
            Some(t.t("请先打开磁盘或文件夹", "Open a drive or folder first"))
        } else if !self.model.can_upload() || self.listing.creating() || self.action.is_some() {
            Some(t.t("请先完成当前操作", "Finish the current operation first"))
        } else {
            None
        }
    }

    fn receive_drop(&mut self, ctx: &Context, t: Theme, preview: bool) -> bool {
        // winit delivers shell paths to this viewport even without focus or
        // pointer coordinates. Consume them once, independent of the row underneath.
        let (hovering, files) = ctx.input_mut(|input| {
            (
                !input.raw.hovered_files.is_empty(),
                std::mem::take(&mut input.raw.dropped_files),
            )
        });
        if hovering || !files.is_empty() {
            self.nav.dismiss(ctx);
        }
        if files.is_empty() {
            return hovering;
        }
        if let Some(reason) = self.drop_blocked(t, preview) {
            self.model.message = reason.into();
        } else if let Some(paths) = files
            .into_iter()
            .map(|f| f.path)
            .collect::<Option<Vec<_>>>()
        {
            self.model.upload(paths);
        } else {
            self.model.message = t
                .t(
                    "请从本机磁盘拖入文件或文件夹",
                    "Drop files or folders from a local drive",
                )
                .into();
        }
        false
    }

    pub fn show(&mut self, ctx: &Context, t: Theme, s: &mut Store) -> bool {
        if ctx.input(|i| i.viewport().close_requested()) {
            return false;
        }
        if self.focus {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.focus = false;
        }
        self.model.poll();
        if self.revision != Some(self.model.revision)
            && (self.revision.is_some() || self.model.revision > 0 && !self.model.busy())
        {
            self.nav.sync(&self.model.path);
            self.listing.reset(&mut self.model.rows);
            self.action = None;
            self.revision = Some(self.model.revision);
        }
        if !self.model.connected {
            self.action = None;
        }
        let hovering = self.receive_drop(ctx, t, s.preview);
        CentralPanel::default()
            .frame(Frame::NONE.fill(t.paper))
            .show(ctx, |ui| {
                let bounds = ui.max_rect();
                let top = bounds.with_max_y(bounds.top() + TITLE);
                let tools = rect(bounds.left(), top.bottom(), bounds.width(), TOOLS);
                let foot = bounds.with_min_y(bounds.bottom() - STATUS);
                let list = bounds.with_min_y(tools.bottom()).with_max_y(foot.top());
                self.title(ui, t, top);
                let editing = self.nav.active(ctx);
                let blocked = self.listing.creating() || self.action.is_some();
                if self.nav.show(ui, t, tools, &mut self.model, blocked) {
                    self.listing
                        .create(&self.model.rows, t.t("新建文件夹", "New folder"));
                }
                let keyboard = !editing
                    && !self.nav.active(ui.ctx())
                    && !self.model.conflict
                    && self.action.is_none()
                    && !Popup::is_any_open(ctx);
                match self.listing.show(ui, t, list, &mut self.model, keyboard) {
                    Some(Open::Folder(path)) => self.model.list(path),
                    Some(Open::Download) => self.download(t, s.preview),
                    Some(Open::Action(action)) => self.action = Some(action),
                    None => {}
                }
                self.status(ui, t, foot, s);
                if hovering && !self.model.conflict {
                    self.overlay(ui, t, list, s.preview);
                }
                resize(ui);
            });
        if self.model.conflict {
            self.conflict(ctx, t);
        } else if let Some(action) = &mut self.action
            && action.show(ctx, t, &mut self.model)
        {
            self.action = None;
        }
        self.prefs.update(
            ctx,
            &self.model,
            self.listing.columns(),
            self.nav.favorites(),
        );
        true
    }

    fn title(&self, ui: &mut Ui, t: Theme, top: Rect) {
        fill(ui, top, 0, t.shade(0xeff3fa, 0x252a32));
        caption(ui, t, top);
        let p = top.left_center();
        Icon::Mixr.paint(ui, p + vec2(25., 0.), 20.);
        bold(
            ui,
            p + vec2(45., 0.),
            t.t("文件传输", "File transfer"),
            14.,
            t.ink,
        );
        let x = if t.en { 144. } else { 117. };
        line(ui, p + vec2(x, -9.), p + vec2(x, 9.), t.outline);
        t.icon(ui, "Monitor", p + vec2(x + 24., 0.), 17., t.text);
        dot(ui, p + vec2(x + 31., 6.), 4.5, t.panel);
        dot(
            ui,
            p + vec2(x + 31., 6.),
            3.3,
            if self.model.connected { t.dot } else { t.hint },
        );
        clipped(
            ui,
            top.with_min_x(x + 44.).with_max_x(top.right() - 140.),
            &self.device.name,
            13.,
            t.text,
            false,
        );
    }

    fn status(&mut self, ui: &mut Ui, t: Theme, r: Rect, s: &Store) {
        fill(ui, r, 0, t.panel);
        line(ui, r.left_top(), r.right_top(), t.line);
        let selected = self.listing.count();
        let count = self.model.rows.len();
        let mut count_text = if t.en {
            format!("{count} items")
        } else {
            format!("{count} 个项目")
        };
        if selected > 0 {
            count_text.push_str(&if t.en {
                format!("    {selected} selected")
            } else {
                format!("    已选 {selected} 项")
            });
        }
        let p = r.left_center() + vec2(16., 0.);
        label(ui, p, &count_text, 12.5, t.text);
        let mut left = p.x + width(ui, &count_text, 12.5) + 18.;
        let mut end = r.right() - 16.;
        if let Some((sent, total)) = self.model.progress {
            let ratio = if total == 0 {
                0.
            } else {
                (sent as f32 / total as f32).min(1.)
            };
            let bar = r.with_max_y(r.top() + 3.);
            fill(ui, bar, 0, t.line);
            fill(
                ui,
                bar.with_max_x(bar.left() + bar.width() * ratio),
                0,
                t.blue,
            );
            let speed = (sent as f64 / self.model.started.elapsed().as_secs_f64().max(0.1)) as u64;
            let info = format!(
                "{} / {}   ·   {}/s     {:.0}%",
                bytes(sent),
                bytes(total),
                bytes(speed),
                ratio * 100.
            );
            let summary = if width(ui, &info, 12.) > r.width() * 0.40 {
                format!("{:.0}%", ratio * 100.)
            } else {
                info
            };
            let x = end - 40.;
            right(ui, pos2(x, p.y), &summary, 12., t.text);
            let verb = if self.model.upload {
                t.t("正在上传", "Uploading")
            } else {
                t.t("正在下载", "Downloading")
            };
            clipped(
                ui,
                r.with_min_x(left)
                    .with_max_x(x - width(ui, &summary, 12.) - 10.),
                &format!("{verb}  {}", self.model.filename),
                13.,
                t.ink,
                false,
            );
            if t.quiet(ui, pos2(end - 4., p.y), "X", 15., t.t("取消", "Cancel")) {
                self.model.cancel(t.t("已取消", "Cancelled").into());
            }
            return;
        }
        if self.model.offline() && !s.preview {
            if t.button(
                ui,
                rect(end - 99., p.y - 14., 99., 28.),
                "",
                t.t("重新连接", "Reconnect"),
                true,
            ) {
                self.prefs.flush();
                *self = Self::open(s, self.device.clone());
                return;
            }
            end -= 114.;
        } else if selected > 0
            && !self.model.path.is_empty()
            && self.model.connected
            && !self.model.busy()
        {
            let text = t.t("下载到本机", "Download to this PC");
            let button = rect(left, p.y - 14., width(ui, text, 13.) + 36., 28.);
            let response = touch(ui, button);
            if response.hovered() {
                fill(ui, button, 4, t.hover)
            }
            transfer_arrow(ui, button.left_center() + vec2(13., 0.), true, t.blue);
            label(ui, button.left_center() + vec2(27., 0.), text, 13., t.blue);
            left = button.right() + 10.;
            if response.clicked() {
                self.download(t, s.preview)
            }
        }
        let text = if !self.model.message.is_empty() {
            &self.model.message
        } else if !self.model.connected {
            t.t("正在连接…", "Connecting…")
        } else if self.model.changing() {
            t.t("正在更新被控端文件…", "Updating remote files…")
        } else if self.model.busy() {
            t.t("正在读取文件夹…", "Loading folder…")
        } else if self.model.path.is_empty() {
            t.t("请先打开磁盘或文件夹", "Open a drive or folder first")
        } else if selected > 0 {
            ""
        } else {
            let hint = t.t(
                "拖入本机文件即可上传到当前文件夹",
                "Drop local files here to upload to this folder",
            );
            transfer_arrow(
                ui,
                pos2(end - width(ui, hint, 12.5) - 15., p.y),
                false,
                t.muted,
            );
            hint
        };
        let width = width(ui, text, 12.5);
        let area = r.with_min_x(left.max(end - width - 1.)).with_max_x(end);
        clipped(ui, area, text, 12.5, t.text, false);
        if width > area.width() {
            ui.interact(area, ui.id().with("transfer-status"), Sense::hover())
                .on_hover_text(text);
        }
    }

    fn overlay(&self, ui: &Ui, t: Theme, area: Rect, preview: bool) {
        let r = area.shrink(7.);
        let blocked = self.drop_blocked(t, preview);
        let color = if blocked.is_some() { t.muted } else { t.blue };
        fill(ui, r, 7, highlight(t).gamma_multiply(0.94));
        let path = [
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
            r.left_top(),
        ];
        ui.painter()
            .extend(Shape::dashed_line(&path, Stroke::new(1.6, color), 7., 5.));
        let p = r.center();
        Icon::Upload.paint(ui, p - vec2(0., 31.), 72.);
        let title = blocked.unwrap_or(t.t(
            "松开即可上传到当前文件夹",
            "Release to upload to this folder",
        ));
        center(ui, p + vec2(0., 31.), title, 19., t.ink);
        let target = format!(
            "{}   ·   {}",
            self.device.name,
            if self.model.path.is_empty() {
                t.t("此电脑", "This PC")
            } else {
                &self.model.path
            }
        );
        let mut job = egui::text::LayoutJob::simple(
            target,
            FontId::proportional(14.),
            t.text,
            r.width() - 48.,
        );
        job.wrap.break_anywhere = true;
        job.wrap.max_rows = 3;
        job.halign = Align::Center;
        let block = ui.painter().layout_job(job);
        ui.painter().galley(p + vec2(0., 53.), block, t.text);
    }

    fn conflict(&mut self, ctx: &Context, t: Theme) {
        let mut choice = None;
        let mut cancel = false;
        let modal = Modal::new(Id::new("file-conflict"))
            .frame(
                Frame::window(&ctx.style())
                    .corner_radius(10)
                    .inner_margin(22)
                    .fill(t.elev),
            )
            .show(ctx, |ui| {
                ui.set_width(418.);
                ui.spacing_mut().item_spacing = vec2(8., 12.);
                ui.label(
                    RichText::new(t.t("目标文件夹已存在同名文件", "A file already exists"))
                        .size(18.)
                        .strong(),
                );
                let name = &self.model.filename;
                let message = if t.en {
                    format!("Replace “{name}” at the destination?")
                } else if self.model.upload {
                    format!("继续上传会覆盖被控端的「{name}」。")
                } else {
                    format!("继续下载会覆盖本机的「{name}」。")
                };
                ui.colored_label(t.text, message);
                let (local, remote) = self.model.conflict_entries();
                if local.is_some() || remote.is_some() {
                    Frame::new()
                        .fill(t.panel)
                        .inner_margin(12)
                        .corner_radius(7)
                        .stroke(Stroke::new(1., t.line))
                        .show(ui, |ui| {
                            ui.set_width(392.);
                            for (caption, entry) in [
                                (t.t("本机文件", "Local file"), local),
                                (t.t("远程文件", "Remote file"), remote),
                            ] {
                                if let Some(row) = entry {
                                    ui.horizontal(|ui| {
                                        ui.label(caption);
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(bytes(row.bytes));
                                                ui.colored_label(t.muted, modified(row.modified));
                                            },
                                        );
                                    });
                                }
                            }
                        });
                }
                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(RichText::new(t.t("替换", "Replace")).color(t.on))
                                .min_size(vec2(86., 34.))
                                .fill(t.blue),
                        )
                        .clicked()
                    {
                        choice = Some(true)
                    }
                    if ui
                        .add(Button::new(t.t("跳过", "Skip")).min_size(vec2(86., 34.)))
                        .clicked()
                    {
                        choice = Some(false)
                    }
                    cancel = ui
                        .add(Button::new(t.t("取消", "Cancel")).min_size(vec2(86., 34.)))
                        .clicked();
                });
            });
        if cancel || modal.should_close() {
            self.model.cancel(t.t("已取消", "Cancelled").into());
        } else if let Some(replace) = choice {
            self.model.resolve(replace);
        }
    }
}

fn transfer_arrow(ui: &Ui, p: Pos2, down: bool, color: Color32) {
    let d = if down { 1. } else { -1. };
    let stroke = Stroke::new(1.4, color);
    let arrow = p + vec2(0., 5. * d - 1.);
    ui.painter()
        .line_segment([arrow, p + vec2(0., -5. * d - 1.)], stroke);
    ui.painter().add(Shape::line(
        vec![arrow - vec2(4., 4. * d), arrow, arrow + vec2(4., -4. * d)],
        stroke,
    ));
    ui.painter().add(Shape::line(
        vec![
            p + vec2(-6., 3.),
            p + vec2(-6., 7.),
            p + vec2(6., 7.),
            p + vec2(6., 3.),
        ],
        stroke,
    ));
}
