//! `%APPDATA%/dsh-pet-standalone/config.json` 持久化。
//! 位置、DSH 会话绑定、事件动画映射与随机动作间隔统一存储。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;

pub const CONFIG_VERSION: u32 = 4;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct PetConfig {
    pub rx: Option<f64>,
    pub ry: Option<f64>,
    pub facing: String,
    pub scale: f64,
    pub on_top: bool,
    pub no_move: bool,
    /// None 同时监听所有会话。source:* 按服务筛选，其他值绑定指定会话。
    pub session_id: Option<String>,
}

impl Default for PetConfig {
    fn default() -> Self {
        Self {
            rx: None,
            ry: None,
            facing: "left".to_string(),
            scale: crate::state::DEFAULT_SCALE,
            on_top: true,
            no_move: false,
            session_id: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct DshConfig {
    pub enabled: bool,
    /// DSH Web 服务监听地址，格式为 `host:port`。
    pub address: String,
    /// DSH Web 进程令牌（`dsh web` 启动输出的 URL 中 `token=` 参数）。
    /// Web 认证开启时必填；换取的会话 Cookie 在 DSH 重启后依然有效。
    pub web_token: Option<String>,
}

impl Default for DshConfig {
    fn default() -> Self {
        Self {
            address: "127.0.0.1:3080".to_string(),
            enabled: true,
            web_token: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct EventMappings {
    pub task_started: String,
    pub task_completed: String,
    pub question_pending: String,
    pub approval_pending: String,
    pub agent_error: String,
    pub background_job_completed: String,
}

impl EventMappings {
    pub fn animation_for(&self, event: &str) -> Option<&str> {
        match event {
            "task_started" => Some(&self.task_started),
            "task_completed" => Some(&self.task_completed),
            "question_pending" => Some(&self.question_pending),
            "approval_pending" => Some(&self.approval_pending),
            "agent_error" => Some(&self.agent_error),
            "background_job_completed" => Some(&self.background_job_completed),
            _ => None,
        }
    }
}

impl Default for EventMappings {
    fn default() -> Self {
        Self {
            task_started: "深度思考碎碎念".to_string(),
            task_completed: "点击回应 - 开心跃动".to_string(),
            question_pending: "东张西望".to_string(),
            approval_pending: "东张西望".to_string(),
            agent_error: "被吓一跳（炸毛）".to_string(),
            background_job_completed: "轻快记录".to_string(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct RandomActionConfig {
    pub min_seconds: u64,
    pub max_seconds: u64,
}

impl Default for RandomActionConfig {
    fn default() -> Self {
        Self {
            min_seconds: 45,
            max_seconds: 120,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub dir: PathBuf,
    pub pets: Vec<PetConfig>,
    pub character: String,
    pub dsh: DshConfig,
    pub event_mappings: EventMappings,
    pub random_actions: RandomActionConfig,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
struct ConfigFile {
    version: u32,
    pets: Vec<PetConfig>,
    character: String,
    dsh: DshConfig,
    event_mappings: EventMappings,
    random_actions: RandomActionConfig,
    /// v2 used a URL string instead of the structured DSH section.
    #[serde(skip_serializing_if = "Option::is_none")]
    dsh_url: Option<String>,
    /// v2 used DSH protocol event names as mapping keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    event_animations: Option<HashMap<String, String>>,
}

impl Default for ConfigFile {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            pets: vec![PetConfig::default()],
            character: crate::state::DEFAULT_CHARACTER.to_string(),
            dsh: DshConfig::default(),
            event_mappings: EventMappings::default(),
            random_actions: RandomActionConfig::default(),
            dsh_url: None,
            event_animations: None,
        }
    }
}

impl ConfigFile {
    fn migrate_legacy(&mut self) {
        if let Some(url) = self.dsh_url.take() {
            let address = url
                .trim()
                .trim_end_matches('/')
                .strip_prefix("http://")
                .or_else(|| url.trim().trim_end_matches('/').strip_prefix("ws://"))
                .unwrap_or(url.trim().trim_end_matches('/'));
            if !address.is_empty() {
                self.dsh.address = address.to_string();
            }
        }

        let Some(legacy) = self.event_animations.take() else {
            return;
        };
        apply_legacy_mapping(
            &legacy,
            &["task_start"],
            &mut self.event_mappings.task_started,
        );
        apply_legacy_mapping(
            &legacy,
            &["task_complete", "turn_end"],
            &mut self.event_mappings.task_completed,
        );
        apply_legacy_mapping(
            &legacy,
            &["question_requested"],
            &mut self.event_mappings.question_pending,
        );
        apply_legacy_mapping(
            &legacy,
            &["approval_requested"],
            &mut self.event_mappings.approval_pending,
        );
        apply_legacy_mapping(
            &legacy,
            &["agent_error"],
            &mut self.event_mappings.agent_error,
        );
        apply_legacy_mapping(
            &legacy,
            &["job_completed"],
            &mut self.event_mappings.background_job_completed,
        );
    }
}

fn apply_legacy_mapping(legacy: &HashMap<String, String>, keys: &[&str], target: &mut String) {
    if let Some(value) = keys
        .iter()
        .find_map(|key| legacy.get(*key))
        .filter(|value| !value.trim().is_empty())
    {
        *target = value.clone();
    }
}

impl Config {
    pub fn load() -> Self {
        Self::load_from_dir(config_dir())
    }

    fn load_from_dir(dir: PathBuf) -> Self {
        let mut file = fs::read_to_string(dir.join("config.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<ConfigFile>(&text).ok())
            .unwrap_or_default();
        file.migrate_legacy();
        let mut cfg = Self {
            dir,
            pets: file.pets,
            character: file.character,
            dsh: file.dsh,
            event_mappings: file.event_mappings,
            random_actions: file.random_actions,
        };
        cfg.sanitize();
        cfg
    }

    fn sanitize(&mut self) {
        if self.pets.is_empty() {
            self.pets.push(PetConfig::default());
        }
        for pet in &mut self.pets {
            if !pet.scale.is_finite() || pet.scale <= 0.0 {
                pet.scale = PetConfig::default().scale;
            } else {
                pet.scale = pet.scale.min(crate::state::MAX_SCALE);
            }
            if pet.facing != "left" && pet.facing != "right" {
                pet.facing = "left".to_string();
            }
            if pet
                .session_id
                .as_ref()
                .is_some_and(|value| value.trim().is_empty())
            {
                pet.session_id = None;
            }
        }
        if self.character.trim().is_empty() {
            self.character = crate::state::DEFAULT_CHARACTER.to_string();
        }
        self.random_actions.min_seconds = self.random_actions.min_seconds.clamp(5, 86_400);
        self.random_actions.max_seconds = self.random_actions.max_seconds.clamp(5, 86_400);
        if self.random_actions.max_seconds < self.random_actions.min_seconds {
            self.random_actions.max_seconds = self.random_actions.min_seconds;
        }
        if self.dsh.address.trim().is_empty() {
            self.dsh = DshConfig::default();
        }
        if self.dsh.web_token.as_ref().is_some_and(|value| value.trim().is_empty()) {
            self.dsh.web_token = None;
        }
    }

    pub fn save(&self) {
        let _ = fs::create_dir_all(&self.dir);
        let file = ConfigFile {
            version: CONFIG_VERSION,
            pets: self.pets.clone(),
            character: self.character.clone(),
            dsh: self.dsh.clone(),
            event_mappings: self.event_mappings.clone(),
            random_actions: self.random_actions.clone(),
            dsh_url: None,
            event_animations: None,
        };
        if let Ok(text) = serde_json::to_string_pretty(&file) {
            let _ = fs::write(self.dir.join("config.json"), format!("{text}\n"));
        }
    }
}

pub fn config_dir() -> PathBuf {
    env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            env::var("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("."))
        })
        .join("dsh-pet-standalone")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_defaults_and_saved_choices() {
        let pet: PetConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(pet.scale, 0.85);
        assert_eq!(crate::state::SCALE_STEPS, [0.5, 0.72, 0.85, 1.0, 1.25, 1.5, 1.75, 2.0]);
        for scale in crate::state::SCALE_STEPS {
            let saved = format!(r#"{{"scale":{scale}}}"#);
            assert_eq!(serde_json::from_str::<PetConfig>(&saved).unwrap().scale, scale);
        }
    }

    #[test]
    fn legacy_pet_config_gains_dsh_defaults() {
        let file: ConfigFile = serde_json::from_str(
            r#"{"version":2,"pets":[{"facing":"right","scale":0.5,"on_top":false,"no_move":true}]}"#,
        )
        .expect("legacy config parses");
        assert_eq!(file.dsh.address, "127.0.0.1:3080");
        assert_eq!(file.dsh.web_token, None);
        assert_eq!(file.pets[0].session_id, None);
        assert_eq!(file.event_mappings.task_started, "深度思考碎碎念");
    }

    #[test]
    fn v2_dsh_fields_are_migrated_without_losing_mappings() {
        let mut file: ConfigFile = serde_json::from_str(
            r#"{
                "version":2,
                "dsh_url":"http://127.0.0.1:4080/",
                "event_animations":{
                    "task_start":"思考",
                    "task_complete":"开心",
                    "assistant_chunk":"旧版高频事件",
                    "tool_call":"旧版工具事件"
                },
                "pets":[]
            }"#,
        )
        .expect("v2 config parses");
        file.migrate_legacy();
        assert_eq!(file.dsh.address, "127.0.0.1:4080");
        assert_eq!(file.event_mappings.task_started, "思考");
        assert_eq!(file.event_mappings.task_completed, "开心");
        assert_eq!(file.event_mappings.agent_error, "被吓一跳（炸毛）");
    }

    #[test]
    fn mapping_names_are_stable() {
        let mappings = EventMappings::default();
        assert_eq!(
            mappings.animation_for("task_started"),
            Some("深度思考碎碎念")
        );
        assert_eq!(mappings.animation_for("approval_pending"), Some("东张西望"));
        assert_eq!(mappings.animation_for("token_output"), None);
        assert_eq!(mappings.animation_for("tool_call"), None);
        assert_eq!(mappings.animation_for("unknown"), None);
    }
}
