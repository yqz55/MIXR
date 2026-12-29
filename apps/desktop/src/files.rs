use crate::*;
use anyhow::{Context as ErrorContext, Result, ensure};
use mixr_transfer::{drive, valid_name};
use std::collections::VecDeque;
#[derive(Default)]
pub struct Pane {
    pub path: String,
    pub rows: Vec<Entry>,
    pub selected: Option<usize>,
}
impl Pane {
    fn set(&mut self, path: String, rows: Vec<Entry>) {
        self.path = path;
        self.rows = rows;
        self.selected = None;
    }
    fn local(&mut self, path: String) -> Result<()> {
        self.set(path.clone(), mixr_runtime::list_local(&path)?);
        Ok(())
    }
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
        "{:02}/{:02} {:02}:{:02}",
        local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}
fn symbol(e: &Entry) -> &'static str {
    if e.folder {
        return "Folder";
    }
    match e
        .name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" | "jpg" | "jpeg" | "bmp" | "webp" => "Image",
        "mp4" | "mkv" | "avi" | "mov" => "Film",
        "pdf" | "doc" | "docx" | "txt" => "FileText",
        _ => "File",
    }
}
#[derive(Clone)]
struct Task {
    local: String,
    remote: String,
    entry: Entry,
}
enum Action {
    List(String),
    New,
    Drop(bool, usize),
}
pub struct Window {
    pub device: Device,
    pub focus: bool,
    pub local: Pane,
    pub remote: Pane,
    session: Option<Session>,
    pub connected: bool,
    pub progress: Option<(u64, u64)>,
    pub conflict: bool,
    pub filename: String,
    pub upload: bool,
    started: Instant,
    queue: VecDeque<Task>,
    current: Option<Task>,
    waiting: bool,
    mkdir: Option<(bool, String)>,
    message: String,
}
impl Window {
    pub fn open(s: &Store, d: Device) -> Self {
        let mut local = Pane::default();
        if !s.preview {
            let _ = local.local(String::new());
        }
        Self {
            session: s
                .runtime
                .as_ref()
                .map(|r| r.connect(d.clone(), Kind::Files)),
            device: d,
            local,
            remote: Pane::default(),
            focus: true,
            connected: s.preview,
            progress: None,
            conflict: false,
            filename: String::new(),
            upload: true,
            started: Instant::now(),
            queue: VecDeque::new(),
            current: None,
            waiting: false,
            mkdir: None,
            message: String::new(),
        }
    }
    fn send(&mut self, c: Command) {
        if let Some(s) = &self.session {
            s.send(c);
            self.waiting = true;
        }
    }
    fn enqueue(&mut self, rows: Vec<Entry>, local: &str, remote: &str) -> Result<()> {
        ensure!(self.queue.len() + rows.len() <= 50000, "传输项目过多");
        for entry in rows {
            ensure!(valid_name(&entry.name), "文件或文件夹名称无效");
            let l = child(local, &entry.name);
            let r = child(remote, &entry.name);
            ensure!(l.len() < 2048 && r.len() < 2048, "文件夹层级过深");
            self.queue.push_back(Task {
                local: l,
                remote: r,
                entry,
            });
        }
        Ok(())
    }
    fn start(&mut self, upload: bool) -> Result<()> {
        if self.waiting || self.session.is_none() {
            return Ok(());
        }
        let pane = if upload { &self.local } else { &self.remote };
        let row = pane
            .selected
            .and_then(|i| pane.rows.get(i))
            .context("请选择要传输的文件或文件夹")?
            .clone();
        ensure!(
            !self.remote.path.is_empty() && !self.local.path.is_empty(),
            "请在两侧分别打开目标文件夹"
        );
        self.message.clear();
        self.upload = upload;
        self.enqueue(
            vec![row],
            &self.local.path.clone(),
            &self.remote.path.clone(),
        )?;
        self.advance(false)
    }
    fn advance(&mut self, replace: bool) -> Result<()> {
        if !replace {
            self.current = self.queue.pop_front();
        }
        let Some(task) = self.current.clone() else {
            self.progress = None;
            self.message = "传输完成".into();
            self.local.local(self.local.path.clone())?;
            self.send(Command::List(self.remote.path.clone()));
            return Ok(());
        };
        let Task {
            local,
            remote,
            entry,
        } = task;
        self.filename = entry.name;
        self.progress = Some((0, entry.bytes));
        self.started = Instant::now();
        if entry.folder {
            if self.upload {
                let rows = mixr_runtime::list_local(&local)?;
                self.enqueue(rows, &local, &remote)?;
                self.send(Command::Mkdir(remote));
            } else {
                let path = std::path::Path::new(&local);
                if !path.try_exists()? {
                    std::fs::create_dir(path)?;
                }
                use std::os::windows::fs::MetadataExt;
                let meta = path.symlink_metadata()?;
                ensure!(
                    meta.is_dir() && meta.file_attributes() & 0x400 == 0,
                    "目标文件夹无效"
                );
                self.send(Command::List(remote));
            }
        } else if self.upload {
            self.send(Command::Upload {
                local,
                remote,
                replace,
            });
        } else {
            self.send(Command::Download {
                local,
                remote,
                bytes: entry.bytes,
                replace,
            });
        }
        Ok(())
    }
    fn cancel(&mut self, msg: String) {
        if self.waiting
            && let Some(s) = &self.session
        {
            s.send(Command::Cancel);
        }
        self.queue.clear();
        self.current = None;
        self.waiting = false;
        self.progress = None;
        self.conflict = false;
        self.message = msg;
    }
    fn poll(&mut self) -> Result<()> {
        for _ in 0..256 {
            let Some(event) = self.session.as_ref().and_then(|s| s.poll()) else {
                break;
            };
            match event {
                SessionEvent::Ready => {
                    self.connected = true;
                    self.send(Command::List(String::new()));
                }
                SessionEvent::Files(p, rows) => {
                    self.waiting = false;
                    if let Some(task) = self.current.clone() {
                        ensure!(
                            task.entry.folder && !self.upload && task.remote == p,
                            "目录响应与传输任务不符"
                        );
                        self.enqueue(rows, &task.local, &task.remote)?;
                        self.advance(false)?;
                    } else {
                        self.remote.set(p, rows);
                    }
                }
                SessionEvent::Progress(a, b) => self.progress = Some((a, b)),
                SessionEvent::Done => {
                    self.waiting = false;
                    if self.current.is_some() {
                        self.advance(false)?;
                    } else {
                        self.send(Command::List(self.remote.path.clone()));
                    }
                }
                SessionEvent::Conflict(_) => {
                    self.waiting = false;
                    self.conflict = true;
                }
                SessionEvent::Error(e) => {
                    self.waiting = false;
                    self.cancel(e);
                }
                SessionEvent::Closed => {
                    self.session = None;
                    self.connected = false;
                    self.cancel(if self.message.is_empty() {
                        "文件会话已断开".into()
                    } else {
                        self.message.clone()
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }
    pub fn show(&mut self, ctx: &Context, t: Theme, s: &mut Store) -> bool {
        if ctx.input(|i| i.viewport().close_requested()) {
            return false;
        }
        if self.focus {
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.focus = false;
        }
        if let Err(e) = self.poll() {
            self.cancel(e.to_string());
        }
        let panel = CentralPanel::default()
            .frame(Frame::NONE.fill(t.rail))
            .show(ctx, |ui| -> Result<()> {
                let bounds = ui.max_rect();
                let (w, h) = (bounds.width(), bounds.height());
                let top = rect(0., 0., w, 48.);
                fill(ui, top, 0, t.paper);
                caption(ui, t, top);
                t.icon(ui, "Mark", pos2(30., 24.), 24., WHITE);
                bold(
                    ui,
                    pos2(54., 24.),
                    t.t("文件传输", "File transfer"),
                    15.,
                    t.ink,
                );
                let x = if t.en { 172. } else { 142. };
                line(ui, pos2(x - 16., 16.), pos2(x - 16., 32.), t.line);
                dot(
                    ui,
                    pos2(x, 24.),
                    3.5,
                    if self.connected { t.dot } else { t.hint },
                );
                label(ui, pos2(x + 16., 24.), &self.device.name, 13., t.text);
                let pane_w = (w - 166.) / 2.;
                let pane_h = h - 247.;
                for local in [true, false] {
                    let r = rect(
                        if local { 24. } else { w - pane_w - 24. },
                        69.,
                        pane_w,
                        pane_h,
                    );
                    let name = if local {
                        &s.snapshot.profile.local_name
                    } else {
                        &self.device.name
                    };
                    let pane = if local {
                        &mut self.local
                    } else {
                        &mut self.remote
                    };
                    let act = draw_pane(ui, t, r, pane, local, name, s.preview);
                    if let Some(act) = act
                        && !self.waiting
                        && !s.preview
                    {
                        match act {
                            Action::Drop(from, index) => {
                                if from {
                                    self.local.selected = Some(index);
                                } else {
                                    self.remote.selected = Some(index);
                                }
                                self.start(from)?;
                            }
                            Action::List(path) if local => self.local.local(path)?,
                            Action::List(path) => self.send(Command::List(path)),
                            Action::New => {
                                ensure!(!pane.path.is_empty(), "请先打开文件夹");
                                self.mkdir = Some((local, String::new()));
                            }
                        }
                    }
                }
                let mid = pos2(w / 2., 69. + pane_h / 2.);
                if t.button(
                    ui,
                    rect(mid.x - 44., mid.y - 41., 88., 36.),
                    "ArrowRight",
                    t.t("发送", "Send"),
                    true,
                ) {
                    self.start(true)?;
                }
                if t.button(
                    ui,
                    rect(mid.x - 44., mid.y + 5., 88., 36.),
                    "ArrowLeft",
                    t.t("接收", "Get"),
                    false,
                ) {
                    self.start(false)?;
                }
                let r = rect(24., h - 160., w - 48., 138.);
                panel(ui, r, 14, t.paper, t.line);
                bold(
                    ui,
                    r.min + vec2(21., 29.),
                    t.t("传输任务", "Transfers"),
                    15.,
                    t.ink,
                );
                if let Some((a, b)) = self.progress {
                    let ratio = if b == 0 {
                        0.
                    } else {
                        (a as f32 / b as f32).min(1.)
                    };
                    let x = if t.en { 149. } else { 129. };
                    fill(
                        ui,
                        rect(r.left() + x - 38., r.top() + 16., 83., 26.),
                        6,
                        t.shade(0xebf4ff, 0x1a324a),
                    );
                    center(
                        ui,
                        r.min + vec2(x + 3., 29.),
                        if t.en { "1 active" } else { "1 项进行中" },
                        12.,
                        t.blue,
                    );
                    let local = t.t("本地电脑", "Local PC");
                    let direction = if self.upload {
                        format!("{local}  →  {}", self.device.name)
                    } else {
                        format!("{}  →  {local}", self.device.name)
                    };
                    right(ui, r.right_top() + vec2(-21., 29.), direction, 13., t.muted);
                    t.icon(ui, "Film", r.min + vec2(29., 68.), 16., t.muted);
                    clipped(
                        ui,
                        rect(r.left() + 50., r.top() + 54., r.width() - 350., 28.),
                        &self.filename,
                        14.,
                        t.ink,
                        false,
                    );
                    right(
                        ui,
                        r.right_top() + vec2(-102., 68.),
                        format!("{} / {}", bytes(a), bytes(b)),
                        13.,
                        t.muted,
                    );
                    right(
                        ui,
                        r.right_top() + vec2(-60., 68.),
                        format!("{:.0}%", ratio * 100.),
                        14.,
                        t.ink,
                    );
                    if t.quiet(
                        ui,
                        r.right_top() + vec2(-34., 68.),
                        "X",
                        14.,
                        t.t("取消", "Cancel"),
                    ) {
                        self.cancel(t.t("已取消", "Cancelled").into());
                    }
                    let bar = rect(r.left() + 21., r.top() + 95., r.width() - 42., 5.);
                    fill(ui, bar, 3, t.hover);
                    fill(
                        ui,
                        bar.with_max_x(bar.left() + bar.width() * ratio),
                        3,
                        t.primary,
                    );
                    let speed = (a as f64 / self.started.elapsed().as_secs_f64().max(0.1)) as u64;
                    let msg = if s.preview {
                        "正在发送   ·   12 MB/s   ·   约剩 7 秒".into()
                    } else {
                        format!(
                            "{}   ·   {}/s   ·   {} s",
                            if self.upload {
                                t.t("正在发送", "Sending")
                            } else {
                                t.t("正在接收", "Receiving")
                            },
                            bytes(speed),
                            b.saturating_sub(a) / speed.max(1)
                        )
                    };
                    label(ui, r.min + vec2(21., 118.), msg, 12., t.muted);
                } else {
                    clipped(
                        ui,
                        rect(r.left() + 22., r.top() + 50., r.width() - 205., 45.),
                        if self.message.is_empty() {
                            t.t("暂无传输任务", "No active transfers")
                        } else {
                            &self.message
                        },
                        14.,
                        t.muted,
                        false,
                    );
                    if self.session.is_none()
                        && !s.preview
                        && t.button(
                            ui,
                            rect(r.right() - 130., r.top() + 50., 105., 36.),
                            "",
                            t.t("重新连接", "Reconnect"),
                            true,
                        )
                    {
                        *self = Self::open(s, self.device.clone());
                    }
                }
                resize(ui);
                Ok(())
            });
        if let Err(e) = panel.inner {
            self.message = e.to_string();
        }
        if self.conflict {
            let mut replace = false;
            let mut skip = false;
            let modal = Modal::new(Id::new("file-conflict"))
                .frame(
                    Frame::window(&ctx.style())
                        .corner_radius(14)
                        .inner_margin(24)
                        .fill(t.elev),
                )
                .show(ctx, |ui| {
                    ui.set_width(428.);
                    ui.spacing_mut().item_spacing = vec2(9., 13.);
                    ui.label(
                        RichText::new(t.t("目标文件夹已存在同名文件", "A file already exists"))
                            .size(20.)
                            .strong(),
                    );
                    let name = &self.filename;
                    let msg = if t.en {
                        format!("Continuing will overwrite “{name}”.")
                    } else if self.upload {
                        format!("继续发送会覆盖远程的「{name}」。")
                    } else {
                        format!("继续接收会覆盖本地的「{name}」。")
                    };
                    ui.colored_label(t.muted, msg);
                    Frame::new()
                        .fill(t.panel)
                        .inner_margin(14)
                        .corner_radius(10)
                        .stroke(Stroke::new(1., t.line))
                        .show(ui, |ui| {
                            ui.set_width(398.);
                            for (title, entries) in [
                                (t.t("本地文件", "Local file"), &self.local.rows),
                                (t.t("远程文件", "Remote file"), &self.remote.rows),
                            ] {
                                ui.horizontal(|ui| {
                                    ui.label(title);
                                    if let Some(row) =
                                        entries.iter().find(|v| v.name.eq_ignore_ascii_case(name))
                                    {
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(bytes(row.bytes));
                                                ui.colored_label(t.muted, modified(row.modified));
                                            },
                                        );
                                    }
                                });
                            }
                        });
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        replace = ui
                            .add(
                                Button::new(RichText::new(t.t("替换", "Replace")).color(t.on))
                                    .min_size(vec2(90., 36.))
                                    .fill(t.primary),
                            )
                            .clicked();
                        skip = ui
                            .add(Button::new(t.t("跳过", "Skip")).min_size(vec2(86., 36.)))
                            .clicked();
                        if ui
                            .add(Button::new(t.t("取消", "Cancel")).min_size(vec2(86., 36.)))
                            .clicked()
                        {
                            self.cancel(t.t("已取消", "Cancelled").into());
                        }
                    });
                });
            if modal.should_close() {
                self.cancel(t.t("已取消", "Cancelled").into());
            } else if replace || skip {
                self.conflict = false;
                if !s.preview
                    && let Err(e) = self.advance(replace)
                {
                    self.cancel(e.to_string());
                }
            }
        }
        if let Some((local, mut name)) = self.mkdir.take() {
            let mut create = false;
            let modal = Modal::new(Id::new("mkdir")).show(ctx, |ui| {
                ui.heading(t.t("新建文件夹", "New folder"));
                ui.text_edit_singleline(&mut name);
                create = ui
                    .add_enabled(valid_name(&name), Button::new(t.t("创建", "Create")))
                    .clicked();
            });
            if create {
                if local {
                    let path = child(&self.local.path, &name);
                    if let Err(e) = std::fs::create_dir(path) {
                        self.message = e.to_string();
                    } else if let Err(e) = self.local.local(self.local.path.clone()) {
                        self.message = e.to_string();
                    }
                } else {
                    self.send(Command::Mkdir(child(&self.remote.path, &name)));
                }
            } else if !modal.should_close() {
                self.mkdir = Some((local, name));
            }
        }
        true
    }
}
fn draw_pane(
    ui: &mut Ui,
    t: Theme,
    r: Rect,
    pane: &mut Pane,
    local: bool,
    name: &str,
    preview: bool,
) -> Option<Action> {
    let mut action = None;
    let drop = ui.interact(r, ui.id().with(("destination", local)), Sense::hover());
    if let Some(payload) = drop.dnd_release_payload::<(bool, usize)>()
        && payload.0 != local
    {
        action = Some(Action::Drop(payload.0, payload.1));
    }
    panel(ui, r, 14, t.paper, t.line);
    t.icon(
        ui,
        if local { "Laptop" } else { "Monitor" },
        r.min + vec2(26., 32.),
        19.,
        t.text,
    );
    let title = if local {
        t.t("本地电脑", "Local PC")
    } else {
        t.t("远程电脑", "Remote PC")
    };
    bold(ui, r.min + vec2(45., 32.), title, 15., t.ink);
    let offset = if t.en { 138. } else { 114. };
    clipped(
        ui,
        rect(
            r.left() + offset,
            r.top() + 19.,
            r.width() - offset - 93.,
            26.,
        ),
        name,
        13.,
        t.muted,
        false,
    );
    if t.quiet(
        ui,
        r.right_top() + vec2(-63., 32.),
        "FolderPlus",
        17.,
        t.t("新建文件夹", "New folder"),
    ) {
        action = Some(Action::New);
    }
    if t.quiet(
        ui,
        r.right_top() + vec2(-25., 32.),
        "RefreshCw",
        17.,
        t.t("刷新", "Refresh"),
    ) {
        action = Some(Action::List(pane.path.clone()));
    }
    let bar = rect(r.left() + 17., r.top() + 63., r.width() - 34., 36.);
    fill(ui, bar, 8, t.rail);
    if t.quiet(
        ui,
        bar.left_center() + vec2(18., 0.),
        "ArrowUp",
        16.,
        t.t("上一级", "Go up"),
    ) {
        action = Some(Action::List(parent(&pane.path)));
    }
    line(
        ui,
        bar.left_center() + vec2(37., -8.),
        bar.left_center() + vec2(37., 8.),
        t.outline,
    );
    let path = if pane.path.is_empty() {
        t.t("此电脑", "This PC").to_owned()
    } else {
        pane.path.trim_end_matches('\\').replace('\\', "    ›    ")
    };
    clipped(
        ui,
        rect(bar.left() + 49., bar.top(), bar.width() - 54., 36.),
        &path,
        13.,
        t.text,
        false,
    );
    let columns = if r.width() >= 411. {
        [27., r.width() - 200., r.width() - 27.]
    } else {
        [27., r.width() - 161., r.width() - 20.]
    };
    label(
        ui,
        r.min + vec2(columns[0], 127.),
        t.t("名称", "Name"),
        12.,
        t.muted,
    );
    label(
        ui,
        r.min + vec2(columns[1], 127.),
        t.t("修改时间", "Modified"),
        12.,
        t.muted,
    );
    right(
        ui,
        r.min + vec2(columns[2], 127.),
        t.t("大小", "Size"),
        12.,
        t.muted,
    );
    let list = rect(
        r.left() + 17.,
        r.top() + 150.,
        r.width() - 34.,
        r.height() - 194.,
    );
    line(
        ui,
        list.left_top() - vec2(0., 5.),
        list.right_top() - vec2(0., 5.),
        t.line,
    );
    line(ui, list.left_bottom(), list.right_bottom(), t.line);
    ui.scope_builder(UiBuilder::new().max_rect(list), |ui| {
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ScrollArea::vertical()
            .id_salt(("files", local, &pane.path))
            .show_rows(ui, 43., pane.rows.len(), |ui, range| {
                for i in range {
                    let row = &pane.rows[i];
                    let (r, res) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 43.),
                        Sense::click_and_drag(),
                    );
                    res.dnd_set_drag_payload((local, i));
                    if res.drag_started() {
                        pane.selected = Some(i);
                    }
                    let selected = pane.selected == Some(i);
                    if selected || res.hovered() {
                        fill(ui, r, 6, if selected { t.soft } else { t.hover });
                    }
                    if res.clicked() {
                        pane.selected = Some(i);
                    }
                    if res.double_clicked()
                        && row.folder
                        && (drive(&row.name) || valid_name(&row.name))
                    {
                        action = Some(Action::List(child(&pane.path, &row.name)));
                    }
                    let p = r.left_center();
                    t.icon(
                        ui,
                        symbol(row),
                        p + vec2(18., 0.),
                        17.,
                        if selected {
                            t.primary
                        } else if row.folder {
                            t.shade(0xa35d11, 0xffc270)
                        } else {
                            t.muted
                        },
                    );
                    clipped(
                        ui,
                        rect(p.x + 37., p.y - 17., columns[1] - 62., 34.),
                        &row.name,
                        13.,
                        if selected { t.primary } else { t.ink },
                        false,
                    );
                    let stamp = if preview {
                        if local {
                            [
                                "今天 10:30",
                                "昨天 18:30",
                                "今天 10:31",
                                "今天 10:20",
                                "周三 16:22",
                            ][i]
                        } else {
                            ["今天 10:31", "昨天 16:30", "周三 12:49", "周一 09:38"][i]
                        }
                        .to_string()
                    } else {
                        modified(row.modified)
                    };
                    label(ui, p + vec2(columns[1] - 17., 0.), stamp, 12., t.muted);
                    right(
                        ui,
                        r.right_center() - vec2(10., 0.),
                        if row.folder {
                            "—".into()
                        } else {
                            bytes(row.bytes)
                        },
                        12.,
                        t.muted,
                    );
                }
            });
    });
    let status = if t.en {
        format!(
            "{} items{}",
            pane.rows.len(),
            if pane.selected.is_some() {
                "   ·   1 selected"
            } else {
                ""
            }
        )
    } else {
        format!(
            "{} 个项目{}",
            pane.rows.len(),
            if pane.selected.is_some() {
                "   ·   已选中 1 个"
            } else {
                ""
            }
        )
    };
    label(ui, r.left_bottom() + vec2(22., -21.), status, 12., t.muted);
    action
}
