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
use crate::menu::{self, WM_MENU_COMMAND};
use crate::opencode::{Event as OcEvent, PREFIX};
use crate::pet::{self, Pet};
use crate::role::{self, RoleAssets};
use crate::runtime::{AppCommand, SharedBridge, WM_DSH_EVENT};
use crate::state;
use crate::tray::{self, WM_TRAY};
use crate::win32::{PetWindow, WindowCallback};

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

    /// 处理异步弹出菜单回传的命令（菜单线程只负责选中项，状态变更都在主线程）。
    fn handle_menu_command(&mut self, hwnd: HWND, cmd: usize) {
        if cmd == 0 {
            return;
        }
        if (pet::MID_SESSION_BASE..pet::MID_SESSION_BASE + pet::LISTEN_SCOPES.len()).contains(&cmd) {
            if let Some(index) = self.pets.iter().position(|item| item.win.hwnd == hwnd) {
                self.bind_pet_session(index, cmd - pet::MID_SESSION_BASE);
            }
            return;
        }
        self.handle_pet_command(hwnd, cmd);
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
                        OcEvent::Action(action) => self.dispatch_dsh_action(action),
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
        self.completed_jobs.retain(|k| k.starts_with(PREFIX) != oc);
        if let Some(handle) = &self.app_handle {
            crate::bubble::clear_source(handle, &self.bubble_store, oc);
        }
        self.apply_sessions(vec![], oc);
    }

    fn apply_sessions(&mut self, list: Vec<SessionSummary>, oc: bool) {
        self.sessions.retain(|key, _| key.starts_with(PREFIX) != oc);
        self.sessions
            .extend(list.into_iter().map(|s| (s.session_id.clone(), s)));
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

    fn bind_pet_session(&mut self, index: usize, choice: usize) {
        let Some(&(filter, label)) = pet::LISTEN_SCOPES.get(choice) else {
            return;
        };
        let session_id = filter.map(str::to_owned);
        let body = label.to_owned();
        self.cfg.pets[index].session_id = session_id.clone();
        self.cfg.save();

        if let Some(handle) = &self.app_handle {
            let pet = &self.pets[index];
            let action = DshAction {
                event_key: "session_binding".to_string(),
                session_id: session_id.unwrap_or_default(),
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
                "",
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

        let address = self.cfg.dsh.address.clone();
        let session = self.sessions.get(&action.session_id);
        if session.is_none() && !action.session_id.starts_with(PREFIX) {
            self.bridge.request_session_refresh();
        }
        let context = session_context(&action.session_id, session);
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
            let binding = self
                .cfg
                .pets
                .get(index)
                .and_then(|p| p.session_id.as_deref());
            if !accepts_session(binding, &action.session_id) {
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
                        &context,
                    );
                }
            }
        }
    }

    fn resolve_request(&mut self, event_id: &str) {
        if let Some(handle) = &self.app_handle {
            crate::bubble::dismiss_request(handle, &self.bubble_store, event_id);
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

fn accepts_session(binding: Option<&str>, session: &str) -> bool {
    match binding {
        None => true,
        Some("source:opencode") => session.starts_with(PREFIX),
        Some("source:dsh") => !session.starts_with(PREFIX),
        Some(id) => id == session,
    }
}

fn session_context(id: &str, row: Option<&SessionSummary>) -> String {
    let source = if id.starts_with(PREFIX) {
        "OpenCode"
    } else {
        "DSH Web"
    };
    let title = row
        .and_then(|r| r.title.as_deref())
        .map(|title| title.trim_start_matches("[OpenCode] ").trim())
        .filter(|title| !title.is_empty())
        .unwrap_or("新会话");
    let short = id.get(id.len().saturating_sub(6)..).unwrap_or(id);
    format!("{source} · {short} · {title}")
}

fn session_id_of(payload: &serde_json::Value) -> &str {
    payload
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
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
                    let selected_session_id = self
                        .cfg
                        .pets
                        .get(index)
                        .and_then(|config| config.session_id.clone());
                    let items = self.pets[index]
                        .context_menu_items(selected_session_id.as_deref());
                    let (x, y) = self.pets[index].context_menu_position(lparam);
                    menu::show_async(hwnd, x, y, items);
                }
                Some(0)
            }
            WM_MENU_COMMAND => {
                self.handle_menu_command(hwnd, wparam as usize);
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
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_includes_parallel_sessions_across_both_services() {
        let cfg = PetConfig::default();
        for id in ["oc:ses_a", "oc:ses_b", "dsh-one", "dsh-two"] {
            assert!(accepts_session(cfg.session_id.as_deref(), id));
            assert_eq!(
                accepts_session(Some("source:dsh"), id),
                !id.starts_with(PREFIX)
            );
            assert_eq!(
                accepts_session(Some("source:opencode"), id),
                id.starts_with(PREFIX)
            );
            assert_eq!(accepts_session(Some("oc:ses_a"), id), id == "oc:ses_a");
        }
    }
}
