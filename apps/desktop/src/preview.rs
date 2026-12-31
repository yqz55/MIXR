//! Design fixtures. Only entered with --preview. No vault, service, network or disk browsing.
use crate::*;

pub fn is_session(page: &str) -> bool {
    matches!(
        page,
        "session"
            | "displays"
            | "displays-compact"
            | "displays-dark"
            | "displays-detached"
            | "fullscreen-displays"
            | "fullscreen-single"
            | "sound"
            | "screen"
            | "offline"
            | "fullscreen"
            | "fullscreen-controls"
            | "fullscreen-pointer"
            | "fullscreen-quality"
    )
}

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
    profile.dark_mode = matches!(page, "dark" | "displays-dark");
    profile.english = page == "dark";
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
                kind: Kind::Playback,
                rights: rights::ALL,
                caps: rights::ALL,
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
            use mixr_transfer::{Place, PlaceKind::*};
            f.model.places = [
                (Drive, r"C:\", "Win (C:)"),
                (Drive, r"D:\", "Data (D:)"),
                (Drive, r"E:\", "work (E:)"),
                (Desktop, r"C:\Users\Studio\Desktop", "桌面"),
                (Documents, r"C:\Users\Studio\Documents", "文档"),
                (Pictures, r"C:\Users\Studio\Pictures", "图片"),
                (Videos, r"C:\Users\Studio\Videos", "视频"),
                (Music, r"C:\Users\Studio\Music", "音乐"),
                (Downloads, r"C:\Users\Studio\Downloads", "下载"),
            ]
            .into_iter()
            .map(|(kind, path, label)| Place {
                kind,
                path: path.into(),
                label: label.into(),
            })
            .collect();
            f.model.list(r"C:\Users\Studio\Desktop".into());
            if page == "conflict" {
                f.model.conflict = true;
                f.model.upload = false;
                f.model.filename = "使用说明.pdf".into();
            }
            w.files.push(f);
        }
        _ if is_session(page) => w.video.preview(s, page),
        _ => {}
    }
}

pub(crate) fn file_listing(path: &str, places: &[mixr_transfer::Place]) -> Vec<Entry> {
    if path.is_empty() {
        return places
            .iter()
            .filter(|p| p.kind == mixr_transfer::PlaceKind::Drive)
            .map(|p| Entry {
                name: p.path.clone(),
                folder: true,
                ..Default::default()
            })
            .collect();
    }
    let items: &[(&str, u64)] = match path {
        r"C:\Users\Studio\Desktop" => &[
            ("工具", 0),
            ("项目资料", 0),
            ("重要文件", 0),
            ("MIXR-0.6.1-windows-x64.exe", 29622),
            ("MIXR.lnk", 1),
            ("preliminary.zip", 983),
            ("屏幕截图 2026-12-31 200651.png", 1843),
            ("使用说明.pdf", 438),
            ("新建 文本文档.txt", 1),
        ],
        r"C:\" => &[("Users", 0)],
        r"C:\Users" => &[("Studio", 0), ("Public", 0)],
        r"C:\Users\Studio" => &[
            ("Desktop", 0),
            ("Downloads", 0),
            ("Documents", 0),
            ("Pictures", 0),
            ("Videos", 0),
            ("Music", 0),
        ],
        r"D:\" => &[("备份", 0), ("共享", 0), ("项目", 0)],
        r"E:\" => &[("工作资料", 0), ("归档", 0)],
        r"C:\Users\Studio\Desktop\项目资料" | r"D:\共享" => &[
            ("设计稿", 0),
            ("会议纪要.docx", 177),
            ("演示视频.mp4", 30720),
        ],
        _ => &[],
    };
    items
        .iter()
        .enumerate()
        .map(|(i, &(name, kb))| Entry {
            name: name.to_string(),
            folder: kb == 0,
            bytes: kb * 1024,
            modified: 1_798_718_400 - i as u64 * 103_260,
        })
        .collect()
}
