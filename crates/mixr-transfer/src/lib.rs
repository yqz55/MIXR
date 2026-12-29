//! One active operation per authenticated file channel. The caller drives
//! next() one block at a time so cancellation and revocation can interrupt IO.
pub mod records {
    include!(concat!(env!("OUT_DIR"), "/mixr.records.rs"));
}
mod paths;
use anyhow::{Context, Result, bail, ensure};
use mixr_media::{Frame, Op};
use paths::{Pending, Source};
pub use paths::{drive, valid_name};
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
fn frame(op: Op, id: i32, msg: impl Message) -> Frame {
    Frame::new(op, id, 0, msg.encode_to_vec())
}
fn done(op: Op, id: i32) -> Frame {
    frame(op, id, FileTransferDone { id, file_num: 0 })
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
                        | Op::Chunk
                        | Op::Finish
                ),
            "无效的文件操作"
        );
        if self.handle(f).is_err() {
            self.cancel(id);
            let mut r = frame(
                Op::Receipt,
                id,
                FileTransferError {
                    id,
                    error: "无法完成文件操作，请检查目录、权限与磁盘空间。".into(),
                    file_num: 0,
                },
            );
            r.b = -1;
            self.out.push_back(r);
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
            self.upload.is_none() && self.download.is_none() && self.out.is_empty(),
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
    Files(String, Vec<Entry>),
    Progress(u64, u64),
    Done,
    Conflict(String),
}
enum Job {
    List(String, Vec<Entry>),
    Mkdir,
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
                Job::List(path, vec![]),
            ),
            Request::Mkdir(path) => (
                frame(Op::MakeDirectory, id, FileDirCreate { id, path }),
                Job::Mkdir,
            ),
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
                let Job::List(_, rows) = job else {
                    bail!("未请求目录")
                };
                let d = FileDirectory::decode(data)?;
                ensure!(
                    d.id == id && d.entries.len() <= 128 && rows.len() + d.entries.len() <= 50000,
                    "目录批次无效"
                );
                for r in d.entries {
                    ensure!(
                        !r.is_hidden
                            && match r.entry_type {
                                3 => drive(&r.name),
                                0 | 4 => valid_name(&r.name),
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
                        Job::List(p, rows) => {
                            self.events.push_back(Notice::Files(p, rows));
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
            h.receive(f)?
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
