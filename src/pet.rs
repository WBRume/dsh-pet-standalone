//! 单只桌宠：窗口 + 动画状态机 + 交互 + 渲染。
#![allow(non_snake_case, dead_code)]

use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, POINT, WPARAM},
    UI::HiDpi::GetDpiForWindow,
    UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
    UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, TrackPopupMenu, HMENU, HTCLIENT,
        HTTRANSPARENT, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, TPM_RETURNCMD,
        TPM_RIGHTBUTTON, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_TIMER,
    },
};

use crate::clip::{ClipDecoder, H, W};
use crate::config::PetConfig;
use crate::role::RoleAssets;
use crate::state::{self, Category};
use crate::win32::{PetWindow, FRAME_TIMER};

// 菜单 ID
pub const MID_ACT_BASE: usize = 100;
pub const MID_MOVE_BASE: usize = 150;
pub const MID_CLICK_BASE: usize = 160;
pub const MID_IDLE_BASE: usize = 170;
pub const MID_TURN_BASE: usize = 180;
pub const MID_CORNER: usize = 190;
pub const MID_ONTOP: usize = 191;
pub const MID_NOMOVE: usize = 192;
pub const MID_AUTOSTART: usize = 193;
pub const MID_SETTINGS: usize = 194;
pub const MID_SCALE_BASE: usize = 200;
pub const MID_SPAWN: usize = 300;
pub const MID_QUIT_PET: usize = 301;
pub const MID_ROLE_BASE: usize = 400;
pub const MID_SESSION_AUTO: usize = 900;
pub const MID_SESSION_BASE: usize = 1000;

// 画布包含透明留白。工作区比画布小时居中显示，避免 clamp 的边界颠倒。
fn fit_axis(pos: i32, size: i32, start: i32, end: i32) -> i32 {
    let free = end - start - size;
    if free < 0 {
        start + free / 2
    } else {
        pos.clamp(start, start + free)
    }
}

#[derive(Clone, Debug)]
pub struct SessionMenuEntry {
    pub session_id: String,
    pub label: String,
    pub workspace: Option<String>,
}

#[derive(Clone)]
struct MovePlan {
    start_x: i32,
    target_x: i32,
    y: i32,
    duration_ms: u64,
}

pub struct Pet {
    pub id: usize,
    pub win: PetWindow,
    pub role_id: String,
    pub cats: Category,
    pub clips: HashMap<String, ClipDecoder>,
    pub cur_anim: String,
    pub facing_right: bool,
    pub scale: f64,
    /// 窗口所在显示器 DPI / 96（高分屏适配，跨屏拖动时动态更新）。
    pub dpi_scale: f64,
    pub no_move: bool,
    pub win_topmost: bool,
    pub visible: bool,
    pub render_buf: Vec<u8>,
    pub anim_ended_fired: bool,
    decoded_frame_buf: Vec<u8>,
    event_animation_active: bool,
    random_action_min_seconds: u64,
    random_action_max_seconds: u64,
    next_random_action: Instant,

    press_global: Option<(i32, i32)>,
    grab_offset: Option<(i32, i32)>,
    dragging: bool,
    just_dragged: bool,

    move_plan: Option<MovePlan>,
    move_accum_ms: u64,

    anim_started: Instant,
    last_tick: Instant,
}

/// 从角色素材集构建解码器 + 动态分类。
fn build_from_role(role: &RoleAssets) -> (HashMap<String, ClipDecoder>, Category) {
    let mut clips: HashMap<String, ClipDecoder> = HashMap::new();
    for (name, wm) in &role.videos {
        if let Some(dec) = ClipDecoder::new(wm.clone()) {
            clips.insert(name.clone(), dec);
        }
    }
    // 无子目录（flat，如内置 shenshen）时 folder_files 传 None → 走"无子目录"分类分支
    let folder_files = if role.folder_files.is_empty() {
        None
    } else {
        Some(&role.folder_files)
    };
    let cats = state::build_categories(&role.names, role.manifest.as_ref(), folder_files);
    (clips, cats)
}

impl Pet {
    pub fn new(
        id: usize,
        win: PetWindow,
        role: &Rc<RoleAssets>,
        pc: &PetConfig,
        random_actions: &crate::config::RandomActionConfig,
    ) -> Pet {
        let (clips, cats) = build_from_role(role);
        let dpi = unsafe { GetDpiForWindow(win.hwnd) };
        let dpi_scale = if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 };
        let mut pet = Pet {
            id,
            win,
            role_id: role.id.clone(),
            cats,
            clips,
            cur_anim: String::new(),
            facing_right: pc.facing == "right",
            scale: pc.scale,
            dpi_scale,
            no_move: pc.no_move,
            win_topmost: pc.on_top,
            visible: true,
            render_buf: vec![0u8; W * (H + 30) * 4],
            anim_ended_fired: false,
            decoded_frame_buf: Vec::with_capacity(W * H * 4),
            event_animation_active: false,
            random_action_min_seconds: random_actions.min_seconds,
            random_action_max_seconds: random_actions.max_seconds,
            next_random_action: Instant::now(),
            press_global: None,
            grab_offset: None,
            dragging: false,
            just_dragged: false,
            move_plan: None,
            move_accum_ms: 0,
            anim_started: Instant::now(),
            last_tick: Instant::now(),
        };
        let (w, h) = pet.window_size();
        pet.win.resize(w, h);
        pet.win.set_topmost(pc.on_top);
        let idle = pet.cats.idle.clone().unwrap_or_default();
        pet.switch_anim(&idle);
        pet.schedule_next_random_action();
        pet.win.show();
        pet.win.start_frame_timer(10);
        pet
    }

    /// 切换角色：重建解码器 + 分类，回到待机。
    pub fn apply_role(&mut self, role: &Rc<RoleAssets>) {
        let (clips, cats) = build_from_role(role);
        self.role_id = role.id.clone();
        self.clips = clips;
        self.cats = cats;
        let idle = self.cats.idle.clone().unwrap_or_default();
        self.switch_anim(&idle);
    }

    pub fn window_size(&self) -> (i32, i32) {
        let w = (state::CANVAS_W * self.scale * self.dpi_scale).round() as i32;
        let h = ((state::CANVAS_H + state::PAD) * self.scale * self.dpi_scale).round() as i32;
        (w.max(1), h.max(1))
    }

    /// 高分屏适配：按窗口所在显示器 DPI 重新计算物理尺寸。
    /// 跨屏拖动时每 tick 检测，DPI 变化则按新的比例重绘并保持落地位置。
    fn refresh_dpi(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.win.hwnd) };
        let s = if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 };
        if (s - self.dpi_scale).abs() < 1e-6 {
            return;
        }
        let old_bottom = self.win.get_rect().3;
        self.dpi_scale = s;
        let (wx, wh) = self.window_size();
        self.win.resize(wx, wh);
        self.win.move_to(self.win.get_rect().0, old_bottom - wh + 1);
        self.render_current();
    }

    pub fn switch_anim(&mut self, name: &str) {
        if self.cur_anim == name {
            // 同名动画：若当前 clip 尚未播完则不打断；若已播完（cur 越界）
            // 必须回卷重播，否则会永久定格在最后一帧
            let still_playing = self
                .clips
                .get(&self.cur_anim)
                .map(|c| c.cur < c.frame_count())
                .unwrap_or(false);
            if still_playing {
                return;
            }
        }
        self.cancel_move();
        // 切走时立即释放上一段的 VP9 参考帧，避免每个动作都常驻两组高清帧。
        if let Some(previous) = self.clips.get_mut(&self.cur_anim) {
            previous.seek(0);
        }
        self.cur_anim = name.to_string();
        if let Some(clip) = self.clips.get_mut(&self.cur_anim) {
            clip.seek(0);
        }
        self.anim_ended_fired = false;
        self.decode_next_frame_and_present();
        self.anim_started = Instant::now();
    }

    /// DSH 事件触发的动画。相同的连续 token 事件不会反复把动画倒回首帧。
    pub fn trigger_event_animation(&mut self, name: &str) {
        let animation = if self.clips.contains_key(name) {
            name.to_string()
        } else {
            self.cats.idle.clone().unwrap_or_default()
        };
        if self.event_animation_active && self.cur_anim == animation {
            return;
        }
        self.event_animation_active = true;
        if self.cur_anim == animation {
            if let Some(clip) = self.clips.get_mut(&animation) {
                clip.seek(0);
            }
            self.anim_ended_fired = false;
            self.decode_next_frame_and_present();
            self.anim_started = Instant::now();
        } else {
            self.switch_anim(&animation);
        }
    }

    pub fn set_random_action_interval(&mut self, min_seconds: u64, max_seconds: u64) {
        self.random_action_min_seconds = min_seconds;
        self.random_action_max_seconds = max_seconds.max(min_seconds);
        self.schedule_next_random_action();
    }

    fn schedule_next_random_action(&mut self) {
        let span = self
            .random_action_max_seconds
            .saturating_sub(self.random_action_min_seconds);
        let extra = if span == 0 {
            0
        } else {
            (state::rand_f64() * (span + 1) as f64).floor() as u64
        };
        self.next_random_action =
            Instant::now() + Duration::from_secs(self.random_action_min_seconds + extra);
    }

    pub fn render_current(&mut self) {
        let Some((w, h)) = self
            .clips
            .get(&self.cur_anim)
            .map(|clip| (clip.webm.width as usize, clip.webm.height as usize))
        else {
            return;
        };
        self.present_decoded_frame(w, h);
    }

    fn on_anim_ended(&mut self) {
        let name = self.cur_anim.clone();
        let drag = self.cats.drag.clone().unwrap_or_default();
        if name == drag && self.dragging {
            if let Some(clip) = self.clips.get_mut(&self.cur_anim) {
                clip.seek(0);
            }
            self.anim_ended_fired = false;
            self.decode_next_frame_and_present();
            self.anim_started = Instant::now();
            return;
        }
        if self.event_animation_active {
            self.event_animation_active = false;
            self.switch_anim(&self.cats.idle.clone().unwrap_or_default());
            return;
        }
        if self.cats.turns.contains(&name) {
            self.facing_right = !self.facing_right;
        }
        if name == drag || self.cats.clicks.contains(&name) {
            // 交互动画 → 待机缓冲
            self.switch_anim(&self.cats.idle.clone().unwrap_or_default());
            return;
        }
        if Instant::now() >= self.next_random_action {
            self.schedule_next_random_action();
            if !self.cats.acts.is_empty() {
                let next = state::pick(&self.cats.acts, Some(&name));
                self.switch_anim(&next);
                return;
            }
        }

        // 非随机动作期间保持呼吸、转向和移动；特殊动作只按配置的时间窗触发。
        let roll = state::rand_f64();
        if roll < 0.50 {
            self.switch_anim(&self.cats.idle.clone().unwrap_or_default());
        } else if roll < 0.67 && !self.cats.turns.is_empty() {
            let turn = state::pick(&self.cats.turns, Some(&name));
            self.switch_anim(&turn);
        } else if !self.try_plan_move() {
            self.switch_anim(&self.cats.idle.clone().unwrap_or_default());
        }
    }

    fn try_plan_move(&mut self) -> bool {
        if self.no_move || self.move_plan.is_some() {
            return false;
        }
        let (lx, _ly, rx, _ry) = self.avail_rect();
        let (wx, _) = self.window_size();
        let (x, _, x2, _) = self.win.get_rect();
        let cx = (x + x2) as f64 / 2.0;
        let dir_sign = if self.facing_right { 1.0 } else { -1.0 };
        let distance =
            state::MOVE_MIN_PX + (state::MOVE_MAX_PX - state::MOVE_MIN_PX) * state::rand_f64();
        let target_cx = cx + dir_sign * distance;
        let half_w = wx as f64 / 2.0;
        if target_cx < lx as f64 + state::MOVE_MARGIN + half_w
            || target_cx > rx as f64 - state::MOVE_MARGIN - half_w
        {
            return false;
        }
        if self.cats.moves.is_empty() {
            return false;
        }
        let move_name = state::pick(&self.cats.moves, Some(&self.cur_anim));
        let duration_ms = self
            .clips
            .get(&move_name)
            .map(|c| c.duration_ms())
            .unwrap_or(2400);
        self.switch_anim(&move_name);
        self.move_plan = Some(MovePlan {
            start_x: x,
            target_x: (target_cx - half_w).round() as i32,
            y: self.win.get_rect().1,
            duration_ms,
        });
        self.move_accum_ms = 0;
        true
    }

    pub fn trigger_move(&mut self, name: &str) {
        self.cancel_move();
        if !self.try_plan_move_named(name) {
            self.switch_anim(name);
        }
    }

    fn try_plan_move_named(&mut self, name: &str) -> bool {
        let (lx, _ly, rx, _ry) = self.avail_rect();
        let (wx, _) = self.window_size();
        let (x, _, x2, _) = self.win.get_rect();
        let cx = (x + x2) as f64 / 2.0;
        let dir_sign = if self.facing_right { 1.0 } else { -1.0 };
        let distance =
            state::MOVE_MIN_PX + (state::MOVE_MAX_PX - state::MOVE_MIN_PX) * state::rand_f64();
        let target_cx = cx + dir_sign * distance;
        let half_w = wx as f64 / 2.0;
        if target_cx < lx as f64 + state::MOVE_MARGIN + half_w
            || target_cx > rx as f64 - state::MOVE_MARGIN - half_w
        {
            return false;
        }
        let duration_ms = self
            .clips
            .get(name)
            .map(|c| c.duration_ms())
            .unwrap_or(2400);
        self.switch_anim(name);
        self.move_plan = Some(MovePlan {
            start_x: x,
            target_x: (target_cx - half_w).round() as i32,
            y: self.win.get_rect().1,
            duration_ms,
        });
        self.move_accum_ms = 0;
        true
    }

    fn cancel_move(&mut self) {
        self.move_plan = None;
        self.move_accum_ms = 0;
    }

    pub fn go_corner(&mut self) {
        let (lx, ly, rx, ry) = self.avail_rect();
        let (wx, wh) = self.window_size();
        let x = fit_axis(rx - wx - state::CORNER_MARGIN.round() as i32, wx, lx, rx);
        let y = fit_axis(ry - wh, wh, ly, ry);
        self.win.move_to(x, y);
        // 位置保存由 App 统一处理
    }

    pub fn restore_position(&mut self, pc: &PetConfig) {
        let (lx, ly, rx, ry) = self.avail_rect();
        let (wx, wh) = self.window_size();
        match (pc.rx, pc.ry) {
            (Some(rxv), Some(ryv)) => {
                let x = lx + (rxv * (rx - lx) as f64) as i32 - wx / 2;
                let y = ly + (ryv * (ry - ly) as f64) as i32 - wh / 2;
                let x = fit_axis(x, wx, lx, rx);
                let y = fit_axis(y, wh, ly, ry);
                self.win.move_to(x, y);
            }
            _ => self.go_corner(),
        }
    }

    pub fn save_position(&mut self, pc: &mut PetConfig) {
        let (lx, ly, rx, ry) = self.avail_rect();
        let (x, y, x2, y2) = self.win.get_rect();
        let cx = (x + x2) as f64 / 2.0;
        let cy = (y + y2) as f64 / 2.0;
        if rx > lx && ry > ly {
            pc.rx = Some((cx - lx as f64) / (rx - lx) as f64);
            pc.ry = Some((cy - ly as f64) / (ry - ly) as f64);
        }
        pc.facing = if self.facing_right { "right" } else { "left" }.to_string();
        pc.scale = self.scale;
        pc.on_top = self.win_topmost;
        pc.no_move = self.no_move;
    }

    fn avail_rect(&self) -> (i32, i32, i32, i32) {
        crate::monitor::primary_work_area()
    }

    pub fn change_scale(&mut self, s: f64) {
        if (s - self.scale).abs() < 1e-6 {
            return;
        }
        self.cancel_move();
        let old = self.win.get_rect();
        let (lx, ly, rx, ry) = crate::monitor::work_area_for_rect(old);
        self.scale = s;
        let (wx, wh) = self.window_size();
        let x = fit_axis(old.0 + (old.2 - old.0 - wx) / 2, wx, lx, rx);
        let y = fit_axis(old.3 - wh, wh, ly, ry);
        self.win.resize(wx, wh);
        self.win.move_to(x, y);
        self.render_current();
    }

    pub fn set_no_move(&mut self, on: bool) {
        self.no_move = on;
        if on && self.move_plan.is_some() {
            self.switch_anim(&self.cats.idle.clone().unwrap_or_default());
        }
    }

    pub fn set_topmost(&mut self, on: bool) {
        self.win_topmost = on;
        self.win.set_topmost(on);
    }

    pub fn toggle_visible(&mut self) {
        if self.visible {
            self.win.hide();
            self.visible = false;
        } else {
            self.win.show();
            self.visible = true;
        }
    }

    /// 每 tick（10ms）驱动：DPI 检测 + WebM 时间戳推进帧 + 移动插值。
    fn on_tick(&mut self) {
        self.refresh_dpi();
        let dt = self.last_tick.elapsed();
        self.last_tick = Instant::now();
        let dt_ms = dt.as_millis() as u64;
        if dt_ms == 0 {
            return;
        }

        self.advance_animation_to(self.anim_started.elapsed());

        if let Some(plan) = self.move_plan.clone() {
            self.move_accum_ms += dt_ms;
            let t = self.move_accum_ms as f64 / 1000.0;
            let dur = plan.duration_ms as f64 / 1000.0;
            let (lead, tail) = (state::MOVE_LEAD_SEC, state::MOVE_TAIL_SEC);
            let x = if t <= lead {
                plan.start_x as f64
            } else if t >= dur - tail {
                plan.target_x as f64
            } else {
                let progress = (t - lead) / (dur - lead - tail).max(0.1);
                plan.start_x as f64 + (plan.target_x - plan.start_x) as f64 * progress
            };
            self.win.move_to(x.round() as i32, plan.y);
            if t >= dur - tail {
                self.cancel_move();
            }
        }
    }

    fn advance_animation_to(&mut self, elapsed: Duration) {
        let elapsed_ms = elapsed.as_millis().min(u64::MAX as u128) as u64;
        let anim = self.cur_anim.clone();
        let (next_frame, due_end, frame_count, duration_ms) = match self.clips.get(&anim) {
            Some(clip) => (
                clip.cur,
                clip.webm.due_frame_end(clip.cur, elapsed_ms),
                clip.frame_count(),
                clip.duration_ms(),
            ),
            None => return,
        };

        if due_end > next_frame {
            if let Some(clip) = self.clips.get_mut(&anim) {
                while clip.cur + 1 < due_end {
                    if !clip.discard_next_frame() {
                        break;
                    }
                }
            }
            self.decode_next_frame_and_present();
        }

        let finished = self
            .clips
            .get(&anim)
            .is_some_and(|clip| clip.cur >= frame_count && elapsed_ms >= duration_ms);
        if finished && !self.anim_ended_fired {
            self.anim_ended_fired = true;
            self.on_anim_ended();
        }
    }

    fn decode_next_frame_and_present(&mut self) {
        let anim = self.cur_anim.clone();
        let decoded: Option<(usize, usize)> = self.clips.get_mut(&anim).and_then(|clip| {
            clip.next_frame_into(&mut self.decoded_frame_buf)
                .then_some((clip.webm.width as usize, clip.webm.height as usize))
        });
        if let Some((w, h)) = decoded {
            self.present_decoded_frame(w, h);
        }
    }

    fn present_decoded_frame(&mut self, w: usize, h: usize) {
        if self.decoded_frame_buf.len() < w * h * 4 {
            return;
        }
        let (dw, dh) = self.window_size();
        // 用解码帧的行数换算原画布的留白，保持不同分辨率下的比例。
        // 窗口已按档位和 DPI 缩放，源帧留白保持固定比例，避免放大后裁掉底部。
        let pad = (state::PAD * h as f64 / state::CANVAS_H).round() as usize;
        let required = w * (h + pad) * 4;
        if self.render_buf.len() != required {
            self.render_buf.resize(required, 0);
        }
        let dst_h = self.render_buf.len() / (w * 4);
        let start = pad.min(dst_h) * w * 4;
        let len = (required - start).min(w * h * 4);
        self.render_buf[..start].fill(0);
        self.render_buf[start..start + len].copy_from_slice(&self.decoded_frame_buf[..len]);
        self.render_buf[start + len..].fill(0);
        self.win.resize(dw, dh);
        self.win
            .present(&self.render_buf, w, dst_h, self.facing_right);
    }

    // ---------------- 交互（含 SetCapture 拖拽修复） ----------------
    fn on_lbutton_down(&mut self, lparam: LPARAM) {
        // 捕获鼠标：快速拖拽时鼠标移出窗口仍能收到事件（原版 Qt 自动捕获）
        unsafe { SetCapture(self.win.hwnd) };
        let (cx, cy) = client_pos(lparam);
        let (wx, wy, _, _) = self.win.get_rect();
        let (sx, sy) = (wx + cx, wy + cy);
        self.press_global = Some((sx, sy));
        self.grab_offset = Some((sx - wx, sy - wy));
        self.dragging = false;
        self.cancel_move();
    }

    fn on_mouse_move(&mut self, lparam: LPARAM) {
        let _ = lparam;
        if self.press_global.is_none() {
            return;
        }
        // 用全局光标位置：鼠标可能已移出窗口边界（捕获后），lparam 的 client 坐标不可靠
        let (sx, sy) = cursor_pos();
        if sx == i32::MIN {
            return;
        }
        let (px, py) = self.press_global.unwrap();
        let dx = sx - px;
        let dy = sy - py;
        let dist = ((dx * dx + dy * dy) as f64).sqrt();
        if !self.dragging {
            if dist < state::DRAG_THRESHOLD * self.scale * self.dpi_scale {
                return;
            }
            self.dragging = true;
            self.switch_anim(&self.cats.drag.clone().unwrap_or_default());
        }
        if let Some(off) = self.grab_offset {
            self.win.move_to(sx - off.0, sy - off.1);
        }
    }

    fn on_lbutton_up(&mut self) {
        let was_dragging = self.dragging;
        // 释放鼠标捕获
        unsafe { ReleaseCapture() };
        let (sx, sy) = cursor_pos();
        if was_dragging {
            self.just_dragged = true;
            if let Some(off) = self.grab_offset {
                self.win.move_to(sx - off.0, sy - off.1);
            }
            // 位置保存由 App 在拖拽结束后统一处理
            self.switch_anim(&self.cats.idle.clone().unwrap_or_default());
        } else {
            self.on_click();
        }
        self.dragging = false;
        self.press_global = None;
        self.grab_offset = None;
    }

    fn on_click(&mut self) {
        if self.just_dragged {
            self.just_dragged = false;
            return;
        }
        if self.cats.idle.as_deref() != Some(self.cur_anim.as_str()) {
            return;
        }
        self.cancel_move();
        let c = self.cats.clicks.clone();
        let pick = state::pick(&c, None);
        self.switch_anim(&pick);
    }

    /// 窗口消息处理（App 按 hwnd 分发到这里）。
    pub fn on_wnd_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_NCHITTEST => {
                let x = (lparam & 0xFFFF) as i16 as i32;
                let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
                let (wx, wy, _, _) = self.win.get_rect();
                let hit = self.win.hit_test_alpha(x - wx, y - wy);
                if hit {
                    Some(HTCLIENT as LRESULT)
                } else {
                    Some(HTTRANSPARENT as LRESULT)
                }
            }
            WM_TIMER if (wparam as usize) == FRAME_TIMER => {
                self.on_tick();
                Some(0)
            }
            WM_LBUTTONDOWN => {
                self.on_lbutton_down(lparam);
                Some(0)
            }
            WM_MOUSEMOVE => {
                self.on_mouse_move(lparam);
                Some(0)
            }
            WM_LBUTTONUP => {
                self.on_lbutton_up();
                Some(0)
            }
            _ => None,
        }
    }

    /// 右键菜单。返回选中的菜单命令（0 = 无）。由 App 统一执行。
    pub fn on_context_menu(
        &mut self,
        lparam: LPARAM,
        sessions: &[SessionMenuEntry],
        selected_session_id: Option<&str>,
    ) -> usize {
        let (sx, sy) = if lparam == 0xFFFF_FFFF {
            cursor_pos()
        } else {
            let x = (lparam & 0xFFFF) as i16 as i32;
            let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let (wx, wy, _, _) = self.win.get_rect();
            (wx + x, wy + y)
        };

        let h = unsafe { CreatePopupMenu() };

        let sub_sessions = unsafe { CreatePopupMenu() };
        unsafe {
            AppendMenuW(
                sub_sessions,
                MF_STRING
                    | if selected_session_id.is_none() {
                        MF_CHECKED
                    } else {
                        0
                    },
                MID_SESSION_AUTO,
                wide("自动 · 最近活跃会话"),
            );
            AppendMenuW(sub_sessions, MF_SEPARATOR, 0, std::ptr::null());
        }
        if sessions.is_empty() {
            unsafe {
                AppendMenuW(
                    sub_sessions,
                    MF_STRING | MF_GRAYED,
                    0,
                    wide("暂未发现可监听会话"),
                )
            };
        } else {
            // 先按工作区（cwd）分组，再在每组内按最近更新排序展示。
            let mut groups: Vec<(Option<String>, Vec<(usize, &SessionMenuEntry)>)> = Vec::new();
            for (index, entry) in sessions.iter().enumerate() {
                let key = entry.workspace.clone();
                match groups
                    .iter_mut()
                    .find(|(existing, _)| existing.as_ref() == key.as_ref())
                {
                    Some((_, entries)) => entries.push((index, entry)),
                    None => groups.push((key, vec![(index, entry)])),
                }
            }

            if groups.len() == 1 {
                let (workspace, entries) = groups.remove(0);
                if let Some(path) = workspace.as_deref().filter(|path| !path.trim().is_empty()) {
                    unsafe {
                        AppendMenuW(
                            sub_sessions,
                            MF_STRING | MF_GRAYED,
                            0,
                            wide(&format!(
                                "工作区 · {}",
                                crate::app::truncate_menu_text(path, 40)
                            )),
                        );
                        AppendMenuW(sub_sessions, MF_SEPARATOR, 0, std::ptr::null());
                    };
                }
                append_session_entries_to_menu(sub_sessions, &entries, selected_session_id);
            } else {
                for (workspace, entries) in groups {
                    let sub_workspace = unsafe { CreatePopupMenu() };
                    append_session_entries_to_menu(sub_workspace, &entries, selected_session_id);
                    let label = workspace_label(workspace.as_deref());
                    unsafe {
                        AppendMenuW(
                            sub_sessions,
                            MF_STRING | MF_POPUP,
                            sub_workspace as usize,
                            wide(&label),
                        )
                    };
                }
            }
        }
        unsafe {
            AppendMenuW(
                h,
                MF_STRING | MF_POPUP,
                sub_sessions as usize,
                wide("监听会话"),
            );
            AppendMenuW(h, MF_SEPARATOR, 0, std::ptr::null());
        }

        // 动画·待机（多视频二级菜单）
        if !self.cats.idles.is_empty() {
            let sub_idle = unsafe { CreatePopupMenu() };
            for (i, name) in self.cats.idles.iter().enumerate() {
                unsafe { AppendMenuW(sub_idle, MF_STRING, MID_IDLE_BASE + i, wide(name)) };
            }
            unsafe {
                AppendMenuW(
                    h,
                    MF_STRING | MF_POPUP,
                    sub_idle as usize,
                    wide("动画 · 待机"),
                )
            };
        }
        // 动画·转向（多视频二级菜单）
        if !self.cats.turns.is_empty() {
            let sub_turn = unsafe { CreatePopupMenu() };
            for (i, name) in self.cats.turns.iter().enumerate() {
                unsafe { AppendMenuW(sub_turn, MF_STRING, MID_TURN_BASE + i, wide(name)) };
            }
            unsafe {
                AppendMenuW(
                    h,
                    MF_STRING | MF_POPUP,
                    sub_turn as usize,
                    wide("动画 · 转向"),
                )
            };
        }
        // 动画·移动
        if !self.cats.moves.is_empty() {
            let sub_move = unsafe { CreatePopupMenu() };
            for (i, name) in self.cats.moves.iter().enumerate() {
                unsafe { AppendMenuW(sub_move, MF_STRING, MID_MOVE_BASE + i, wide(name)) };
            }
            unsafe {
                AppendMenuW(
                    h,
                    MF_STRING | MF_POPUP,
                    sub_move as usize,
                    wide("动画 · 移动"),
                )
            };
        }
        // 动画·点击回应
        if !self.cats.clicks.is_empty() {
            let sub_click = unsafe { CreatePopupMenu() };
            for (i, name) in self.cats.clicks.iter().enumerate() {
                unsafe { AppendMenuW(sub_click, MF_STRING, MID_CLICK_BASE + i, wide(name)) };
            }
            unsafe {
                AppendMenuW(
                    h,
                    MF_STRING | MF_POPUP,
                    sub_click as usize,
                    wide("动画 · 点击回应"),
                )
            };
        }
        // 动画·随机动作
        if !self.cats.acts.is_empty() {
            let sub_acts = unsafe { CreatePopupMenu() };
            for (i, name) in self.cats.acts.iter().enumerate() {
                unsafe { AppendMenuW(sub_acts, MF_STRING, MID_ACT_BASE + i, wide(name)) };
            }
            unsafe {
                AppendMenuW(
                    h,
                    MF_STRING | MF_POPUP,
                    sub_acts as usize,
                    wide("动画 · 随机动作"),
                )
            };
        }

        // 切换角色（多角色时显示）
        let chars = crate::role::list_characters();
        if chars.len() > 1 {
            let sub_role = unsafe { CreatePopupMenu() };
            for (i, cid) in chars.iter().enumerate() {
                let checked = self.role_id == *cid;
                unsafe {
                    AppendMenuW(
                        sub_role,
                        if checked {
                            MF_STRING | MF_CHECKED
                        } else {
                            MF_STRING
                        },
                        MID_ROLE_BASE + i,
                        wide(cid),
                    )
                };
            }
            unsafe {
                AppendMenuW(h, MF_STRING | MF_POPUP, sub_role as usize, wide("切换角色"))
            };
        }

        unsafe { AppendMenuW(h, MF_SEPARATOR, 0, std::ptr::null()) };
        unsafe { AppendMenuW(h, MF_STRING, MID_CORNER, wide("回到右下角")) };
        unsafe {
            AppendMenuW(
                h,
                if self.win_topmost {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                },
                MID_ONTOP,
                wide("窗口置顶"),
            )
        };
        unsafe {
            AppendMenuW(
                h,
                if self.no_move {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                },
                MID_NOMOVE,
                wide("不移动"),
            )
        };
        let auto = crate::autostart::is_enabled();
        unsafe {
            AppendMenuW(
                h,
                if auto {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                },
                MID_AUTOSTART,
                wide("开机自启"),
            )
        };
        unsafe { AppendMenuW(h, MF_STRING, MID_SETTINGS, wide("设置…")) };
        let sub_scale = unsafe { CreatePopupMenu() };
        for (i, s) in state::SCALE_STEPS.iter().enumerate() {
            // 百分比相对 640×360 逻辑画布，物理像素随 DPI 变化。
            let pct = (s * 100.0).round() as i32;
            let checked = (self.scale - s).abs() < 0.02;
            unsafe {
                AppendMenuW(
                    sub_scale,
                    if checked {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    },
                    MID_SCALE_BASE + i,
                    wide(&format!("{}%", pct)),
                )
            };
        }
        unsafe { AppendMenuW(h, MF_STRING | MF_POPUP, sub_scale as usize, wide("大小")) };
        unsafe { AppendMenuW(h, MF_SEPARATOR, 0, std::ptr::null()) };
        unsafe { AppendMenuW(h, MF_STRING, MID_SPAWN, wide("生成新桌宠")) };
        unsafe { AppendMenuW(h, MF_STRING, MID_QUIT_PET, wide("删除此桌宠")) };

        let cmd = unsafe {
            TrackPopupMenu(
                h,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                sx,
                sy,
                0,
                self.win.hwnd,
                std::ptr::null(),
            )
        };
        unsafe { DestroyMenu(h) };

        cmd as usize
    }

    /// 执行宠物自身的命令（动画/位置/大小/置顶/不移动）。全局命令（角色切换/生成/删除）由 App 处理。
    pub fn apply_command(&mut self, id: usize) {
        match id {
            MID_CORNER => self.go_corner(),
            MID_ONTOP => {
                let on = !self.win_topmost;
                self.set_topmost(on);
            }
            MID_NOMOVE => {
                let on = !self.no_move;
                self.set_no_move(on);
            }
            _ => {
                // 各子菜单区间必须互不重叠，否则后面的分支会被前面的吞掉
                if id >= MID_ACT_BASE && id < MID_ACT_BASE + 50 {
                    let i = id - MID_ACT_BASE;
                    if i < self.cats.acts.len() {
                        self.switch_anim(&self.cats.acts[i].clone());
                    }
                } else if id >= MID_MOVE_BASE && id < MID_MOVE_BASE + 10 {
                    let i = id - MID_MOVE_BASE;
                    if i < self.cats.moves.len() {
                        self.trigger_move(&self.cats.moves[i].clone());
                    }
                } else if id >= MID_CLICK_BASE && id < MID_CLICK_BASE + 10 {
                    let i = id - MID_CLICK_BASE;
                    if i < self.cats.clicks.len() {
                        self.switch_anim(&self.cats.clicks[i].clone());
                    }
                } else if id >= MID_IDLE_BASE && id < MID_IDLE_BASE + 10 {
                    let i = id - MID_IDLE_BASE;
                    if i < self.cats.idles.len() {
                        self.switch_anim(&self.cats.idles[i].clone());
                    }
                } else if id >= MID_TURN_BASE && id < MID_TURN_BASE + 10 {
                    let i = id - MID_TURN_BASE;
                    if i < self.cats.turns.len() {
                        self.switch_anim(&self.cats.turns[i].clone());
                    }
                } else if (MID_SCALE_BASE..MID_SCALE_BASE + state::SCALE_STEPS.len()).contains(&id) {
                    self.change_scale(state::SCALE_STEPS[id - MID_SCALE_BASE]);
                }
            }
        }
    }
}

fn append_session_entry(
    menu: HMENU,
    entry: &SessionMenuEntry,
    index: usize,
    selected_session_id: Option<&str>,
) {
    let checked = selected_session_id == Some(entry.session_id.as_str());
    unsafe {
        AppendMenuW(
            menu,
            MF_STRING | if checked { MF_CHECKED } else { 0 },
            MID_SESSION_BASE + index,
            wide(&entry.label),
        )
    };
}

fn workspace_label(workspace: Option<&str>) -> String {
    match workspace {
        Some(path) if !path.trim().is_empty() => format!(
            "工作区 · {}",
            crate::app::truncate_menu_text(path.trim(), 40)
        ),
        _ => "未指定工作区".to_string(),
    }
}

fn append_session_entries_to_menu(
    menu: HMENU,
    entries: &[(usize, &SessionMenuEntry)],
    selected_session_id: Option<&str>,
) {
    let direct_count = entries.len().min(12);
    for (index, entry) in entries.iter().take(direct_count) {
        append_session_entry(menu, entry, *index, selected_session_id);
    }
    for (group, chunk) in entries[direct_count..].chunks(18).enumerate() {
        let more = unsafe { CreatePopupMenu() };
        for (index, entry) in chunk.iter() {
            append_session_entry(more, entry, *index, selected_session_id);
        }
        let label = if entries.len() - direct_count <= 18 {
            "更多会话…".to_string()
        } else {
            format!("更多会话 {}", group + 1)
        };
        unsafe { AppendMenuW(menu, MF_STRING | MF_POPUP, more as usize, wide(&label)) };
    }
}

fn client_pos(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as i16 as i32;
    let y = ((lparam >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn cursor_pos() -> (i32, i32) {
    let mut p: POINT = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetCursorPos(&mut p) };
    if ok != 0 {
        (p.x, p.y)
    } else {
        (i32::MIN, i32::MIN)
    }
}

fn wide(s: &str) -> *const u16 {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    let ptr = v.as_ptr();
    std::mem::forget(v);
    ptr
}

#[cfg(test)]
mod tests {
    use super::fit_axis;

    #[test]
    fn large_scale_fits_work_area_or_centers_oversized_canvas() {
        assert_eq!(fit_axis(1256, 1280, 0, 1920), 640);
        assert_eq!(fit_axis(-1600, 1280, -1920, 0), -1600);
        assert_eq!(fit_axis(0, 780, 0, 720), -30);
        assert_eq!(fit_axis(0, 1280, -1024, 0), -1152);
    }
}
