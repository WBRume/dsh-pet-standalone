//! 桌宠应用：管理多只桌宠（窗口/状态机/交互）+ 角色切换 + 托盘 + 菜单分发 + 开机自启。
#![allow(non_snake_case, dead_code)]

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc::Receiver;

use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::WindowsAndMessaging::{
        PostMessageW, PostQuitMessage, WM_CLOSE, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP,
    },
};

use crate::config::{Config, PetConfig};
use crate::dsh::{DshAction, SessionSummary};
use crate::opencode::{Event as OcEvent, PREFIX};
use crate::pet::{self, Pet};
use crate::role::{self, RoleAssets};
use crate::runtime::{AppCommand, SharedBridge, WM_DSH_EVENT};
use crate::state;
use crate::tray::{self, WM_TRAY};
use crate::win32::{PetWindow, WindowCallback};

const MAX_PENDING_AUTO_SESSIONS: usize = 8;
const MAX_PENDING_AUTO_ACTIONS_PER_SESSION: usize = 16;
pub struct App {
    pub pets: Vec<Pet>,
    /// 当前角色素材集（所有宠物共享解码器源）。
    pub role: Rc<RoleAssets>,
    pub current_character: String,
    pub cfg: Config,
    pub quitting: bool,
    next_pet_id: usize,
    pub instance: windows_sys::Win32::Foundation::HINSTANCE,
    pub app_handle: Option<tauri::AppHandle>,
    pub bridge: SharedBridge,
    commands: Receiver<AppCommand>,
    pub bubble_store: crate::bubble::BubbleStore,
    pub tray: crate::tray::Tray,
    sessions: HashMap<String, SessionSummary>,
    auto_session_id: Option<String>,
    pending_auto_actions: HashMap<String, Vec<DshAction>>,
    completed_jobs: HashSet<String>,
}

impl App {
    pub fn new(
        instance: windows_sys::Win32::Foundation::HINSTANCE,
        app_handle: Option<tauri::AppHandle>,
        bridge: SharedBridge,
        commands: Receiver<AppCommand>,
        bubble_store: crate::bubble::BubbleStore,
    ) -> App {
        let mut cfg = Config::load();
        // 加载配置中的角色（失败回退默认）
        let character = cfg.character.clone();
        let role = Rc::new(
            role::load_role(&character)
                .or_else(|| role::load_role(state::DEFAULT_CHARACTER))
                .unwrap_or_else(|| RoleAssets {
                    id: state::DEFAULT_CHARACTER.to_string(),
                    videos: HashMap::new(),
                    folder_files: HashMap::new(),
                    manifest: None,
                    names: Vec::new(),
                }),
        );
        let current_character = role.id.clone();
        cfg.character = current_character.clone();
        let mut app = App {
            pets: Vec::new(),
            role,
            current_character,
            cfg,
            quitting: false,
            next_pet_id: 1,
            instance,
            app_handle,
            bridge,
            commands,
            bubble_store,
            tray: crate::tray::Tray::new(),
            sessions: HashMap::new(),
            auto_session_id: None,
            pending_auto_actions: HashMap::new(),
            completed_jobs: HashSet::new(),
        };
        // 创建所有已保存的宠物（至少一只）
        let count = app.cfg.pets.len().max(1);
        for i in 0..count {
            let pc = app.cfg.pets.get(i).cloned().unwrap_or_default();
            app.spawn_pet_from_cfg(i + 1, &pc);
        }
        app
    }

    /// 用已有配置创建宠物（按 id 追加）。
    fn spawn_pet_from_cfg(&mut self, id: usize, pc: &PetConfig) {
        if let Some(win) = PetWindow::create(self.instance, pc.on_top) {
            let mut pet = Pet::new(id, win, &self.role, pc, &self.cfg.random_actions);
            pet.restore_position(pc);
            self.pets.push(pet);
            if self.next_pet_id <= id {
                self.next_pet_id = id + 1;
            }
        }
    }

    pub fn start_dsh_listener(&self) {
        if !self.cfg.dsh.enabled {
            self.bridge.begin_generation("");
            return;
        }
        crate::dsh::start_listener(
            self.cfg.dsh.address.clone(),
            self.cfg.dsh.web_token.clone(),
            self.bridge.clone(),
        );
    }

    /// 生成一只新桌宠。
    pub fn spawn_pet(&mut self) {
        let id = self.next_pet_id;
        self.next_pet_id += 1;
        let mut pc = PetConfig::default();
        if let Some(first) = self.pets.first() {
            if let Some(p0) = self.cfg.pets.first() {
                pc.rx = p0.rx.map(|v| v + 0.02);
                pc.ry = p0.ry.map(|v| v + 0.02);
            }
            let _ = first;
        }
        self.spawn_pet_from_cfg(id, &pc);
        self.cfg.pets.push(pc);
        self.save_all_positions();
    }

    /// 切换角色：加载新角色素材，重建所有宠物。
    pub fn switch_character(&mut self, id: &str) {
        if id == self.current_character {
            return;
        }
        let role = match role::load_role(id) {
            Some(r) => Rc::new(r),
            None => return,
        };
        self.current_character = id.to_string();
        self.cfg.character = id.to_string();
        self.cfg.save();
        self.role = role;
        for pet in &mut self.pets {
            pet.apply_role(&self.role);
        }
    }

    /// 退出当前宠物（最后一只则退出整个应用）。
    pub fn quit_pet(&mut self, hwnd: HWND) {
        if let Some(idx) = self.pets.iter().position(|p| p.win.hwnd == hwnd) {
            // 先异步发送 WM_CLOSE 销毁窗口（不能同步 DestroyWindow：
            // 当前正处在窗口过程调用栈中，同步销毁会重入 wnd_proc 导致双重 &mut self）
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
            self.pets.remove(idx);
            if idx < self.cfg.pets.len() {
                self.cfg.pets.remove(idx);
            }
            self.cfg.save();
            self.bridge.set_wake_hwnd(self.primary_hwnd());
        }
        if self.pets.is_empty() {
            self.quit_all();
        }
    }

    /// 保存某只宠物的位置。
    pub fn save_pet_position(&mut self, hwnd: HWND) {
        if let Some(idx) = self.pets.iter().position(|p| p.win.hwnd == hwnd) {
            while self.cfg.pets.len() <= idx {
                self.cfg.pets.push(PetConfig::default());
            }
            let pc = self.cfg.pets.get_mut(idx).unwrap();
            self.pets[idx].save_position(pc);
            self.cfg.save();
        }
    }

    /// 保存所有宠物位置。
    pub fn save_all_positions(&mut self) {
        while self.cfg.pets.len() < self.pets.len() {
            self.cfg.pets.push(PetConfig::default());
        }
        for i in 0..self.pets.len() {
            self.pets[i].save_position(&mut self.cfg.pets[i]);
        }
        self.cfg.save();
    }

    pub fn quit_all(&mut self) {
        self.quitting = true;
        self.save_all_positions();
        self.tray.remove(self.primary_hwnd());
        if let Some(handle) = &self.app_handle {
            handle.exit(0);
        } else {
            unsafe { PostQuitMessage(0) };
        }
    }

    pub fn primary_hwnd(&self) -> HWND {
        self.pets
            .first()
            .map(|p| p.win.hwnd)
            .unwrap_or(std::ptr::null_mut())
    }

    pub fn toggle_all_visible(&mut self) {
        for pet in &mut self.pets {
            pet.toggle_visible();
        }
    }

    /// 处理宠物菜单命令（全局命令 + 宠物命令）。
    fn handle_pet_command(&mut self, hwnd: HWND, cmd: usize) {
        match cmd {
            pet::MID_SPAWN => {
                self.spawn_pet();
            }
            pet::MID_QUIT_PET => {
                self.quit_pet(hwnd);
            }
            pet::MID_AUTOSTART => {
                let on = !crate::autostart::is_enabled();
                crate::autostart::set_enabled(on);
            }
            pet::MID_SETTINGS => {
                if let Some(handle) = &self.app_handle {
                    let _ = crate::settings::show(handle);
                }
            }
            _ => {
                if cmd >= pet::MID_ROLE_BASE && cmd < pet::MID_ROLE_BASE + 100 {
                    // 切换角色
                    let chars = role::list_characters();
                    let i = cmd - pet::MID_ROLE_BASE;
                    if let Some(cid) = chars.get(i) {
                        self.switch_character(cid);
                    }
                } else if let Some(pet) = self.pets.iter_mut().find(|p| p.win.hwnd == hwnd) {
                    pet.apply_command(cmd);
                }
                self.sync_bubble_to_pet(hwnd);
                self.save_all_positions();
            }
        }
    }

    fn drain_commands(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            match command {
                AppCommand::OpenCode { generation, event } => {
                    if !self.bridge.oc.current(generation) {
                        continue;
                    }
                    match event {
                        OcEvent::Reset => {
                            self.clear_source(true);
                        }
                        OcEvent::Sessions(list) => self.apply_sessions(list, true),
                        OcEvent::Resolved(id) => self.resolve_request(&id),
                        OcEvent::Action(mut action) => {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64;
                            let row = self
                                .sessions
                                .entry(action.session_id.clone())
                                .or_insert_with(|| SessionSummary {
                                    session_id: action.session_id.clone(),
                                    title: Some("[OpenCode] 新会话".into()),
                                    cwd: None,
                                    running: false,
                                    blank: false,
                                    updated_at: now,
                                });
                            row.updated_at = now;
                            if action.event_key != "background_job_completed" {
                                row.running = matches!(
                                    action.event_key.as_str(),
                                    "task_started" | "approval_pending" | "question_pending"
                                );
                            }
                            if action.approval.is_some() {
                                if let Some(title) = &row.title {
                                    action.title = title.clone();
                                }
                            }
                            self.auto_session_id = Some(action.session_id.clone());
                            self.dispatch_dsh_action(action);
                        }
                    }
                }
                AppCommand::DshFrame {
                    generation,
                    stream,
                    envelope,
                } => {
                    if generation != self.bridge.generation() {
                        continue;
                    }
                    let _ = stream;
                    // 瀑布请求被其他客户端处理或撤回 → 收敛本端气泡。
                    if let Some(event_id) = crate::dsh::cancelled_event_from_envelope(&envelope) {
                        self.resolve_request(&event_id);
                        continue;
                    }
                    if self.seed_background_job_baseline(&envelope) {
                        continue;
                    }
                    for action in crate::dsh::actions_from_envelope(&envelope) {
                        self.dispatch_dsh_action(action);
                    }
                }
                AppCommand::Sessions {
                    generation,
                    sessions,
                } => {
                    if generation != self.bridge.generation() {
                        continue;
                    }
                    self.apply_sessions(sessions, false);
                }
                AppCommand::ApplySettings(update) => self.apply_settings(update),
            }
        }
    }

    fn clear_source(&mut self, oc: bool) {
        self.bubble_store.clear_pending(oc);
        self.pending_auto_actions
            .retain(|k, _| k.starts_with(PREFIX) != oc);
        self.completed_jobs.retain(|k| k.starts_with(PREFIX) != oc);
        if let Some(handle) = &self.app_handle {
            for pet in &self.pets {
                if let Some(id) = self
                    .bubble_store
                    .interactive(pet.id)
                    .filter(|id| id.starts_with(PREFIX) == oc)
                {
                    let _ = crate::bubble::dismiss_request(handle, &self.bubble_store, &id);
                }
            }
        }
        self.apply_sessions(vec![], oc);
    }

    fn apply_sessions(&mut self, list: Vec<SessionSummary>, oc: bool) {
        self.sessions.retain(|key, _| key.starts_with(PREFIX) != oc);
        self.sessions
            .extend(list.into_iter().map(|s| (s.session_id.clone(), s)));
        let mut sessions: Vec<_> = self.sessions.values().collect();
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        let cwd = std::env::current_dir()
            .ok()
            .map(|path| path.to_string_lossy().to_string());
        self.auto_session_id = sessions
            .iter()
            .find(|session| {
                !session.blank
                    && cwd.as_ref().is_some_and(|cwd| {
                        session
                            .cwd
                            .as_ref()
                            .is_some_and(|value| value.eq_ignore_ascii_case(cwd))
                    })
            })
            .or_else(|| sessions.iter().find(|session| !session.blank))
            .map(|session| session.session_id.clone());
        self.replay_pending_auto_actions();
    }

    fn apply_settings(&mut self, update: crate::runtime::SettingsUpdate) {
        let address_changed =
            self.cfg.dsh.address != update.address || self.cfg.dsh.enabled != update.dsh_enabled;
        self.cfg.dsh.enabled = update.dsh_enabled;
        let token_changed = self.cfg.dsh.web_token != update.web_token;
        self.cfg.dsh.address = update.address;
        self.cfg.dsh.web_token = update
            .web_token
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.cfg.event_mappings = update.event_mappings;
        self.cfg.random_actions = update.random_actions;
        for binding in update.pet_sessions {
            if binding.pet_id == 0 {
                continue;
            }
            if let Some(config) = self.cfg.pets.get_mut(binding.pet_id - 1) {
                config.session_id = binding.session_id;
            }
        }
        for pet in &mut self.pets {
            pet.set_random_action_interval(
                self.cfg.random_actions.min_seconds,
                self.cfg.random_actions.max_seconds,
            );
        }
        self.cfg.save();
        if address_changed || token_changed {
            self.clear_source(false);
            self.start_dsh_listener();
        }
    }

    fn session_menu_entries(&self) -> Vec<pet::SessionMenuEntry> {
        let mut sessions: Vec<&SessionSummary> = self
            .sessions
            .values()
            .filter(|session| !session.blank)
            .collect();
        sessions.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
        sessions
            .into_iter()
            .map(|session| {
                let title = session.title.as_deref().unwrap_or("未命名会话");
                let short_id = session
                    .session_id
                    .rsplit('-')
                    .next()
                    .unwrap_or(&session.session_id);
                let state = if session.running { "● " } else { "" };
                let time = format_session_time(session.updated_at);
                pet::SessionMenuEntry {
                    session_id: session.session_id.clone(),
                    label: format!(
                        "{state}{} · {short_id} · {time}",
                        truncate_menu_text(title, 20)
                    ),
                    workspace: session.cwd.clone(),
                }
            })
            .collect()
    }

    fn bind_pet_session(&mut self, hwnd: HWND, cmd: usize, sessions: &[pet::SessionMenuEntry]) {
        let Some(index) = self.pets.iter().position(|item| item.win.hwnd == hwnd) else {
            return;
        };
        let (session_id, body) = if cmd == pet::MID_SESSION_AUTO {
            (None, "自动跟随最近活跃的会话".to_string())
        } else {
            let Some(entry) = cmd
                .checked_sub(pet::MID_SESSION_BASE)
                .and_then(|item| sessions.get(item))
            else {
                return;
            };
            (Some(entry.session_id.clone()), entry.label.clone())
        };
        while self.cfg.pets.len() <= index {
            self.cfg.pets.push(PetConfig::default());
        }
        self.cfg.pets[index].session_id = session_id.clone();
        self.cfg.save();

        if let Some(handle) = &self.app_handle {
            let pet = &self.pets[index];
            let action = DshAction {
                event_key: "session_binding".to_string(),
                session_id: session_id
                    .or_else(|| self.auto_session_id.clone())
                    .unwrap_or_default(),
                title: "监听会话已切换".to_string(),
                body,
                rpc_id: None,
                client_id: None,
                questions: Vec::new(),
                approval: None,
                job_id: None,
            };
            let _ = crate::bubble::show(
                handle,
                &self.bubble_store,
                pet.id,
                pet.win.get_content_rect(),
                &self.cfg.dsh.address,
                &action,
            );
        }
    }

    /// 控制流基线帧（`payload.baseline == true`）是历史快照：
    /// 记录其中已完成任务 id，避免把旧任务当成新完成展示。返回 true 表示该帧已被消化。
    fn seed_background_job_baseline(&mut self, envelope: &serde_json::Value) -> bool {
        let Some(payload) = envelope.get("payload") else {
            return false;
        };
        if payload.get("type").and_then(serde_json::Value::as_str) != Some("session/jobs") {
            return false;
        }
        if payload.get("baseline").and_then(serde_json::Value::as_bool) != Some(true) {
            return false;
        }
        if let Some(jobs) = payload.get("jobs").and_then(serde_json::Value::as_array) {
            for job in jobs {
                if job.get("status").and_then(serde_json::Value::as_str) != Some("completed") {
                    continue;
                }
                if let Some(job_id) = job.get("id").and_then(serde_json::Value::as_str) {
                    self.completed_jobs
                        .insert(format!("{}:{job_id}", session_id_of(payload)));
                }
            }
        }
        true
    }

    fn dispatch_dsh_action(&mut self, action: DshAction) {
        if let Some(job_id) = &action.job_id {
            if !self
                .completed_jobs
                .insert(format!("{}:{job_id}", action.session_id))
            {
                return;
            }
        }
        let animation = match self.cfg.event_mappings.animation_for(&action.event_key) {
            Some(value) => value.to_string(),
            None => return,
        };

        let waits_for_auto_session = self.has_auto_bound_pet()
            && self.auto_session_id.as_deref() != Some(action.session_id.as_str())
            && self
                .sessions
                .get(&action.session_id)
                .map_or(true, |session| session.blank);
        if waits_for_auto_session {
            self.buffer_auto_action(action.clone());
            self.bridge.request_session_refresh();
        }

        self.present_dsh_action(&action, &animation, false);
    }

    fn has_auto_bound_pet(&self) -> bool {
        (0..self.pets.len()).any(|index| {
            self.cfg
                .pets
                .get(index)
                .and_then(|config| config.session_id.as_deref())
                .is_none()
        })
    }

    fn buffer_auto_action(&mut self, action: DshAction) {
        if !self.pending_auto_actions.contains_key(&action.session_id)
            && self.pending_auto_actions.len() >= MAX_PENDING_AUTO_SESSIONS
        {
            return;
        }
        let pending = self
            .pending_auto_actions
            .entry(action.session_id.clone())
            .or_default();
        if pending.len() >= MAX_PENDING_AUTO_ACTIONS_PER_SESSION {
            pending.remove(0);
        }
        pending.push(action);
    }

    fn replay_pending_auto_actions(&mut self) {
        let selected_session_id = self.auto_session_id.clone();
        let pending = selected_session_id
            .as_ref()
            .and_then(|session_id| self.pending_auto_actions.remove(session_id))
            .unwrap_or_default();

        // 已经能从列表确认、但没有被自动模式选中的会话，不再保留其历史提示。
        self.pending_auto_actions.retain(|session_id, _| {
            self.sessions
                .get(session_id)
                .map_or(true, |session| session.blank)
        });

        for action in pending {
            let Some(animation) = self
                .cfg
                .event_mappings
                .animation_for(&action.event_key)
                .map(str::to_string)
            else {
                continue;
            };
            self.present_dsh_action(&action, &animation, true);
        }
    }

    /// 瀑布请求在其他客户端被处理或撤回后，按 eventId 收敛
    /// 缓冲的自动动作与已展示的气泡。
    fn resolve_request(&mut self, event_id: &str) {
        self.pending_auto_actions.retain(|_session_id, actions| {
            actions.retain(|action| action.rpc_id.as_deref() != Some(event_id));
            !actions.is_empty()
        });
        if let Some(handle) = &self.app_handle {
            let _ = crate::bubble::dismiss_request(handle, &self.bubble_store, event_id);
        }
    }

    fn present_dsh_action(&mut self, action: &DshAction, animation: &str, auto_only: bool) {
        let auto_session = self.auto_session_id.as_deref();
        let address = self.cfg.dsh.address.clone();
        let show_bubble = matches!(
            action.event_key.as_str(),
            "task_started"
                | "task_completed"
                | "question_pending"
                | "approval_pending"
                | "agent_error"
                | "background_job_completed"
        );

        for index in 0..self.pets.len() {
            let explicit_session = self
                .cfg
                .pets
                .get(index)
                .and_then(|config| config.session_id.as_deref());
            if auto_only && explicit_session.is_some() {
                continue;
            }
            let selected = explicit_session.or(auto_session);
            if selected != Some(action.session_id.as_str()) {
                continue;
            }
            let pet = &mut self.pets[index];
            pet.trigger_event_animation(&animation);
            if show_bubble {
                if let Some(handle) = &self.app_handle {
                    let _ = crate::bubble::show(
                        handle,
                        &self.bubble_store,
                        pet.id,
                        pet.win.get_content_rect(),
                        &address,
                        &action,
                    );
                }
            }
        }
    }

    fn sync_bubble_to_pet(&self, hwnd: HWND) {
        let Some(pet) = self.pets.iter().find(|pet| pet.win.hwnd == hwnd) else {
            return;
        };
        if let Some(handle) = &self.app_handle {
            let _ = crate::bubble::follow(
                handle,
                &self.bubble_store,
                pet.id,
                pet.win.get_content_rect(),
            );
        }
    }

    fn forward_pet_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        let index = self.pets.iter().position(|pet| pet.win.hwnd == hwnd)?;
        let before = self.pets[index].win.get_rect();
        let result = self.pets[index].on_wnd_message(msg, wparam, lparam);
        let after = self.pets[index].win.get_rect();
        if before != after {
            self.sync_bubble_to_pet(hwnd);
        }
        result
    }
}

pub(crate) fn truncate_menu_text(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn session_id_of(payload: &serde_json::Value) -> &str {
    payload
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
}

/// 把 DSH 返回的 `updatedAt`（秒或毫秒时间戳）格式化为相对时间。
fn format_session_time(updated_at: u64) -> String {
    if updated_at == 0 {
        return "未知时间".to_string();
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    // DSH 早期版本可能返回秒级时间戳；毫秒级时间戳远大于 100 亿。
    let updated_ms = if updated_at >= 10_000_000_000 {
        updated_at
    } else {
        updated_at.saturating_mul(1000)
    };
    let elapsed_secs = now_ms.saturating_sub(updated_ms) / 1000;

    if elapsed_secs < 60 {
        "刚刚".to_string()
    } else if elapsed_secs < 3600 {
        format!("{}分钟前", elapsed_secs / 60)
    } else if elapsed_secs < 86400 {
        format!("{}小时前", elapsed_secs / 3600)
    } else {
        format!("{}天前", elapsed_secs / 86400)
    }
}

impl WindowCallback for App {
    fn on_wnd_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match msg {
            WM_RBUTTONUP => {
                if let Some(index) = self.pets.iter().position(|item| item.win.hwnd == hwnd) {
                    let sessions = self.session_menu_entries();
                    let selected_session_id = self
                        .cfg
                        .pets
                        .get(index)
                        .and_then(|config| config.session_id.clone());
                    let cmd = self.pets[index].on_context_menu(
                        lparam,
                        &sessions,
                        selected_session_id.as_deref(),
                    );
                    if cmd == pet::MID_SESSION_AUTO || cmd >= pet::MID_SESSION_BASE {
                        self.bind_pet_session(hwnd, cmd, &sessions);
                    } else if cmd != 0 {
                        self.handle_pet_command(hwnd, cmd);
                    }
                }
                Some(0)
            }
            WM_LBUTTONUP => {
                let r = self.forward_pet_message(hwnd, msg, wparam, lparam);
                // 拖拽/点击后保存位置
                self.save_pet_position(hwnd);
                r
            }
            WM_TRAY => {
                let msg2 = (lparam & 0xFFFF) as u32;
                if msg2 == WM_LBUTTONDBLCLK {
                    self.toggle_all_visible();
                } else if msg2 == WM_RBUTTONUP {
                    tray::show_menu(self);
                }
                Some(0)
            }
            WM_DSH_EVENT => {
                self.drain_commands();
                Some(0)
            }
            _ => self.forward_pet_message(hwnd, msg, wparam, lparam),
        }
    }
}
