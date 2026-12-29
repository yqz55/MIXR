//! Wintun is loaded only from the service directory after checksum verification.
//! A single worker owns all handles and packet buffers for an adapter.
use anyhow::{Context, Result, bail, ensure};
use mixr_auth::digest;
use mixr_network_service::allowed;
use std::{
    ffi::OsString,
    fs, io,
    net::Ipv4Addr,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    ptr,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};
use windows_sys::{
    Win32::{
        Foundation::*,
        NetworkManagement::{IpHelper::ConvertInterfaceLuidToIndex, Ndis::NET_LUID_LH},
        System::{LibraryLoader::*, SystemInformation::GetSystemDirectoryW, Threading::*},
    },
    core::{GUID, w},
};

const DRIVER: &str = "E5DA8447DC2C320EDC0FC52FA01885C103DE8C118481F683643CACC3220DAFCE";
const ID: GUID = GUID::from_u128(0xb26187a691654079820890ae9343fe82);

pub async fn netsh(args: &[&str]) -> Result<()> {
    let mut buf = vec![0; 32768];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!(len > 0 && len < buf.len());
    let path = PathBuf::from(OsString::from_wide(&buf[..len])).join("netsh.exe");
    let result = timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(path)
            .creation_flags(0x08000000)
            .kill_on_drop(true)
            .args(args)
            .output(),
    )
    .await??;
    ensure!(result.status.success(), "network configuration failed");
    Ok(())
}

macro_rules! api{
    ($($name:ident:($($arg:ty),*) -> $ret:ty),+ $(,)?)=>{
        #[allow(non_snake_case)]
        struct Driver{$($name:unsafe extern "system" fn($($arg),*)->$ret,)*}
        impl Driver{
            unsafe fn load(handle:HMODULE)->Result<Self>{
                unsafe{
                    Ok(Self{$($name:std::mem::transmute::<unsafe extern "system" fn()->isize,unsafe extern "system" fn($($arg),*)->$ret>(
                        GetProcAddress(handle,concat!(stringify!($name),"\0").as_ptr()).context("incompatible Wintun")?),)*})
                }
            }
        }
    }
}
api! {
    WintunCreateAdapter:(*const u16,*const u16,*const GUID)->HANDLE,
    WintunGetAdapterLUID:(HANDLE,*mut NET_LUID_LH)->(),
    WintunCloseAdapter:(HANDLE)->(),
    WintunStartSession:(HANDLE,u32)->HANDLE,
    WintunEndSession:(HANDLE)->(),
    WintunGetReadWaitEvent:(HANDLE)->HANDLE,
    WintunReceivePacket:(HANDLE,*mut u32)->*mut u8,
    WintunReleaseReceivePacket:(HANDLE,*const u8)->(),
    WintunAllocateSendPacket:(HANDLE,u32)->*mut u8,
    WintunSendPacket:(HANDLE,*const u8)->(),
}
#[derive(Default)]
struct Device {
    lock: HANDLE,
    module: HMODULE,
    api: Option<Driver>,
    adapter: HANDLE,
    session: HANDLE,
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {
            if let Some(api) = &self.api {
                if !self.session.is_null() {
                    (api.WintunEndSession)(self.session);
                }
                if !self.adapter.is_null() {
                    (api.WintunCloseAdapter)(self.adapter);
                }
            }
            if !self.module.is_null() {
                FreeLibrary(self.module);
            }
            if !self.lock.is_null() {
                CloseHandle(self.lock);
            }
        }
    }
}
impl Device {
    fn open() -> Result<(Self, u32)> {
        let path = std::env::current_exe()?.with_file_name("wintun.dll");
        ensure!(
            digest(&fs::read(&path)?) == DRIVER,
            "driver integrity check failed"
        );
        let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut dev = Self::default();
        unsafe {
            dev.lock = CreateMutexW(ptr::null(), 0, w!("Global\\MIXR.Network.Tunnel"));
            ensure!(
                !dev.lock.is_null() && GetLastError() != ERROR_ALREADY_EXISTS,
                "adapter already running"
            );
            dev.module =
                LoadLibraryExW(path.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            ensure!(!dev.module.is_null(), "cannot load Wintun");
            dev.api = Some(Driver::load(dev.module)?);
            let api = dev.api.as_ref().unwrap();
            dev.adapter = (api.WintunCreateAdapter)(w!("MIXR"), w!("MIXR"), &ID);
            ensure!(!dev.adapter.is_null(), "adapter unavailable");
            let mut luid = NET_LUID_LH::default();
            (api.WintunGetAdapterLUID)(dev.adapter, &mut luid);
            let mut index = 0;
            ensure!(
                ConvertInterfaceLuidToIndex(&luid, &mut index) == 0,
                "interface unavailable"
            );
            dev.session = (api.WintunStartSession)(dev.adapter, 4 << 20);
            ensure!(!dev.session.is_null(), "session unavailable");
            Ok((dev, index))
        }
    }
    fn pump(
        self,
        ip: Ipv4Addr,
        stop: Arc<AtomicBool>,
        tx: mpsc::Sender<Vec<u8>>,
        mut rx: mpsc::Receiver<Vec<u8>>,
    ) -> Result<()> {
        let api = self.api.as_ref().unwrap();
        let event = unsafe { (api.WintunGetReadWaitEvent)(self.session) };
        while !stop.load(Ordering::Acquire) {
            for _ in 0..64 {
                let Ok(data) = rx.try_recv() else { break };
                if !allowed(&data, ip, false) || data.len() > 65535 {
                    continue;
                }
                unsafe {
                    let buf = (api.WintunAllocateSendPacket)(self.session, data.len() as u32);
                    if buf.is_null() {
                        if GetLastError() == ERROR_BUFFER_OVERFLOW {
                            continue;
                        }
                        return Err(io::Error::last_os_error().into());
                    }
                    ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len());
                    (api.WintunSendPacket)(self.session, buf);
                }
            }
            unsafe {
                let mut n = 0;
                let buf = (api.WintunReceivePacket)(self.session, &mut n);
                if buf.is_null() {
                    if GetLastError() != ERROR_NO_MORE_ITEMS {
                        return Err(io::Error::last_os_error().into());
                    }
                    if WaitForSingleObject(event, 1) == WAIT_FAILED {
                        bail!("Wintun wait failed")
                    }
                    continue;
                }
                let packet = std::slice::from_raw_parts(buf, n as usize);
                if allowed(packet, ip, true) {
                    let _ = tx.try_send(packet.to_vec());
                }
                (api.WintunReleaseReceivePacket)(self.session, buf);
            }
        }
        Ok(())
    }
}
pub struct Adapter {
    pub outgoing: mpsc::Receiver<Vec<u8>>,
    pub incoming: mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Result<()>>>,
}
impl Drop for Adapter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Adapter {
    pub async fn open(ip: Ipv4Addr) -> Result<Self> {
        let (tx, outgoing) = mpsc::channel(512);
        let (incoming, rx) = mpsc::channel(512);
        let (ready, index) = tokio::sync::oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("mixr-wintun".into())
            .spawn(move || {
                let (device, index) = Device::open()?;
                let _ = ready.send(index);
                device.pump(ip, cancel, tx, rx)
            })?;
        let this = Self {
            outgoing,
            incoming,
            stop,
            worker: Some(worker),
        };
        let idx = index.await?;
        netsh(&[
            "interface",
            "ipv4",
            "set",
            "subinterface",
            &format!("interface={idx}"),
            "mtu=1380",
            "store=active",
        ])
        .await?;
        netsh(&[
            "interface",
            "ipv4",
            "set",
            "address",
            &format!("name={idx}"),
            "source=static",
            &format!("address={ip}"),
            "mask=255.255.255.0",
            "gateway=none",
            "store=active",
        ])
        .await?;
        Ok(this)
    }
}
