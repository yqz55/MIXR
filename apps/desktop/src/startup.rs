//! A VM console may expose only Microsoft's OpenGL 1.1 driver. Keep the same
//! egui application and native child windows with a Direct3D software fallback.
use anyhow::Result;
use eframe::{NativeOptions, Renderer, egui::ViewportBuilder, egui_wgpu::WgpuSetupCreateNew};
use std::{panic::AssertUnwindSafe, sync::Arc};
use windows_sys::{
    Win32::{
        System::{
            SystemInformation::{
                OSVERSIONINFOEXW, VER_PRODUCT_TYPE, VerSetConditionMask, VerifyVersionInfoW,
            },
            SystemServices::{VER_EQUAL, VER_NT_WORKSTATION},
        },
        UI::WindowsAndMessaging::{
            GetSystemMetrics, MB_ICONERROR, MB_TASKMODAL, MessageBoxW, SM_REMOTESESSION,
        },
    },
    core::w,
};

pub(crate) fn window_corners(hwnd: windows_sys::Win32::Foundation::HWND, fullscreen: bool) -> i32 {
    use windows_sys::Win32::Graphics::Dwm::*;
    let preference = if fullscreen {
        DWMWCP_DONOTROUND
    } else {
        DWMWCP_ROUND
    };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            std::ptr::from_ref(&preference).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    }
}

// Keep MIXR's custom caption but let DWM draw the native border, corners
// and drop shadow. Immediate child viewports don't expose their own HWND.
fn native_frames(cc: &eframe::CreationContext<'_>) {
    use wgpu::rwh::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        Graphics::Dwm::*,
        System::Threading::GetCurrentThreadId,
        UI::{
            Controls::MARGINS,
            WindowsAndMessaging::{EnumThreadWindows, GCW_ATOM, GetClassLongW},
        },
    };

    unsafe extern "system" fn apply(hwnd: HWND, class: LPARAM) -> i32 {
        unsafe {
            if GetClassLongW(hwnd, GCW_ATOM) != class as u32 {
                return 1;
            }
            // Opening another child must not round an existing fullscreen session.
            let mut preference = DWMWCP_DEFAULT;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                std::ptr::from_mut(&mut preference).cast(),
                size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
            );
            if preference == DWMWCP_DEFAULT && window_corners(hwnd, false) < 0 {
                // Before Windows 11 a one-pixel frame enables the system shadow.
                let margins = MARGINS {
                    cyBottomHeight: 1,
                    ..Default::default()
                };
                DwmExtendFrameIntoClientArea(hwnd, &margins);
            }
        }
        1
    }

    let Ok(RawWindowHandle::Win32(root)) = cc.window_handle().map(|h| h.as_raw()) else {
        return;
    };
    let class = unsafe { GetClassLongW(root.hwnd.get() as HWND, GCW_ATOM) };
    cc.egui_ctx.on_begin_pass(
        "MIXR native frame",
        Arc::new(move |ctx| {
            // Only on creation, limited to winit windows on this UI thread.
            if class != 0 && ctx.cumulative_pass_nr() == 0 {
                unsafe { EnumThreadWindows(GetCurrentThreadId(), Some(apply), class as LPARAM) };
            }
        }),
    );
}

fn server_or_remote() -> bool {
    // Same product-type test as Windows' IsWindowsServer version helper.
    let mut os = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOEXW>() as u32,
        wProductType: VER_NT_WORKSTATION as u8,
        ..Default::default()
    };
    unsafe {
        let mask = VerSetConditionMask(0, VER_PRODUCT_TYPE, VER_EQUAL as u8);
        GetSystemMetrics(SM_REMOTESESSION) != 0
            || VerifyVersionInfoW(&mut os, VER_PRODUCT_TYPE, mask) == 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Backend {
    OpenGL,
    Dx12,
    Warp,
}

fn order(server: bool, software: bool) -> &'static [Backend] {
    use Backend::*;
    match (server, software) {
        (_, true) => &[Warp],
        (true, _) => &[Dx12, Warp, OpenGL],
        (false, _) => &[OpenGL, Dx12, Warp],
    }
}

fn options(viewport: ViewportBuilder, backend: Backend) -> NativeOptions {
    let mut result = NativeOptions {
        viewport,
        centered: true,
        renderer: Renderer::Glow,
        run_and_return: true,
        ..Default::default()
    };
    if backend != Backend::OpenGL {
        let mut setup = WgpuSetupCreateNew::default();
        setup.instance_descriptor.backends = wgpu::Backends::DX12;
        setup
            .instance_descriptor
            .backend_options
            .dx12
            .shader_compiler = wgpu::Dx12Compiler::Fxc;
        if backend == Backend::Warp {
            // wgpu maps DXGI_ADAPTER_FLAG_SOFTWARE to DeviceType::Cpu.
            setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
                adapters
                    .iter()
                    .find(|a| {
                        a.get_info().device_type == wgpu::DeviceType::Cpu
                            && surface.is_none_or(|s| a.is_surface_supported(s))
                    })
                    .cloned()
                    .ok_or_else(|| "找不到支持当前窗口的 Direct3D 12 软件适配器。".into())
            }));
        }
        result.renderer = Renderer::Wgpu;
        result.wgpu_options.wgpu_setup = setup.into();
    }
    result
}

pub fn run(
    viewport: ViewportBuilder,
    software: bool,
    create: eframe::AppCreator<'static>,
) -> Result<()> {
    // eframe reuses its thread-local event loop. Only retry before the factory
    // takes ownership of the runtime, tray and sessions.
    let mut create = Some(create);
    let mut errors = Vec::new();
    for &backend in order(server_or_remote(), software) {
        let attempt = std::panic::catch_unwind(AssertUnwindSafe(|| {
            eframe::run_native(
                "MIXR",
                options(viewport.clone(), backend),
                Box::new(|cc| {
                    native_frames(cc);
                    if let Some(state) = &cc.wgpu_render_state {
                        let info = state.adapter.get_info();
                        eprintln!("MIXR {backend:?} {:?} {}", info.device_type, info.name);
                    }
                    create.take().expect("single MIXR instance")(cc)
                }),
            )
        }));
        let message = match attempt {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(err)) => err.to_string(),
            Err(reason) => reason
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| reason.downcast_ref::<&str>().copied())
                .unwrap_or("窗口运行异常")
                .to_owned(),
        };
        errors.push(format!("{backend:?}  {message}"));
        if create.is_none() {
            break;
        }
    }
    anyhow::bail!("{}", errors.join("\n"))
}

pub fn report(reason: &str) {
    eprintln!("MIXR: {reason}");
    if std::env::args().any(|a| a == "--preview") && std::env::args().any(|a| a == "--screenshot") {
        return;
    }
    let text: Vec<u16> = reason
        .chars()
        .take(1600)
        .collect::<String>()
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            w!("MIXR 窗口启动或运行失败"),
            MB_ICONERROR | MB_TASKMODAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_preserves_gl_and_server_prefers_direct3d() {
        use Backend::*;
        assert_eq!(order(false, false), &[OpenGL, Dx12, Warp]);
        assert_eq!(order(true, false), &[Dx12, Warp, OpenGL]);
        for server in [true, false] {
            assert_eq!(order(server, true), &[Warp]);
        }
        let opts = options(ViewportBuilder::default(), Warp);
        assert_eq!(opts.renderer, Renderer::Wgpu);
        let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = opts.wgpu_options.wgpu_setup else {
            panic!()
        };
        assert_eq!(setup.instance_descriptor.backends, wgpu::Backends::DX12);
        assert!(matches!(
            setup
                .instance_descriptor
                .backend_options
                .dx12
                .shader_compiler,
            wgpu::Dx12Compiler::Fxc
        ));
        assert!(setup.native_adapter_selector.unwrap()(&[], None).is_err());
    }
}
