//! 异步原生弹出菜单。
//!
//! `TrackPopupMenu` 会运行同步模态消息循环；如果在桌宠窗口过程里直接调用，
//! 主线程的帧定时器与事件分发都会被阻塞，菜单打开期间动画随之暂停。
//! 这里只在主线程采集菜单项快照，把 HMENU 的创建/显示/销毁放到独立线程的隐藏
//! 宿主窗口中执行；选中项通过 `WM_MENU_COMMAND` 异步回传给主线程。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

use windows_sys::Win32::{
    Foundation::{HINSTANCE, HWND},
    System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        PostMessageW, RegisterClassExW, TrackPopupMenu, HMENU, MF_CHECKED, MF_POPUP, MF_SEPARATOR,
        MF_STRING, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WNDCLASSEXW, WS_POPUP,
    },
};

/// 菜单命令回传消息（wparam = 选中菜单项 ID）。
pub const WM_MENU_COMMAND: u32 = WM_APP + 102;

const HOST_CLASS: &str = "dsh_pet_menu_host";

/// 菜单项快照（与原生 HMENU 无关，可安全跨线程传递）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuItem {
    Command {
        id: usize,
        label: String,
        checked: bool,
    },
    Separator,
    Submenu {
        label: String,
        items: Vec<MenuItem>,
    },
}

impl MenuItem {
    pub fn command(id: usize, label: impl Into<String>) -> Self {
        MenuItem::Command {
            id,
            label: label.into(),
            checked: false,
        }
    }

    pub fn checked(id: usize, label: impl Into<String>, checked: bool) -> Self {
        MenuItem::Command {
            id,
            label: label.into(),
            checked,
        }
    }

    pub fn separator() -> Self {
        MenuItem::Separator
    }

    pub fn submenu(label: impl Into<String>, items: Vec<MenuItem>) -> Self {
        MenuItem::Submenu {
            label: label.into(),
            items,
        }
    }
}

static MENU_OPEN: AtomicBool = AtomicBool::new(false);
static REGISTER_CLASS: Once = Once::new();

struct MenuOpenGuard;

impl Drop for MenuOpenGuard {
    fn drop(&mut self) {
        MENU_OPEN.store(false, Ordering::Release);
    }
}

/// 在指定屏幕坐标异步弹出菜单。同一时间只保留一个弹出菜单。
pub fn show_async(owner: HWND, x: i32, y: i32, items: Vec<MenuItem>) {
    if owner.is_null() || items.is_empty() {
        return;
    }
    if MENU_OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    let owner_addr = owner as isize;
    let spawned = std::thread::Builder::new()
        .name("dsh-pet-menu".to_string())
        .spawn(move || {
            let _guard = MenuOpenGuard;
            let command = run_menu(x, y, &items);
            if command != 0 {
                unsafe {
                    PostMessageW(owner_addr as HWND, WM_MENU_COMMAND, command, 0);
                }
            }
        });
    if spawned.is_err() {
        MENU_OPEN.store(false, Ordering::Release);
    }
}

/// 在调用线程创建隐藏宿主窗口并显示菜单，返回选中项 ID（0 = 取消）。
fn run_menu(x: i32, y: i32, items: &[MenuItem]) -> usize {
    unsafe {
        ensure_host_class();
        let class = wide(HOST_CLASS);
        let instance = GetModuleHandleW(std::ptr::null()) as HINSTANCE;
        let host = CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        );
        if host.is_null() {
            return 0;
        }
        let menu = build_menu(items);
        let command = if menu.is_null() {
            0
        } else {
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                x,
                y,
                0,
                host,
                std::ptr::null(),
            );
            DestroyMenu(menu);
            cmd as usize
        };
        DestroyWindow(host);
        command
    }
}

fn ensure_host_class() {
    REGISTER_CLASS.call_once(|| unsafe {
        let class = wide(HOST_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: GetModuleHandleW(std::ptr::null()) as HINSTANCE,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };
        RegisterClassExW(&wc);
    });
}

fn build_menu(items: &[MenuItem]) -> HMENU {
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        return menu;
    }
    for item in items {
        match item {
            MenuItem::Separator => unsafe {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            },
            MenuItem::Command { id, label, checked } => {
                let flags = if *checked {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let label = wide(label);
                unsafe {
                    AppendMenuW(menu, flags, *id, label.as_ptr());
                }
            }
            MenuItem::Submenu { label, items } => {
                let sub = build_menu(items);
                if sub.is_null() {
                    continue;
                }
                let label = wide(label);
                unsafe {
                    AppendMenuW(menu, MF_STRING | MF_POPUP, sub as usize, label.as_ptr());
                }
            }
        }
    }
    menu
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuState, GetSubMenu, MF_BYPOSITION,
    };

    #[test]
    fn menu_spec_builds_checked_commands_submenus_and_separators() {
        let items = vec![
            MenuItem::submenu(
                "监听范围",
                vec![
                    MenuItem::checked(1000, "全部会话", true),
                    MenuItem::separator(),
                    MenuItem::command(194, "查找指定会话…"),
                ],
            ),
            MenuItem::separator(),
            MenuItem::command(190, "回到右下角"),
        ];
        let menu = build_menu(&items);
        assert!(!menu.is_null());
        unsafe {
            assert_eq!(GetMenuItemCount(menu), 3);
            assert_eq!(
                GetMenuState(menu, 1, MF_BYPOSITION) & MF_SEPARATOR as u32,
                MF_SEPARATOR as u32
            );
            let sub = GetSubMenu(menu, 0);
            assert!(!sub.is_null());
            assert_eq!(GetMenuItemCount(sub), 3);
            assert_eq!(
                GetMenuState(sub, 0, MF_BYPOSITION) & MF_CHECKED as u32,
                MF_CHECKED as u32
            );
            assert_eq!(
                GetMenuState(sub, 1, MF_BYPOSITION) & MF_SEPARATOR as u32,
                MF_SEPARATOR as u32
            );
            DestroyMenu(menu);
        }
    }
}
