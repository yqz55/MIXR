//! One authenticated file session accepts one operation at a time. Each queued
//! item owns both paths, including the destination captured when it was dropped.
use super::child;
use crate::{Command, Device, Entry, Kind, Session, SessionEvent, Store};
use anyhow::{Context, Result, ensure};
use mixr_transfer::{Place, PlaceKind, check_local, drive, valid_name};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};

const MAX_ITEMS: usize = 50_000;

struct Task {
    local: String,
    remote: String,
    entry: Entry,
}

fn local_entry(path: &Path) -> Result<Entry> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("无效的本地文件名")?;
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() || meta.is_dir(), "请选择普通文件或文件夹");
    Ok(Entry {
        name: name.to_owned(),
        folder: meta.is_dir(),
        bytes: if meta.is_file() { meta.len() } else { 0 },
        modified: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_secs()),
    })
}

fn local_path(path: &Path) -> Result<&str> {
    path.to_str().context("本地路径包含无法表示的字符")
}

impl Task {
    fn new(local: &str, remote: &str, entry: Entry) -> Result<Self> {
        ensure!(!remote.is_empty(), "请先打开被控端的磁盘或文件夹");
        ensure!(valid_name(&entry.name), "文件或文件夹名称无效");
        let local = child(local, &entry.name);
        let remote = child(remote, &entry.name);
        ensure!(
            local.encode_utf16().count() <= 1024 && remote.encode_utf16().count() <= 1024,
            "文件夹层级过深"
        );
        Ok(Self {
            local,
            remote,
            entry,
        })
    }

    fn dropped(path: &Path, remote: &str) -> Result<Self> {
        let path = check_local(local_path(path)?)?;
        let parent = path.parent().context("不能上传整个磁盘")?;
        Self::new(local_path(parent)?, remote, local_entry(&path)?)
    }
}

fn children(local: &str, remote: &str, rows: Vec<Entry>) -> Result<Vec<Task>> {
    rows.into_iter()
        .map(|entry| Task::new(local, remote, entry))
        .collect()
}

pub(super) fn directory(input: &str) -> Result<String> {
    ensure!(input.encode_utf16().count() <= 1024, "路径过长");
    let mut path = input.trim().replace('/', "\\");
    if path.is_empty() {
        return Ok(path);
    }
    if path.len() == 2 && path.ends_with(':') {
        path.push('\\');
    }
    let root = path
        .get(..3)
        .filter(|p| drive(p))
        .context("请输入以盘符开头的完整路径")?;
    let mut result = root.to_ascii_uppercase();
    for part in path[3..].split('\\').filter(|p| !p.is_empty()) {
        ensure!(valid_name(part), "路径中包含无效的文件夹名称");
        if !result.ends_with('\\') {
            result.push('\\');
        }
        result.push_str(part);
    }
    Ok(result)
}

enum Pending {
    Idle,
    Listing(String),
    Changing,
    Transfer(Task),
}

pub struct Model {
    pub path: String,
    pub rows: Vec<Entry>,
    pub places: Vec<Place>,
    pub revision: u64,
    pub connected: bool,
    pub progress: Option<(u64, u64)>,
    pub conflict: bool,
    pub filename: String,
    pub upload: bool,
    pub started: Instant,
    pub message: String,
    session: Option<Session>,
    restore: Option<String>,
    preview: bool,
    pending: Pending,
    queue: VecDeque<Task>,
    conflict_local: Option<Entry>,
}

impl Model {
    pub fn open(s: &Store, device: &Device, restore: Option<String>) -> Self {
        let session = s
            .runtime
            .as_ref()
            .map(|r| r.connect(device.clone(), Kind::Files));
        Self {
            restore,
            ..Self::new(session, s.preview)
        }
    }

    fn new(session: Option<Session>, preview: bool) -> Self {
        Self {
            session,
            restore: None,
            preview,
            path: String::new(),
            rows: Vec::new(),
            places: Vec::new(),
            revision: 0,
            connected: preview,
            progress: None,
            conflict: false,
            filename: String::new(),
            upload: true,
            started: Instant::now(),
            message: String::new(),
            pending: Pending::Idle,
            queue: VecDeque::new(),
            conflict_local: None,
        }
    }

    pub fn offline(&self) -> bool {
        !self.connected && self.session.is_none()
    }

    pub fn changing(&self) -> bool {
        matches!(self.pending, Pending::Changing)
    }

    pub fn busy(&self) -> bool {
        !matches!(self.pending, Pending::Idle)
            || self.conflict
            || self.session.is_some() && !self.connected
    }

    pub fn can_upload(&self) -> bool {
        self.connected
            && !self.preview
            && !self.path.is_empty()
            && !self.conflict
            && (!self.busy() || self.upload && matches!(self.pending, Pending::Transfer(_)))
    }

    fn send(&self, command: Command) {
        if let Some(session) = &self.session {
            session.send(command);
        }
    }

    fn listing(&mut self, path: String) -> Command {
        self.pending = Pending::Listing(path.clone());
        Command::List(path)
    }

    fn show_directory(&mut self, path: String, rows: Vec<Entry>) {
        self.pending = Pending::Idle;
        self.path = path;
        self.rows = rows;
        self.revision += 1;
    }

    pub fn list(&mut self, path: String) {
        if self.busy() || !self.connected {
            return;
        }
        self.message.clear();
        match directory(&path) {
            Ok(path) if self.preview => {
                let rows = crate::preview::file_listing(&path, &self.places);
                self.show_directory(path, rows);
            }
            Ok(path) => {
                let command = self.listing(path);
                self.send(command);
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    pub fn mkdir(&mut self, name: &str) {
        if self.busy() || !self.connected {
            return;
        }
        self.message.clear();
        if self.path.is_empty() {
            self.message = "请先打开被控端的磁盘或文件夹".into();
        } else if !valid_name(name) {
            self.message = "文件夹名称无效".into();
        } else if self.rows.iter().any(|e| e.name.eq_ignore_ascii_case(name)) {
            self.message = "已存在同名文件或文件夹".into();
        } else if self.preview {
            self.rows.push(Entry {
                name: name.into(),
                folder: true,
                ..Default::default()
            });
            self.revision += 1;
        } else {
            self.pending = Pending::Changing;
            self.send(Command::Mkdir(child(&self.path, name)));
        }
    }

    fn can_edit(&self, entry: &Entry) -> bool {
        self.connected
            && !self.busy()
            && !self.path.is_empty()
            && valid_name(&entry.name)
            && self.rows.contains(entry)
    }

    pub fn can_rename(&self, entry: &Entry, name: &str) -> bool {
        mixr_transfer::valid_remote_name(name)
            && !self
                .rows
                .iter()
                .any(|row| row.name != entry.name && row.name.eq_ignore_ascii_case(name))
    }

    pub fn rename(&mut self, entry: &Entry, new_name: &str) {
        if !self.can_edit(entry) || entry.name == new_name || !self.can_rename(entry, new_name) {
            return;
        }
        self.message.clear();
        if self.preview {
            if let Some(row) = self.rows.iter_mut().find(|row| *row == entry) {
                row.name = new_name.into();
                self.revision += 1;
            }
        } else {
            self.pending = Pending::Changing;
            self.send(Command::Rename {
                path: child(&self.path, &entry.name),
                new_name: new_name.into(),
                folder: entry.folder,
            });
        }
    }

    pub fn delete(&mut self, entry: &Entry) {
        if !self.can_edit(entry) {
            return;
        }
        self.message.clear();
        if self.preview {
            self.rows.retain(|row| row != entry);
            self.revision += 1;
        } else {
            self.pending = Pending::Changing;
            self.send(Command::Delete {
                path: child(&self.path, &entry.name),
                folder: entry.folder,
            });
        }
    }

    pub fn upload(&mut self, paths: Vec<PathBuf>) {
        if !self.can_upload() || paths.is_empty() {
            self.message = if self.path.is_empty() {
                "请先打开被控端的磁盘或文件夹"
            } else if self.busy() {
                "请等待当前文件操作完成"
            } else {
                "无法接收拖入的文件"
            }
            .into();
            return;
        }
        if self.queue.len() + paths.len() > MAX_ITEMS {
            self.message = "传输项目过多".into();
            return;
        }
        // Validate the whole drop before appending it to an existing transfer.
        let tasks = paths
            .iter()
            .map(|path| Task::dropped(path, &self.path))
            .collect();
        self.start(true, tasks);
    }

    pub fn download(&mut self, rows: Vec<Entry>, destination: PathBuf) {
        if self.busy() || !self.connected || self.preview {
            return;
        }
        let tasks = (|| {
            ensure!(!rows.is_empty(), "请选择要下载的文件或文件夹");
            ensure!(rows.len() <= MAX_ITEMS, "传输项目过多");
            let folder = check_local(local_path(&destination)?)?;
            ensure!(folder.is_dir(), "本地目标文件夹不存在");
            children(local_path(&folder)?, &self.path, rows)
        })();
        self.start(false, tasks);
    }

    fn start(&mut self, upload: bool, tasks: Result<Vec<Task>>) {
        match tasks {
            Ok(tasks) => {
                self.message.clear();
                self.queue.extend(tasks);
                if !self.busy() {
                    self.upload = upload;
                    let result = self.advance(false);
                    self.dispatch(result);
                }
            }
            Err(e) => self.message = e.to_string(),
        }
    }

    fn advance(&mut self, replace: bool) -> Result<Option<Command>> {
        self.conflict = false;
        self.conflict_local = None;
        if !replace {
            let Some(task) = self.queue.pop_front() else {
                self.pending = Pending::Idle;
                self.progress = None;
                self.message = "传输完成".into();
                return Ok(self.upload.then(|| self.listing(self.path.clone())));
            };
            self.pending = Pending::Transfer(task);
        }
        let Pending::Transfer(task) = &self.pending else {
            anyhow::bail!("没有待处理的传输任务");
        };
        self.filename.clone_from(&task.entry.name);
        self.progress = Some((0, task.entry.bytes));
        self.started = Instant::now();
        let local = task.local.clone();
        let remote = task.remote.clone();
        let command = if task.entry.folder {
            if self.upload {
                let rows = mixr_transfer::list_local(&local)?;
                ensure!(self.queue.len() + rows.len() <= MAX_ITEMS, "传输项目过多");
                self.queue.extend(children(&local, &remote, rows)?);
                Command::Mkdir(remote)
            } else {
                let path = check_local(&local)?;
                if !path.try_exists()? {
                    std::fs::create_dir(&path)?;
                }
                ensure!(check_local(&local)?.is_dir(), "目标文件夹无效");
                Command::List(remote)
            }
        } else if self.upload {
            Command::Upload {
                local,
                remote,
                replace,
            }
        } else {
            Command::Download {
                local,
                remote,
                replace,
                bytes: task.entry.bytes,
            }
        };
        Ok(Some(command))
    }

    pub fn conflict_entries(&self) -> (Option<Entry>, Option<Entry>) {
        let remote = match &self.pending {
            Pending::Transfer(task) if !self.upload => Some(task.entry.clone()),
            Pending::Transfer(task) if child(&self.path, &task.entry.name) != task.remote => None,
            _ => self
                .rows
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(&self.filename))
                .cloned(),
        };
        (self.conflict_local.clone(), remote)
    }

    pub fn resolve(&mut self, replace: bool) {
        if !self.conflict {
            return;
        }
        if self.preview {
            self.reset(String::new());
        } else {
            let result = self.advance(replace);
            self.dispatch(result);
        }
    }

    fn reset(&mut self, msg: String) {
        self.queue.clear();
        self.pending = Pending::Idle;
        self.progress = None;
        self.conflict = false;
        self.conflict_local = None;
        self.message = msg;
    }

    fn finish_interrupted(&mut self, msg: String) -> Option<Command> {
        // Re-read a partial batch after cancellation or an error. A listing
        // also prevents late progress/done events advancing a new transfer.
        let refresh = self.changing() || matches!(self.pending, Pending::Transfer(_));
        self.reset(msg);
        refresh.then(|| self.listing(self.path.clone()))
    }

    pub fn cancel(&mut self, msg: String) {
        if self.busy() && !self.conflict {
            self.send(Command::Cancel);
        }
        if let Some(command) = self.finish_interrupted(msg) {
            self.send(command);
        }
    }

    fn handle(&mut self, event: SessionEvent) -> Result<Option<Command>> {
        match event {
            SessionEvent::Ready => {
                self.connected = true;
                return Ok(Some(self.listing(String::new())));
            }
            SessionEvent::Files(path, rows, places) => match &self.pending {
                Pending::Listing(requested) if &path == requested => {
                    let first = self.revision == 0;
                    if path.is_empty() {
                        self.places = places;
                    }
                    // Fetch drives and shortcuts first. Keep them as a fallback if the
                    // previous folder has moved or is no longer accessible.
                    self.show_directory(path, rows);
                    if first {
                        // Some("") means the user deliberately left This PC open.
                        let target = self.restore.take().or_else(|| {
                            self.places
                                .iter()
                                .find(|p| p.kind == PlaceKind::Desktop)
                                .map(|p| p.path.clone())
                        });
                        if let Some(path) = target.filter(|p| !p.is_empty()) {
                            return Ok(Some(self.listing(path)));
                        }
                    }
                }
                Pending::Transfer(task) if !self.upload && task.entry.folder => {
                    ensure!(task.remote == path, "目录响应与传输任务不符");
                    ensure!(self.queue.len() + rows.len() <= MAX_ITEMS, "传输项目过多");
                    self.queue
                        .extend(children(&task.local, &task.remote, rows)?);
                    return self.advance(false);
                }
                _ => {}
            },
            SessionEvent::Progress(done, total) if matches!(self.pending, Pending::Transfer(_)) => {
                self.progress = Some((done, total));
            }
            SessionEvent::Done => match self.pending {
                Pending::Changing => return Ok(Some(self.listing(self.path.clone()))),
                Pending::Transfer(_) => return self.advance(false),
                _ => {}
            },
            SessionEvent::Conflict(path) => {
                if let Pending::Transfer(task) = &self.pending {
                    let target = if self.upload {
                        &task.remote
                    } else {
                        &task.local
                    };
                    ensure!(&path == target, "冲突记录与传输任务不符");
                    self.conflict_local = if self.upload {
                        Some(task.entry.clone())
                    } else {
                        check_local(&task.local).and_then(|p| local_entry(&p)).ok()
                    };
                    self.conflict = true;
                }
            }
            SessionEvent::Error(e) => return Ok(self.finish_interrupted(e)),
            SessionEvent::Closed => {
                self.session = None;
                self.connected = false;
                let message = if self.message.is_empty() {
                    "文件会话已断开".into()
                } else {
                    std::mem::take(&mut self.message)
                };
                self.reset(message);
            }
            _ => {}
        }
        Ok(None)
    }

    fn dispatch(&mut self, result: Result<Option<Command>>) {
        match result {
            Ok(Some(command)) => self.send(command),
            Ok(None) => {}
            Err(e) => {
                if let Some(command) = self.finish_interrupted(e.to_string()) {
                    self.send(command);
                }
            }
        }
    }

    pub fn poll(&mut self) {
        for _ in 0..256 {
            let Some(event) = self.session.as_ref().and_then(Session::poll) else {
                break;
            };
            let result = self.handle(event);
            self.dispatch(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mixr_transfer::{Client, Host, Notice, Request};

    #[test]
    fn addresses_are_remote_drive_paths() {
        assert_eq!(directory("").unwrap(), "");
        assert_eq!(directory("d:").unwrap(), r"D:\");
        assert_eq!(directory(r"e:/工作\\项目\").unwrap(), r"E:\工作\项目");
        for path in [r"\\share\data", r"C:relative", r"C:\..\x", r"C:\NUL"] {
            assert!(directory(path).is_err());
        }
    }

    #[test]
    fn drag_is_atomic_and_preserves_the_confirmed_destination() -> Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let first = tmp.path().join("一.txt");
        let second = tmp.path().join("二.txt");
        std::fs::write(&first, b"1")?;
        std::fs::write(&second, b"2")?;
        let mut model = Model::new(None, false);
        model.connected = true;
        model.path = r"D:\共享".into();
        model.upload(vec![first.clone(), tmp.path().join("不存在.txt")]);
        assert!(!model.busy() && model.queue.is_empty());
        model.upload(vec![first]);
        assert!(model.can_upload() && model.busy());
        model.upload(vec![second]);
        assert_eq!(model.queue.len(), 1);
        model.list(r"E:\另一个位置".into());
        assert_eq!(model.path, r"D:\共享");
        let Some(Command::Upload {
            remote, replace, ..
        }) = model.handle(SessionEvent::Done)?
        else {
            panic!("expected the second queued file");
        };
        assert_eq!(remote, r"D:\共享\二.txt");
        assert!(!replace);
        model.cancel("已取消".into());
        model.handle(SessionEvent::Progress(1, 1))?;
        assert!(model.progress.is_none() && !model.can_upload());
        Ok(())
    }

    #[test]
    fn edit_waits_for_a_fresh_listing_and_keeps_remote_errors_visible() -> Result<()> {
        let mut model = Model::new(None, false);
        model.connected = true;
        let file = Entry {
            name: "文件.txt".into(),
            ..Default::default()
        };
        let dir = r"D:\工作";
        model.show_directory(dir.into(), vec![file.clone()]);
        model.rename(&file, "新名称.txt");
        assert!(model.changing() && !model.can_upload());
        assert_eq!(model.rows, [file.clone()]);
        let error = SessionEvent::Error("请更新被控端".into());
        assert!(matches!(model.handle(error)?, Some(Command::List(p)) if p == dir));
        model.handle(SessionEvent::Files(dir.into(), vec![file.clone()], vec![]))?;
        assert_eq!(model.message, "请更新被控端");
        model.delete(&file);
        assert!(model.changing());
        assert!(matches!(model.handle(SessionEvent::Done)?, Some(Command::List(p)) if p == dir));
        assert_eq!(model.rows, [file]);
        model.handle(SessionEvent::Files(dir.into(), vec![], vec![]))?;
        assert!(model.message.is_empty() && model.rows.is_empty() && !model.busy());
        Ok(())
    }

    #[test]
    fn restores_last_folder_once_and_respects_an_explicit_drive_list() -> Result<()> {
        let root = || {
            SessionEvent::Files(
                String::new(),
                vec![Entry {
                    name: r"D:\".into(),
                    folder: true,
                    ..Default::default()
                }],
                vec![Place {
                    path: r"D:\桌面".into(),
                    label: "桌面".into(),
                    kind: PlaceKind::Desktop,
                }],
            )
        };
        let mut model = Model::new(None, false);
        model.restore = Some(r"D:\项目".into());
        model.handle(SessionEvent::Ready)?;
        assert!(matches!(model.handle(root())?, Some(Command::List(p)) if p == r"D:\项目"));
        assert!(model.busy() && model.path.is_empty());
        model.handle(SessionEvent::Files(r"D:\项目".into(), vec![], vec![]))?;
        assert_eq!(model.path, r"D:\项目");
        assert_eq!(model.places.len(), 1);
        model.list(String::new());
        assert!(model.handle(root())?.is_none());

        let mut model = Model::new(None, false);
        model.restore = Some(String::new());
        model.handle(SessionEvent::Ready)?;
        assert!(model.handle(root())?.is_none());
        assert!(model.path.is_empty() && !model.busy());

        let mut model = Model::new(None, false);
        model.restore = Some(r"D:\已移动".into());
        model.handle(SessionEvent::Ready)?;
        model.handle(root())?;
        let error = SessionEvent::Error("目录不存在".into());
        assert!(model.handle(error)?.is_none());
        assert!(model.path.is_empty() && !model.busy());
        assert_eq!(model.rows[0].name, r"D:\");
        Ok(())
    }

    #[test]
    fn desktop_is_tried_once_and_drive_list_survives_failure() -> Result<()> {
        let mut model = Model::new(None, false);
        let desktop = Place {
            path: r"D:\重定向\桌面".into(),
            label: "桌面".into(),
            kind: PlaceKind::Desktop,
        };
        let drive = Entry {
            name: r"D:\".into(),
            folder: true,
            ..Default::default()
        };
        let root =
            || SessionEvent::Files(String::new(), vec![drive.clone()], vec![desktop.clone()]);
        assert!(
            matches!(model.handle(SessionEvent::Ready)?, Some(Command::List(path)) if path.is_empty())
        );
        assert!(matches!(model.handle(root())?, Some(Command::List(path)) if path == desktop.path));
        assert!(!model.can_upload());
        model.handle(SessionEvent::Error("目录已移动".into()))?;
        assert_eq!(model.rows, [drive.clone()]);
        assert!(!model.busy() && !model.can_upload());
        model.list(String::new());
        assert!(model.handle(root())?.is_none());
        model.list(desktop.path.clone());
        model.handle(SessionEvent::Files(desktop.path.clone(), vec![], vec![]))?;
        assert!(model.can_upload());
        model.handle(SessionEvent::Closed)?;
        assert!(model.offline() && !model.can_upload());
        Ok(())
    }

    // Loop the model's commands through the real wire records and both file
    // endpoints. No device enrollment, user data or network is involved.
    fn transfer(model: &mut Model) -> Result<()> {
        let mut host = Host::default();
        let mut client = Client::default();
        // Calling this helper again after a conflict authorizes replacement.
        let mut next = model.advance(model.conflict)?;
        while let Some(command) = next.take() {
            let request = match command {
                Command::Upload {
                    local,
                    remote,
                    replace,
                } => Request::Upload {
                    local,
                    remote,
                    replace,
                },
                Command::Download {
                    local,
                    remote,
                    replace,
                    bytes,
                } => Request::Download {
                    local,
                    remote,
                    replace,
                    bytes,
                },
                Command::List(path) => Request::List(path),
                Command::Mkdir(path) => Request::Mkdir(path),
                _ => unreachable!(),
            };
            if let Some(frame) = client.start(request)? {
                host.receive(frame)?;
            }
            for _ in 0..128 {
                if let Some(frame) = host.next_frame()? {
                    client.receive(frame)?;
                }
                if let Some(frame) = client.next_frame()? {
                    host.receive(frame)?;
                }
                if !client.busy() {
                    break;
                }
            }
            assert!(!client.busy());
            while let Some(event) = client.notice() {
                next = model.handle(match event {
                    Notice::Files(path, rows, places) => SessionEvent::Files(path, rows, places),
                    Notice::Progress(now, total) => SessionEvent::Progress(now, total),
                    Notice::Done => SessionEvent::Done,
                    Notice::Conflict(path) => SessionEvent::Conflict(path),
                })?;
            }
        }
        Ok(())
    }

    #[test]
    fn drop_multiple_sources_and_download_tree() -> Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let src = tmp.path().join("本机");
        let dst = tmp.path().join("被控端");
        let back = tmp.path().join("下载");
        let folder = src.join("资料");
        let first = src.join("文件.txt");
        let second = tmp.path().join("外部.txt");
        std::fs::create_dir_all(&folder)?;
        std::fs::create_dir(&dst)?;
        std::fs::create_dir(&back)?;
        std::fs::write(&first, b"first")?;
        std::fs::write(&second, b"second")?;
        std::fs::write(folder.join("内容.bin"), [42; 180_000])?;
        let mut model = Model::new(None, false);
        model.connected = true;
        model.path = local_path(&dst)?.into();
        for item in [&first, &second, &folder] {
            model.queue.push_back(Task::dropped(item, &model.path)?);
        }
        transfer(&mut model)?;
        assert!(!model.busy());
        assert_eq!(model.rows.len(), 3);
        assert_eq!(std::fs::read(dst.join("文件.txt"))?, b"first");
        assert_eq!(std::fs::read(dst.join("外部.txt"))?, b"second");
        assert_eq!(
            std::fs::read(dst.join(r"资料\内容.bin"))?,
            vec![42; 180_000]
        );
        model.upload = false;
        model.queue.extend(children(
            local_path(&back)?,
            &model.path,
            model.rows.clone(),
        )?);
        transfer(&mut model)?;
        assert!(!model.busy());
        assert_eq!(
            std::fs::read(back.join(r"资料\内容.bin"))?,
            vec![42; 180_000]
        );
        assert_eq!(std::fs::read(back.join("外部.txt"))?, b"second");
        model.upload = true;
        std::fs::write(&first, b"replacement")?;
        model.queue.push_back(Task::dropped(&first, &model.path)?);
        transfer(&mut model)?;
        assert!(model.conflict && !model.can_upload());
        let (local, remote) = model.conflict_entries();
        assert_eq!(local.unwrap().bytes, 11);
        assert_eq!(remote.unwrap().bytes, 5);
        assert_eq!(std::fs::read(dst.join("文件.txt"))?, b"first");
        transfer(&mut model)?;
        assert!(!model.conflict && !model.busy());
        assert_eq!(std::fs::read(dst.join("文件.txt"))?, b"replacement");
        model.download(model.rows.clone(), back.clone());
        assert!(!model.upload && model.busy());
        model.cancel("已取消".into());
        assert!(model.queue.is_empty() && model.progress.is_none() && !model.conflict);
        Ok(())
    }

    #[test]
    fn download_conflict_skip_advances_without_overwriting() -> Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let original = tmp.path().join("原件.txt");
        std::fs::write(&original, b"saved")?;
        let mut model = Model::new(None, false);
        model.path = r"E:\文档".into();
        model.connected = true;
        let entries = ["原件.txt", "另一份.txt"].map(|name| Entry {
            name: name.into(),
            bytes: 25,
            ..Default::default()
        });
        model.download(entries.to_vec(), tmp.path().into());
        model.handle(SessionEvent::Conflict(local_path(&original)?.into()))?;
        let (local, remote) = model.conflict_entries();
        assert_eq!(local.unwrap().bytes, 5);
        assert_eq!(remote.unwrap().bytes, 25);
        model.resolve(false);
        assert!(!model.conflict && model.busy());
        assert_eq!(model.filename, "另一份.txt");
        assert_eq!(std::fs::read(original)?, b"saved");
        Ok(())
    }
}
