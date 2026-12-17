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
    pub serial: u64,
    pub context: String,
    pub pet_id: usize,
    pub event_key: String,
    pub title: String,
    pub body: String,
    pub address: String,
    pub session_id: String,
    /// 瀑布请求的 eventId：答复与撤回的唯一关联 id。
    pub event_id: Option<String>,
    /// 下发该请求的 $events 客户端 id。
    pub client_id: Option<String>,
    pub questions: Vec<QuestionItem>,
    pub approval: Option<ApprovalItem>,
}

#[derive(Default)]
struct Inbox {
    entries: std::collections::VecDeque<BubblePayload>,
    pet_rect: (i32, i32, i32, i32),
}

impl Inbox {
    // Keep unanswered requests ahead of notices, in order of arrival.
    fn enqueue(&mut self, item: BubblePayload) -> bool {
        let q = &mut self.entries;
        if item.event_id.is_some() {
            if q.iter().any(|p| p.event_id == item.event_id) {
                return false;
            }
            let i = q
                .iter()
                .position(|p| p.event_id.is_none())
                .unwrap_or(q.len());
            q.insert(i, item);
        } else {
            // A finished turn supersedes its own start, never another session's notice.
            if matches!(
                item.event_key.as_str(),
                "task_started" | "task_completed" | "agent_error"
            ) {
                q.retain(|p| !(p.event_key == "task_started" && p.session_id == item.session_id));
            }
            let notices = q.iter().filter(|p| p.event_id.is_none()).count();
            if notices >= 12 {
                if let Some(i) = q.iter().position(|p| p.event_id.is_none()) {
                    q.remove(i);
                }
            }
            q.push_back(item);
        }
        true
    }

    fn advance(&mut self, serial: u64, rotate: bool) -> bool {
        if self.entries.front().map(|p| p.serial) != Some(serial) {
            return false;
        }
        if rotate {
            let n = self
                .entries
                .iter()
                .take_while(|p| p.event_id.is_some())
                .count();
            if n < 2 {
                return false;
            }
            self.entries.make_contiguous()[..n].rotate_left(1);
        } else {
            self.entries.pop_front();
        }
        true
    }
}

#[derive(Clone, Default)]
pub struct BubbleStore(Arc<Mutex<HashMap<usize, Inbox>>>);

#[derive(Serialize)]
pub struct BubbleView {
    #[serde(flatten)]
    payload: BubblePayload,
    pending: Vec<u64>,
    notices: usize,
}

#[tauri::command]
pub fn get_bubble(pet_id: usize, store: tauri::State<'_, BubbleStore>) -> Option<BubbleView> {
    let map = store.0.lock().ok()?;
    let q = &map.get(&pet_id)?.entries;
    let pending: Vec<_> = q
        .iter()
        .take_while(|p| p.event_id.is_some())
        .map(|p| p.serial)
        .collect();
    Some(BubbleView {
        payload: q.front()?.clone(),
        notices: q.len() - pending.len(),
        pending,
    })
}

#[tauri::command]
pub fn dismiss_bubble(
    pet_id: usize,
    serial: u64,
    rotate: bool,
    handle: tauri::AppHandle,
    store: tauri::State<'_, BubbleStore>,
) -> Result<(), String> {
    let changed = store
        .0
        .lock()
        .unwrap()
        .get_mut(&pet_id)
        .is_some_and(|q| q.advance(serial, rotate));
    if changed {
        refresh(&handle, &store, pet_id)?;
    }
    Ok(())
}

fn remove_matching(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    matches: impl Fn(&BubblePayload) -> bool,
) {
    let mut changed = vec![];
    {
        let mut map = store.0.lock().unwrap();
        for (pet, inbox) in map.iter_mut() {
            let n = inbox.entries.len();
            inbox.entries.retain(|p| !matches(p));
            if inbox.entries.len() != n {
                changed.push(*pet);
            }
        }
    }
    for pet in changed {
        let _ = refresh(handle, store, pet);
    }
}

pub fn clear_source(handle: &tauri::AppHandle, store: &BubbleStore, oc: bool) {
    remove_matching(handle, store, |p| {
        p.session_id.starts_with(crate::opencode::PREFIX) == oc
    });
}
pub fn dismiss_request(handle: &tauri::AppHandle, store: &BubbleStore, event_id: &str) {
    remove_matching(handle, store, |p| p.event_id.as_deref() == Some(event_id));
}

pub fn show(
    handle: &tauri::AppHandle,
    store: &BubbleStore,
    pet_id: usize,
    pet_rect: (i32, i32, i32, i32),
    address: &str,
    action: &DshAction,
    context: &str,
) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let payload = BubblePayload {
        serial: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        context: context.to_owned(),
        pet_id,
        event_key: action.event_key.clone(),
        title: action.title.clone(),
        body: action.body.clone(),
        address: address.to_owned(),
        session_id: action.session_id.clone(),
        event_id: if action.questions.is_empty() && action.approval.is_none() {
            None
        } else {
            action.rpc_id.clone()
        },
        client_id: action.client_id.clone(),
        questions: action.questions.clone(),
        approval: action.approval.clone(),
    };
    {
        let mut map = store.0.lock().unwrap();
        let inbox = map.entry(pet_id).or_default();
        inbox.pet_rect = pet_rect;
        if !inbox.enqueue(payload) {
            return Ok(());
        }
    }
    refresh(handle, store, pet_id)
}

fn refresh(handle: &tauri::AppHandle, store: &BubbleStore, pet_id: usize) -> Result<(), String> {
    let state = store.0.lock().unwrap().get(&pet_id).and_then(|q| {
        q.entries
            .front()
            .map(|p| (p.event_id.is_some(), q.pet_rect))
    });
    let Some((interactive, pet_rect)) = state else {
        if let Some(window) = handle.get_webview_window(&format!("bubble-{pet_id}")) {
            let _ = window.eval("window.dispatchEvent(new Event('dsh-bubble-refresh'))");
            window.hide().map_err(|e| e.to_string())?;
        }
        return Ok(());
    };
    let (width, height) = bubble_size(interactive);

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
    if !window.is_visible().unwrap_or(false) {
        window.show().map_err(|error| error.to_string())?;
    }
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
    let interactive = {
        let mut map = store.0.lock().unwrap();
        let Some(inbox) = map.get_mut(&pet_id) else {
            return Ok(());
        };
        inbox.pet_rect = pet_rect;
        let Some(p) = inbox.entries.front() else {
            return Ok(());
        };
        p.event_id.is_some()
    };
    let Some(window) = handle.get_webview_window(&format!("bubble-{pet_id}")) else {
        return Ok(());
    };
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
    use super::{bubble_position_in_bounds, BubblePayload, Inbox};

    fn message(serial: u64, sid: &str, key: &str, req: Option<&str>) -> BubblePayload {
        BubblePayload {
            serial,
            pet_id: 1,
            session_id: sid.into(),
            context: String::new(),
            event_key: key.into(),
            title: String::new(),
            body: String::new(),
            address: String::new(),
            event_id: req.map(str::to_owned),
            client_id: None,
            questions: vec![],
            approval: None,
        }
    }

    #[test]
    fn both_sources_preserve_requests_and_ignore_stale_dismissals() {
        let mut q = Inbox::default();
        q.enqueue(message(1, "d1", "task_started", None));
        q.enqueue(message(2, "oc:s1", "task_started", None));
        q.enqueue(message(
            3,
            "oc:s2",
            "question_pending",
            Some("oc:s2:form:f"),
        ));
        q.enqueue(message(4, "d1", "approval_pending", Some("event-1")));
        assert!(!q.enqueue(message(5, "d1", "approval_pending", Some("event-1"))));
        q.enqueue(message(6, "d1", "task_completed", None));
        assert!(!q.advance(1, false));
        assert!(q.advance(3, true));
        assert!(!q.advance(3, false));
        assert_eq!(
            q.entries.iter().map(|p| p.serial).collect::<Vec<_>>(),
            vec![4, 3, 2, 6]
        );
        for i in 7..44 {
            q.enqueue(message(i, "d3", "background_job_completed", None));
        }
        assert_eq!(q.entries.len(), 14);
        assert!(q.advance(4, false));
        assert_eq!(q.entries.front().unwrap().serial, 3);
    }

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
