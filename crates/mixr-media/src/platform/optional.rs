//! Optional Windows components. A missing DLL or export must not prevent the
//! desktop from reaching main. Resolve whole API tables on first use only.
use std::{
    ffi::{CStr, c_void},
    sync::LazyLock,
};
use windows::{
    Win32::{
        Foundation::{FARPROC, FreeLibrary, HANDLE, HMODULE},
        UI::Input::XboxController::{XINPUT_STATE, XINPUT_VIBRATION},
    },
    core::{HRESULT, PCSTR, PCWSTR, w},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: PCWSTR, file: HANDLE, flags: u32) -> HMODULE;
    fn GetProcAddress(module: HMODULE, name: PCSTR) -> FARPROC;
}

fn load<T>(name: PCWSTR, bind: impl FnOnce(&dyn Fn(&CStr) -> FARPROC) -> Option<T>) -> Option<T> {
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    // Only fixed DLL names supplied below. Never search the working directory.
    let module = unsafe { LoadLibraryExW(name, HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_invalid() {
        return None;
    }
    let api = bind(&|name| unsafe { GetProcAddress(module, PCSTR(name.as_ptr().cast())) });
    // The process-wide LazyLock retains the corresponding library reference
    // until exit. A partial table has no callers and can be unloaded now.
    if api.is_none() {
        unsafe {
            let _ = FreeLibrary(module);
        }
    }
    api
}

type CreateObject = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
pub(super) struct MediaFoundation {
    pub startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    pub shutdown: unsafe extern "system" fn() -> HRESULT,
    pub create_type: CreateObject,
    pub create_sample: CreateObject,
    pub create_buffer: unsafe extern "system" fn(u32, u32, *mut *mut c_void) -> HRESULT,
}

pub(super) struct XInput {
    pub read: unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32,
    pub write: unsafe extern "system" fn(u32, *const XINPUT_VIBRATION) -> u32,
}

// SAFETY: The signatures above match the Win32 ABIs of the named exports.
// No null function pointer can escape the binder.
static MEDIA: LazyLock<Option<MediaFoundation>> = LazyLock::new(|| {
    load(w!("mfplat.dll"), |symbol| unsafe {
        Some(MediaFoundation {
            startup: std::mem::transmute(symbol(c"MFStartup")?),
            shutdown: std::mem::transmute(symbol(c"MFShutdown")?),
            create_type: std::mem::transmute(symbol(c"MFCreateMediaType")?),
            create_sample: std::mem::transmute(symbol(c"MFCreateSample")?),
            create_buffer: std::mem::transmute(symbol(c"MFCreateAlignedMemoryBuffer")?),
        })
    })
});
static PAD: LazyLock<Option<XInput>> = LazyLock::new(|| {
    load(w!("xinput1_4.dll"), |symbol| unsafe {
        Some(XInput {
            read: std::mem::transmute(symbol(c"XInputGetState")?),
            write: std::mem::transmute(symbol(c"XInputSetState")?),
        })
    })
});

#[cfg(test)]
thread_local! { static MISSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

pub(super) fn media() -> Option<&'static MediaFoundation> {
    #[cfg(test)]
    if MISSING.get() {
        return None;
    }
    MEDIA.as_ref()
}
pub(super) fn xinput() -> Option<&'static XInput> {
    #[cfg(test)]
    if MISSING.get() {
        return None;
    }
    PAD.as_ref()
}

#[cfg(test)]
mod tests {
    use super::super::{Controller, Decoder, codec::VideoEncoder};
    use super::*;
    use crate::{Frame, Op};
    #[test]
    fn optional_binding_rejects_incomplete_modules() {
        assert!(load(w!("kernel32.dll"), |find| find(c"MIXR_Missing_Export")).is_none());
        assert!(load(w!("MIXR_Nonexistent_Test_Library.dll"), |_| Some(())).is_none());
    }
    #[test]
    fn missing_server_components_preserve_basic_video_and_disable_gamepad() {
        // Thread-local so the real system codec tests can run in parallel.
        MISSING.set(true);
        let mut pad = Controller::new();
        assert!(pad.poll(true).is_none());
        let mut tx = VideoEncoder::new(160, 120, 60, 4096, false, false).unwrap();
        assert!(matches!(tx, VideoEncoder::Software(_)));
        let mut rx = Decoder::new();
        let frame = tx.encode(&vec![128; 160 * 120 * 3 / 2]).unwrap().unwrap();
        let picture = rx.decode(&frame).unwrap().unwrap();
        assert_eq!((picture.width, picture.height), (160, 120));
        let hevc = Frame::new(Op::Video, 0x0202_0000, 0, vec![0]);
        assert_eq!(
            rx.decode(&hevc).unwrap_err().kind(),
            std::io::ErrorKind::Unsupported
        );
        MISSING.set(false);
    }
}
