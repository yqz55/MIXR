//! Design fixtures. Only entered with --preview. No vault, service, network or disk browsing.
use crate::*;
fn device(name: &str, suffix: usize, laptop: bool) -> Device {
    Device {
        name: name.into(),
        address: format!("10.77.84.{suffix}"),
        fingerprint: format!("{:064X}", suffix * 16 + usize::from(laptop)),
        ..Default::default()
    }
}
pub fn setup(s: &mut Store, w: &mut Workbench, page: &str) {
    let profile = &mut s.snapshot.profile;
    profile.local_name = "Studio PC".into();
    profile.dark_mode = page == "dark";
    profile.english = profile.dark_mode;
    profile.devices = vec![
        device("工作室", 4, true),
        device("书房 Windows", 3, false),
        device("客厅主机", 5, false),
        device("随身笔记本", 6, true),
    ];
    for (i, d) in profile.devices.iter_mut().enumerate() {
        d.last_used = Some(format!("{}", 9 - i));
        s.snapshot.peers.push(Peer {
            name: d.name.clone(),
            address: d.address.clone(),
            fingerprint: d.fingerprint.clone(),
            ..Default::default()
        });
    }
    profile.removed_devices.push(mixr_core::RemovedDevice {
        address: "10.77.84.7".into(),
        fingerprint: "A".repeat(64),
    });
    let route = |n, path: &str, ms| Route {
        address: format!("10.77.84.{n}"),
        path: path.into(),
        latency_ms: ms,
        ..Default::default()
    };
    s.snapshot.status = Status {
        state: "online".into(),
        address: profile.local_address.clone(),
        routes: vec![
            route(1, "direct", Some(36.4)),
            route(4, "relay", None),
            route(3, "direct", Some(3.2)),
        ],
        ..Default::default()
    };
    match page {
        "host" => w.page = Page::Host,
        "visitors" => {
            w.page = Page::Host;
            w.expanded = Some(1);
            s.snapshot.visitors.push(mixr_runtime::Visitor {
                id: 1,
                address: "10.77.84.3".into(),
                name: "书房 Windows".into(),
                kind: Kind::Desktop,
                rights: 7,
                caps: 7,
                seconds: 1122,
            });
        }
        "network" => w.page = Page::Network,
        "settings" => w.page = Page::Settings,
        "menu" => w.menu = Some((profile.devices[1].clone(), pos2(1054., 195.))),
        "quality" => w.dialog = Some(dialogs::Dialog::Quality(profile.devices[1].clone())),
        "empty" => {
            profile.devices.clear();
            profile.removed_devices.clear();
        }
        "files" | "conflict" => {
            let mut f = files::Window::open(s, device("书房 Windows", 3, false));
            let item = |name: &str, kb: u64| Entry {
                name: name.into(),
                folder: kb == 0,
                bytes: kb * 1024,
                modified: 0,
            };
            f.local = files::Pane {
                path: r"C:\用户\桌面".into(),
                rows: vec![
                    item("素材", 0),
                    item("归档", 0),
                    item("参考图.png", 4710),
                    item("剪辑预览.mp4", 240 * 1024),
                    item("项目说明.pdf", 580),
                ],
                selected: Some(3),
            };
            f.remote = files::Pane {
                path: r"D:\工作资料\项目".into(),
                rows: vec![
                    item("共享文件夹", 0),
                    item("收件箱", 0),
                    item("项目备份.zip", 186 * 1024),
                    item("交接清单.pdf", 380),
                ],
                selected: None,
            };
            f.filename = "剪辑预览.mp4".into();
            f.progress = Some((156 << 20, 240 << 20));
            f.conflict = page == "conflict";
            if f.conflict {
                f.upload = false;
                f.filename = "交接清单.pdf".into();
                f.local.rows[4].name = f.filename.clone();
            }
            w.files.push(f);
        }
        "session" | "screen" | "offline" | "fullscreen" => w.video.preview(s, page),
        _ => {}
    }
}
