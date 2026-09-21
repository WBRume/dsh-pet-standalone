//! dsh-pet —— Tauri 应用外壳 + Win32 原生透明桌宠窗口 + libvpx。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod assets;
mod autostart;
mod bubble;
mod clip;
mod config;
mod dsh;
mod dshauth;
mod monitor;
mod pet;
mod role;
mod runtime;
mod settings;
mod state;
mod tray;
mod vpx;
mod webm;
mod win32;

use std::ffi::c_void;

use windows_sys::Win32::{
    Foundation::HINSTANCE,
    Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::HiDpi::SetProcessDpiAwarenessContext,
    UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO},
};

fn main() {
    if run_probe_if_requested() {
        return;
    }
    // 感知 DPI（物理像素坐标，避免缩放失真）
    unsafe {
        SetProcessDpiAwarenessContext(-4isize as _); // PER_MONITOR_AWARE_V2
    }
    state::init_random();

    let (command_tx, command_rx) = std::sync::mpsc::channel();
    let bridge = runtime::SharedBridge::new(command_tx);
    let bubble_store = bubble::BubbleStore::default();
    let setup_bridge = bridge.clone();
    let setup_bubbles = bubble_store.clone();
    let open_settings_on_start = std::env::args().any(|arg| arg == "--settings");

    let tauri_app = tauri::Builder::default()
        .manage(bridge)
        .manage(bubble_store)
        .invoke_handler(tauri::generate_handler![
            settings::get_settings,
            settings::list_sessions,
            settings::get_dsh_status,
            settings::save_settings,
            settings::answer_question,
            settings::answer_approval,
            bubble::get_bubble,
            bubble::dismiss_bubble,
        ])
        .setup(move |tauri_app| {
            let instance: HINSTANCE = unsafe { GetModuleHandleW(std::ptr::null()) } as HINSTANCE;
            let native_app = app::App::new(
                instance,
                Some(tauri_app.handle().clone()),
                setup_bridge.clone(),
                command_rx,
                setup_bubbles.clone(),
            );
            if native_app.pets.is_empty() {
                return Err("无法创建桌宠窗口".into());
            }
            let native_app: &'static mut app::App = Box::leak(Box::new(native_app));
            setup_bridge.set_wake_hwnd(native_app.primary_hwnd());
            win32::set_global_callback(native_app);

            let icon = generate_icon(native_app);
            let primary = native_app.primary_hwnd();
            let _ = native_app.tray.add(primary, icon, "dsh-pet · DSH 已接入");
            native_app.start_dsh_listener();
            if open_settings_on_start {
                let _ = settings::show(
                    &native_app
                        .app_handle
                        .clone()
                        .expect("Tauri handle is available"),
                );
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("构建 Tauri 应用失败");

    tauri_app.run(|_handle, event| {
        if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
            // 关闭设置窗口不退出常驻桌宠；托盘/右键“退出”使用程序化退出码。
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}

fn run_probe_if_requested() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--dsh-probe") {
        return false;
    }
    let address = args.get(2).map(String::as_str).unwrap_or("127.0.0.1:3080");
    let Some(session_id) = args.get(3) else {
        eprintln!("用法: dsh-pet --dsh-probe host:port session-id");
        std::process::exit(2);
    };
    // 认证令牌来自配置（设置页保存的 web_token）。
    let token = config::Config::load().dsh.web_token;
    match dsh::probe_session(
        address,
        token.as_deref(),
        session_id,
        std::time::Duration::from_secs(8),
    ) {
        Ok(envelope) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&envelope).unwrap_or_default()
            );
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

/// 从当前渲染帧生成 32×32 托盘图标（CreateIconIndirect）。
fn generate_icon(app: &mut app::App) -> isize {
    let size = 32i32;
    let (dw, dh) = (size as usize, size as usize);

    let pet = match app.pets.first() {
        Some(p) => p,
        None => return 0,
    };
    // 取当前帧 BGRA 缩略（从 render_buf）
    let (sw, sh) = (pet.render_buf.len() / ((clip::H + 30) * 4), clip::H + 30);
    let thumb = make_thumb(&pet.render_buf, sw, sh, dw, dh);

    let hdc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    if hdc.is_null() {
        return 0;
    }

    // 彩色 32bpp 位图
    let mut cbmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    cbmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    cbmi.bmiHeader.biWidth = size;
    cbmi.bmiHeader.biHeight = -size;
    cbmi.bmiHeader.biPlanes = 1;
    cbmi.bmiHeader.biBitCount = 32;
    cbmi.bmiHeader.biCompression = BI_RGB;
    let mut color_bits: *mut c_void = std::ptr::null_mut();
    let color_bmp = unsafe {
        CreateDIBSection(
            hdc,
            &cbmi,
            DIB_RGB_COLORS,
            &mut color_bits,
            std::ptr::null_mut(),
            0,
        )
    };

    // 1bpp mask 位图
    let mut mbmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    mbmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    mbmi.bmiHeader.biWidth = size;
    mbmi.bmiHeader.biHeight = -size;
    mbmi.bmiHeader.biPlanes = 1;
    mbmi.bmiHeader.biBitCount = 1;
    let mut mask_bits: *mut c_void = std::ptr::null_mut();
    let mask_bmp = unsafe {
        CreateDIBSection(
            hdc,
            &mbmi,
            DIB_RGB_COLORS,
            &mut mask_bits,
            std::ptr::null_mut(),
            0,
        )
    };

    if color_bmp.is_null() || mask_bmp.is_null() {
        if !color_bmp.is_null() {
            unsafe { DeleteObject(color_bmp) };
        }
        if !mask_bmp.is_null() {
            unsafe { DeleteObject(mask_bmp) };
        }
        unsafe { DeleteDC(hdc) };
        return 0;
    }

    // 填充彩色位图（BGRA premultiplied）
    unsafe {
        let cb = std::slice::from_raw_parts_mut(color_bits as *mut u8, dw * dh * 4);
        for (i, px) in thumb.iter().enumerate() {
            cb[i] = *px;
        }
        // 填充 mask：alpha>0 → 位 0（不透明）
        let stride = ((size + 31) / 32 * 4) as usize;
        let mb = std::slice::from_raw_parts_mut(mask_bits as *mut u8, stride * dh);
        for y in 0..dh {
            for x in 0..dw {
                let a = thumb[(y * dw + x) * 4 + 3];
                if a >= 128 {
                    let byte = y * stride + x / 8;
                    mb[byte] |= 0x80 >> (x % 8);
                }
            }
        }
    }

    let info = ICONINFO {
        fIcon: 1,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };
    let icon = unsafe { CreateIconIndirect(&info) };

    unsafe {
        DeleteObject(color_bmp);
        DeleteObject(mask_bmp);
        DeleteDC(hdc);
    }
    icon as isize
}

/// 双线性近似缩略图（BGRA）。
fn make_thumb(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let sy = (y as u64 * sh as u64 / dh as u64) as usize;
        for x in 0..dw {
            let sx = (x as u64 * sw as u64 / dw as u64) as usize;
            let s = sy * sw * 4 + sx * 4;
            let d = y * dw * 4 + x * 4;
            out[d] = src[s];
            out[d + 1] = src[s + 1];
            out[d + 2] = src[s + 2];
            out[d + 3] = src[s + 3];
        }
    }
    out
}
