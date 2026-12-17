//! Tauri 设置窗口与 IPC 命令。

use serde::Serialize;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

use crate::config::{Config, EventMappings, RandomActionConfig};
use crate::dsh::{self, ApprovalAnswerRequest, QuestionAnswerRequest, SessionSummary};
use crate::dshauth;
use crate::runtime::{AppCommand, DshStatus, PetSessionBinding, SettingsUpdate, SharedBridge};

#[derive(Serialize)]
pub struct PetSettingsView {
    pub pet_id: usize,
    pub session_id: Option<String>,
}

#[derive(Serialize)]
pub struct SettingsPayload {
    pub dsh_enabled: bool,
    pub address: String,
    pub web_token: Option<String>,
    pub pets: Vec<PetSettingsView>,
    pub event_mappings: EventMappings,
    pub random_actions: RandomActionConfig,
    pub animations: Vec<String>,
}

#[tauri::command]
pub fn get_settings() -> SettingsPayload {
    let cfg = Config::load();
    let animations = animations_for_character(&cfg.character);
    SettingsPayload {
        dsh_enabled: cfg.dsh.enabled,
        address: cfg.dsh.address,
        web_token: cfg.dsh.web_token,
        pets: cfg
            .pets
            .iter()
            .enumerate()
            .map(|(index, pet)| PetSettingsView {
                pet_id: index + 1,
                session_id: pet.session_id.clone(),
            })
            .collect(),
        event_mappings: cfg.event_mappings,
        random_actions: cfg.random_actions,
        animations,
    }
}

#[tauri::command]
pub async fn list_sessions(
    address: String,
    web_token: Option<String>,
) -> Result<Vec<SessionSummary>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let token = web_token.as_deref().and_then(dshauth::extract_token);
        dsh::fetch_sessions_with_token(&address, token.as_deref())
    })
    .await
    .map_err(|error| format!("会话刷新线程失败：{error}"))?
}

#[tauri::command]
pub fn get_dsh_status(bridge: tauri::State<'_, SharedBridge>) -> DshStatus {
    bridge.status()
}

#[tauri::command]
pub fn save_settings(
    update: SettingsUpdate,
    bridge: tauri::State<'_, SharedBridge>,
) -> Result<(), String> {
    let address = if update.dsh_enabled {
        dsh::validate_address(&update.address)?
    } else {
        update.address.clone()
    };
    if update.random_actions.min_seconds < 5
        || update.random_actions.max_seconds > 86_400
        || update.random_actions.max_seconds < update.random_actions.min_seconds
    {
        return Err("随机动作时间需满足 5 秒 ≤ 最短时间 ≤ 最长时间 ≤ 86400 秒".to_string());
    }
    let cfg = Config::load();
    let known: std::collections::HashSet<String> = animations_for_character(&cfg.character)
        .into_iter()
        .collect();
    for (event, animation) in mapping_pairs(&update.event_mappings) {
        if !known.contains(animation) {
            return Err(format!("事件 {event} 选择了不存在的动画：{animation}"));
        }
    }
    let normalized = SettingsUpdate {
        dsh_enabled: update.dsh_enabled,
        address,
        web_token: update
            .web_token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .and_then(|value| dshauth::extract_token(&value)),
        pet_sessions: update
            .pet_sessions
            .into_iter()
            .map(|binding| PetSessionBinding {
                pet_id: binding.pet_id,
                session_id: binding.session_id.filter(|value| !value.trim().is_empty()),
            })
            .collect(),
        event_mappings: update.event_mappings,
        random_actions: update.random_actions,
    };
    bridge.send(AppCommand::ApplySettings(normalized));
    Ok(())
}

fn animations_for_character(character: &str) -> Vec<String> {
    let mut animations = crate::role::load_role(character)
        .map(|role| role.names)
        .unwrap_or_else(|| {
            crate::assets::ANIMS
                .iter()
                .map(|(name, _, _)| name.to_string())
                .collect()
        });
    animations.sort();
    animations
}

#[tauri::command]
pub async fn answer_question(
    request: QuestionAnswerRequest,
    bridge: tauri::State<'_, SharedBridge>,
) -> Result<(), String> {
    let bridge = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if request.event_id.starts_with(crate::opencode::PREFIX) {
            return crate::opencode::submit(
                &bridge,
                &request.event_id,
                crate::opencode::Reply::Form(&request.answers),
            );
        }
        dsh::post_question_answer(request)
    })
    .await
    .map_err(|error| format!("答案提交线程失败：{error}"))?
}

#[tauri::command]
pub async fn answer_approval(
    request: ApprovalAnswerRequest,
    bridge: tauri::State<'_, SharedBridge>,
) -> Result<(), String> {
    let bridge = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if request.event_id.starts_with(crate::opencode::PREFIX) {
            return crate::opencode::submit(
                &bridge,
                &request.event_id,
                crate::opencode::Reply::Approval(&request.outcome),
            );
        }
        dsh::post_approval_answer(request)
    })
    .await
    .map_err(|error| format!("审批提交线程失败：{error}"))?
}

pub fn show(handle: &tauri::AppHandle) -> Result<(), String> {
    if let Some(window) = handle.get_webview_window("settings") {
        window.show().map_err(|error| error.to_string())?;
        window.set_focus().map_err(|error| error.to_string())?;
        return Ok(());
    }
    WebviewWindowBuilder::new(handle, "settings", WebviewUrl::App("settings.html".into()))
        .title("dsh-pet 设置")
        .inner_size(980.0, 720.0)
        .min_inner_size(820.0, 620.0)
        .center()
        .build()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn mapping_pairs(mappings: &EventMappings) -> [(&'static str, &str); 6] {
    [
        ("任务开始", &mappings.task_started),
        ("任务完成", &mappings.task_completed),
        ("待答问题", &mappings.question_pending),
        ("待审批", &mappings.approval_pending),
        ("Agent 错误", &mappings.agent_error),
        ("后台任务完成", &mappings.background_job_completed),
    ]
}
