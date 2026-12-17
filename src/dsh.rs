//! DeepSeek Harness Web API 客户端：令牌认证、会话列表、`/api/remote.mux`
//! 双逻辑流（`$events` 转发事件 + `session/control` 控制状态）和交互答复。
//!
//! 当前 DSH 的浏览器协议（`client-connection` + `api-gateway`）：
//! - 单目 RPC：`POST /api/<namespace>/<method>`，信封
//!   `{type:"client-request", rpcId, method, payload:{args:{…}}}`；
//! - 事件/流：WebSocket `/api/remote.mux`，客户端发
//!   `{type:"open", streamId, endpoint, payload}`，服务端回
//!   `{type:"item"|"error"|"end", streamId, …}`；
//! - 待答问题/审批以 `waterfall` 帧下发，答复通过
//!   `POST /api/$events/result` 携带 `{clientId, eventId, outcome}` 返回。
//! 所有请求都经过 Host/Origin 栅栏与会话 Cookie 认证（见 `dshauth`）。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::net::TcpStream;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{connect, ClientRequestBuilder, Error as WebSocketError, Message, WebSocket};

use crate::dshauth;
use crate::runtime::{AppCommand, SharedBridge};

/// `$events` 逻辑流：Host 转发的广播事件与 agent 作用域瀑布。
const EVENTS_STREAM: &str = "dsh-pet-events";
/// `session/control` 逻辑流：全量控制基线 + jobs/projection 增量。
const CONTROL_STREAM: &str = "dsh-pet-control";
/// WS 断开后重连前的等待时间。
const RECONNECT_DELAY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub running: bool,
    pub blank: bool,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QuestionItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<Value>,
    pub id: String,
    pub question: String,
    pub header: Option<String>,
    pub detail: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ApprovalItem {
    pub id: String,
    pub tool_name: String,
    pub call_id: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DshAction {
    pub event_key: String,
    pub session_id: String,
    pub title: String,
    pub body: String,
    /// 瀑布帧的 `eventId`：问题与审批的唯一关联 id。
    pub rpc_id: Option<String>,
    /// 下发该瀑布的 `$events` 客户端 id；答复必需。
    pub client_id: Option<String>,
    pub questions: Vec<QuestionItem>,
    pub approval: Option<ApprovalItem>,
    pub job_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct QuestionAnswer {
    pub id: String,
    pub selected: Vec<String>,
    pub custom: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct QuestionAnswerRequest {
    pub address: String,
    pub client_id: Option<String>,
    pub event_id: String,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ApprovalAnswerRequest {
    pub address: String,
    pub client_id: Option<String>,
    pub event_id: String,
    pub outcome: String,
}

pub fn validate_address(address: &str) -> Result<String, String> {
    let trimmed = address.trim().trim_end_matches('/');
    let authority = trimmed.strip_prefix("http://").unwrap_or(trimmed);
    if authority.contains("://") || authority.contains('/') || authority.is_empty() {
        return Err("请输入 host:port，例如 127.0.0.1:3080".to_string());
    }
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| "监听地址必须包含端口".to_string())?;
    if host.trim().is_empty() || port.parse::<u16>().is_err() {
        return Err("监听地址或端口无效".to_string());
    }
    Ok(authority.to_string())
}

// ---------------------------------------------------------------------------
// 认证与 HTTP 载荷
// ---------------------------------------------------------------------------

/// `$events` 客户端 id 登记表：监听线程在 ready 帧时登记，
/// 答复线程据此回填 `$events/result`。
fn event_clients() -> &'static Mutex<HashMap<String, String>> {
    static CLIENTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    CLIENTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_event_client(authority: &str, client_id: &str) {
    if let Ok(mut clients) = event_clients().lock() {
        clients.insert(authority.to_string(), client_id.to_string());
    }
}

fn current_event_client(authority: &str, fallback: Option<&str>) -> Option<String> {
    if let Ok(clients) = event_clients().lock() {
        if let Some(client_id) = clients.get(authority) {
            return Some(client_id.clone());
        }
    }
    fallback.map(str::to_string)
}

fn drop_event_client(authority: &str) {
    if let Ok(mut clients) = event_clients().lock() {
        clients.remove(authority);
    }
}

fn describe_http_error(error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(status, _) => format!("DSH 返回 HTTP {status}"),
        other => format!("无法连接 DSH：{other}"),
    }
}

/// 携带会话 Cookie 执行一次 HTTP 调用；401 时刷新 Cookie 重试一次。
fn call_with_cookie<F>(authority: &str, token: Option<&str>, call: F) -> Result<ureq::Response, String>
where
    F: Fn(&str) -> Result<ureq::Response, ureq::Error>,
{
    let cookie = dshauth::cookie_header(authority, token)?;
    match call(&cookie) {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(401, _)) => {
            dshauth::invalidate_cookie(authority);
            let cookie = dshauth::cookie_header(authority, token)?;
            call(&cookie).map_err(describe_http_error)
        }
        Err(error) => Err(describe_http_error(error)),
    }
}

/// 答复线程没有现成的令牌上下文，从配置读取当前设置。
fn configured_token() -> Option<String> {
    crate::config::Config::load().dsh.web_token
}

pub fn fetch_sessions_with_token(address: &str, token: Option<&str>) -> Result<Vec<SessionSummary>, String> {
    let authority = validate_address(address)?;
    let body: Value = call_with_cookie(&authority, token, |cookie| {
        ureq::post(&format!("http://{authority}/api/session/list"))
            .set("Content-Type", "application/json")
            .set("Cookie", cookie)
            .timeout(Duration::from_secs(5))
            .send_json(json!({
                "type": "client-request",
                "rpcId": format!("dsh-pet-list-{}", now_millis()),
                "method": "session/list",
                "payload": { "args": { "_request": {} } }
            }))
    })
    .and_then(|response| {
        response
            .into_json()
            .map_err(|error| format!("DSH 会话响应不是有效 JSON：{error}"))
    })?;
    parse_session_list(&body)
}

pub fn parse_session_list(body: &Value) -> Result<Vec<SessionSummary>, String> {
    if body.pointer("/result/ok").and_then(Value::as_bool) != Some(true) {
        let message = body
            .pointer("/result/error/message")
            .and_then(Value::as_str)
            .unwrap_or("session/list 调用失败");
        return Err(message.to_string());
    }
    let items = body
        .pointer("/result/value/items")
        .and_then(Value::as_array)
        .ok_or_else(|| "DSH 会话列表缺少 items".to_string())?;
    let mut sessions = Vec::with_capacity(items.len());
    for item in items {
        let Some(session_id) = item.get("sessionId").and_then(Value::as_str) else {
            continue;
        };
        let title = item
            .pointer("/projections/values/title")
            .and_then(Value::as_str)
            .map(str::to_string);
        sessions.push(SessionSummary {
            session_id: session_id.to_string(),
            title,
            cwd: item.get("cwd").and_then(Value::as_str).map(str::to_string),
            running: item
                .get("running")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            blank: item.get("blank").and_then(Value::as_bool).unwrap_or(false),
            updated_at: item.get("updatedAt").and_then(Value::as_u64).unwrap_or(0),
        });
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(sessions)
}

// ---------------------------------------------------------------------------
// 交互答复：POST /api/$events/result
// ---------------------------------------------------------------------------

fn post_event_result(
    address: &str,
    token: Option<&str>,
    client_id: Option<String>,
    event_id: &str,
    outcome: Value,
) -> Result<(), String> {
    let authority = validate_address(address)?;
    let client_id = current_event_client(&authority, client_id.as_deref())
        .ok_or_else(|| "事件流尚未连接，请稍候再试".to_string())?;
    let receipt: Value = call_with_cookie(&authority, token, |cookie| {
        ureq::post(&format!("http://{authority}/api/$events/result"))
            .set("Content-Type", "application/json")
            .set("Cookie", cookie)
            .timeout(Duration::from_secs(10))
            .send_json(json!({
                "type": "client-request",
                "rpcId": format!("dsh-pet-answer-{}", now_millis()),
                "method": "$events/result",
                "payload": {
                    "args": {
                        "clientId": client_id,
                        "eventId": event_id,
                        "outcome": outcome
                    }
                }
            }))
    })
    .and_then(|response| {
        response
            .into_json()
            .map_err(|error| format!("DSH 回执不是有效 JSON：{error}"))
    })?;
    validate_receipt(&receipt)
}

pub fn post_question_answer(request: QuestionAnswerRequest) -> Result<(), String> {
    let token = configured_token();
    let answers: Vec<Value> = request
        .answers
        .into_iter()
        .map(|answer| {
            let mut value = json!({ "id": answer.id, "selected": answer.selected });
            if let Some(custom) = answer.custom.filter(|value| !value.trim().is_empty()) {
                value["custom"] = Value::String(custom);
            }
            value
        })
        .collect();
    post_event_result(
        &request.address,
        token.as_deref(),
        request.client_id,
        &request.event_id,
        json!({ "kind": "result", "value": { "answers": answers } }),
    )
}

pub fn post_approval_answer(request: ApprovalAnswerRequest) -> Result<(), String> {
    if !matches!(request.outcome.as_str(), "allowed-once" | "rejected") {
        return Err("审批结果必须是 allowed-once 或 rejected".to_string());
    }
    let token = configured_token();
    post_event_result(
        &request.address,
        token.as_deref(),
        request.client_id,
        &request.event_id,
        json!({ "kind": "result", "value": request.outcome }),
    )
}

fn validate_receipt(receipt: &Value) -> Result<(), String> {
    if receipt.pointer("/result/ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    Err(format!(
        "DSH 未接受操作：{}",
        receipt
            .pointer("/result/error/message")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
    ))
}

// ---------------------------------------------------------------------------
// 帧归一化：把新协议帧折算成 app 层熟悉的旧信封形状
// ---------------------------------------------------------------------------

/// 监听线程解析一帧后的效果。
#[derive(Debug, PartialEq)]
pub struct FrameEffects {
    /// 转发给 app 层的信封（已折算成旧协议形状）。
    pub envelopes: Vec<Value>,
    /// 触发一次会话列表刷新。
    pub refresh: bool,
    /// 控制流已建立（host 状态灯亮起）。
    pub control_ready: bool,
    /// 登记新的 `$events` 客户端 id。
    pub client_id: Option<String>,
}

impl FrameEffects {
    fn none() -> Self {
        Self {
            envelopes: Vec::new(),
            refresh: false,
            control_ready: false,
            client_id: None,
        }
    }

    fn one(envelope: Value) -> Self {
        Self {
            envelopes: vec![envelope],
            refresh: false,
            control_ready: false,
            client_id: None,
        }
    }
}

/// 归一化 `$events` 逻辑流的一帧（ready/emit/waterfall/cancel）。
pub fn events_frame_effects(
    value: &Value,
    running_state: &mut HashMap<String, bool>,
) -> FrameEffects {
    let frame_type = value.get("type").and_then(Value::as_str).unwrap_or_default();
    match frame_type {
        "ready" => FrameEffects {
            client_id: value
                .get("clientId")
                .and_then(Value::as_str)
                .map(str::to_string),
            ..FrameEffects::none()
        },
        "emit" => emit_frame_effects(value, running_state),
        "waterfall" => waterfall_frame_effects(value),
        "cancel" => {
            let event_id = value.get("eventId").and_then(Value::as_str).unwrap_or("");
            if event_id.is_empty() {
                FrameEffects::none()
            } else {
                FrameEffects::one(json!({
                    "type": "server-request",
                    "rpcId": format!("dsh-pet-cancel-{}", now_millis()),
                    "method": "event/cancelled",
                    "payload": { "type": "event/cancelled", "eventId": event_id }
                }))
            }
        }
        _ => FrameEffects::none(),
    }
}

fn emit_frame_effects(
    value: &Value,
    running_state: &mut HashMap<String, bool>,
) -> FrameEffects {
    let event = value.get("event").and_then(Value::as_str).unwrap_or_default();
    let Some(args) = value.get("args").and_then(Value::as_array) else {
        return FrameEffects::none();
    };
    match event {
        // [sessionId, running]：折叠成任务开始/结束的回合事件。
        "api-session/status" => {
            let (Some(session_id), Some(running)) = (
                args.first().and_then(Value::as_str),
                args.get(1).and_then(Value::as_bool),
            ) else {
                return FrameEffects::none();
            };
            let previous = running_state.insert(session_id.to_string(), running);
            if previous == Some(running) {
                return FrameEffects::none();
            }
            let event_type = if running { "turn/start" } else { "turn/end" };
            FrameEffects::one(json!({
                "type": "server-request",
                "rpcId": format!("dsh-pet-status-{}", now_millis()),
                "method": "session/event",
                "payload": {
                    "type": "session/event",
                    "sessionId": session_id,
                    "event": {
                        "type": event_type,
                        "seq": 0,
                        "time": now_millis(),
                        "data": { "reason": { "kind": "completed" } }
                    }
                }
            }))
        }
        // [sessionId, errorChain]。
        "api-session/error" => {
            let Some(session_id) = args.first().and_then(Value::as_str) else {
                return FrameEffects::none();
            };
            let message = args
                .get(1)
                .map(|value| match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_else(|| "未知错误".to_string());
            FrameEffects::one(json!({
                "type": "server-request",
                "rpcId": format!("dsh-pet-error-{}", now_millis()),
                "method": "host/agent-error",
                "payload": {
                    "type": "host/agent-error",
                    "sessionId": session_id,
                    "message": message
                }
            }))
        }
        // 会话增删与活跃度都意味着列表需要校准。
        "api-session/added" | "api-session/removed" | "api-session/activity" => FrameEffects {
            refresh: true,
            ..FrameEffects::none()
        },
        _ => FrameEffects::none(),
    }
}

fn waterfall_frame_effects(value: &Value) -> FrameEffects {
    let event = value.get("event").and_then(Value::as_str).unwrap_or_default();
    let Some(event_id) = value.get("eventId").and_then(Value::as_str) else {
        return FrameEffects::none();
    };
    let session_id = value.get("agentId").and_then(Value::as_str).unwrap_or_default();
    let request = value.get("request").cloned().unwrap_or(Value::Null);
    match event {
        "user-questions/request" => {
            let questions = request.get("questions").cloned().unwrap_or(json!([]));
            FrameEffects::one(json!({
                "type": "server-request",
                "rpcId": event_id,
                "method": "question/requested",
                "payload": {
                    "type": "question/requested",
                    "sessionId": session_id,
                    "questions": questions,
                    "clientId": value.get("clientId").cloned().unwrap_or(Value::Null)
                }
            }))
        }
        "approval/request" => {
            let mut payload = json!({
                "type": "approval/requested",
                "sessionId": session_id,
                "approvalId": event_id,
                "toolName": request.get("toolName").cloned().unwrap_or(json!("unknown")),
                "clientId": value.get("clientId").cloned().unwrap_or(Value::Null)
            });
            if let Some(call_id) = request.get("callId") {
                payload["callId"] = call_id.clone();
            }
            if let Some(reason) = request.get("reason") {
                payload["reason"] = reason.clone();
            }
            FrameEffects::one(json!({
                "type": "server-request",
                "rpcId": event_id,
                "method": "approval/requested",
                "payload": payload
            }))
        }
        _ => FrameEffects::none(),
    }
}

/// 归一化 `session/control` 逻辑流的一帧（baseline/projection/jobs）。
pub fn control_frame_effects(value: &Value) -> FrameEffects {
    let frame_type = value.get("type").and_then(Value::as_str).unwrap_or_default();
    match frame_type {
        // 首帧全量基线：jobs 按会话分组，仅用于登记历史已完成任务。
        "baseline" => {
            let mut effects = FrameEffects::none();
            effects.control_ready = true;
            if let Some(jobs) = value.pointer("/value/jobs").and_then(Value::as_object) {
                for (session_id, items) in jobs {
                    effects.envelopes.push(json!({
                        "type": "server-request",
                        "rpcId": format!("dsh-pet-jobs-{}", now_millis()),
                        "method": "session/jobs",
                        "payload": {
                            "type": "session/jobs",
                            "sessionId": session_id,
                            "jobs": items,
                            "baseline": true
                        }
                    }));
                }
            }
            effects
        }
        "jobs" => FrameEffects::one(json!({
            "type": "server-request",
            "rpcId": format!("dsh-pet-jobs-{}", now_millis()),
            "method": "session/jobs",
            "payload": {
                "type": "session/jobs",
                "sessionId": value.get("sessionId").cloned().unwrap_or(Value::Null),
                "jobs": value.get("jobs").cloned().unwrap_or(json!([])),
                "baseline": false
            }
        })),
        // 标题投影更新 → 刷新会话菜单标签。
        "projection" => {
            if value.get("key").and_then(Value::as_str) == Some("title") {
                FrameEffects {
                    refresh: true,
                    ..FrameEffects::none()
                }
            } else {
                FrameEffects::none()
            }
        }
        _ => FrameEffects::none(),
    }
}

// ---------------------------------------------------------------------------
// 动作映射（app 层入口，输入是归一化后的信封）
// ---------------------------------------------------------------------------

/// 从归一化信封中读取「瀑布已被其他客户端处理」事件。
pub fn cancelled_event_from_envelope(envelope: &Value) -> Option<String> {
    let payload = envelope.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("event/cancelled") {
        return None;
    }
    payload
        .get("eventId")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub fn actions_from_envelope(envelope: &Value) -> Vec<DshAction> {
    let Some(payload) = envelope.get("payload") else {
        return Vec::new();
    };
    let Some(frame_type) = payload.get("type").and_then(Value::as_str) else {
        return Vec::new();
    };
    let session_id = payload
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let client_id = payload
        .get("clientId")
        .and_then(Value::as_str)
        .map(str::to_string);
    match frame_type {
        "session/event" => action_from_session_event(payload, session_id)
            .into_iter()
            .collect(),
        "approval/requested" => {
            let Some(approval) = parse_approval(payload) else {
                return Vec::new();
            };
            let body = approval
                .reason
                .clone()
                .unwrap_or_else(|| format!("工具 {} 请求审批", approval.tool_name));
            vec![DshAction {
                event_key: "approval_pending".to_string(),
                session_id,
                title: "需要你的审批".to_string(),
                body,
                rpc_id: envelope
                    .get("rpcId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                client_id,
                questions: Vec::new(),
                approval: Some(approval),
                job_id: None,
            }]
        }
        "question/requested" => {
            let questions: Vec<QuestionItem> = payload
                .get("questions")
                .and_then(Value::as_array)
                .map(|items| items.iter().filter_map(parse_question).collect())
                .unwrap_or_default();
            vec![DshAction {
                event_key: "question_pending".to_string(),
                session_id,
                title: "需要你的选择".to_string(),
                body: questions
                    .first()
                    .map(|item| item.question.clone())
                    .unwrap_or_default(),
                rpc_id: envelope
                    .get("rpcId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                client_id,
                questions,
                approval: None,
                job_id: None,
            }]
        }
        "session/jobs" => payload
            .get("jobs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|job| job.get("status").and_then(Value::as_str) == Some("completed"))
            .filter_map(|job| {
                let id = job.get("id")?.as_str()?.to_string();
                let label = job
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("后台任务");
                Some(DshAction {
                    event_key: "background_job_completed".to_string(),
                    session_id: session_id.clone(),
                    title: "后台任务完成".to_string(),
                    body: label.to_string(),
                    rpc_id: None,
                    client_id: None,
                    questions: Vec::new(),
                    approval: None,
                    job_id: Some(id),
                })
            })
            .collect(),
        "host/agent-error" => vec![DshAction {
            event_key: "agent_error".to_string(),
            session_id,
            title: "Agent 出错了".to_string(),
            body: payload
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("未知错误")
                .to_string(),
            rpc_id: None,
            client_id: None,
            questions: Vec::new(),
            approval: None,
            job_id: None,
        }],
        _ => Vec::new(),
    }
}

fn action_from_session_event(payload: &Value, session_id: String) -> Option<DshAction> {
    let event = payload.get("event")?;
    let event_type = event.get("type")?.as_str()?;
    let (event_key, title, body) = match event_type {
        "turn/start" => ("task_started", "任务开始", "我开始认真处理啦".to_string()),
        "turn/end" => ("task_completed", "任务完成", "这一回合已经完成".to_string()),
        _ => return None,
    };
    Some(DshAction {
        event_key: event_key.to_string(),
        session_id,
        title: title.to_string(),
        body,
        rpc_id: None,
        client_id: None,
        questions: Vec::new(),
        approval: None,
        job_id: None,
    })
}

fn parse_question(value: &Value) -> Option<QuestionItem> {
    Some(QuestionItem {
        field: None,
        id: value.get("id")?.as_str()?.to_string(),
        question: value.get("question")?.as_str()?.to_string(),
        header: value
            .get("header")
            .and_then(Value::as_str)
            .map(str::to_string),
        detail: value
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string),
        options: value
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|option| {
                Some(QuestionOption {
                    label: option.get("label")?.as_str()?.to_string(),
                    description: option
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                })
            })
            .collect(),
        multi_select: value
            .get("multiSelect")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn parse_approval(value: &Value) -> Option<ApprovalItem> {
    Some(ApprovalItem {
        id: value.get("approvalId")?.as_str()?.to_string(),
        tool_name: value.get("toolName")?.as_str()?.to_string(),
        call_id: value
            .get("callId")
            .and_then(Value::as_str)
            .map(str::to_string),
        reason: value
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

// ---------------------------------------------------------------------------
// 监听线程
// ---------------------------------------------------------------------------

/// 运行状态表：由会话列表种子化，WS 状态事件驱动翻转。
type SharedRunningState = Arc<Mutex<HashMap<String, bool>>>;

pub fn start_listener(address: String, token: Option<String>, bridge: SharedBridge) {
    let authority = match validate_address(&address) {
        Ok(value) => value,
        Err(error) => {
            let generation = bridge.begin_generation(&address);
            bridge.mark_disconnected(generation, "mux", error);
            return;
        }
    };
    let generation = bridge.begin_generation(&authority);

    let running_state: SharedRunningState = Arc::new(Mutex::new(HashMap::new()));

    let session_bridge = bridge.clone();
    let session_address = authority.clone();
    let session_running = running_state.clone();
    let session_token = token.clone();
    thread::spawn(move || {
        let mut first_fetch = true;
        while session_bridge.is_current(generation) {
            let refresh_epoch = session_bridge.session_refresh_epoch();
            match fetch_sessions_with_token(&session_address, session_token.as_deref()) {
                Ok(sessions) => {
                    if first_fetch {
                        if let Ok(mut state) = session_running.lock() {
                            for session in &sessions {
                                state.entry(session.session_id.clone()).or_insert(session.running);
                            }
                        }
                    }
                    session_bridge.mark_sessions(generation, sessions.len(), sessions.iter().filter(|s| s.running).count());
                    session_bridge.send(AppCommand::Sessions {
                        generation,
                        sessions,
                    });
                }
                Err(error) if first_fetch => {
                    session_bridge.mark_disconnected(generation, "mux", error)
                }
                Err(_) => {}
            }
            first_fetch = false;
            // 正常状态下每 5 秒校准一次；事件流发现新会话时最迟 100ms 内立即刷新。
            for _ in 0..50 {
                if !session_bridge.is_current(generation) {
                    return;
                }
                if session_bridge.session_refresh_epoch() != refresh_epoch {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    });

    let stream_bridge = bridge.clone();
    let stream_authority = authority.clone();
    thread::spawn(move || {
        listen_with_reconnect(
            "mux",
            &stream_authority,
            token.as_deref(),
            generation,
            &stream_bridge,
            running_state,
        )
    });
}

fn listen_with_reconnect(
    stream: &'static str,
    authority: &str,
    token: Option<&str>,
    generation: u64,
    bridge: &SharedBridge,
    running_state: SharedRunningState,
) {
    loop {
        if !bridge.is_current(generation) {
            return;
        }
        match listen_once(authority, token, generation, bridge, &running_state) {
            Ok(()) => {
                bridge.mark_disconnected(
                    generation,
                    stream,
                    "事件流已关闭，正在重连".to_string(),
                )
            }
            Err(error) => bridge.mark_disconnected(generation, stream, error),
        }
        if !bridge.is_current(generation) {return;}
        drop_event_client(authority);
        for _ in 0..(RECONNECT_DELAY.as_millis() / 100) {
            if !bridge.is_current(generation) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

struct WsConnectError {
    message: String,
    unauthorized: bool,
}

fn connect_mux(authority: &str, cookie: &str) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, WsConnectError> {
    let uri: tungstenite::http::Uri = format!("ws://{authority}/api/remote.mux")
        .parse()
        .map_err(|error| WsConnectError {
            message: format!("事件流地址无效：{error}"),
            unauthorized: false,
        })?;
    let request = ClientRequestBuilder::new(uri).with_header("Cookie", cookie);
    connect(request)
        .map(|(socket, _response)| socket)
        .map_err(|error| {
            let unauthorized = matches!(&error, WebSocketError::Http(response) if response.status().as_u16() == 401);
            WsConnectError {
                message: format!("事件流连接失败：{error}"),
                unauthorized,
            }
        })
}

fn listen_once(
    authority: &str,
    token: Option<&str>,
    generation: u64,
    bridge: &SharedBridge,
    running_state: &SharedRunningState,
) -> Result<(), String> {
    // 认证：缓存 Cookie → 失效则用令牌交换；连接 401 时刷新一次重试。
    let mut socket = {
        let cookie = dshauth::cookie_header(authority, token)?;
        match connect_mux(authority, &cookie) {
            Ok(socket) => socket,
            Err(error) if error.unauthorized => {
                dshauth::invalidate_cookie(authority);
                let cookie = dshauth::cookie_header(authority, token)?;
                connect_mux(authority, &cookie).map_err(|error| error.message)?
            }
            Err(error) => return Err(error.message),
        }
    };

    for stream_endpoint in [
        (EVENTS_STREAM, "$events"),
        (CONTROL_STREAM, "session/control"),
    ] {
        socket
            .send(Message::text(
                json!({
                    "type": "open",
                    "streamId": stream_endpoint.0,
                    "endpoint": stream_endpoint.1,
                    "payload": { "args": {} }
                })
                .to_string(),
            ))
            .map_err(|error| format!("事件流订阅失败：{error}"))?;
    }
    set_read_timeout(&mut socket, Duration::from_millis(500))?;

    let mut control_ready = false;
    while bridge.is_current(generation) {
        let message = match socket.read() {
            Ok(message) => message,
            Err(WebSocketError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(format!("事件流读取失败：{error}")),
        };
        let Message::Text(text) = message else {
            continue;
        };
        trace_frame("mux", text.as_str());
        let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else {
            return Err("事件流 JSON 无效".to_string());
        };
        let frame_type = frame.get("type").and_then(Value::as_str).unwrap_or_default();
        let stream_id = frame.get("streamId").and_then(Value::as_str).unwrap_or_default();
        match frame_type {
            "item" => {
                let Some(value) = frame.get("value") else {
                    continue;
                };
                let mut effects = match stream_id {
                    EVENTS_STREAM => {
                        let mut state = running_state
                            .lock()
                            .map_err(|error| format!("运行状态表损坏：{error}"))?;
                        events_frame_effects(value, &mut state)
                    }
                    CONTROL_STREAM => control_frame_effects(value),
                    _ => continue,
                };
                if effects.control_ready && !control_ready {
                    control_ready = true;
                    bridge.mark_connected(generation, "host");
                }
                if let Some(client_id) = effects.client_id.take() {
                    if !bridge.is_current(generation) {return Ok(());}
                    store_event_client(authority, &client_id);
                    bridge.mark_connected(generation, "mux");
                }
                if effects.refresh {
                    bridge.request_session_refresh();
                }
                for envelope in effects.envelopes {
                    if let Some(method) = envelope.get("method").and_then(Value::as_str) {
                        bridge.mark_event(generation, method);
                    }
                    bridge.send(AppCommand::DshFrame {
                        generation,
                        stream: "mux",
                        envelope,
                    });
                }
            }
            "error" => {
                let message = frame
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("未知错误");
                return Err(format!("事件流错误：{message}"));
            }
            "end" => return Ok(()),
            _ => {}
        }
    }
    Ok(())
}

fn set_read_timeout(
    socket: &mut WebSocket<MaybeTlsStream<TcpStream>>,
    timeout: Duration,
) -> Result<(), String> {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => stream
            .set_read_timeout(Some(timeout))
            .map_err(|error| format!("设置事件流读取超时失败：{error}")),
        _ => Err("当前版本仅支持 ws:// 本地事件流".to_string()),
    }
}

pub fn probe_session(
    address: &str,
    token: Option<&str>,
    session_id: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let authority = validate_address(address)?;
    let sessions = fetch_sessions_with_token(&authority, token)?;
    let session = sessions
        .iter()
        .find(|item| item.session_id == session_id)
        .ok_or_else(|| format!("会话 {session_id} 不在 DSH 会话列表中"))?;

    let mut socket = {
        let cookie = dshauth::cookie_header(&authority, token)?;
        match connect_mux(&authority, &cookie) {
            Ok(socket) => socket,
            Err(error) if error.unauthorized => {
                dshauth::invalidate_cookie(&authority);
                let cookie = dshauth::cookie_header(&authority, token)?;
                connect_mux(&authority, &cookie).map_err(|error| error.message)?
            }
            Err(error) => return Err(error.message),
        }
    };
    socket
        .send(Message::text(
            json!({
                "type": "open",
                "streamId": EVENTS_STREAM,
                "endpoint": "$events",
                "payload": { "args": {} }
            })
            .to_string(),
        ))
        .map_err(|error| format!("事件流订阅失败：{error}"))?;
    set_read_timeout(&mut socket, Duration::from_millis(250))?;

    let started = Instant::now();
    while started.elapsed() <= timeout {
        let message = match socket.read() {
            Ok(message) => message,
            Err(WebSocketError::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(error) => return Err(format!("事件流读取失败：{error}")),
        };
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else {
            continue;
        };
        if frame.get("type").and_then(Value::as_str) == Some("item")
            && frame.pointer("/value/type").and_then(Value::as_str) == Some("ready")
        {
            return Ok(json!({
                "session": {
                    "sessionId": session.session_id,
                    "title": session.title,
                    "cwd": session.cwd,
                    "running": session.running,
                    "blank": session.blank,
                    "updatedAt": session.updated_at
                },
                "eventsReady": frame.get("value")
            }));
        }
    }
    Err(format!("等待 $events 就绪帧超时（会话 {session_id} 在列表中）"))
}

fn trace_frame(stream: &str, text: &str) {
    let Some(path) = std::env::var_os("DSH_PET_TRACE") else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{}\t{}\t{}", now_millis(), stream, text);
    }
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running_state() -> HashMap<String, bool> {
        HashMap::new()
    }

    #[test]
    fn validates_local_address() {
        assert_eq!(
            validate_address("http://127.0.0.1:3080/"),
            Ok("127.0.0.1:3080".to_string())
        );
        assert!(validate_address("127.0.0.1").is_err());
        assert!(validate_address("https://example.test:3080").is_err());
    }

    #[test]
    fn status_emit_folds_into_turn_events_once() {
        let mut state = running_state();
        let frame = json!({
            "type": "emit", "event": "api-session/status",
            "args": ["session-1", true]
        });
        let effects = events_frame_effects(&frame, &mut state);
        assert_eq!(effects.envelopes.len(), 1);
        assert_eq!(
            effects.envelopes[0].pointer("/payload/event/type").and_then(Value::as_str),
            Some("turn/start")
        );
        // 相同状态不重复触发。
        let effects = events_frame_effects(&frame, &mut state);
        assert!(effects.envelopes.is_empty());
        // 翻转为 false → 任务完成。
        let frame = json!({
            "type": "emit", "event": "api-session/status",
            "args": ["session-1", false]
        });
        let effects = events_frame_effects(&frame, &mut state);
        assert_eq!(
            effects.envelopes[0].pointer("/payload/event/type").and_then(Value::as_str),
            Some("turn/end")
        );
    }

    #[test]
    fn session_lifecycle_emits_request_refresh() {
        let mut state = running_state();
        for event in ["api-session/added", "api-session/removed", "api-session/activity"] {
            let frame = json!({ "type": "emit", "event": event, "args": ["session-1"] });
            assert!(events_frame_effects(&frame, &mut state).refresh);
        }
    }

    #[test]
    fn error_emit_maps_to_agent_error() {
        let mut state = running_state();
        let frame = json!({
            "type": "emit", "event": "api-session/error",
            "args": ["session-1", "boom: cause"]
        });
        let effects = events_frame_effects(&frame, &mut state);
        assert_eq!(effects.envelopes.len(), 1);
        assert_eq!(
            effects.envelopes[0].pointer("/payload/type").and_then(Value::as_str),
            Some("host/agent-error")
        );
        assert_eq!(
            effects.envelopes[0].pointer("/payload/message").and_then(Value::as_str),
            Some("boom: cause")
        );
    }

    #[test]
    fn waterfall_frames_carry_event_and_client_ids() {
        let mut state = running_state();
        let question = json!({
            "type": "waterfall", "event": "user-questions/request",
            "eventId": "evt-1", "agentId": "session-1", "clientId": "client-1",
            "request": { "questions": [ { "id": "pick", "question": "选哪个？",
                "options": [ { "label": "A" } ], "multiSelect": false } ] }
        });
        let effects = events_frame_effects(&question, &mut state);
        let envelope = &effects.envelopes[0];
        assert_eq!(
            envelope.pointer("/payload/type").and_then(Value::as_str),
            Some("question/requested")
        );
        assert_eq!(envelope.get("rpcId").and_then(Value::as_str), Some("evt-1"));
        assert_eq!(
            envelope.pointer("/payload/clientId").and_then(Value::as_str),
            Some("client-1")
        );
        let actions = actions_from_envelope(envelope);
        assert_eq!(actions[0].event_key, "question_pending");
        assert_eq!(actions[0].rpc_id.as_deref(), Some("evt-1"));
        assert_eq!(actions[0].client_id.as_deref(), Some("client-1"));
        assert_eq!(actions[0].questions[0].options[0].label, "A");

        let approval = json!({
            "type": "waterfall", "event": "approval/request",
            "eventId": "evt-2", "agentId": "session-1", "clientId": "client-1",
            "request": { "toolName": "bash", "callId": "call-1", "reason": "需要写文件" }
        });
        let effects = events_frame_effects(&approval, &mut state);
        let actions = actions_from_envelope(&effects.envelopes[0]);
        assert_eq!(actions[0].event_key, "approval_pending");
        assert_eq!(actions[0].rpc_id.as_deref(), Some("evt-2"));
        assert_eq!(actions[0].approval.as_ref().unwrap().id, "evt-2");
        assert_eq!(actions[0].approval.as_ref().unwrap().tool_name, "bash");
        assert_eq!(
            actions[0].approval.as_ref().unwrap().reason.as_deref(),
            Some("需要写文件")
        );
    }

    #[test]
    fn cancel_frame_resolves_request_by_event_id() {
        let mut state = running_state();
        let frame = json!({ "type": "cancel", "eventId": "evt-1" });
        let effects = events_frame_effects(&frame, &mut state);
        assert_eq!(effects.envelopes.len(), 1);
        assert_eq!(
            cancelled_event_from_envelope(&effects.envelopes[0]).as_deref(),
            Some("evt-1")
        );
        assert!(cancelled_event_from_envelope(&json!({ "payload": {} })).is_none());
    }

    #[test]
    fn control_baseline_marks_ready_and_seeds_jobs() {
        let frame = json!({
            "type": "baseline",
            "value": { "jobs": { "session-1": [
                { "id": "pwsh-1", "kind": "pwsh", "label": "npm start", "status": "completed" }
            ] } }
        });
        let effects = control_frame_effects(&frame);
        assert!(effects.control_ready);
        assert_eq!(effects.envelopes.len(), 1);
        assert_eq!(
            effects.envelopes[0].pointer("/payload/baseline").and_then(Value::as_bool),
            Some(true)
        );
        let actions = actions_from_envelope(&effects.envelopes[0]);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].event_key, "background_job_completed");
        assert_eq!(actions[0].job_id.as_deref(), Some("pwsh-1"));
    }

    #[test]
    fn live_jobs_frames_do_not_seed_baseline() {
        let frame = json!({
            "type": "jobs", "sessionId": "session-1",
            "jobs": [ { "id": "pwsh-2", "kind": "pwsh", "label": "cargo build", "status": "completed" } ]
        });
        let effects = control_frame_effects(&frame);
        assert!(!effects.control_ready);
        assert_eq!(
            effects.envelopes[0].pointer("/payload/baseline").and_then(Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn reads_question_and_approval_receipts() {
        assert!(validate_receipt(&json!({ "type": "server-response", "rpcId": "x", "result": { "ok": true } })).is_ok());
        assert!(validate_receipt(&json!({
            "type": "server-response", "rpcId": "x",
            "result": { "ok": false, "error": { "code": "c", "message": "bad", "details": {} } }
        }))
        .is_err());
    }

    #[test]
    fn maps_turn_events_while_ignoring_noisy_ones() {
        let start = json!({
            "type":"server-request","rpcId":"x","method":"session/event",
            "payload":{"type":"session/event","sessionId":"s1","event":{"type":"turn/start","seq":1,"time":1,"data":{}}}
        });
        assert_eq!(actions_from_envelope(&start)[0].event_key, "task_started");

        let tool = json!({
            "type":"server-request","rpcId":"x","method":"session/event",
            "payload":{"type":"session/event","sessionId":"s1","event":{"type":"tool/call","seq":1,"time":1,"data":{"name":"exec"}}}
        });
        assert!(actions_from_envelope(&tool).is_empty());
    }

    #[test]
    fn parses_new_session_list_shape() {
        let body = json!({
            "type": "server-response", "rpcId": "x",
            "result": { "ok": true, "value": { "items": [
                {
                    "sessionId": "session-1", "updatedAt": 1000, "running": true,
                    "blank": false, "cwd": "G:/proj",
                    "projections": { "asOfSeq": 1, "values": { "title": "标题" } }
                }
            ] } }
        });
        let sessions = parse_session_list(&body).expect("parses");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("标题"));
        assert_eq!(sessions[0].cwd.as_deref(), Some("G:/proj"));
        assert!(sessions[0].running);
    }
}
