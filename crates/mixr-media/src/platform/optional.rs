//! Optional Windows components. A missing DLL or export must not prevent the
//! desktop from reaching main. Resolve whole API tables on first use only.
use std::{ffi::CStr, sync::LazyLock};
use windows::{
    Win32::{
        Foundation::{FARPROC, FreeLibrary, HANDLE, HMODULE},
        UI::Input::XboxController::{XINPUT_STATE, XINPUT_VIBRATION},
    },
    core::{PCSTR, PCWSTR, w},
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

pub(super) struct XInput {
    pub read: unsafe extern "system" fn(u32, *mut XINPUT_STATE) -> u32,
    pub write: unsafe extern "system" fn(u32, *const XINPUT_VIBRATION) -> u32,
}

// SAFETY: The signatures above match the Win32 ABIs of the named exports.
// No null function pointer can escape the binder.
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

pub(super) fn xinput() -> Option<&'static XInput> {
    #[cfg(test)]
    if MISSING.get() {
        return None;
    }
    PAD.as_ref()
}

#[cfg(test)]
mod tests {
    use super::super::Controller;
    use super::*;
    #[test]
    fn optional_binding_rejects_incomplete_modules() {
        assert!(load(w!("kernel32.dll"), |find| find(c"MIXR_Missing_Export")).is_none());
        assert!(load(w!("MIXR_Nonexistent_Test_Library.dll"), |_| Some(())).is_none());
    }
    #[test]
    fn missing_xinput_disables_gamepad() {
        MISSING.set(true);
        let mut pad = Controller::new();
        assert!(pad.poll(true).is_none());
        MISSING.set(false);
    }
}
