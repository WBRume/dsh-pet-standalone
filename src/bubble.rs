//! 桌宠上方的 Tauri 气泡窗口。

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

use crate::dsh::{ApprovalItem, DshAction, QuestionItem};

const NOTICE_WIDTH: u32 = 300;
const NOTICE_HEIGHT: u32 = 132;
const QUESTION_WIDTH: u32 = 388;
const QUESTION_HEIGHT: u32 = 300;

#[derive(Clone, Debug, Serialize)]
pub struct BubblePayload {
    pub pet_id: usize,
    pub event_key: String,
    pub title: String,
    pub body: String,
    pub address: String,
    pub session_id: String,
    pub rpc_id: Option<String>,
    pub questions: Vec<QuestionItem>,
    pub approval: Option<ApprovalItem>,
}

#[derive(Clone, Default)]
pub struct BubbleStore(Arc<Mutex<HashMap<usize, BubblePayload>>>);

impl BubbleStore {
    fn set(&self, payload: BubblePayload) {
        if let Ok(mut values) = self.0.lock() {
            values.insert(payload.pet_id, payload);
        }
    }

    fn get(&self, pet_id: usize) -> Option<BubblePayload> {
        self.0.lock().ok()?.get(&pet_id).cloned()
    }

    fn remove(&self, pet_id: usize) {
        if let Ok(mut values) = self.0.lock() {
            values.remove(&pet_id);
        }
    }

    fn question_pet_ids(&self, session_id: &str, rpc_id: &str) -> Vec<usize> {
        self.0
            .lock()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|(pet_id, payload)| {
                        (payload.session_id == session_id
                            && payload.rpc_id.as_deref() == Some(rpc_id))
                        .then_some(*pet_id)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn approval_pet_ids(&self, session_id: &str, approval_id: &str) -> Vec<usize> {
        self.0
            .lock()
            .map(|values| {
                values
                    .iter()
                    .filter_map(|(pet_id, payload)| {
                        (payload.session_id == session_id
                            && payload
                                .approval
                                .as_ref()
                                .is_some_and(|approval| approval.id == approval_id))
                        .then_some(*pet_id)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[tauri::command]
pub fn get_bubble(pet_id: usize, store: tauri::State<'_, BubbleStore>) -> Option<BubblePayload> {
    store.get(pet_id)
}

#[tauri::command]
pub fn dismiss_bubble(
    pet_id: usize,
    handle: tauri::AppHandle,
    store: tauri::State<'_, BubbleStore>,
) -> Result<(), String> {
    dismiss_pet(&handle, &store, pet_id)
}

fn dismiss_pet(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    pet_id: usize,
) -> Result<(), String> {
    let result = handle
        .get_webview_window(&format!("bubble-{pet_id}"))
        .map(|window| window.hide().map_err(|error| error.to_string()))
        .unwrap_or(Ok(()));
    store.remove(pet_id);
    result
}

/// DSH 在任意客户端完成或取消问题后，关闭所有展示同一请求的桌宠气泡。
pub fn dismiss_question(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    session_id: &str,
    rpc_id: &str,
) -> Result<(), String> {
    let mut first_error = None;
    for pet_id in store.question_pet_ids(session_id, rpc_id) {
        if let Err(error) = dismiss_pet(handle, store, pet_id) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// DSH 在任意客户端完成或撤回审批后，关闭所有展示同一审批的桌宠气泡。
pub fn dismiss_approval(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    session_id: &str,
    approval_id: &str,
) -> Result<(), String> {
    let mut first_error = None;
    for pet_id in store.approval_pet_ids(session_id, approval_id) {
        if let Err(error) = dismiss_pet(handle, store, pet_id) {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

pub fn show(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    pet_id: usize,
    pet_rect: (i32, i32, i32, i32),
    address: &str,
    action: &DshAction,
) -> Result<(), String> {
    let interactive =
        (!action.questions.is_empty() || action.approval.is_some()) && action.rpc_id.is_some();
    let (width, height) = bubble_size(interactive);
    let payload = BubblePayload {
        pet_id,
        event_key: action.event_key.clone(),
        title: action.title.clone(),
        body: action.body.clone(),
        address: address.to_string(),
        session_id: action.session_id.clone(),
        rpc_id: action.rpc_id.clone(),
        questions: action.questions.clone(),
        approval: action.approval.clone(),
    };
    store.set(payload);

    let label = format!("bubble-{pet_id}");
    let window = if let Some(window) = handle.get_webview_window(&label) {
        window
    } else {
        WebviewWindowBuilder::new(
            handle,
            &label,
            WebviewUrl::App(format!("bubble.html?pet={pet_id}").into()),
        )
        .title("dsh-pet")
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .visible(false)
        .inner_size(width as f64, height as f64)
        .build()
        .map_err(|error| error.to_string())?
    };

    window
        .set_size(PhysicalSize::new(width, height))
        .map_err(|error| error.to_string())?;
    let (x, y) = bubble_position(pet_rect, width, height);
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| error.to_string())?;
    window
        .set_ignore_cursor_events(!interactive)
        .map_err(|error| error.to_string())?;
    window.show().map_err(|error| error.to_string())?;
    let _ = window.eval("window.dispatchEvent(new Event('dsh-bubble-refresh'))");
    Ok(())
}

/// 桌宠移动时同步已有气泡的位置；隐藏或已销毁的气泡不处理。
pub fn follow(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    pet_id: usize,
    pet_rect: (i32, i32, i32, i32),
) -> Result<(), String> {
    let Some(payload) = store.get(pet_id) else {
        return Ok(());
    };
    let Some(window) = handle.get_webview_window(&format!("bubble-{pet_id}")) else {
        return Ok(());
    };
    if !window.is_visible().map_err(|error| error.to_string())? {
        return Ok(());
    }
    let interactive =
        (!payload.questions.is_empty() || payload.approval.is_some()) && payload.rpc_id.is_some();
    let (width, height) = bubble_size(interactive);
    let (x, y) = bubble_position(pet_rect, width, height);
    window
        .set_position(PhysicalPosition::new(x, y))
        .map_err(|error| error.to_string())
}

fn bubble_size(interactive: bool) -> (u32, u32) {
    if interactive {
        (QUESTION_WIDTH, QUESTION_HEIGHT)
    } else {
        (NOTICE_WIDTH, NOTICE_HEIGHT)
    }
}

fn bubble_position(pet_rect: (i32, i32, i32, i32), width: u32, height: u32) -> (i32, i32) {
    bubble_position_in_bounds(
        pet_rect,
        width,
        height,
        crate::monitor::work_area_for_rect(pet_rect),
        crate::monitor::virtual_screen_rect(),
    )
}

fn bubble_position_in_bounds(
    pet_rect: (i32, i32, i32, i32),
    width: u32,
    height: u32,
    monitor_work_area: (i32, i32, i32, i32),
    virtual_screen: (i32, i32, i32, i32),
) -> (i32, i32) {
    const MARGIN: i32 = 8;

    let pet_center = (pet_rect.0 + pet_rect.2) / 2;
    let desired_x = pet_center - width as i32 / 2;
    let min_x = virtual_screen.0 + MARGIN;
    let max_x = (virtual_screen.2 - width as i32 - MARGIN).max(min_x);
    let x = desired_x.clamp(min_x, max_x);

    let above = pet_rect.1 - height as i32 + 18;
    let min_y = monitor_work_area.1 + MARGIN;
    let max_y = (monitor_work_area.3 - height as i32 - MARGIN).max(min_y);
    let desired_y = if above < min_y {
        pet_rect.1 + 20
    } else {
        above
    };
    let y = desired_y.clamp(min_y, max_y);
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::bubble_position_in_bounds;

    const PRIMARY_WORK: (i32, i32, i32, i32) = (0, 0, 1920, 1040);
    const PRIMARY_VIRTUAL: (i32, i32, i32, i32) = (0, 0, 1920, 1080);

    #[test]
    fn bubble_position_tracks_pet_center() {
        assert_eq!(
            bubble_position_in_bounds(
                (400, 500, 600, 800),
                300,
                132,
                PRIMARY_WORK,
                PRIMARY_VIRTUAL
            ),
            (350, 386)
        );
        assert_eq!(
            bubble_position_in_bounds(
                (430, 520, 630, 820),
                300,
                132,
                PRIMARY_WORK,
                PRIMARY_VIRTUAL
            ),
            (380, 406)
        );
    }

    #[test]
    fn bubble_position_moves_below_pet_when_top_space_is_insufficient() {
        assert_eq!(
            bubble_position_in_bounds((20, 40, 120, 300), 300, 132, PRIMARY_WORK, PRIMARY_VIRTUAL),
            (8, 60)
        );
    }

    #[test]
    fn bubble_position_follows_pet_onto_negative_coordinate_monitor() {
        let left_monitor = (-1920, 0, 0, 1040);
        let two_monitor_virtual_screen = (-1920, 0, 1920, 1080);
        assert_eq!(
            bubble_position_in_bounds(
                (-1600, 500, -1400, 800),
                300,
                132,
                left_monitor,
                two_monitor_virtual_screen
            ),
            (-1650, 386)
        );
    }

    #[test]
    fn bubble_position_uses_negative_top_monitor_work_area() {
        let top_monitor = (0, -1080, 1920, 0);
        let two_monitor_virtual_screen = (0, -1080, 1920, 1080);
        assert_eq!(
            bubble_position_in_bounds(
                (600, -800, 800, -500),
                300,
                132,
                top_monitor,
                two_monitor_virtual_screen
            ),
            (550, -914)
        );
    }
}
