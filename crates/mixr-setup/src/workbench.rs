//! Only the confirmed install/uninstall worker may ask the registered desktop
//! to exit. Keep its single-instance mutex until commit or rollback.
use super::{
    os,
    transaction::{regular, release},
};
use anyhow::{Context, Result, ensure};
use mixr_display::{process_sid, require_protected};
use serde_json::Value;
use std::{
    fs, io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{Diagnostics::ToolHelp::*, RemoteDesktop::ProcessIdToSessionId, Threading::*},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

fn handle(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn session(pid: u32) -> Result<u32> {
    let mut id = 0;
    ensure!(unsafe { ProcessIdToSessionId(pid, &mut id) } != 0 && id != 0);
    Ok(id)
}

fn matches(process: &OwnedHandle, image: &Path, sid: &str) -> Result<bool> {
    let raw = process.as_raw_handle();
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    unsafe {
        ensure!(QueryFullProcessImageNameW(raw, 0, path.as_mut_ptr(), &mut len) != 0);
        let pid = GetProcessId(raw);
        Ok(pid != 0
            && pid != GetCurrentProcessId()
            && image
                .as_os_str()
                .eq_ignore_ascii_case(String::from_utf16(&path[..len as usize])?)
            && session(pid)? == session(GetCurrentProcessId())?
            && process_sid(process)? == sid
            && WaitForSingleObject(raw, 0) == WAIT_TIMEOUT)
    }
}

fn rust_tray(pid: u32) -> Option<HWND> {
    let mut window = null_mut();
    unsafe {
        loop {
            window = FindWindowExW(null_mut(), window, w!("MIXR.Rust.Tray.1"), null());
            if window.is_null() {
                return None;
            }
            let mut owner = 0;
            if GetWindowThreadProcessId(window, &mut owner) != 0 && owner == pid {
                return Some(window);
            }
        }
    }
}

// C# installations used a per-process exit event. Only a real workbench
// creates it; a legacy maintenance process may use the very same executable.
fn legacy_event(pid: u32, raw: HANDLE) -> Result<Vec<u16>> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    ensure!(unsafe { GetProcessTimes(raw, &mut start, &mut end, &mut kernel, &mut user) } != 0);
    let stamp = (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime);
    Ok(format!(r"Local\MIXR.UpgradeExit.{pid}.{stamp:016x}")
        .encode_utf16()
        .chain([0])
        .collect())
}

fn desktop_pids() -> Result<Vec<u32>> {
    let snapshot = handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut pids = vec![];
    let mut row = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut next = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut row) };
    while next != 0 {
        let name = row.szExeFile.split(|&c| c == 0).next().unwrap_or_default();
        if String::from_utf16_lossy(name).eq_ignore_ascii_case("MIXR.exe") {
            pids.push(row.th32ProcessID);
        }
        next = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut row) };
    }
    Ok(pids)
}
fn request_exit(pids: &[u32], image: &Path, sid: &str, rust: bool) -> Result<bool> {
    for &pid in pids {
        if pid == unsafe { GetCurrentProcessId() } {
            continue;
        }
        let tray = rust.then(|| rust_tray(pid)).flatten();
        if rust && tray.is_none() {
            continue;
        }
        let mut rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        if rust {
            rights |= PROCESS_TERMINATE;
        }
        let Ok(process) = handle(unsafe { OpenProcess(rights, 0, pid) }) else {
            continue;
        };
        if !matches(&process, image, sid).unwrap_or(false) {
            continue;
        }
        let raw = process.as_raw_handle();
        if let Some(window) = tray {
            // See apps/desktop/src/tray.rs. WM_CLOSE only minimizes to tray.
            unsafe {
                PostMessageW(window, WM_APP + 53, pid as usize, 0);
            }
        } else {
            let name = legacy_event(pid, raw)?;
            if !handle(unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) })
                .is_ok_and(|event| unsafe { SetEvent(event.as_raw_handle()) } != 0)
            {
                continue;
            }
        }
        match unsafe { WaitForSingleObject(raw, 5_000) } {
            WAIT_OBJECT_0 => return Ok(true),
            WAIT_TIMEOUT if tray.is_some() => {
                // Older Rust builds do not implement SETUP_EXIT. Recheck the
                // protected image and tray, and use the same pinned handle.
                require_protected(image)?;
                if unsafe { WaitForSingleObject(raw, 0) } == WAIT_OBJECT_0 {
                    return Ok(true);
                }
                ensure!(
                    matches(&process, image, sid)? && rust_tray(pid) == tray,
                    "无法确认占用程序仍是已安装的 MIXR 工作台。"
                );
                unsafe {
                    ensure!(
                        TerminateProcess(raw, ERROR_PROCESS_ABORTED) != 0
                            || WaitForSingleObject(raw, 0) == WAIT_OBJECT_0,
                        "无法关闭已安装的 MIXR 工作台。"
                    );
                    ensure!(
                        WaitForSingleObject(raw, 3_000) == WAIT_OBJECT_0,
                        "等待 MIXR 工作台退出超时。"
                    );
                }
                return Ok(true);
            }
            _ => anyhow::bail!("等待 MIXR 工作台退出超时。"),
        }
    }
    Ok(false)
}

pub(super) fn close(record: Option<&Value>, sid: &str) -> Result<os::Guard> {
    let name = format!(r"Local\MIXR.Workbench.{sid}");
    let mut reservation = os::reserve(&name)?;
    if let Some(r) = record {
        ensure!(r["owner"] == sid, "工作台属于其他用户。");
        let dir = Path::new(
            r["application"]
                .as_str()
                .context("安装记录缺少工作台路径。")?,
        );
        let image = dir.join("MIXR.exe");
        if regular(&image)? {
            let rust = r["rustVersion"].is_string();
            if rust {
                require_protected(dir)?;
                require_protected(&image)?;
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while reservation.is_none() && Instant::now() < deadline {
                if !request_exit(&desktop_pids()?, &image, sid, rust)? {
                    thread::sleep(Duration::from_millis(150));
                }
                reservation = os::reserve(&name)?;
            }
            // Another session or a scanner can still have an image mapping.
            // No unrelated process is ever closed to resolve that conflict.
            release(|| {
                fs::File::options()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(&image)
            })
            .context("MIXR.exe 仍被其他程序或另一登录会话占用。")?;
        }
    }
    reservation.context("检测到未能核实归属的 MIXR 工作台，未关闭其他副本。")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::BufRead,
        process::{Command, Stdio},
    };

    // The child only owns a private event, never a real tray icon or service.
    #[test]
    fn exit_fixture() -> Result<()> {
        if std::env::var_os("MIXR_SETUP_EXIT_FIXTURE").is_none() {
            return Ok(());
        }
        unsafe {
            let name = legacy_event(GetCurrentProcessId(), GetCurrentProcess())?;
            let event = handle(CreateEventW(null(), 0, 0, name.as_ptr()))?;
            println!("Fixture ready");
            ensure!(WaitForSingleObject(event.as_raw_handle(), 8_000) == WAIT_OBJECT_0);
        }
        Ok(())
    }
    #[test]
    fn only_the_verified_desktop_receives_the_exit_request() -> Result<()> {
        if session(unsafe { GetCurrentProcessId() }).is_err() {
            return Ok(()); // Session 0 is never eligible for desktop shutdown.
        }
        let root = crate::test_dir()?;
        let image = std::path::absolute(root.path().join("MIXR.exe"))?;
        fs::copy(std::env::current_exe()?, &image)?;
        let mut fixture = Command::new(&image)
            .args(["--exact", "workbench::tests::exit_fixture", "--nocapture"])
            .env("MIXR_SETUP_EXIT_FIXTURE", "1")
            .stdout(Stdio::piped())
            .spawn()?;
        let mut output = io::BufReader::new(fixture.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains("Fixture ready") {
            ensure!(output.read_line(&mut line)? != 0, "测试进程没有启动");
        }
        let pid = [fixture.id()];
        let sid = mixr_display::user_sid()?;
        assert!(!request_exit(
            &pid,
            &image.with_file_name("other.exe"),
            &sid,
            false
        )?);
        assert!(!request_exit(&pid, &image, "different-owner", false)?);
        assert!(!request_exit(&pid, &image, &sid, true)?); // no Rust tray
        assert!(fixture.try_wait()?.is_none());
        assert!(request_exit(&pid, &image, &sid, false)?);
        assert!(fixture.wait()?.success());
        Ok(())
    }
    #[test]
    fn reservation_covers_the_whole_transaction() -> Result<()> {
        let sid = format!("test-workbench-{}", std::process::id());
        let guard = close(None, &sid)?;
        assert!(close(None, &sid).is_err());
        drop(guard);
        close(None, &sid)?;
        Ok(())
    }
}
