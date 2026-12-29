//! Startup breadcrumbs only. Never write paths, command lines, user data,
//! grant values, enrollment responses or unfiltered errors to the log.
use std::{
    fs::File,
    io::Write,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
struct Log {
    path: PathBuf,
    file: Mutex<File>,
}
static LOG: OnceLock<Log> = OnceLock::new();
pub fn start() {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = std::env::temp_dir().join(format!("MIXR-Setup-{epoch}-{}.log", std::process::id()));
    // Exclusive create: elevated setup must never follow an existing file.
    if let Ok(file) = File::create_new(&path) {
        let _ = LOG.set(Log {
            path,
            file: Mutex::new(file),
        });
        phase("start");
        write(&format!("version={}", super::VERSION))
    }
}
fn write(s: &str) {
    if let Some(l) = LOG.get()
        && let Ok(mut f) = l.file.lock()
    {
        let _ = writeln!(f, "{s}");
        let _ = f.flush();
    }
}
pub fn platform(p: &mixr_setup::Platform) {
    write(&format!(
        "os_build={}\nserver={}\nremote={}",
        p.build, p.server, p.remote
    ))
}
pub fn phase(s: &'static str) {
    write(&format!("phase={s}"))
}
pub fn fatal(msg: &str) {
    phase("failed");
    let mut info = format!(
        "MIXR {} 无法启动安装向导。\nSetup could not start.\n\n{msg}",
        super::VERSION
    );
    if let Some(l) = LOG.get() {
        info.push_str(&format!("\n\n启动日志 / Log\n{}", l.path.display()))
    }
    super::win::message(&info)
}
