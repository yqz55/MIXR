//! One active operation per authenticated file channel. The caller drives
//! next() one block at a time so cancellation and revocation can interrupt IO.
pub mod records {
    include!(concat!(env!("OUT_DIR"), "/mixr.records.rs"));

    impl CursorImage {
        /// Check the exact buffer sizes before handing either plane to GDI.
        pub fn valid(&self) -> bool {
            let edge = mixr_media::MAX_CURSOR_EDGE as u32;
            if !(1..=edge).contains(&self.width)
                || !(1..=edge).contains(&self.height)
                || self.hot_x >= self.width
                || self.hot_y >= self.height
            {
                return false;
            }
            let pixels = (self.width * self.height) as usize;
            self.bgra.len() == pixels * 4
                && (self.mask.is_empty()
                    || (self.mask.len() == pixels && self.mask.iter().all(|&m| m == 0 || m == 255)))
        }
    }
}
mod edits;
mod paths;
mod places;
use anyhow::{Context, Result, bail, ensure};
use mixr_media::{Frame, Op};
use paths::{Pending, Source};
pub use paths::{drive, valid_name};
pub use places::{Place, PlaceKind};
use prost::Message;
use records::*;
use std::collections::VecDeque;
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub bytes: u64,
    pub modified: u64,
}
pub fn list_local(path: &str) -> Result<Vec<Entry>> {
    paths::list(path, false)
}
pub fn check_local(path: &str) -> Result<std::path::PathBuf> {
    paths::check(path, false)
}
pub fn valid_remote_name(name: &str) -> bool {
    paths::valid_part(name, true)
}
fn frame(op: Op, id: i32, msg: impl Message) -> Frame {
    Frame::new(op, id, 0, msg.encode_to_vec())
}
fn done(op: Op, id: i32) -> Frame {
    frame(op, id, FileTransferDone { id, file_num: 0 })
}
fn failure(id: i32, error: &str) -> Frame {
    let mut r = frame(
        Op::Receipt,
        id,
        FileTransferError {
            id,
            error: error.into(),
            file_num: 0,
        },
    );
    r.b = -1;
    r
}
fn receipt(f: &Frame) -> Result<()> {
    let m = FileTransferDone::decode(f.data.as_slice())?;
    ensure!(m.id == f.a && m.file_num == 0, "错误的完成记录");
    Ok(())
}
fn append(p: &mut Pending, f: &Frame) -> Result<()> {
    let b = FileTransferBlock::decode(f.data.as_slice())?;
    ensure!(
        b.id == f.a && b.file_num == 0 && b.blk_id == p.index && !b.compressed,
        "分块序号或格式错误"
    );
    p.append(&b.data)
}
#[derive(Default)]
pub struct Host {
    upload: Option<(i32, Pending)>,
    download: Option<(i32, Source)>,
    edit: Option<(i32, edits::Edit)>,
    out: VecDeque<Frame>,
}
impl Host {
    pub fn receive(&mut self, f: Frame) -> Result<()> {
        let id = f.a;
        ensure!(
            id > 0
                && matches!(
                    f.op,
                    Op::Cancel
                        | Op::List
                        | Op::Fetch
                        | Op::Put
                        | Op::MakeDirectory
                        | Op::FileEdit
                        | Op::Chunk
                        | Op::Finish
                ),
            "无效的文件操作"
        );
        if self.handle(f).is_err() {
            self.cancel(id);
            self.out.push_back(failure(
                id,
                "无法完成文件操作，请检查目录、权限与磁盘空间。",
            ));
        }
        ensure!(self.out.len() <= 400, "请求过多");
        Ok(())
    }
    fn cancel(&mut self, id: i32) {
        if self.upload.as_ref().is_some_and(|v| v.0 == id) {
            self.upload = None
        }
        if self.download.as_ref().is_some_and(|v| v.0 == id) {
            self.download = None
        }
        if self.edit.as_ref().is_some_and(|v| v.0 == id) {
            self.edit = None
        }
        self.out.retain(|f| f.a != id);
    }
    fn handle(&mut self, f: Frame) -> Result<()> {
        let id = f.a;
        let data = f.data.as_slice();
        if f.op == Op::Cancel {
            ensure!(FileTransferCancel::decode(data)?.id == id, "取消编号错误");
            self.cancel(id);
            return Ok(());
        }
        if matches!(f.op, Op::Chunk | Op::Finish) {
            if !self.upload.as_ref().is_some_and(|v| v.0 == id) {
                return Ok(());
            }
            if f.op == Op::Chunk {
                return append(&mut self.upload.as_mut().unwrap().1, &f);
            }
            receipt(&f)?;
            self.upload.take().unwrap().1.commit()?;
            self.out.push_back(done(Op::Receipt, id));
            return Ok(());
        }
        ensure!(
            self.upload.is_none()
                && self.download.is_none()
                && self.edit.is_none()
                && self.out.is_empty(),
            "前一操作尚未完成"
        );
        match f.op {
            Op::List => {
                let req = ReadDir::decode(data)?;
                ensure!(!req.include_hidden, "不支持隐藏文件");
                for rows in paths::list(&req.path, true)?.chunks(128) {
                    let entries = rows
                        .iter()
                        .map(|r| FileEntry {
                            entry_type: if drive(&r.name) {
                                3
                            } else if r.folder {
                                0
                            } else {
                                4
                            },
                            name: r.name.clone(),
                            size: r.bytes,
                            modified_time: r.modified,
                            is_hidden: false,
                        })
                        .collect();
                    self.out.push_back(frame(
                        Op::Items,
                        id,
                        FileDirectory {
                            id,
                            entries,
                            path: String::new(),
                            mixr_places: if req.path.is_empty() {
                                places::enumerate(rows)
                            } else {
                                Vec::new()
                            },
                        },
                    ))
                }
            }
            Op::MakeDirectory => {
                let req = FileDirCreate::decode(data)?;
                ensure!(req.id == id, "请求编号错误");
                let p = paths::check(&req.path, true)?;
                if !p.is_dir() {
                    std::fs::create_dir(p)?
                }
            }
            Op::FileEdit => {
                let req = FileEdit::decode(data)?;
                ensure!(req.id == id, "请求编号错误");
                self.edit = Some((id, edits::Edit::new(req)?));
                return Ok(());
            }
            Op::Put => {
                let r = FileTransferReceiveRequest::decode(data)?;
                ensure!(
                    r.id == id && r.files.is_empty() && r.file_num == 0,
                    "不支持批量写入"
                );
                if !r.mixr_replace && paths::check(&r.path, true)?.try_exists()? {
                    self.out.push_back(Frame::control(Op::Receipt, id, 2));
                    return Ok(());
                }
                self.upload = Some((
                    id,
                    Pending::new(&r.path, r.total_size, r.mixr_replace, true)?,
                ));
                self.out.push_back(Frame::control(Op::Receipt, id, 1));
                return Ok(());
            }
            Op::Fetch => {
                let r = FileTransferSendRequest::decode(data)?;
                ensure!(
                    r.id == id && !r.include_hidden && r.file_num == 0,
                    "请求无效"
                );
                let src = Source::open(&r.path, true)?;
                ensure!(src.len == r.mixr_size, "文件已变化");
                self.download = Some((id, src));
                return Ok(());
            }
            _ => bail!("操作不被允许"),
        }
        self.out.push_back(done(Op::Receipt, id));
        Ok(())
    }
    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        if let Some(f) = self.out.pop_front() {
            return Ok(Some(f));
        }
        if let Some((id, edit)) = &mut self.edit {
            let result = match edit.advance() {
                Ok(false) => return Ok(None),
                Ok(true) => done(Op::Receipt, *id),
                Err(_) => failure(
                    *id,
                    "操作未完成，请检查重名、文件占用、访问权限和受保护的项目。",
                ),
            };
            self.edit = None;
            return Ok(Some(result));
        }
        if let Some((id, file)) = &mut self.download {
            let id = *id;
            if let Some(b) = file.next(id)? {
                return Ok(Some(b));
            }
            self.download = None;
            return Ok(Some(done(Op::Receipt, id)));
        }
        Ok(None)
    }
}
#[derive(Debug, Clone)]
pub enum Request {
    List(String),
    Mkdir(String),
    Rename {
        path: String,
        new_name: String,
        folder: bool,
    },
    Delete {
        path: String,
        folder: bool,
    },
    Upload {
        local: String,
        remote: String,
        replace: bool,
    },
    Download {
        local: String,
        remote: String,
        bytes: u64,
        replace: bool,
    },
}
#[derive(Debug, Clone)]
pub enum Notice {
    Files(String, Vec<Entry>, Vec<Place>),
    Progress(u64, u64),
    Done,
    Conflict(String),
}
enum Job {
    List(String, Vec<Entry>, Vec<FilePlace>),
    Upload(String, Source, bool),
    Wait,
    Download(Pending, u64),
}
#[derive(Default)]
pub struct Client {
    id: i32,
    job: Option<Job>,
    events: VecDeque<Notice>,
}
impl Client {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
    pub fn notice(&mut self) -> Option<Notice> {
        self.events.pop_front()
    }
    pub fn cancel(&mut self) -> Option<Frame> {
        self.job
            .take()
            .map(|_| frame(Op::Cancel, self.id, FileTransferCancel { id: self.id }))
    }
    pub fn start(&mut self, r: Request) -> Result<Option<Frame>> {
        ensure!(!self.busy(), "正在传输");
        self.id = self.id.checked_add(1).context("请求编号已耗尽")?;
        let id = self.id;
        let edit = |path, folder, action| {
            (
                frame(
                    Op::FileEdit,
                    id,
                    FileEdit {
                        id,
                        path,
                        folder: Some(folder),
                        action: Some(action),
                    },
                ),
                Job::Wait,
            )
        };
        let (f, j) = match r {
            Request::List(path) => (
                frame(
                    Op::List,
                    id,
                    ReadDir {
                        path: path.clone(),
                        include_hidden: false,
                    },
                ),
                Job::List(path, vec![], vec![]),
            ),
            Request::Mkdir(path) => (
                frame(Op::MakeDirectory, id, FileDirCreate { id, path }),
                Job::Wait,
            ),
            Request::Rename {
                path,
                new_name,
                folder,
            } => edit(path, folder, file_edit::Action::Rename(new_name)),
            Request::Delete { path, folder } => edit(path, folder, file_edit::Action::Delete(true)),
            Request::Upload {
                local,
                remote,
                replace,
            } => {
                let s = Source::open(&local, false)?;
                (
                    frame(
                        Op::Put,
                        id,
                        FileTransferReceiveRequest {
                            id,
                            path: remote.clone(),
                            total_size: s.len,
                            mixr_replace: replace,
                            ..Default::default()
                        },
                    ),
                    Job::Upload(remote, s, false),
                )
            }
            Request::Download {
                local,
                remote,
                bytes,
                replace,
            } => {
                if !replace && paths::check(&local, false)?.try_exists()? {
                    self.events.push_back(Notice::Conflict(local));
                    return Ok(None);
                }
                (
                    frame(
                        Op::Fetch,
                        id,
                        FileTransferSendRequest {
                            id,
                            path: remote,
                            mixr_size: bytes,
                            ..Default::default()
                        },
                    ),
                    Job::Download(Pending::new(&local, bytes, replace, false)?, bytes),
                )
            }
        };
        self.job = Some(j);
        Ok(Some(f))
    }
    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        if let Some(Job::Upload(_, src, true)) = &mut self.job {
            if let Some(b) = src.next(self.id)? {
                self.events.push_back(Notice::Progress(src.sent, src.len));
                return Ok(Some(b));
            }
            self.job = Some(Job::Wait);
            return Ok(Some(done(Op::Finish, self.id)));
        }
        Ok(None)
    }
    pub fn receive(&mut self, f: Frame) -> Result<()> {
        ensure!(
            matches!(f.op, Op::Items | Op::Chunk | Op::Receipt),
            "收到非文件操作"
        );
        if f.a != self.id || self.job.is_none() {
            return Ok(());
        }
        let id = self.id;
        let data = f.data.as_slice();
        let job = self.job.as_mut().unwrap();
        match f.op {
            Op::Items => {
                let Job::List(path, rows, places) = job else {
                    bail!("未请求目录")
                };
                let d = FileDirectory::decode(data)?;
                let root = path.is_empty();
                let limit = if root { 26 } else { 50000 };
                ensure!(
                    d.id == id && d.entries.len() <= 128 && rows.len() + d.entries.len() <= limit,
                    "目录批次无效"
                );
                if root {
                    places.extend(d.mixr_places.into_iter().take(32 - places.len()));
                }
                for r in d.entries {
                    ensure!(
                        !r.is_hidden
                            && match r.entry_type {
                                3 => root && drive(&r.name),
                                0 | 4 => !root && valid_name(&r.name),
                                _ => false,
                            },
                        "不支持的目录项"
                    );
                    rows.push(Entry {
                        name: r.name,
                        folder: r.entry_type != 4,
                        bytes: r.size,
                        modified: r.modified_time,
                    })
                }
            }
            Op::Chunk => {
                let Job::Download(p, total) = job else {
                    bail!("未请求分块")
                };
                append(p, &f)?;
                self.events.push_back(Notice::Progress(p.written, *total));
            }
            Op::Receipt => match f.b {
                -1 => {
                    let e = FileTransferError::decode(data)?;
                    ensure!(e.id == id && e.file_num == 0, "错误记录无效");
                    self.job = None;
                    bail!("{}", e.error)
                }
                1 => {
                    let Job::Upload(_, _, started) = job else {
                        bail!("上传授权无效")
                    };
                    ensure!(!*started, "重复授权");
                    *started = true
                }
                2 => {
                    let Job::Upload(path, _, false) = job else {
                        bail!("冲突记录无效")
                    };
                    self.events.push_back(Notice::Conflict(path.clone()));
                    self.job = None
                }
                0 => {
                    receipt(&f)?;
                    match self.job.take().unwrap() {
                        Job::List(p, rows, metadata) => {
                            let places = if p.is_empty() {
                                places::resolve(&rows, metadata)
                            } else {
                                Vec::new()
                            };
                            self.events.push_back(Notice::Files(p, rows, places));
                            return Ok(());
                        }
                        Job::Download(p, _) => p.commit()?,
                        Job::Upload(..) => bail!("上传被提前结束"),
                        _ => {}
                    }
                    self.events.push_back(Notice::Done);
                }
                _ => bail!("未知回执"),
            },
            _ => unreachable!(),
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn temp() -> tempfile::TempDir {
        tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap()
    }
    fn run(h: &mut Host, c: &mut Client, r: Request) -> Result<Vec<Notice>> {
        if let Some(f) = c.start(r)? {
            let mut wire = vec![];
            f.write(&mut wire)?;
            h.receive(Frame::read(&mut wire.as_slice())?)?
        }
        for _ in 0..100 {
            if let Some(f) = h.next_frame()? {
                c.receive(f)?
            }
            if let Some(f) = c.next_frame()? {
                h.receive(f)?
            }
            if !c.busy() {
                return Ok(c.events.drain(..).collect());
            }
        }
        bail!("timeout")
    }

    #[cfg(windows)]
    #[test]
    fn rename_and_delete_files_and_nonempty_folders() -> Result<()> {
        use std::fs;
        let tmp = temp();
        let path = |name: &str| tmp.path().join(name).to_str().unwrap().to_owned();
        fs::create_dir_all(path(r"资料\子目录"))?;
        fs::write(path(r"资料\子目录\a.txt"), b"data")?;
        fs::write(path("保留.txt"), b"keep")?;
        fs::write(path("file.txt"), b"file")?;
        let mut host = Host::default();
        let mut client = Client::default();
        let rename = |old: &str, new: &str, folder| Request::Rename {
            path: path(old),
            new_name: new.into(),
            folder,
        };
        for invalid in [
            "",
            "..",
            r"..\other",
            r"child\file",
            "NUL",
            "保留.txt",
            ".mixr-a.part",
        ] {
            assert!(run(&mut host, &mut client, rename("file.txt", invalid, false)).is_err());
            assert!(!client.busy());
        }
        for (from, to, folder) in [
            ("file.txt", "File.TXT", false),
            ("File.TXT", "文件.txt", false),
            ("资料", "Archive", true),
            ("Archive", "archive", true),
            ("archive", "资料库", true),
        ] {
            assert!(matches!(
                run(&mut host, &mut client, rename(from, to, folder))?.as_slice(),
                [Notice::Done]
            ));
            assert!(fs::read_dir(tmp.path())?.any(|f| f.unwrap().file_name() == to));
        }
        assert_eq!(fs::read(path("文件.txt"))?, b"file");
        assert_eq!(fs::read(path(r"资料库\子目录\a.txt"))?, b"data");
        for (item, folder) in [("文件.txt", false), ("资料库", true)] {
            let delete = |folder| Request::Delete {
                path: path(item),
                folder,
            };
            assert!(run(&mut host, &mut client, delete(!folder)).is_err());
            assert!(matches!(
                run(&mut host, &mut client, delete(folder))?.as_slice(),
                [Notice::Done]
            ));
            assert!(!tmp.path().join(item).exists());
        }
        assert_eq!(fs::read(path("保留.txt"))?, b"keep");
        Ok(())
    }

    #[test]
    fn incomplete_edits_never_default_to_deletion() -> Result<()> {
        use file_edit::Action;
        let tmp = temp();
        let item = tmp.path().join("keep");
        std::fs::write(&item, b"intact")?;
        let mut host = Host::default();
        for (id, folder, action) in [
            (2, Some(false), Some(Action::Delete(true))),
            (1, None, Some(Action::Delete(true))),
            (1, Some(false), None),
            (1, Some(false), Some(Action::Delete(false))),
            (1, Some(false), Some(Action::Rename(String::new()))),
        ] {
            let edit = FileEdit {
                id,
                path: item.to_str().unwrap().into(),
                folder,
                action,
            };
            host.receive(frame(Op::FileEdit, 1, edit))?;
            assert_eq!(host.next_frame()?.unwrap().b, -1);
            assert_eq!(std::fs::read(&item)?, b"intact");
        }
        Ok(())
    }

    #[test]
    fn delete_checks_the_entire_tree_and_accepts_cancellation() -> Result<()> {
        use std::fs;
        let tmp = temp();
        let tree = tmp.path().join("tree");
        fs::create_dir(&tree)?;
        for n in 0..80 {
            fs::write(tree.join(format!("item{n}")), b"ok")?;
        }
        let request = || Request::Delete {
            path: tree.to_str().unwrap().into(),
            folder: true,
        };
        let mut host = Host::default();
        let mut client = Client::default();
        host.receive(client.start(request())?.unwrap())?;
        assert!(host.next_frame()?.is_none());
        host.receive(client.cancel().unwrap())?;
        assert!(host.next_frame()?.is_none());
        assert_eq!(fs::read_dir(&tree)?.count(), 80);
        // An in-progress upload is hidden from listings and must not be removed.
        let protected = tree.join(".mixr-test.part");
        fs::write(&protected, b"partial")?;
        assert!(run(&mut host, &mut client, request()).is_err());
        assert_eq!(fs::read_dir(&tree)?.count(), 81);
        assert_eq!(fs::read(&protected)?, b"partial");
        fs::remove_file(protected)?;
        assert!(matches!(
            run(&mut host, &mut client, request())?.as_slice(),
            [Notice::Done]
        ));
        assert!(!tree.exists());
        Ok(())
    }

    fn root_response(metadata: Vec<FilePlace>) -> Result<Vec<Place>> {
        let mut c = Client::default();
        let id = c.start(Request::List(String::new()))?.unwrap().a;
        let directory = FileDirectory {
            id,
            entries: vec![FileEntry {
                name: r"Q:\".into(),
                entry_type: FileType::DirDrive as i32,
                ..Default::default()
            }],
            mixr_places: metadata,
            ..Default::default()
        };
        c.receive(frame(Op::Items, id, directory))?;
        assert!(c.notice().is_none());
        c.receive(done(Op::Receipt, id))?;
        let Some(Notice::Files(path, entries, places)) = c.notice() else {
            bail!("missing root listing")
        };
        assert!(path.is_empty());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, r"Q:\");
        Ok(places)
    }

    #[test]
    fn legacy_root_without_metadata_uses_only_listed_drives() -> Result<()> {
        let places = root_response(Vec::new())?;
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].kind, PlaceKind::Drive);
        assert_eq!(places[0].path, r"Q:\");
        assert_eq!(places[0].label, "本地磁盘 (Q:)");
        Ok(())
    }

    #[test]
    fn remote_places_use_host_paths_and_ignore_invalid_shortcuts() -> Result<()> {
        let folder = |path: &str| FilePlace {
            kind: PlaceKind::Desktop as i32,
            path: path.into(),
            volume_label: String::new(),
        };
        let places = root_response(vec![
            FilePlace {
                volume_label: "Data".into(),
                ..Default::default()
            },
            FilePlace {
                kind: 12345,
                ..folder(r"Q:\unknown")
            },
            FilePlace {
                path: r"Q:\".into(),
                volume_label: "工作".into(),
                ..Default::default()
            },
            folder(r"\\server\shared"),
            folder(r"X:\missing"),
            folder(r"Q:\a\..\b"),
            folder(r"Q:\folder:stream"),
            folder(r"Q:\PROGRA~1"),
            folder(r"Q:\用户\重定向的桌面"),
            folder(r"Q:\duplicate"),
        ])?;
        assert_eq!(places.len(), 2);
        assert_eq!(places[0].label, "工作 (Q:)");
        assert_eq!(places[1].kind, PlaceKind::Desktop);
        assert_eq!(places[1].label, "桌面");
        assert_eq!(places[1].path, r"Q:\用户\重定向的桌面");
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn host_root_exposes_only_accessible_places() -> Result<()> {
        let result = run(
            &mut Host::default(),
            &mut Client::default(),
            Request::List(String::new()),
        )?;
        let [Notice::Files(path, drives, places)] = result.as_slice() else {
            bail!("missing host listing")
        };
        assert!(path.is_empty());
        assert!(!drives.is_empty());
        assert_eq!(
            places.iter().filter(|p| p.kind == PlaceKind::Drive).count(),
            drives.len()
        );
        for place in places {
            assert!(paths::check(&place.path, true)?.is_dir());
            assert!(!place.label.is_empty());
        }
        Ok(())
    }

    #[test]
    fn subdirectory_batches_remain_plain_entries() -> Result<()> {
        let dir = temp();
        for i in 0..130 {
            std::fs::write(dir.path().join(format!("item{i}")), b"test")?;
        }
        let target = dir.path().to_str().unwrap().to_owned();
        let result = run(
            &mut Host::default(),
            &mut Client::default(),
            Request::List(target.clone()),
        )?;
        let [Notice::Files(path, rows, places)] = result.as_slice() else {
            bail!("missing folder listing")
        };
        assert_eq!(path, &target);
        assert_eq!(rows.len(), 130);
        assert!(places.is_empty());
        Ok(())
    }
    #[test]
    fn roundtrip_and_conflict() -> Result<()> {
        let dir = temp();
        let path = |n: &str| dir.path().join(n).to_str().unwrap().to_owned();
        let mut h = Host::default();
        let mut c = Client::default();
        for len in [0, 1, 131072, 278100] {
            let bytes = vec![42; len];
            std::fs::write(path("from"), &bytes)?;
            let upload = |replace| Request::Upload {
                local: path("from"),
                remote: path("to"),
                replace,
            };
            run(&mut h, &mut c, upload(true))?;
            assert!(matches!(
                run(&mut h, &mut c, upload(false))?.last(),
                Some(Notice::Conflict(_))
            ));
            run(
                &mut h,
                &mut c,
                Request::Download {
                    local: path("back"),
                    remote: path("to"),
                    bytes: len as u64,
                    replace: true,
                },
            )?;
            assert_eq!(std::fs::read(path("back"))?, bytes);
        }
        Ok(())
    }
    #[test]
    fn interrupted_write_never_replaces_target() -> Result<()> {
        let dir = temp();
        let t = dir.path().join("target");
        std::fs::write(&t, b"original")?;
        {
            let mut p = Pending::new(t.to_str().unwrap(), 5, true, true)?;
            let bad = frame(
                Op::Chunk,
                1,
                FileTransferBlock {
                    id: 1,
                    blk_id: 1,
                    data: vec![1],
                    ..Default::default()
                },
            );
            assert!(append(&mut p, &bad).is_err());
            p.append(b"abc")?;
            assert!(p.commit().is_err());
        }
        assert_eq!(std::fs::read(&t)?, b"original");
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
    #[test]
    fn rejects_untrusted_paths() {
        for name in [
            "..",
            "A:B",
            "a/../b",
            "LPT2.exe",
            "con.txt",
            "trailing.",
            "nul",
            "COM¹",
            "x\\x",
            "a\0b",
        ] {
            assert!(!valid_name(name))
        }
        #[cfg(windows)]
        for p in [
            r"\\server\share",
            r"\\?\C:\a",
            r"C:\a\..\b",
            r"C:\windows\x",
            r"C:\x:stream",
            r"C:\PROGRA~1\x",
        ] {
            assert!(paths::check(p, true).is_err())
        }
    }
}
