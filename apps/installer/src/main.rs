#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod folders;
mod log;
mod pages;
mod win;
mod worker;
use anyhow::{Result, ensure};
use mixr_setup::{AudioSetup, EnrollmentPlan};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use win::*;
use windows_sys::Win32::UI::{Controls::*, WindowsAndMessaging::*};
use worker::{Job, Update, Worker};
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn tr<'a>(english: bool, zh: &'a str, en: &'a str) -> &'a str {
    if english { en } else { zh }
}
fn version(v: &str) -> [u32; 4] {
    let mut out = [0; 4];
    for (n, value) in out.iter_mut().zip(v.split('.')) {
        *n = value.parse().unwrap_or_default()
    }
    out
}
fn name_ok(s: &str) -> bool {
    !s.trim().is_empty()
        && s.trim().encode_utf16().count() <= 63
        && !s.chars().any(char::is_control)
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Page {
    Language,
    Destination,
    Folders,
    Options,
    ConfirmEnrollment(EnrollmentPlan),
    Review,
    Remove,
    Maintain,
    Confirm(Job),
    Working(Job),
    Failure(Job),
    Done(Job),
}
#[derive(Clone)]
struct Options {
    path: String,
    name: String,
    shortcut: bool,
    access: bool,
    display: bool,
    english: bool,
    // Only automatically safe or explicitly confirmed plans may enter the installer.
    enrollment: Option<EnrollmentPlan>,
    // Keep the verified package for installation and retries of the same choices.
    info: Option<Arc<mixr_setup::Info>>,
}
struct Wizard {
    ui: Ui,
    page: Page,
    options: Options,
    preview: bool,
    previous: Option<String>,
    locked: bool,
    revoked: bool,
    legacy: bool,
    platform: mixr_setup::Platform,
    system_en: bool,
    language: usize,
    folders: folders::Folders,
    worker: Option<Worker>,
    details: String,
    online: bool,
    audio: AudioSetup,
}
impl Wizard {
    fn new(ui: Ui) -> Self {
        let args: Vec<_> = std::env::args_os().collect();
        let has = |k: &str| args.iter().any(|v| v == k);
        let preview = cfg!(debug_assertions) && has("--preview");
        let page = if has("--uninstall") {
            Page::Remove
        } else if has("--maintenance") {
            Page::Maintain
        } else {
            Page::Language
        };
        let mut platform = mixr_setup::platform();
        if preview && has("--server-preview") {
            platform.server = true;
            platform.remote = false;
            platform.local_display = true;
            platform.build = 26100;
        }
        log::platform(&platform);
        let previous = if preview {
            has("--upgrade").then(|| "0.5.1".into())
        } else {
            mixr_setup::previous().ok().flatten()
        };
        let system_en = if preview {
            has("--english")
        } else {
            unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() & 0x3ff != 4 }
        };
        let language = if previous.is_some() && !preview {
            if mixr_setup::preferred_english() {
                2
            } else {
                1
            }
        } else {
            0
        };
        let english = match language {
            0 => system_en,
            1 => false,
            _ => true,
        };
        let (name, blocked, shortcut, display) = if preview {
            ("STUDIO-PC".into(), false, true, !platform.server)
        } else {
            mixr_setup::preferences()
        };
        let locked = if preview {
            previous.is_some()
        } else {
            mixr_setup::installed_directory().is_ok_and(|p| p.is_some())
        };
        let path = if preview {
            r"C:\Program Files\MIXR".into()
        } else {
            mixr_setup::directory()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        };
        let revoked = !preview && mixr_setup::display_revoked();
        let legacy = page == Page::Maintain && (preview || mixr_setup::legacy_available());
        let options = Options {
            path,
            name,
            shortcut,
            access: !blocked,
            display: display && platform.local_display && !revoked,
            english,
            enrollment: None,
            info: None,
        };
        let mut w = Self {
            ui,
            page,
            options,
            preview,
            previous,
            locked,
            revoked,
            legacy,
            platform,
            system_en,
            language,
            folders: Default::default(),
            worker: None,
            details: String::new(),
            online: false,
            audio: AudioSetup::default(),
        };
        w.show(page);
        w.ui.show();
        w.focus();
        w
    }
    fn start(&mut self, job: Job) {
        if self.worker.is_some() {
            return;
        }
        if job == Job::Check {
            self.options.enrollment = None;
            self.options.info = None;
        }
        self.details.clear();
        log::phase(if job == Job::Check {
            "checking"
        } else {
            "installing"
        });
        match Worker::new(job, self.options.clone(), self.preview) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.show(Page::Working(job))
            }
            Err(e) => self.failed(job, e.to_string()),
        }
    }
    fn failed(&mut self, job: Job, why: String) {
        log::phase("failed");
        self.details = why;
        self.worker = None;
        self.show(Page::Failure(job))
    }
    fn poll(&mut self) {
        if self.page == Page::Folders {
            self.folders.update(&self.ui, self.options.english)
        }
        let Some(worker) = &self.worker else { return };
        let job = worker.job;
        let Some(update) = worker.poll() else { return };
        match update {
            Update::Progress(p, s) => {
                let text = worker::status(self.options.english, job, p, &s);
                self.ui.send(BAR, PBM_SETPOS, p as usize, 0);
                self.ui.text(INFO, &text);
                self.details.push_str(&format!("{p:>3}%   {text}\r\n"));
                self.ui.text(REPORT, &self.details);
                self.ui.send(REPORT, EM_SETSEL, usize::MAX, -1);
                self.ui.send(REPORT, EM_LINESCROLL, 0, 500);
            }
            Update::Checked(plan, info) => {
                let plan = plan.unconfirmed();
                self.worker = None;
                self.options.info = info;
                log::phase("checked");
                if plan.requires_confirmation() {
                    self.show(Page::ConfirmEnrollment(plan));
                } else {
                    self.options.enrollment = Some(plan);
                    self.show(Page::Review);
                }
            }
            Update::Complete { online, audio } => {
                self.worker = None;
                self.options.info = None;
                self.online = online;
                self.audio = audio;
                log::phase("installed");
                self.show(Page::Done(job))
            }
            Update::Failure(s) => self.failed(job, s),
        }
    }
    fn save_options(&mut self) {
        self.options.name = self.ui.read(NAME);
        self.options.shortcut = self.ui.checked(SHORTCUT);
        self.options.access = self.ui.checked(ACCESS);
        self.options.display =
            self.ui.checked(DISPLAY) && self.platform.local_display && !self.revoked;
    }
    fn back(&mut self) {
        match self.page {
            Page::Folders => self.show(Page::Destination),
            Page::Destination => {
                self.options.path = self.ui.read(DEST);
                self.show(Page::Language)
            }
            Page::Options => {
                self.save_options();
                self.show(Page::Destination)
            }
            Page::Review => {
                if let Some(plan) = self
                    .options
                    .enrollment
                    .take()
                    .map(EnrollmentPlan::unconfirmed)
                    && plan.requires_confirmation()
                {
                    self.show(Page::ConfirmEnrollment(plan));
                } else {
                    self.show(Page::Options);
                }
            }
            Page::ConfirmEnrollment(_) | Page::Failure(Job::Check | Job::Install) => {
                self.show(Page::Options)
            }
            Page::Failure(Job::Uninstall) => self.show(Page::Remove),
            Page::Confirm(_) | Page::Failure(_) => self.show(Page::Maintain),
            _ => {}
        }
    }
    fn next(&mut self) -> Result<bool> {
        let en = self.options.english;
        match self.page {
            Page::Language => self.show(Page::Destination),
            Page::Destination => {
                let input = self.ui.read(DEST);
                let dest = Path::new(input.trim());
                if !self.preview {
                    mixr_setup::validate_directory(dest)?;
                } else {
                    ensure!(
                        dest.is_absolute() && dest.file_name().is_some(),
                        "Invalid path"
                    )
                }
                self.options.path = dest.components().collect::<PathBuf>().display().to_string();
                self.show(Page::Options)
            }
            Page::Folders => {
                if self.folders.enter(&self.ui, false) {
                    self.loading()
                }
            }
            Page::Options => {
                self.save_options();
                ensure!(
                    name_ok(&self.options.name),
                    "{}",
                    tr(
                        en,
                        "请输入 1 至 63 个有效字符作为设备名称。",
                        "Enter a device name with 1–63 characters."
                    )
                );
                self.options.name = self.options.name.trim().into();
                self.start(Job::Check)
            }
            Page::ConfirmEnrollment(plan) => {
                if self.ui.checked(NEW_DEVICE) {
                    self.options.enrollment = Some(plan.confirmed());
                    self.show(Page::Review);
                }
            }
            Page::Review => self.start(Job::Install),
            Page::Remove => self.start(Job::Uninstall),
            Page::Confirm(job) | Page::Failure(job) => self.start(job),
            Page::Maintain => return Ok(true),
            Page::Done(job) => {
                if job == Job::Install && self.ui.checked(LAUNCH) && !self.preview {
                    if let Err(e) = mixr_setup::launch() {
                        self.ui.check(LAUNCH, false);
                        self.ui.text(
                            ERROR_TEXT,
                            &format!(
                                "{} {e}",
                                tr(
                                    en,
                                    "安装已完成，未能打开 MIXR。",
                                    "MIXR was installed but could not start."
                                )
                            ),
                        );
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            Page::Working(_) => {}
        }
        Ok(false)
    }
    fn loading(&self) {
        self.ui.send(FOLDERS, LB_RESETCONTENT, 0, 0);
        self.ui.text(ERROR_TEXT, "");
        self.ui.text(
            CURRENT,
            tr(self.options.english, "正在读取文件夹…", "Loading folders…"),
        );
        for id in [UP, SELECT, NEXT] {
            self.ui.enable(id, false)
        }
    }
    fn command(&mut self, id: Id, code: u32) -> bool {
        if id == CANCEL {
            return !matches!(self.page, Page::Working(j) if j != Job::Check);
        }
        if !self.ui.enabled(id) || self.worker.is_some() {
            return false;
        }
        if id == SECTION && code == CBN_SELCHANGE && self.page == Page::Review {
            self.jump_to_section();
            return false;
        }
        if id == LANG && code == CBN_SELCHANGE && self.page == Page::Language {
            self.language = self.ui.send(LANG, CB_GETCURSEL, 0, 0) as usize;
            self.options.english = match self.language {
                1 => false,
                2 => true,
                _ => self.system_en,
            };
            self.show(Page::Language);
            return false;
        }
        if self.page == Page::Folders && id == FOLDERS && code == LBN_DBLCLK {
            if self.folders.enter(&self.ui, false) {
                self.loading()
            }
            return false;
        }
        if code != BN_CLICKED {
            return false;
        }
        match id {
            NEW_DEVICE if matches!(self.page, Page::ConfirmEnrollment(_)) => {
                self.ui.enable(NEXT, self.ui.checked(NEW_DEVICE));
            }
            BACK => self.back(),
            NEXT => match self.next() {
                Ok(close) => return close,
                Err(e) => {
                    self.ui.text(ERROR_TEXT, &e.to_string());
                    self.focus()
                }
            },
            BROWSE if self.page == Page::Destination && !self.locked => {
                self.options.path = self.ui.read(DEST);
                self.folders.open(&self.options.path);
                self.show(Page::Folders);
                self.loading();
            }
            UP if self.page == Page::Folders => {
                if self.folders.enter(&self.ui, true) {
                    self.loading()
                }
            }
            SELECT if self.page == Page::Folders => {
                if let Some(dest) = self.folders.selected() {
                    self.options.path = dest.display().to_string();
                    self.show(Page::Destination)
                }
            }
            RESTART | REVOKE | REMOVE_OLD if self.page == Page::Maintain => {
                self.show(Page::Confirm(match id {
                    RESTART => Job::Restart,
                    REVOKE => Job::Revoke,
                    _ => Job::RemoveLegacy,
                }))
            }
            _ => {}
        }
        false
    }
    fn run(&mut self) -> Result<()> {
        log::phase("ready");
        loop {
            match self.ui.event()? {
                Event::Tick => self.poll(),
                Event::Command(id, code) => {
                    if self.command(id, code) {
                        break;
                    }
                }
                Event::Exit => break,
            }
        }
        Ok(())
    }
}
fn run() -> Result<()> {
    log::phase("controls");
    let ui = Ui::new()?;
    log::phase("window");
    Wizard::new(ui).run()
}
fn main() -> std::process::ExitCode {
    log::start();
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::phase("panic");
        original(info);
    }));
    match std::panic::catch_unwind(run) {
        Ok(Ok(())) => {
            log::phase("exit");
            return std::process::ExitCode::SUCCESS;
        }
        Ok(Err(e)) => log::fatal(&format!("{e:#}")),
        Err(_) => log::fatal("安装程序遇到内部错误。 / Unexpected setup error."),
    }
    std::process::ExitCode::FAILURE
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn valid_names() {
        assert!(name_ok("云服务器 01"));
        assert!(name_ok(&"中".repeat(63)));
        assert!(!name_ok(&"中".repeat(64)));
        assert!(!name_ok("  "));
        assert!(!name_ok("a\nb"));
    }
    #[test]
    fn comparable_versions() {
        assert!(version("0.5.1") < version(VERSION));
        assert_eq!(version("0.5.2"), version("0.5.2.0"));
        assert!(version("0.10.0") > version("0.9.0"))
    }
}
