//! Fixed-size local lease protocol. No paths, commands, driver selections or
//! network endpoints are accepted from a client.
use super::{Registration, consent, device, digest, dpi, install, text, wide};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{Pipes::*, RemoteDesktop::*, Threading::*},
};

const PIPE: &str = r"\\.\pipe\MIXR.DisplayLease.v3";
const OPEN: Duration = Duration::from_millis(15500);
// Creating an extension occupies the same display lock as the desktop's
// heartbeat. Leave time for mode validation and renewal of the other slots.
const EXTEND_OPEN: Duration = Duration::from_secs(11);
const LOST: Duration = Duration::from_millis(14500);
const READ_WRITE: u32 = 0x12019b;
static STOP: AtomicBool = AtomicBool::new(false);
static PROJECTION: RwLock<()> = RwLock::new(());
// Keep the exact SWD callback identity for each slot until Windows completes
// removal, even if the callback returned a decorated instance name.
struct LastDevice {
    root: String,
    panel: String,
}
static LAST: [Mutex<Option<LastDevice>>; device::ROOTS.len()] =
    [const { Mutex::new(None) }; device::ROOTS.len()];

fn pipe_name(slot: usize) -> String {
    if slot == 0 {
        PIPE.to_owned()
    } else {
        format!("{PIPE}.extend{slot}")
    }
}

fn retry() {
    thread::sleep(Duration::from_millis(20));
}
fn handle(raw: HANDLE) -> Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn binding(scope: &str, fingerprint: &str, token: &str) -> Result<[u8; 32]> {
    ensure!(
        [scope, fingerprint, token]
            .iter()
            .all(|s| !s.is_empty() && !s.contains('\0')),
        "缺少授权"
    );
    Ok(Sha256::digest(["MIXR/lease/2", scope, fingerprint, token].join("\0")).into())
}
fn proof(id: &[u8; 32], root: &str, receipt: &str) -> String {
    digest(
        [
            "MIXR/receipt/3",
            &STANDARD.encode(id),
            &root.to_ascii_uppercase(),
            receipt,
        ]
        .join("\0"),
    )
}
fn success(root: &str, hash: &str) -> Result<[u8; 512]> {
    ensure!(
        device::valid_root(root) && hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit())
    );
    let mut msg = [0; 512];
    msg[0] = 3;
    msg[2] = root.len() as u8;
    for (out, unit) in msg[8..448].chunks_exact_mut(2).zip(root.encode_utf16()) {
        out.copy_from_slice(&unit.to_le_bytes());
    }
    msg[448..].copy_from_slice(hash.as_bytes());
    Ok(msg)
}
fn decode(data: &[u8; 512]) -> Result<(String, &str)> {
    ensure!(
        data[0] == 3 && data[1] <= 13 && data[3] == 0,
        "无效显示服务协议"
    );
    let err = u32::from_le_bytes(data[4..8].try_into()?);
    ensure!(
        data[1] == 0 && err == 0,
        "虚拟显示器不可用 (SS{:02} 0x{err:08X})",
        data[1]
    );
    ensure!(data[2] < 200);
    let root = String::from_utf16(
        &data[8..8 + 2 * data[2] as usize]
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect::<Vec<_>>(),
    )?;
    let hash = std::str::from_utf8(&data[448..])?;
    ensure!(
        device::valid_root(&root) && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "临时设备回执无效"
    );
    Ok((root, hash))
}

struct Pipe(OwnedHandle);
impl Pipe {
    fn listen(name: &str, owner: &str) -> Result<Self> {
        ensure!(
            owner.starts_with("S-1-")
                && owner[4..].bytes().all(|v| v.is_ascii_digit() || v == b'-')
        );
        let acl = install::descriptor(&format!(
            "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;0x12019b;;;{owner})"
        ))?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: acl.0,
            bInheritHandle: 0,
        };
        Ok(Self(handle(unsafe {
            CreateNamedPipeW(
                wide(name).as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS | PIPE_NOWAIT,
                1,
                1024,
                1024,
                0,
                &attrs,
            )
        })?))
    }
    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }
    fn connected(&self) -> Result<bool> {
        if unsafe { ConnectNamedPipe(self.raw(), null_mut()) } != 0 {
            return Ok(true);
        }
        match unsafe { GetLastError() } {
            ERROR_PIPE_CONNECTED => Ok(true),
            ERROR_PIPE_LISTENING => Ok(false),
            ERROR_NO_DATA => {
                // Client disconnected before we observed the connection.
                unsafe { DisconnectNamedPipe(self.raw()) };
                Ok(false)
            }
            _ => bail!("等待显示通道失败"),
        }
    }
    fn ready(&self) -> Result<usize> {
        let mut n = 0;
        ensure!(
            unsafe { PeekNamedPipe(self.raw(), null_mut(), 0, null_mut(), &mut n, null_mut()) }
                != 0,
            "显示服务已断开"
        );
        Ok(n as usize)
    }
    fn write(&self, msg: &[u8]) -> Result<()> {
        let mut sent = 0;
        ensure!(
            unsafe {
                WriteFile(
                    self.raw(),
                    msg.as_ptr(),
                    msg.len() as u32,
                    &mut sent,
                    null_mut(),
                )
            } != 0
                && sent as usize == msg.len(),
            "写入显示租约失败"
        );
        Ok(())
    }
    fn read<const N: usize>(&self, until: Instant) -> Result<[u8; N]> {
        loop {
            ensure!(
                Instant::now() < until && !STOP.load(Ordering::Acquire),
                "等待显示服务超时"
            );
            if self.ready()? < N {
                retry();
                continue;
            }
            let mut msg = [0; N];
            let mut n = 0;
            ensure!(
                unsafe { ReadFile(self.raw(), msg.as_mut_ptr(), N as u32, &mut n, null_mut()) }
                    != 0
                    && n as usize == N
            );
            return Ok(msg);
        }
    }
    fn connect(service: &Service, deadline: Instant, slot: usize) -> Result<Self> {
        let name = wide(&pipe_name(slot));
        let until = deadline.min(Instant::now() + Duration::from_millis(2500));
        loop {
            if Instant::now() >= until {
                if slot != 0 {
                    bail!("扩展屏服务无响应，请确认被控端已更新 MIXR 显示组件");
                }
                bail!("显示服务无响应");
            }
            let raw = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    READ_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            };
            if raw == INVALID_HANDLE_VALUE {
                let e = std::io::Error::last_os_error();
                if matches!(e.raw_os_error(), Some(2 | 231)) {
                    retry();
                    continue;
                }
                return Err(e.into());
            }
            let pipe = Self(handle(raw)?);
            let mut pid = 0;
            ensure!(unsafe { GetNamedPipeServerProcessId(raw, &mut pid) } != 0 && pid != 0);
            let status = service.query_status()?;
            ensure!(
                status.current_state == ServiceState::Running
                    && status.service_type == ServiceType::OWN_PROCESS
                    && status.process_id == Some(pid),
                "显示服务进程未通过验证"
            );
            ensure!(unsafe { SetNamedPipeHandleState(raw, &PIPE_NOWAIT, null(), null()) } != 0);
            return Ok(pipe);
        }
    }
}

fn grant() -> Result<String> {
    let (r, scope) = Registration::current()?;
    ensure!(
        r.super_screen.as_ref() == Some(&scope),
        "未授予按需显示权限"
    );
    Ok(scope)
}
fn slot_free(slot: usize) -> Result<bool> {
    let previous = LAST[slot]
        .lock()
        .map_err(|_| anyhow::anyhow!("显示状态异常"))?;
    let expected = device::ROOTS[slot];
    if device::present(expected)? {
        return Ok(false);
    }
    if let Some(last) = previous
        .as_ref()
        .filter(|d| !d.root.eq_ignore_ascii_case(expected))
    {
        return Ok(!device::present(&last.root)?);
    }
    Ok(true)
}
// Pipe closure and PnP removal are asynchronous. A recently closed panel
// must not be adopted by the next tab as an existing, unleased monitor.
pub(super) fn leased_panel(path: &str) -> bool {
    LAST.iter().any(|slot| {
        slot.lock().map_or(true, |last| {
            last.as_ref()
                .is_some_and(|d| super::layout::owned(path, &d.panel))
        })
    })
}
pub(super) fn free() -> Result<bool> {
    for slot in 0..device::ROOTS.len() {
        if !slot_free(slot)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn extension_slot(unused: impl Fn(usize) -> Result<bool>) -> Result<usize> {
    ensure!(unused(0)?, "请先退出独占超级屏，再添加显示器");
    for slot in 1..device::ROOTS.len() {
        if unused(slot)? {
            return Ok(slot);
        }
    }
    bail!("已达到 {} 块虚拟扩展屏上限", device::ROOTS.len() - 1)
}
pub(super) fn available() -> bool {
    grant().is_ok() && free().unwrap_or(false) && install::client().is_ok()
}
pub(super) struct Device {
    pipe: Pipe,
    binding: [u8; 32],
    panel: String,
    scope: String,
    root: String,
    receipt: String,
    checked: Instant,
    sent: Instant,
}
impl Device {
    pub(super) fn open(fingerprint: &str, token: &str) -> Result<Self> {
        ensure!(free()?, "已有临时显示设备");
        Self::open_slot(fingerprint, token, 0)
    }
    pub(super) fn extend(fingerprint: &str, token: &str) -> Result<Self> {
        Self::open_slot(fingerprint, token, extension_slot(slot_free)?)
    }
    fn open_slot(fingerprint: &str, token: &str, slot: usize) -> Result<Self> {
        let budget = if slot == 0 {
            Duration::from_secs(18)
        } else {
            EXTEND_OPEN + Duration::from_secs(1)
        };
        let deadline = Instant::now() + budget;
        let scope = grant()?;
        let binding = binding(&scope, fingerprint, token)?;
        let service = install::client()?;
        let start = Instant::now();
        loop {
            ensure!(start.elapsed() < Duration::from_secs(5), "启动显示服务超时");
            match service.query_status()?.current_state {
                ServiceState::Running => break,
                ServiceState::Stopped => service.start::<&str>(&[])?,
                ServiceState::StopPending | ServiceState::StartPending => {}
                _ => bail!("显示服务不可用"),
            }
            retry();
        }
        let pipe = Pipe::connect(&service, deadline, slot)?;
        ensure!(grant()? == scope);
        if slot == 0 {
            ensure!(free()?, "已有临时显示设备");
        } else {
            ensure!(slot_free(0)? && slot_free(slot)?, "显示设备已变化，请重试");
        }
        pipe.write(&binding)?;
        let reply = pipe.read::<512>(deadline.min(Instant::now() + Duration::from_secs(16)))?;
        let (root, hash) = decode(&reply)?;
        let panel = device::inspect(&root)?.context("未找到临时屏幕")?;
        *LAST[slot]
            .lock()
            .map_err(|_| anyhow::anyhow!("显示状态异常"))? = Some(LastDevice {
            root: root.clone(),
            panel: panel.name.clone(),
        });
        ensure!(
            proof(&binding, &root, &panel.receipt) == hash
                && grant()? == scope
                && pipe.ready()? == 0,
            "显示器回执验证失败"
        );
        Ok(Self {
            pipe,
            binding,
            panel: panel.name,
            root,
            scope,
            receipt: panel.receipt,
            checked: Instant::now(),
            sent: Instant::now(),
        })
    }
    pub(super) fn panel(&self) -> &str {
        &self.panel
    }
    pub(super) fn alive(&self) -> bool {
        self.pipe.ready().ok() == Some(0)
    }
    pub(super) fn pulse(&mut self) -> bool {
        if !self.alive() || !dpi::local() {
            return false;
        }
        if self.checked.elapsed() >= Duration::from_secs(2) {
            if !Registration::read()
                .is_ok_and(|r| !r.display_revoked && r.super_screen.as_ref() == Some(&self.scope))
                || !device::inspect(&self.root)
                    .ok()
                    .flatten()
                    .is_some_and(|p| p.receipt == self.receipt)
            {
                return false;
            }
            self.checked = Instant::now();
        }
        if self.sent.elapsed() < Duration::from_secs(1) {
            return true;
        }
        self.sent = Instant::now();
        self.pipe.write(&self.binding).is_ok()
    }
}

define_windows_service!(dispatcher, service_main);
pub fn run_service() -> Result<()> {
    let image = install::image()?;
    ensure!(
        std::env::args_os().count() == 1
            && consent::sid(unsafe { GetCurrentProcess() })? == "S-1-5-18"
            && std::env::current_exe()?
                .to_string_lossy()
                .eq_ignore_ascii_case(&image.to_string_lossy())
    );
    consent::protected(image.parent().context("服务目录错误")?)?;
    consent::protected(&image)?;
    service_dispatcher::start(install::NAME, dispatcher)?;
    Ok(())
}
fn service_main(args: Vec<OsString>) {
    let _ = dispatch(args);
}
fn dispatch(args: Vec<OsString>) -> Result<()> {
    let status = service_control_handler::register(install::NAME, |event| {
        match event {
            ServiceControl::Stop | ServiceControl::Shutdown => STOP.store(true, Ordering::Release),
            ServiceControl::Interrogate => {}
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    })?;
    let mut report = ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::NO_ERROR,
        checkpoint: 0,
        wait_hint: Duration::ZERO,
        process_id: None,
    };
    status.set_service_status(report.clone())?;
    if args.len() != 1 || listen().is_err() {
        report.exit_code = ServiceExitCode::Win32(5);
    }
    report.current_state = ServiceState::Stopped;
    report.controls_accepted = ServiceControlAccept::empty();
    status.set_service_status(report)?;
    Ok(())
}

fn listen() -> Result<()> {
    let host = &Registration::read()?;
    ensure!(!host.display_revoked && host.super_screen.is_some());
    // Reserve every first-instance name for the lifetime of this process.
    // Each worker owns one pipe connection and its corresponding SWD. A slow
    // attach must not block heartbeats on monitors already being streamed.
    let pipes = (0..device::ROOTS.len())
        .map(|slot| Pipe::listen(&pipe_name(slot), &host.owner))
        .collect::<Result<Vec<_>>>()?;
    thread::scope(|scope| {
        let mut workers = [const { None::<thread::ScopedJoinHandle<()>> }; device::ROOTS.len()];
        let mut idle = Instant::now();
        while !STOP.load(Ordering::Acquire) && idle.elapsed() < Duration::from_secs(25) {
            for (slot, (pipe, worker)) in pipes.iter().zip(&mut workers).enumerate() {
                if let Some(task) = worker {
                    idle = Instant::now();
                    if !task.is_finished() {
                        continue;
                    }
                    worker
                        .take()
                        .unwrap()
                        .join()
                        .map_err(|_| anyhow::anyhow!("显示租约线程异常"))?;
                    unsafe { DisconnectNamedPipe(pipe.raw()) };
                }
                if pipe.connected()? {
                    idle = Instant::now();
                    *worker = Some(scope.spawn(move || {
                        let _ = serve(pipe, host, slot);
                    }));
                }
            }
            retry();
        }
        Ok(())
    })
}

fn identify(pipe: &Pipe) -> Result<String> {
    unsafe {
        ensure!(ImpersonateNamedPipeClient(pipe.raw()) != 0);
        let mut raw = null_mut();
        let ok = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut raw);
        // Never continue the service under an impersonated identity.
        if RevertToSelf() == 0 {
            std::process::exit(5);
        }
        ensure!(ok != 0);
        let token = handle(raw)?;
        let mut info = [0u64; 128];
        let mut size = 0;
        ensure!(
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                info.as_mut_ptr().cast(),
                size_of_val(&info) as u32,
                &mut size
            ) != 0
        );
        let mut out = null_mut();
        ensure!(
            ConvertSidToStringSidW((*info.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut out) != 0
        );
        let _sid = consent::Local(out.cast());
        let n = (0..256).find(|&i| *out.add(i) == 0).context("SID 无效")?;
        Ok(text(std::slice::from_raw_parts(out, n)))
    }
}
fn current(
    registered: bool,
    running: bool,
    session: u32,
    active: u32,
    elapsed: Duration,
    expected: &[u8; 32],
    pulse: &[u8; 32],
) -> bool {
    registered
        && running
        && session != 0
        && active == session
        && elapsed < LOST
        && expected.iter().any(|v| *v != 0)
        && expected == pulse
}
fn serve(pipe: &Pipe, host: &Registration, slot: usize) -> Result<()> {
    let mut pid = 0;
    let mut session = 0;
    ensure!(unsafe { GetNamedPipeClientProcessId(pipe.raw(), &mut pid) } != 0 && pid != 0);
    let process = handle(unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    })?;
    let raw = process.as_raw_handle();
    let running = || unsafe { WaitForSingleObject(raw, 0) == WAIT_TIMEOUT };
    let console = || unsafe { WTSGetActiveConsoleSessionId() };
    ensure!(
        running()
            && unsafe { ProcessIdToSessionId(pid, &mut session) } != 0
            && session != 0
            && session == console()
    );
    let binding = pipe.read::<32>(Instant::now() + Duration::from_secs(3))?;
    ensure!(
        binding != [0; 32] && identify(pipe)? == host.owner && consent::sid(raw)? == host.owner
    );
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    unsafe {
        ensure!(
            QueryFullProcessImageNameW(raw, 0, name.as_mut_ptr(), &mut len) != 0
                && GetProcessTimes(raw, &mut start, &mut end, &mut kernel, &mut user) != 0
        );
        ensure!(
            len > 3
                && name[1] == 58
                && name[2] == 92
                && GetDriveTypeW([name[0], 58, 92, 0].as_ptr()) == 3
        );
    }
    let app = host.app();
    ensure!(text(&name).eq_ignore_ascii_case(&app.to_string_lossy()));
    let locked = fs::OpenOptions::new().read(true).share_mode(1).open(&app)?;
    ensure!(
        locked.metadata()?.last_write_time()
            <= ((start.dwHighDateTime as u64) << 32 | start.dwLowDateTime as u64)
    );
    let scope = host.scope(&consent::hash(&app)?);
    ensure!(!host.display_revoked && host.super_screen.as_ref() == Some(&scope));
    // Distinct pipes can race before Windows publishes their PnP nodes. Hold
    // this guard across the entire authenticated lease, including SWD drop.
    let (_exclusive, _extended);
    if slot == 0 {
        _exclusive = PROJECTION
            .try_write()
            .map_err(|_| anyhow::anyhow!("已有扩展屏"))?;
    } else {
        _extended = PROJECTION
            .try_read()
            .map_err(|_| anyhow::anyhow!("已有独占超级屏"))?;
    }
    let mut policy = None::<Instant>;
    let mut valid = || -> Result<()> {
        ensure!(!STOP.load(Ordering::Acquire) && running() && console() == session);
        if policy.is_none_or(|t| t.elapsed() >= Duration::from_millis(700)) {
            let now = Registration::read()?;
            ensure!(
                !now.display_revoked
                    && now.owner == host.owner
                    && now.fingerprint == host.fingerprint
                    && now.application == host.application
                    && now.super_screen.as_ref() == Some(&scope)
            );
            policy = Some(Instant::now());
        }
        Ok(())
    };
    let started = Instant::now();
    let open = if slot == 0 { OPEN } else { EXTEND_OPEN };
    // A stalled kernel operation cannot hold this service-owned SWD forever.
    let (cancel, watch) = std::sync::mpsc::channel::<()>();
    thread::spawn(move || {
        if matches!(
            watch.recv_timeout(open + Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            std::process::exit(1460)
        }
    });
    let mut check = || -> Result<()> {
        ensure!(started.elapsed() < open && pipe.ready()? == 0);
        valid()
    };
    let mut stage = 5u8;
    let temporary = match device::attach(slot, &mut check, &mut stage) {
        Ok(value) => value,
        Err(error) => {
            drop(cancel);
            let mut msg = [0; 512];
            msg[0] = 3;
            msg[1] = stage;
            let code = error
                .downcast_ref::<std::io::Error>()
                .and_then(|e| e.raw_os_error())
                .unwrap_or(0);
            msg[4..8].copy_from_slice(&code.to_le_bytes());
            if pipe.write(&msg).is_ok() {
                // DisconnectNamedPipe discards unread bytes. Give the client
                // a bounded opportunity to receive the diagnostic and close.
                let until = Instant::now() + Duration::from_millis(300);
                while Instant::now() < until && pipe.ready().is_ok() {
                    retry();
                }
            }
            return Err(error);
        }
    };
    check()?;
    drop(cancel);
    let id = proof(&binding, &temporary.root, &temporary.panel.receipt);
    pipe.write(&success(&temporary.root, &id)?)?;
    let mut last = Instant::now();
    while last.elapsed() < LOST {
        valid()?;
        if pipe.ready()? < 32 {
            thread::sleep(Duration::from_millis(120));
            continue;
        }
        let pulse = pipe.read::<32>(last + LOST)?;
        ensure!(current(
            true,
            running(),
            session,
            console(),
            last.elapsed(),
            &binding,
            &pulse
        ));
        last = Instant::now();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extensions_have_independent_fixed_adapters_and_pipes() -> Result<()> {
        assert_eq!(pipe_name(0), PIPE);
        assert_eq!(device::ROOTS[0], device::ROOT);
        for (i, root) in device::ROOTS.iter().enumerate() {
            assert!(device::valid_root(root));
            for (j, other) in device::ROOTS[..i].iter().enumerate() {
                assert!(!root.eq_ignore_ascii_case(other));
                assert!(!pipe_name(i).eq_ignore_ascii_case(&pipe_name(j)));
            }
        }
        assert_eq!(extension_slot(|_| Ok(true))?, 1);
        assert_eq!(extension_slot(|i| Ok(i != 1))?, 2);
        assert_eq!(extension_slot(|i| Ok(i == 0 || i == 3))?, 3);
        assert!(extension_slot(|i| Ok(i != 0)).is_err());
        assert!(extension_slot(|i| Ok(i == 0)).is_err());
        assert!(extension_slot(|_| bail!("device status unknown")).is_err());
        Ok(())
    }
    #[test]
    fn detached_panel_is_excluded_until_pnp_catches_up() {
        let last = LAST[1].lock().unwrap().replace(LastDevice {
            root: device::ROOTS[1].into(),
            panel: r"DISPLAY\MIXRTEST\123".into(),
        });
        let path = r"\\?\display#mixrtest#123#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
        let detached = leased_panel(path);
        let unrelated = leased_panel(&path.replace("123", "321"));
        *LAST[1].lock().unwrap() = last;
        assert!(detached && !unrelated);
    }
    #[test]
    fn local_channel_is_exclusive_and_reports_owner() -> Result<()> {
        let mut salt = [0u8; 16];
        getrandom::fill(&mut salt).unwrap();
        let name = format!(r"\\.\pipe\MIXR.test.{}", digest(salt));
        let owner = consent::sid(unsafe { GetCurrentProcess() })?;
        let server = Pipe::listen(&name, &owner)?;
        assert!(Pipe::listen(&name, &owner).is_err());
        let open = || {
            handle(unsafe {
                CreateFileW(
                    wide(&name).as_ptr(),
                    READ_WRITE,
                    0,
                    null(),
                    OPEN_EXISTING,
                    SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            })
        };
        let client = Pipe(open()?);
        assert!(server.connected()?);
        assert!(open().is_err());
        ensure!(
            unsafe { SetNamedPipeHandleState(client.raw(), &PIPE_NOWAIT, null(), null()) } != 0
        );
        client.write(&[42; 32])?;
        assert_eq!(
            server.read::<32>(Instant::now() + Duration::from_secs(1))?,
            [42; 32]
        );
        assert_eq!(identify(&server)?, owner);
        server.write(&[1; 512])?;
        assert_eq!(
            client.read::<512>(Instant::now() + Duration::from_secs(1))?,
            [1; 512]
        );
        assert!(client.read::<1>(Instant::now()).is_err());
        drop(client);
        assert!(server.ready().is_err());
        assert_ne!(unsafe { DisconnectNamedPipe(server.raw()) }, 0);
        assert!(!server.connected()?);
        let second = Pipe(open()?);
        assert!(server.connected()?);
        second.write(&[77; 32])?;
        assert_eq!(
            server.read::<32>(Instant::now() + Duration::from_secs(1))?,
            [77; 32]
        );
        Ok(())
    }
    #[test]
    fn binding_and_receipt() {
        let id = binding("scope", "peer", "token").unwrap();
        let hash = proof(&id, device::ROOT, "receipt");
        let mut data = success(device::ROOT, &hash).unwrap();
        assert_eq!(
            decode(&data).unwrap(),
            (device::ROOT.to_string(), hash.as_str())
        );
        assert_ne!(hash, proof(&id, device::ROOT, "another"));
        assert_ne!(id, binding("scope", "other", "token").unwrap());
        assert!(binding("scope", "peer", "").is_err());
        for (i, b) in [(0, 4), (1, 15), (2, 200), (4, 1), (8, 0), (510, 0)] {
            let old = data[i];
            data[i] = b;
            assert!(decode(&data).is_err());
            data[i] = old;
        }
    }
    #[test]
    fn lease_requires_live_owner_and_same_console() {
        let id = [1; 32];
        assert!(current(
            true,
            true,
            3,
            3,
            LOST - Duration::from_millis(1),
            &id,
            &id
        ));
        for (permit, live, session, console, age, token) in [
            (false, true, 3, 3, 0, id),
            (true, false, 3, 3, 0, id),
            (true, true, 0, 0, 0, id),
            (true, true, 3, 4, 0, id),
            (true, true, 3, 3, 14500, id),
            (true, true, 3, 3, 100, [2; 32]),
        ] {
            assert!(!current(
                permit,
                live,
                session,
                console,
                Duration::from_millis(age),
                &id,
                &token
            ));
        }
        assert!(!current(
            true,
            true,
            1,
            1,
            Duration::ZERO,
            &[0; 32],
            &[0; 32]
        ));
    }
}
