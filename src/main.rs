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
mod menu;
mod monitor;
mod opencode;
mod pet;
mod role;
mod runtime;
mod settings;
mod state;
mod tray;
mod vpx;
mod webm;
mod win32;

use windows_sys::Win32::{
    Foundation::HINSTANCE,
    System::LibraryLoader::GetModuleHandleW,
    UI::HiDpi::SetProcessDpiAwarenessContext,
    UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, IDI_APPLICATION, IMAGE_ICON, LR_SHARED, SM_CXSMICON,
        SM_CYSMICON,
    },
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
            opencode::pair_opencode,
            opencode::disconnect_opencode,
            opencode::opencode_status,
            opencode::opencode_sessions,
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

            // Tauri 的 Windows 应用图标资源编号为 32512（IDI_APPLICATION）。
            // 让系统按托盘大小选择同一个 ICO 中的对应分辨率。
            let icon = unsafe {
                LoadImageW(
                    instance,
                    IDI_APPLICATION,
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_SHARED,
                )
            } as isize;
            let primary = native_app.primary_hwnd();
            let _ = native_app
                .tray
                .add(primary, icon, "dsh-pet · DSH Web / OpenCode");
            native_app.start_dsh_listener();
            opencode::start(&setup_bridge);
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
    if matches!(
        args.get(1).map(String::as_str),
        Some("--opencode-pair" | "--opencode-probe")
    ) {
        match opencode::probe(args[1] == "--opencode-pair") {
            Ok(count) => println!("OpenCode API 就绪，已验证 SSE，读取 {count} 个会话"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return true;
    }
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
