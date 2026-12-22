//! OpenCode 2.x official local API. No direct access to the application's data files.
mod auth;

use crate::dsh::{DshAction, SessionSummary};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};

const TYPES: &[&str] = &[
    "session.created",
    "session.renamed",
    "session.archived",
    "session.deleted",
    "session.execution.started",
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
    "session.inbox.enqueued",
    "permission.asked",
    "permission.replied",
    "form.created",
    "form.replied",
    "form.cancelled",
    "experimental.job.updated",
];
pub const PREFIX: &str = "oc:";
fn parse_sessions(value: &Value) -> Result<Vec<SessionSummary>, String> {
    let rows = value
        .as_array()
        .or_else(|| value["data"].as_array())
        .or_else(|| value["items"].as_array())
        .ok_or("OpenCode 会话列表格式不兼容")?;
    let mut result = Vec::new();
    for row in rows {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let time = &row["time"];
        if !time["archived"].is_null() {
            continue;
        }
        let busy = time["busy"].as_u64().unwrap_or_default();
        let idle = time["idle"].as_u64().unwrap_or_default();
        result.push(SessionSummary {
            session_id: format!("{PREFIX}{id}"),
            title: Some(format!(
                "[OpenCode] {}",
                row["title"].as_str().unwrap_or("未命名会话")
            )),
            cwd: row["location"]["directory"].as_str().map(str::to_owned),
            running: busy > idle,
            blank: false,
            updated_at: time["updated"]
                .as_u64()
                .unwrap_or_default()
                .max(busy)
                .max(idle),
        });
    }
    Ok(result)
}

fn sessions(account: &auth::Account) -> Result<Vec<SessionSummary>, String> {
    let mut rows = Vec::new();
    let mut path = "/api/session?limit=200&archived=false".to_string();
    for _ in 0..25 {
        let json: Value = account
            .get(&path, false)?
            .into_json()
            .map_err(|_| "无法读取 OpenCode 会话")?;
        rows.extend(parse_sessions(&json)?);
        let Some(next) = json["cursor"]["next"].as_str().filter(|s| !s.is_empty()) else {
            break;
        };
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("cursor", next)
            .finish();
        path = format!("/api/session?{query}");
    }
    Ok(rows)
}

fn stream(account: &auth::Account) -> Result<impl BufRead + Send + 'static, String> {
    let path = format!("/api/event?types={}", TYPES.join("&types="));
    let r = account.get(&path, true)?;
    if r.content_type() != "text/event-stream" {
        return Err("OpenCode 未返回 SSE 事件流".into());
    }
    Ok(BufReader::new(r.into_reader()))
}

// Bound a single SSE record. Skip comments and keepalives, join multi-line data.
fn next_event(input: &mut impl BufRead) -> Result<Value, String> {
    const LIMIT: usize = 1024 * 1024;
    let mut data = Vec::new();
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        line.clear();
        let n = (&mut *input)
            .take(LIMIT as u64)
            .read_until(b'\n', &mut line)
            .map_err(|_| "OpenCode 事件连接中断")?;
        if n == 0 {
            return Err("OpenCode 事件连接已关闭".into());
        }
        if line == b"\n" || line == b"\r\n" {
            if !data.is_empty() {
                return serde_json::from_slice(&data).map_err(|_| "无法识别 OpenCode 事件".into());
            }
            oversized = false;
            continue;
        }
        // Inbox events can contain user attachments. Drain oversized records without disconnecting.
        if n >= LIMIT && !line.ends_with(b"\n") {
            input
                .skip_until(b'\n')
                .map_err(|_| "OpenCode 事件连接中断")?;
        }
        if n >= LIMIT || data.len() + n > LIMIT {
            oversized = true;
            data.clear();
        }
        if oversized {
            continue;
        }
        if let Some(part) = line.strip_prefix(b"data:") {
            data.extend_from_slice(part.trim_ascii());
            data.push(b'\n');
        }
    }
}

fn verify(account: &auth::Account) -> Result<usize, String> {
    let count = sessions(account)?.len();
    let event = next_event(&mut stream(account)?)?;
    if event["type"] != "server.connected" {
        return Err("OpenCode 事件流握手未完成".into());
    }
    Ok(count)
}

pub fn probe(pair: bool) -> Result<usize, String> {
    if pair {
        let account = auth::redeem(None)?;
        verify(&account)?;
        account.save()?;
    }
    let account = auth::load()?.ok_or("OpenCode 尚未配对")?;
    verify(&account)
}
mod events;
use crate::runtime::{AppCommand, SharedBridge};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum Event {
    Sessions(Vec<SessionSummary>),
    Action(DshAction),
    Resolved(String),
    Reset,
}

#[derive(Default, Clone, serde::Serialize)]
pub struct Status {
    running: usize,
    revision: u64,
    paired: bool,
    connected: bool,
    address: String,
    error: Option<String>,
    count: usize,
}

#[derive(Default)]
struct State {
    generation: u64,
    status: Status,
    sessions: Vec<SessionSummary>,
    pending: HashMap<String, DshAction>,
    account: Option<Arc<auth::Account>>,
}

#[derive(Default, Clone)]
pub struct Controller(Arc<Mutex<State>>);

impl Controller {
    pub fn current(&self, g: u64) -> bool {
        self.0.lock().unwrap().generation == g
    }
    fn update(&self, g: u64, change: impl FnOnce(&mut State)) {
        let mut state = self.0.lock().unwrap();
        if state.generation == g {
            change(&mut state)
        }
    }
    fn install(&self, bridge: &SharedBridge, account: Option<auth::Account>) {
        let mut state = self.0.lock().unwrap();
        let generation = state.generation + 1;
        let account = account.map(Arc::new);
        let revision = state.status.revision + 1;
        *state = State {
            generation,
            account: account.clone(),
            ..Default::default()
        };
        state.status.revision = revision;
        bridge.send(AppCommand::OpenCode {
            generation,
            event: Event::Reset,
        });
        if let Some(account) = account {
            state.status.paired = true;
            state.status.address = format!("127.0.0.1:{}", account.port);
            let bridge = bridge.clone();
            std::thread::spawn(move || listen(account, generation, &bridge));
        }
    }
}

pub fn start(bridge: &SharedBridge) {
    match auth::load() {
        Ok(account) => bridge.oc.install(bridge, account),
        Err(e) => bridge.oc.0.lock().unwrap().status.error = Some(e),
    }
}

// Serialize changes so an old in-flight pairing cannot restore a removed connection.
static PAIR_LOCK: Mutex<()> = Mutex::new(());
#[tauri::command]
pub async fn pair_opencode(
    link: Option<String>,
    bridge: tauri::State<'_, SharedBridge>,
) -> Result<usize, String> {
    let bridge = bridge.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = PAIR_LOCK.try_lock().map_err(|_| "配对操作尚未完成")?;
        let account = auth::redeem(link.as_deref())?;
        let count = verify(&account)?;
        account.save()?;
        bridge.oc.install(&bridge, Some(account));
        Ok(count)
    })
    .await
    .map_err(|_| "配对线程失败")?
}

#[tauri::command]
pub fn disconnect_opencode(bridge: tauri::State<'_, SharedBridge>) -> Result<(), String> {
    let _guard = PAIR_LOCK.try_lock().map_err(|_| "配对操作尚未完成")?;
    auth::forget()?;
    bridge.oc.install(&bridge, None);
    Ok(())
}

#[tauri::command]
pub fn opencode_status(bridge: tauri::State<'_, SharedBridge>) -> Status {
    bridge.oc.0.lock().unwrap().status.clone()
}

#[tauri::command]
pub fn opencode_sessions(bridge: tauri::State<'_, SharedBridge>) -> Vec<SessionSummary> {
    bridge.oc.0.lock().unwrap().sessions.clone()
}

fn publish(bridge: &SharedBridge, generation: u64, event: Event) {
    bridge.oc.update(generation, |state| {
        match &event {
            Event::Sessions(list) => {
                state.sessions = list.clone();
                state.status.count = list.len();
                state.status.revision += 1;
            }
            Event::Action(action) => {
                if let Some(row) = state
                    .sessions
                    .iter_mut()
                    .find(|s| s.session_id == action.session_id)
                {
                    match action.event_key.as_str() {
                        "task_started" => row.running = true,
                        "task_completed" | "agent_error" => row.running = false,
                        _ => {}
                    }
                    row.updated_at = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    state.status.revision += 1;
                }
                if let Some(id) = &action.rpc_id {
                    if state.pending.contains_key(id) {
                        return;
                    }
                    state.pending.insert(id.clone(), action.clone());
                }
            }
            Event::Resolved(id) => {
                state.pending.remove(id);
            }
            _ => {}
        }
        state.status.running = state.sessions.iter().filter(|s| s.running).count();
        bridge.send(AppCommand::OpenCode { generation, event });
    });
}

fn listen(account: Arc<auth::Account>, generation: u64, bridge: &SharedBridge) {
    let mut seen = VecDeque::new();
    while bridge.oc.current(generation) {
        let result = listen_once(&account, generation, bridge, &mut seen);
        if let Err(error) = result {
            bridge.oc.update(generation, |state| {
                state.status.connected = false;
                state.status.error = Some(error);
            });
        }
        for _ in 0..40 {
            if !bridge.oc.current(generation) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn listen_once(
    account: &auth::Account,
    g: u64,
    bridge: &SharedBridge,
    seen: &mut VecDeque<String>,
) -> Result<(), String> {
    let mut input = stream(account)?;
    if next_event(&mut input)?["type"] != "server.connected" {
        return Err("OpenCode 事件流握手未完成".into());
    }
    let list = sessions(account)?;
    let mut recover: Vec<_> = list
        .iter()
        .filter(|s| s.running)
        .map(|s| s.session_id[PREFIX.len()..].to_owned())
        .collect();
    for action in bridge.oc.0.lock().unwrap().pending.values() {
        recover.push(action.session_id[PREFIX.len()..].to_owned());
    }
    recover.sort();
    recover.dedup();
    publish(bridge, g, Event::Sessions(list));
    bridge.oc.update(g, |state| {
        state.status.connected = true;
        state.status.error = None;
    });
    for sid in recover {
        if !bridge.oc.current(g) {
            return Ok(());
        }
        reconcile(account, g, bridge, &sid);
    }
    while bridge.oc.current(g) {
        let item = next_event(&mut input)?;
        if !bridge.oc.current(g) {
            break;
        }
        if let Some(id) = item["id"].as_str() {
            if seen.iter().any(|old| old == id) {
                continue;
            }
            if seen.len() >= 512 {
                seen.pop_front();
            }
            seen.push_back(id.to_owned());
        }
        if let Some(event) = events::translate(&item) {
            publish(bridge, g, event)
        }
        if matches!(
            item["type"].as_str(),
            Some("session.created" | "session.renamed" | "session.archived" | "session.deleted")
        ) {
            if let Ok(list) = sessions(account) {
                publish(bridge, g, Event::Sessions(list))
            }
        }
    }
    Ok(())
}

fn reconcile(account: &auth::Account, g: u64, bridge: &SharedBridge, sid: &str) {
    if !events::safe_id(sid) {
        return;
    }
    for group in ["form", "permission"] {
        let Ok(response) = account.get(&format!("/api/session/{sid}/{group}"), false) else {
            continue;
        };
        let Ok(body) = response.into_json::<Value>() else {
            continue;
        };
        let Some(rows) = body["data"].as_array() else {
            continue;
        };
        let mut previous: Vec<_> = bridge
            .oc
            .0
            .lock()
            .unwrap()
            .pending
            .keys()
            .filter(|key| key.starts_with(&format!("oc:{sid}:{group}:")))
            .cloned()
            .collect();
        for row in rows {
            let event = if group == "form" {
                json!({"type":"form.created","data":{"form":row}})
            } else {
                json!({"type":"permission.asked","data":row})
            };
            if let Some(Event::Action(action)) = events::translate(&event) {
                previous.retain(|id| Some(id) != action.rpc_id.as_ref());
                publish(bridge, g, Event::Action(action))
            }
        }
        for id in previous {
            publish(bridge, g, Event::Resolved(id))
        }
    }
}

pub enum Reply<'a> {
    Form(&'a [crate::dsh::QuestionAnswer]),
    Approval(&'a str),
}

pub fn submit(bridge: &SharedBridge, id: &str, reply: Reply<'_>) -> Result<(), String> {
    // Only an outstanding server-issued request can select a URL. Never use the webview's address.
    let (account, g, action) = {
        let state = bridge.oc.0.lock().unwrap();
        let account = state.account.clone().ok_or("请先配对 OpenCode")?;
        (
            account,
            state.generation,
            state
                .pending
                .get(id)
                .cloned()
                .ok_or("该请求已处理或已撤回")?,
        )
    };
    let mut parts = id.split(':');
    let (Some("oc"), Some(sid), Some(group), Some(key), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err("请求编号无效".into());
    };
    let body = match (group, reply) {
        ("form", Reply::Form(answers)) => events::form_body(&action.questions, answers)?,
        ("permission", Reply::Approval(decision)) => events::decision(decision)?,
        _ => return Err("请求类型不匹配".into()),
    };
    let path = format!("/api/session/{sid}/{group}/{key}/reply");
    let response = account.request("POST", &path, false).send_json(body);
    match response {
        Ok(r) if r.status() == 204 => {
            publish(bridge, g, Event::Resolved(id.to_owned()));
            Ok(())
        }
        Err(ureq::Error::Status(404 | 409, _)) => {
            publish(bridge, g, Event::Resolved(id.to_owned()));
            Err("该请求已处理或已过期".into())
        }
        Err(ureq::Error::Status(400, _)) => {
            Err("OpenCode 拒绝了本次回答，请检查输入格式和选项".into())
        }
        Err(ureq::Error::Status(401 | 403, _)) => Err("OpenCode 授权失效，请重新配对".into()),
        _ => Err("未确认提交结果，请检查 OpenCode 的请求状态".into()),
    }
}
#[cfg(test)]
mod tests;
