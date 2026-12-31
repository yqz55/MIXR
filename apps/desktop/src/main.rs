#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use eframe::egui::{self, *};
use mixr_core::{Device, Kind, Peer, Profile, Route, Status, rights};
use mixr_runtime::{Command, Entry, Event as SessionEvent, Runtime, Session, Snapshot};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
mod catalog;
mod dialogs;
mod files;
mod preview;
mod startup;
mod tray;
mod ui;
mod video;
mod workbench;
use ui::*;
use workbench::Page;

fn viewport(title: &str, size: [f32; 2], min: [f32; 2]) -> ViewportBuilder {
    use std::sync::{Arc, LazyLock};
    static ICON: LazyLock<Arc<IconData>> = LazyLock::new(|| Arc::new(icon_image()));
    ViewportBuilder::default()
        .with_title(title)
        .with_inner_size(size)
        .with_min_inner_size(min)
        .with_decorations(false)
        .with_icon(ICON.clone())
        .with_resizable(true)
}
fn main() -> std::process::ExitCode {
    // This mode only waits for the workbench's pipe to close. Never create
    // a window, claim the tray, open capture or start the network runtime.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--audio-watch")) {
        return match mixr_media::AudioRouting::watch() {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(_) => std::process::ExitCode::FAILURE,
        };
    }
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            startup::report(&format!("{error:#}"));
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|x| x == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let start_hidden = args.iter().any(|s| s == "--tray");
    let demo = args.iter().any(|s| s == "--preview");
    let _instance = if demo {
        None
    } else {
        match tray::claim()? {
            Some(guard) => Some(guard),
            None => return Ok(()),
        }
    };
    let _audio = (!demo).then(mixr_media::AudioRouting::start);
    let page = if demo {
        arg("--page").unwrap_or_default()
    } else {
        String::new()
    };
    let screenshot = if demo {
        arg("--screenshot").map(PathBuf::from)
    } else {
        None
    };
    let size = if page == "compact" {
        [800., 540.]
    } else {
        [1120., 720.]
    };
    let root = if preview::is_session(&page) {
        let width = if page == "displays-compact" {
            430.
        } else {
            1120.
        };
        viewport(
            video::SESSION_TITLE,
            [
                width,
                width * 9. / 16.
                    + if page.starts_with("fullscreen") {
                        0.
                    } else {
                        video::TITLE_HEIGHT
                    },
            ],
            video::SESSION_MIN,
        )
    } else if matches!(page.as_str(), "files" | "conflict") {
        files::viewport("MIXR")
    } else {
        viewport("MIXR", size, [800., 540.])
    };
    startup::run(
        root,
        args.iter().any(|a| a == "--software"),
        Box::new(move |cc| {
            fonts(&cc.egui_ctx);
            let art = Art::new(&cc.egui_ctx);
            let mut store = Store::new(demo);
            let mut work = Workbench::default();
            if demo {
                preview::setup(&mut store, &mut work, &page);
            }
            let tray = if demo {
                None
            } else {
                match tray::Tray::new(cc) {
                    Ok(tray) => Some(tray),
                    Err(error) => {
                        store.notice = format!("无法创建托盘图标，已保留主窗口。{error}");
                        None
                    }
                }
            };
            Ok(Box::new(App {
                store,
                work,
                art,
                screenshot,
                page,
                frames: 0,
                tray,
                exiting: false,
                start_hidden,
            }))
        }),
    )
}
// Never relabel a shared cable just because the adapter happens to exist.
// An old installer without an explicit ownership record counts as shared.
fn update_audio_names(english: bool) {
    let managed = || -> anyhow::Result<bool> {
        let dir = mixr_runtime::vault::system()?;
        let record = dir.join("registration.json");
        mixr_display::require_protected(&dir)?;
        mixr_display::require_protected(&record)?;
        let data: serde_json::Value = serde_json::from_slice(&std::fs::read(record)?)?;
        Ok(data["audioManaged"] == true
            && data["rustVersion"].is_string()
            && data["owner"] == mixr_display::user_sid()?)
    };
    if managed().unwrap_or(false) {
        let _ = mixr_media::localize_virtual_audio(english);
    }
}

struct Store {
    runtime: Option<Runtime>,
    snapshot: Snapshot,
    notice: String,
    polled: Instant,
    preview: bool,
    hidden_message: String,
}
impl Store {
    fn new(preview: bool) -> Self {
        let mut notice = String::new();
        let runtime = if preview {
            None
        } else {
            match Runtime::start() {
                Ok(runtime) => Some(runtime),
                Err(e) => {
                    notice = format!("{e:#}");
                    None
                }
            }
        };
        let snapshot = runtime.as_ref().map(Runtime::snapshot).unwrap_or_default();
        if runtime.is_some() {
            update_audio_names(snapshot.profile.english);
        }
        Self {
            runtime,
            snapshot,
            notice,
            polled: Instant::now(),
            preview,
            hidden_message: String::new(),
        }
    }
    fn poll(&mut self) {
        if self.polled.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.polled = Instant::now();
        if let Some(r) = &self.runtime {
            self.snapshot = r.snapshot();
        }
    }
    fn save(&mut self, profile: Profile) -> bool {
        let result = profile.validate().and_then(|_| match &self.runtime {
            Some(r) => r.save(profile.clone()),
            None if self.preview => Ok(()),
            _ => Err(anyhow::anyhow!("服务尚未启动")),
        });
        if let Err(error) = result {
            self.notice = error.to_string();
            return false;
        }
        if self.runtime.is_some() && self.snapshot.profile.english != profile.english {
            update_audio_names(profile.english);
        }
        self.snapshot.profile = profile;
        true
    }
    fn route(&self, d: &Device) -> Option<&Route> {
        if !self.snapshot.status.ready() {
            return None;
        }
        self.snapshot
            .status
            .routes
            .iter()
            .find(|r| r.address == d.address)
    }
    fn can_use(&self, d: &Device) -> bool {
        self.route(d).is_some()
            && self
                .snapshot
                .peers
                .iter()
                .any(|p| p.matches(&d.address, &d.fingerprint))
    }
    fn change(&mut self, target: &Device, edit: impl FnOnce(&mut Device)) -> bool {
        let mut profile = self.snapshot.profile.clone();
        let Some(device) = profile.devices.iter_mut().find(|d| same(d, target)) else {
            self.notice = "设备身份已改变，请重新选择。".into();
            return false;
        };
        edit(device);
        self.save(profile)
    }
    fn refresh(&mut self) {
        if let Some(r) = &self.runtime {
            r.refresh();
        }
    }
}
fn same(a: &Device, b: &Device) -> bool {
    a.address == b.address && a.fingerprint.eq_ignore_ascii_case(&b.fingerprint)
}
#[derive(Default)]
struct Workbench {
    page: Page,
    search: String,
    focus_search: bool,
    menu: Option<(Device, Pos2)>,
    dialog: Option<dialogs::Dialog>,
    expanded: Option<u64>,
    zoom: i8,
    selected: String,
    files: Vec<files::Window>,
    video: video::Workspace,
}
impl Workbench {
    fn open(&mut self, store: &mut Store, device: Device, kind: Kind) {
        self.menu = None;
        if !store.can_use(&device) {
            store.notice = "设备已离线或尚未核实设备身份。".into();
            return;
        }
        if kind == Kind::Files {
            if let Some(existing) = self.files.iter_mut().find(|w| same(&w.device, &device)) {
                existing.focus = true;
            } else {
                self.files.push(files::Window::open(store, device));
            }
        } else {
            self.video.open(store, device);
        }
    }
}
struct App {
    start_hidden: bool,
    tray: Option<tray::Tray>,
    exiting: bool,
    store: Store,
    work: Workbench,
    art: Art,
    screenshot: Option<PathBuf>,
    page: String,
    frames: u32,
}
impl eframe::App for App {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.store.poll();
        let children_open = self.work.video.is_open() || !self.work.files.is_empty();
        if let Some(tray) = &mut self.tray {
            if !children_open {
                tray.stop_child_timer();
            }
            if self.start_hidden && self.frames == 0 {
                tray.hide_root(ctx, children_open);
                self.start_hidden = false;
            }
            if ctx.input(|i| i.viewport().close_requested()) && !self.exiting {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                if self.store.snapshot.visitors.is_empty() {
                    tray.hide_root(ctx, children_open);
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                }
            }
            while let Some(action) = tray.poll() {
                tray.stop_child_timer();
                match action {
                    tray::Action::Exit => {
                        self.work.video = Default::default();
                        self.work.files.clear();
                        self.exiting = true;
                        tray.close_root(ctx);
                        break;
                    }
                    other => {
                        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(ViewportCommand::Focus);
                        match other {
                            tray::Action::Capture => {
                                if !self.store.snapshot.visitors.is_empty() {
                                    self.store.notice = "请在所有来访结束后调整显示器。".into();
                                } else {
                                    match mixr_display::outputs() {
                                        Ok(choices) => {
                                            let selected = mixr_runtime::vault::home()
                                                .ok()
                                                .and_then(|p| {
                                                    std::fs::read_to_string(
                                                        p.join("capture-display"),
                                                    )
                                                    .ok()
                                                })
                                                .unwrap_or_default();
                                            self.work.dialog =
                                                Some(dialogs::Dialog::Capture(choices, selected));
                                        }
                                        Err(e) => self.store.notice = e.to_string(),
                                    }
                                }
                            }
                            tray::Action::Maintain => {
                                self.work.page = Page::Host;
                                let result = launch_maintenance();
                                if let Err(e) = result {
                                    self.store.notice = format!("无法启动维护程序：{e}");
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        let profile = &self.store.snapshot.profile;
        let t = Theme::new(&self.art, profile.dark_mode, profile.english);
        let theme_changed = self.frames == 0 || ctx.style().visuals.dark_mode != t.dark;
        if theme_changed {
            let mut visuals = if t.dark {
                Visuals::dark()
            } else {
                Visuals::light()
            };
            visuals.panel_fill = t.paper;
            visuals.window_fill = t.elev;
            visuals.override_text_color = Some(t.ink);
            visuals.selection.bg_fill = t.soft;
            visuals.selection.stroke = Stroke::new(1., t.primary);
            visuals.widgets.inactive.bg_fill = t.elev;
            visuals.widgets.inactive.weak_bg_fill = t.elev;
            visuals.widgets.inactive.bg_stroke = Stroke::new(1., t.line);
            visuals.widgets.inactive.fg_stroke = Stroke::new(1., t.text);
            visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
            visuals.widgets.noninteractive.bg_stroke = Stroke::new(1., t.line);
            visuals.widgets.noninteractive.fg_stroke = Stroke::new(1., t.muted);
            visuals.widgets.hovered.weak_bg_fill = t.hover;
            visuals.widgets.hovered.bg_stroke = Stroke::new(1., t.primary);
            visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
            visuals.widgets.active.bg_fill = t.soft;
            visuals.widgets.hovered.bg_fill = t.hover;
            visuals.hyperlink_color = t.primary;
            ctx.set_visuals(visuals);
        }
        // Match the native frame to MIXR and leave the shadow entirely to Windows.
        let sync_frame = |ctx: &Context| {
            if theme_changed || ctx.cumulative_pass_nr() == 0 {
                ctx.send_viewport_cmd(ViewportCommand::SetTheme(if t.dark {
                    egui::SystemTheme::Dark
                } else {
                    egui::SystemTheme::Light
                }));
            }
        };
        sync_frame(ctx);
        ctx.request_repaint_after(Duration::from_millis(if children_open { 16 } else { 250 }));
        let demo_session = preview::is_session(&self.page);
        let demo_files = matches!(self.page.as_str(), "files" | "conflict");
        if demo_session {
            self.work.video.show(ctx, t, &mut self.store);
        } else if demo_files && !self.work.files.is_empty() {
            self.work.files[0].show(ctx, t, &mut self.store);
        } else {
            self.work.show(ctx, t, &mut self.store);
            if let Some(d) =
                self.work
                    .video
                    .show_windows(ctx, t, &mut self.store, false, sync_frame)
            {
                self.work.open(&mut self.store, d, Kind::Files);
            }
            self.work.files.retain_mut(|win| {
                let id = ViewportId::from_hash_of(("MIXR-files", &win.device.address));
                let mut open = true;
                ctx.show_viewport_immediate(
                    id,
                    files::viewport(&format!("MIXR · {}", win.device.name))
                        .with_inner_size(win.initial_size()),
                    |c, _| {
                        sync_frame(c);
                        open = win.show(c, t, &mut self.store);
                    },
                );
                open
            });
        }
        self.frames = self.frames.saturating_add(1);
        if let Some(file) = &self.screenshot {
            if let Some(img) = ctx.input(|i| {
                i.events.iter().find_map(|e| {
                    if let Event::Screenshot { image, .. } = e {
                        Some(image.clone())
                    } else {
                        None
                    }
                })
            }) {
                let data: Vec<_> = img.pixels.iter().flat_map(|p| p.to_array()).collect();
                match std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(file)
                {
                    Ok(f) => {
                        use image::ImageEncoder;
                        let enc = image::codecs::png::PngEncoder::new(f);
                        if let Err(e) = enc.write_image(
                            &data,
                            img.width() as _,
                            img.height() as _,
                            image::ExtendedColorType::Rgba8,
                        ) {
                            eprintln!("{e}");
                        }
                    }
                    Err(e) => eprintln!("{e}"),
                }
                self.screenshot = None;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else if self.frames >= 3 {
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(UserData::default()));
            }
            ctx.request_repaint();
        }
    }
}
use ui::Theme;
fn launch_maintenance() -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::{
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
        core::w,
    };
    let file = std::env::current_exe()?.with_file_name("MIXR-Setup.exe");
    mixr_display::require_protected(
        file.parent()
            .ok_or_else(|| anyhow::anyhow!("无效的安装路径"))?,
    )?;
    mixr_display::require_protected(&file)?;
    let path: Vec<_> = file.as_os_str().encode_wide().chain([0]).collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            w!("runas"),
            path.as_ptr(),
            w!("--maintenance"),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    anyhow::ensure!(result as isize > 32, "启动维护程序失败或已取消");
    Ok(())
}
#[cfg(test)]
mod tests;
