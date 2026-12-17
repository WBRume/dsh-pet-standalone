//! 网络线程、Tauri 命令线程与原生 Win32 UI 线程之间的消息桥。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc::Sender, Arc, Mutex};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::config::{EventMappings, RandomActionConfig};

pub const WM_DSH_EVENT: u32 = 0x0400 + 101;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PetSessionBinding {
    pub pet_id: usize,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SettingsUpdate {
    pub dsh_enabled: bool,
    pub address: String,
    pub web_token: Option<String>,
    pub pet_sessions: Vec<PetSessionBinding>,
    pub event_mappings: EventMappings,
    pub random_actions: RandomActionConfig,
}

#[derive(Clone, Debug)]
pub enum AppCommand {
    OpenCode {
        generation: u64,
        event: crate::opencode::Event,
    },
    DshFrame {
        generation: u64,
        stream: &'static str,
        envelope: Value,
    },
    Sessions {
        generation: u64,
        sessions: Vec<crate::dsh::SessionSummary>,
    },
    ApplySettings(SettingsUpdate),
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DshStatus {
    pub running: usize,
    pub address: String,
    pub mux_connected: bool,
    pub host_connected: bool,
    pub session_count: usize,
    pub last_event: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub struct SharedBridge {
    pub oc: crate::opencode::Controller,
    tx: Sender<AppCommand>,
    wake_hwnd: Arc<AtomicIsize>,
    generation: Arc<AtomicU64>,
    session_refresh_epoch: Arc<AtomicU64>,
    status: Arc<Mutex<DshStatus>>,
}

impl SharedBridge {
    pub fn new(tx: Sender<AppCommand>) -> Self {
        Self {
            tx,
            oc: Default::default(),
            wake_hwnd: Arc::new(AtomicIsize::new(0)),
            generation: Arc::new(AtomicU64::new(0)),
            session_refresh_epoch: Arc::new(AtomicU64::new(0)),
            status: Arc::new(Mutex::new(DshStatus::default())),
        }
    }

    pub fn set_wake_hwnd(&self, hwnd: windows_sys::Win32::Foundation::HWND) {
        self.wake_hwnd.store(hwnd as isize, Ordering::Release);
    }

    pub fn begin_generation(&self, address: &str) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut status) = self.status.lock() {
            *status = DshStatus {
                address: address.to_string(),
                ..DshStatus::default()
            };
        }
        generation
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation() == generation
    }

    /// 通知会话列表线程跳过当前等待，立即重新拉取。
    pub fn request_session_refresh(&self) {
        self.session_refresh_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub fn session_refresh_epoch(&self) -> u64 {
        self.session_refresh_epoch.load(Ordering::Acquire)
    }

    pub fn status(&self) -> DshStatus {
        self.status
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default()
    }

    pub fn mark_connected(&self, generation: u64, stream: &str) {
        if !self.is_current(generation) {
            return;
        }
        if let Ok(mut status) = self.status.lock() {
            if stream == "mux" {
                status.mux_connected = true;
            } else if stream == "host" {
                status.host_connected = true;
            }
            status.last_error = None;
        }
    }

    pub fn mark_disconnected(&self, generation: u64, stream: &str, error: String) {
        if !self.is_current(generation) {
            return;
        }
        if let Ok(mut status) = self.status.lock() {
            if stream == "mux" {
                status.mux_connected = false;
                status.host_connected = false;
            } else if stream == "host" {
                status.host_connected = false;
            }
            status.last_error = Some(error);
        }
    }

    pub fn mark_sessions(&self, generation: u64, count: usize, running: usize) {
        if !self.is_current(generation) {
            return;
        }
        if let Ok(mut status) = self.status.lock() {
            status.session_count = count;
            status.running = running;
        }
    }

    pub fn mark_event(&self, generation: u64, event: &str) {
        if !self.is_current(generation) {
            return;
        }
        if let Ok(mut status) = self.status.lock() {
            status.last_event = Some(event.to_string());
        }
    }

    pub fn send(&self, command: AppCommand) {
        if self.tx.send(command).is_ok() {
            self.wake();
        }
    }

    pub fn wake(&self) {
        let hwnd = self.wake_hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as _, WM_DSH_EVENT, 0, 0);
            }
        }
    }
}
