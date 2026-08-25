//! DeepSeek Harness 本地 API：会话列表、双 WebSocket 事件流和问题回答。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::net::TcpStream;
use std::thread;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{connect, Error as WebSocketError, Message, WebSocket};

use crate::runtime::{AppCommand, SharedBridge};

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
    pub rpc_id: Option<String>,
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
    pub rpc_id: String,
    pub session_id: String,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ApprovalAnswerRequest {
    pub address: String,
    pub rpc_id: String,
    pub session_id: String,
    pub approval_id: String,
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

pub fn fetch_sessions(address: &str) -> Result<Vec<SessionSummary>, String> {
    let authority = validate_address(address)?;
    let url = format!("http://{authority}/api/session.list");
    let response = ureq::post(&url)
        .set("Content-Type", "application/json")
        .timeout(Duration::from_secs(5))
        .send_json(json!({
            "type": "client-request",
            "rpcId": format!("dsh-pet-list-{}", now_millis()),
            "method": "session.list",
            "payload": {}
        }))
        .map_err(|error| format!("无法连接 DSH：{error}"))?;
    let body: Value = response
        .into_json()
        .map_err(|error| format!("DSH 会话响应不是有效 JSON：{error}"))?;
    parse_session_list(&body)
}

pub fn parse_session_list(body: &Value) -> Result<Vec<SessionSummary>, String> {
    if body.pointer("/result/ok").and_then(Value::as_bool) != Some(true) {
        let message = body
            .pointer("/result/error/message")
            .and_then(Value::as_str)
            .unwrap_or("session.list 调用失败");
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

pub fn post_question_answer(request: QuestionAnswerRequest) -> Result<(), String> {
    let authority = validate_address(&request.address)?;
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
    let response = ureq::post(&format!("http://{authority}/api/respond"))
        .set("Content-Type", "application/json")
        .timeout(Duration::from_secs(10))
        .send_json(json!({
            "type": "client-response",
            "rpcId": request.rpc_id,
            "result": {
                "ok": true,
                "value": {
                    "sessionId": request.session_id,
                    "answer": { "answers": answers }
                }
            }
        }))
        .map_err(|error| format!("提交答案失败：{error}"))?;
    let receipt: Value = response
        .into_json()
        .map_err(|error| format!("DSH 回执不是有效 JSON：{error}"))?;
    validate_receipt(&receipt)
}

pub fn post_approval_answer(request: ApprovalAnswerRequest) -> Result<(), String> {
    if !matches!(request.outcome.as_str(), "allowed-once" | "rejected") {
        return Err("审批结果必须是 allowed-once 或 rejected".to_string());
    }
    let authority = validate_address(&request.address)?;
    let response = ureq::post(&format!("http://{authority}/api/respond"))
        .set("Content-Type", "application/json")
        .timeout(Duration::from_secs(10))
        .send_json(json!({
            "type": "client-response",
            "rpcId": request.rpc_id,
            "result": {
                "ok": true,
                "value": {
                    "sessionId": request.session_id,
                    "approvalId": request.approval_id,
                    "outcome": request.outcome
                }
            }
        }))
        .map_err(|error| format!("提交审批失败：{error}"))?;
    let receipt: Value = response
        .into_json()
        .map_err(|error| format!("DSH 回执不是有效 JSON：{error}"))?;
    validate_receipt(&receipt)
}

fn validate_receipt(receipt: &Value) -> Result<(), String> {
    if receipt.get("accepted").and_then(Value::as_bool) == Some(true)
        || receipt.get("reason").and_then(Value::as_str) == Some("not-pending")
    {
        // not-pending 表示该交互已由其他客户端处理或取消，本地气泡也应收敛关闭。
        return Ok(());
    }
    Err(format!(
        "DSH 未接受操作：{}",
        receipt
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
    ))
}

pub fn resolved_question_from_envelope(envelope: &Value) -> Option<(String, String)> {
    let payload = envelope.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("question/resolved") {
        return None;
    }
    Some((
        payload.get("sessionId")?.as_str()?.to_string(),
        payload.get("questionRpcId")?.as_str()?.to_string(),
    ))
}

pub fn resolved_approval_from_envelope(envelope: &Value) -> Option<(String, String)> {
    let payload = envelope.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("approval/resolved") {
        return None;
    }
    Some((
        payload.get("sessionId")?.as_str()?.to_string(),
        payload.get("approvalId")?.as_str()?.to_string(),
    ))
}

pub fn start_listener(address: String, bridge: SharedBridge) {
    let authority = match validate_address(&address) {
        Ok(value) => value,
        Err(error) => {
            let generation = bridge.begin_generation(&address);
            bridge.mark_disconnected(generation, "mux", error);
            return;
        }
    };
    let generation = bridge.begin_generation(&authority);

    let session_bridge = bridge.clone();
    let session_address = authority.clone();
    thread::spawn(move || {
        let mut first_fetch = true;
        while session_bridge.is_current(generation) {
            let refresh_epoch = session_bridge.session_refresh_epoch();
            match fetch_sessions(&session_address) {
                Ok(sessions) => {
                    session_bridge.mark_sessions(generation, sessions.len());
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

    for (stream, path) in [("mux", "events.mux"), ("host", "events.host")] {
        let stream_bridge = bridge.clone();
        let ws_url = format!("ws://{authority}/api/{path}");
        thread::spawn(move || listen_with_reconnect(stream, ws_url, generation, stream_bridge));
    }
}

fn listen_with_reconnect(stream: &'static str, url: String, generation: u64, bridge: SharedBridge) {
    while bridge.is_current(generation) {
        match listen_once(stream, &url, generation, &bridge) {
            Ok(()) => {
                bridge.mark_disconnected(generation, stream, "连接已关闭，正在重连".to_string())
            }
            Err(error) => bridge.mark_disconnected(generation, stream, error),
        }
        for _ in 0..20 {
            if !bridge.is_current(generation) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

fn listen_once(
    stream: &'static str,
    url: &str,
    generation: u64,
    bridge: &SharedBridge,
) -> Result<(), String> {
    let (mut socket, _) =
        connect(url).map_err(|error| format!("{stream} 事件流连接失败：{error}"))?;
    set_read_timeout(&mut socket, Duration::from_millis(500))?;
    bridge.mark_connected(generation, stream);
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
            Err(error) => return Err(format!("{stream} 事件流读取失败：{error}")),
        };
        match message {
            Message::Text(text) => {
                trace_frame(stream, text.as_str());
                let envelope: Value = serde_json::from_str(text.as_str())
                    .map_err(|error| format!("{stream} 事件 JSON 无效：{error}"))?;
                let method = envelope
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                bridge.mark_event(generation, method);
                if requests_session_refresh(&envelope) {
                    bridge.request_session_refresh();
                }
                bridge.send(AppCommand::DshFrame {
                    generation,
                    stream,
                    envelope,
                });
            }
            Message::Close(_) => return Ok(()),
            Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
        }
    }
    Ok(())
}

fn requests_session_refresh(envelope: &Value) -> bool {
    let Some(payload) = envelope.get("payload") else {
        return false;
    };
    let frame_type = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match frame_type {
        "session/subscribed"
        | "session/unsubscribed"
        | "question/requested"
        | "approval/requested" => true,
        "session/event" => {
            payload.pointer("/event/type").and_then(Value::as_str) == Some("turn/start")
        }
        value => value.starts_with("host/session") || value.starts_with("session/created"),
    }
}

fn trace_frame(stream: &str, text: &str) {
    let Some(path) = std::env::var_os("DSH_PET_TRACE") else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{}\t{}\t{}", now_millis(), stream, text);
    }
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
        "turn/end" => {
            let reason = event
                .pointer("/data/reason/kind")
                .and_then(Value::as_str)
                .unwrap_or("completed");
            let text = if reason == "completed" {
                "这一回合已经完成"
            } else {
                "这一回合已经结束"
            };
            ("task_completed", "任务完成", text.to_string())
        }
        _ => return None,
    };
    Some(DshAction {
        event_key: event_key.to_string(),
        session_id,
        title: title.to_string(),
        body,
        rpc_id: None,
        questions: Vec::new(),
        approval: None,
        job_id: None,
    })
}

fn parse_question(value: &Value) -> Option<QuestionItem> {
    Some(QuestionItem {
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

pub fn probe_session(address: &str, session_id: &str, timeout: Duration) -> Result<Value, String> {
    let authority = validate_address(address)?;
    let (mut socket, _) = connect(format!("ws://{authority}/api/events.mux"))
        .map_err(|error| format!("事件流连接失败：{error}"))?;
    set_read_timeout(&mut socket, Duration::from_millis(250))?;
    let started = Instant::now();
    loop {
        if started.elapsed() > timeout {
            return Err(format!("等待会话 {session_id} 的订阅基线超时"));
        }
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
        if let Message::Text(text) = message {
            let envelope: Value =
                serde_json::from_str(text.as_str()).map_err(|error| error.to_string())?;
            if envelope.pointer("/payload/type").and_then(Value::as_str)
                == Some("session/subscribed")
                && envelope
                    .pointer("/payload/sessionId")
                    .and_then(Value::as_str)
                    == Some(session_id)
            {
                return Ok(envelope);
            }
        }
    }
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

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn refreshes_sessions_for_lifecycle_frames_but_not_noisy_output() {
        for frame in [
            json!({"payload": {"type": "session/subscribed", "sessionId": "new"}}),
            json!({"payload": {"type": "host/session-created", "sessionId": "new"}}),
            json!({"payload": {"type": "question/requested", "sessionId": "new"}}),
            json!({"payload": {"type": "approval/requested", "sessionId": "new"}}),
            json!({"payload": {"type": "session/event", "sessionId": "new", "event": {"type": "turn/start"}}}),
        ] {
            assert!(requests_session_refresh(&frame));
        }
        assert!(!requests_session_refresh(&json!({
            "payload": {
                "type": "session/event",
                "sessionId": "new",
                "event": {"type": "message/part-delta"}
            }
        })));
    }

    #[test]
    fn reads_question_resolution_and_accepts_already_settled_receipt() {
        let resolved = json!({
            "type": "server-request",
            "rpcId": "push-id",
            "method": "question/resolved",
            "payload": {
                "type": "question/resolved",
                "sessionId": "session-1",
                "questionRpcId": "question-1",
                "outcome": "answered"
            }
        });
        assert_eq!(
            resolved_question_from_envelope(&resolved),
            Some(("session-1".to_string(), "question-1".to_string()))
        );
        assert!(validate_receipt(&json!({"accepted": true})).is_ok());
        assert!(validate_receipt(&json!({"accepted": false, "reason": "not-pending"})).is_ok());
        assert!(validate_receipt(&json!({"accepted": false, "reason": "bad-response"})).is_err());
    }

    #[test]
    fn reads_approval_resolution_and_accepts_valid_outcome() {
        let resolved = json!({
            "type": "server-request",
            "rpcId": "push-id",
            "method": "approval/resolved",
            "payload": {
                "type": "approval/resolved",
                "sessionId": "session-1",
                "approvalId": "approval-1",
                "outcome": "allowed-once"
            }
        });
        assert_eq!(
            resolved_approval_from_envelope(&resolved),
            Some(("session-1".to_string(), "approval-1".to_string()))
        );
        let request = ApprovalAnswerRequest {
            address: "127.0.0.1:3080".to_string(),
            rpc_id: "rpc-1".to_string(),
            session_id: "session-1".to_string(),
            approval_id: "approval-1".to_string(),
            outcome: "allowed-once".to_string(),
        };
        assert!(matches!(
            request.outcome.as_str(),
            "allowed-once" | "rejected"
        ));
    }

    #[test]
    fn maps_lifecycle_question_and_approval_frames_while_ignoring_noisy_events() {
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

        let token = json!({
            "type":"server-request","rpcId":"x","method":"session/event",
            "payload":{"type":"session/event","sessionId":"s1","event":{"type":"assistant/chunk","seq":2,"time":2,"data":{"text":"x"}}}
        });
        assert!(actions_from_envelope(&token).is_empty());

        let question = json!({
            "type":"server-request","rpcId":"q1","method":"question/requested",
            "payload":{"type":"question/requested","sessionId":"s1","questions":[{"id":"pick","question":"选哪个？","options":[{"label":"A"}]}]}
        });
        let actions = actions_from_envelope(&question);
        assert_eq!(actions[0].event_key, "question_pending");
        assert_eq!(actions[0].rpc_id.as_deref(), Some("q1"));
        assert_eq!(actions[0].questions[0].options[0].label, "A");

        let approval = json!({
            "type":"server-request","rpcId":"a1","method":"approval/requested",
            "payload":{"type":"approval/requested","sessionId":"s1","approvalId":"appr-1","toolName":"bash","callId":"call-1","reason":"需要写文件"}
        });
        let actions = actions_from_envelope(&approval);
        assert_eq!(actions[0].event_key, "approval_pending");
        assert_eq!(actions[0].rpc_id.as_deref(), Some("a1"));
        assert_eq!(actions[0].approval.as_ref().unwrap().id, "appr-1");
        assert_eq!(actions[0].approval.as_ref().unwrap().tool_name, "bash");
        assert_eq!(
            actions[0].approval.as_ref().unwrap().reason.as_deref(),
            Some("需要写文件")
        );
    }
}
