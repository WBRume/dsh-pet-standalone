//! 屏幕与多显示器工作区查询。
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SystemParametersInfoW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub const SPI_GETWORKAREA: u32 = 0x0030;

/// 主屏工作区 (left, top, right, bottom)。
pub fn primary_work_area() -> (i32, i32, i32, i32) {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut r as *mut _ as *mut _, 0);
    }
    (r.left, r.top, r.right, r.bottom)
}

/// 与给定矩形相交面积最大（无相交时距离最近）的显示器工作区。
pub fn work_area_for_rect(rect: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let source = RECT {
        left: rect.0,
        top: rect.1,
        right: rect.2,
        bottom: rect.3,
    };
    let monitor = unsafe { MonitorFromRect(&source, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return primary_work_area();
    }
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return primary_work_area();
    }
    (
        info.rcWork.left,
        info.rcWork.top,
        info.rcWork.right,
        info.rcWork.bottom,
    )
}

/// 整个虚拟桌面的物理像素边界，允许左侧/上方显示器使用负坐标。
pub fn virtual_screen_rect() -> (i32, i32, i32, i32) {
    let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let top = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let width = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let height = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    if width <= 0 || height <= 0 {
        return primary_work_area();
    }
    (left, top, left + width, top + height)
}
