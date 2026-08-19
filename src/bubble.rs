//! 桌宠上方的 Tauri 气泡窗口。

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

use crate::dsh::{DshAction, QuestionItem};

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
}

#[tauri::command]
pub fn get_bubble(pet_id: usize, store: tauri::State<'_, BubbleStore>) -> Option<BubblePayload> {
    store.get(pet_id)
}

#[tauri::command]
pub fn dismiss_bubble(pet_id: usize, handle: tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = handle.get_webview_window(&format!("bubble-{pet_id}")) {
        window.hide().map_err(|error| error.to_string())?;
    }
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
    let width = if interactive { 420 } else { 316 };
    let height = if interactive { 340 } else { 142 };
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
    let pet_center = (pet_rect.0 + pet_rect.2) / 2;
    let mut x = pet_center - width as i32 / 2;
    let mut y = pet_rect.1 - height as i32 + 38;
    if x < 8 {
        x = 8;
    }
    if y < 8 {
        y = pet_rect.1 + 24;
    }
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
