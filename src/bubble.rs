//! 桌宠上方的 Tauri 气泡窗口。

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

use crate::dsh::{DshAction, QuestionItem};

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
    if let Some(window) = handle.get_webview_window(&format!("bubble-{pet_id}")) {
        window.hide().map_err(|error| error.to_string())?;
    }
    store.remove(pet_id);
    Ok(())
}

pub fn show(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    pet_id: usize,
    pet_rect: (i32, i32, i32, i32),
    address: &str,
    action: &DshAction,
) -> Result<(), String> {
    let interactive = !action.questions.is_empty() && action.rpc_id.is_some();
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
    let interactive = !payload.questions.is_empty() && payload.rpc_id.is_some();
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
    let pet_center = (pet_rect.0 + pet_rect.2) / 2;
    let x = (pet_center - width as i32 / 2).max(8);
    let above = pet_rect.1 - height as i32 + 18;
    let y = if above < 8 { pet_rect.1 + 20 } else { above };
    (x, y)
}

#[cfg(test)]
mod tests {
    use super::bubble_position;

    #[test]
    fn bubble_position_tracks_pet_center() {
        assert_eq!(bubble_position((400, 500, 600, 800), 300, 132), (350, 386));
        assert_eq!(bubble_position((430, 520, 630, 820), 300, 132), (380, 406));
    }

    #[test]
    fn bubble_position_moves_below_pet_when_top_space_is_insufficient() {
        assert_eq!(bubble_position((20, 40, 120, 300), 300, 132), (8, 60));
    }
}
