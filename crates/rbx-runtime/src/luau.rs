//! Sandboxed Luau execution with hard memory/instruction/log ceilings and a
//! deterministic, Luau-side `task` scheduler driven by `step_tasks(dt)`.
//!
//! This embeds Roblox's open-source Luau dialect (`mlua` vendored Luau), NOT
//! Roblox's proprietary engine services or precompiled CoreScript environment.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use mlua::thread::ThreadStatus;
use mlua::{
    AnyUserData, Function, Lua, LuaOptions, MetaMethod, MultiValue, RegistryKey,
    Result as MluaResult, StdLib, Table, UserData, UserDataFields, UserDataMethods, Value, VmState,
};
use serde::{Deserialize, Serialize};

use crate::device::{DeviceProfile, DeviceTier};
use crate::{Result, RuntimeError};

const INTERRUPT_QUANTUM: i64 = 64;
const MAX_MESSAGE_CHARS: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LuauBudget {
    pub max_source_bytes: usize,
    pub max_instructions_per_call: u64,
    pub max_memory_bytes: usize,
    pub max_log_entries: usize,
    pub max_log_bytes: usize,
    pub max_live_tasks: usize,
    pub max_resumes_per_step: usize,
}

impl Default for LuauBudget {
    fn default() -> Self {
        Self {
            max_source_bytes: 256 * 1024,
            max_instructions_per_call: 100_000,
            max_memory_bytes: 16 * 1024 * 1024,
            max_log_entries: 64,
            max_log_bytes: 8 * 1024,
            max_live_tasks: 64,
            max_resumes_per_step: 128,
        }
    }
}

impl LuauBudget {
    pub fn for_device(device: &DeviceProfile) -> Self {
        match device.tier {
            DeviceTier::Legacy2Gb => Self {
                max_instructions_per_call: 60_000,
                max_memory_bytes: 12 * 1024 * 1024,
                max_live_tasks: 64,
                max_resumes_per_step: 96,
                ..Self::default()
            },
            DeviceTier::Low3Gb => Self {
                max_instructions_per_call: 100_000,
                max_memory_bytes: 20 * 1024 * 1024,
                ..Self::default()
            },
            DeviceTier::Mid4Gb | DeviceTier::Modern => Self {
                max_instructions_per_call: 250_000,
                max_memory_bytes: 32 * 1024 * 1024,
                max_live_tasks: 256,
                max_resumes_per_step: 256,
                ..Self::default()
            },
        }
    }

    pub fn validate(self) -> Result<Self> {
        if self.max_source_bytes == 0
            || self.max_instructions_per_call < INTERRUPT_QUANTUM as u64
            || self.max_memory_bytes < 256 * 1024
            || self.max_log_entries == 0
            || self.max_log_bytes == 0
            || self.max_live_tasks == 0
            || self.max_resumes_per_step == 0
        {
            return Err(RuntimeError::LuauBudget(format!("{self:?}")));
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub level: String,
    pub text: String,
}

#[derive(Debug, Default)]
struct LogState {
    lines: Vec<LogLine>,
    bytes: usize,
    truncated: bool,
}

impl LogState {
    fn push(&mut self, level: &str, text: String, budget: &LuauBudget) {
        let text = truncate_chars(&text, MAX_MESSAGE_CHARS);
        let cost = text.len() + level.len();
        if self.lines.len() >= budget.max_log_entries
            || self.bytes.saturating_add(cost) > budget.max_log_bytes
        {
            self.truncated = true;
            return;
        }
        self.bytes += cost;
        self.lines.push(LogLine {
            level: level.to_owned(),
            text,
        });
    }

    fn drain(&mut self) -> (Vec<LogLine>, bool) {
        let lines = std::mem::take(&mut self.lines);
        let truncated = std::mem::replace(&mut self.truncated, false);
        self.bytes = 0;
        (lines, truncated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyntaxReport {
    pub name: String,
    pub bytes: usize,
    pub bytecode_like_input: bool,
    pub compiled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkOutcome {
    pub name: String,
    pub ok: bool,
    pub returned: Option<String>,
    pub error: Option<String>,
    pub logs: Vec<LogLine>,
    pub logs_truncated: bool,
    pub task_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskStepSummary {
    pub ran: usize,
    pub finished: usize,
    pub waiting: usize,
    pub clock_seconds: f64,
    pub error_count: usize,
    pub new_errors: Vec<String>,
    pub logs: Vec<LogLine>,
    pub logs_truncated: bool,
}

struct TaskBridge {
    pop: RegistryKey,
    requeue: RegistryKey,
    counts: RegistryKey,
    record_error: RegistryKey,
    drain: RegistryKey,
}

pub struct LuauRuntime {
    budget: LuauBudget,
    lua: Lua,
    bridge: TaskBridge,
    remaining: Arc<AtomicI64>,
    logs: Arc<Mutex<LogState>>,
    last_waiting: usize,
    total_errors: usize,
}

impl std::fmt::Debug for LuauRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauRuntime")
            .field("budget", &self.budget)
            .field("last_waiting", &self.last_waiting)
            .finish_non_exhaustive()
    }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn clean_name(name: &str) -> String {
    let filtered: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    if filtered.is_empty() {
        "chunk".into()
    } else {
        filtered
    }
}

fn clean_error(err: &mlua::Error) -> String {
    let raw = err.to_string();
    let first_useful = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join(" | ");
    let filtered: String = first_useful
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    truncate_chars(&filtered, MAX_MESSAGE_CHARS)
}

fn format_value(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Boolean(b) => b.to_string(),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) if n.is_finite() => format!("{n}"),
        Value::Number(_) => "non-finite number".into(),
        Value::Vector(v) => format!("{}, {}, {}", v.x(), v.y(), v.z()),
        Value::String(s) => match s.to_str() {
            Ok(t) => format!("{:?}", truncate_chars(&t, 128)),
            Err(_) => format!("<binary string {} B>", s.as_bytes().len()),
        },
        Value::UserData(u) => {
            if let Ok(v) = u.borrow::<RbVec3>() {
                return format!("Vector3({}, {}, {})", v.0[0], v.0[1], v.0[2]);
            }
            if let Ok(c) = u.borrow::<RbColor3>() {
                return format!("Color3({}, {}, {})", c.0[0], c.0[1], c.0[2]);
            }
            if let Ok(cf) = u.borrow::<RbCFrame>() {
                return format!("CFrame({}, {}, {})", cf.pos.0[0], cf.pos.0[1], cf.pos.0[2]);
            }
            "<userdata>".into()
        }
        Value::Table(_) => "<table>".into(),
        Value::Function(_) => "<function>".into(),
        Value::Thread(_) => "<thread>".into(),
        Value::Buffer(b) => format!("<buffer {} B>", b.len()),
        Value::LightUserData(_) => "<lightuserdata>".into(),
        Value::Error(_) => "<error>".into(),
        Value::Other(_) => "<other>".into(),
    }
}

fn values_to_text(args: &MultiValue) -> String {
    // Use Display-style primitives without invoking arbitrary __tostring metamethods.
    args.iter()
        .map(|v| match v {
            Value::String(s) => s
                .to_str()
                .map(|t| t.to_string())
                .unwrap_or_else(|_| format!("<binary {} B>", s.as_bytes().len())),
            other => format_value(other),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------- Roblox-style math userdata ----------

#[derive(Debug, Clone, Copy)]
struct RbVec3([f32; 3]);

impl RbVec3 {
    fn finite(v: [f32; 3]) -> [f32; 3] {
        v.map(|x| if x.is_finite() { x } else { 0.0 })
    }

    fn dot(self, o: Self) -> f32 {
        self.0[0] * o.0[0] + self.0[1] * o.0[1] + self.0[2] * o.0[2]
    }

    fn cross(self, o: Self) -> Self {
        Self([
            self.0[1] * o.0[2] - self.0[2] * o.0[1],
            self.0[2] * o.0[0] - self.0[0] * o.0[2],
            self.0[0] * o.0[1] - self.0[1] * o.0[0],
        ])
    }

    fn magnitude(self) -> f32 {
        self.dot(self).sqrt()
    }

    fn unit(self) -> Self {
        let m = self.magnitude();
        if m > 1e-6 && m.is_finite() {
            Self([self.0[0] / m, self.0[1] / m, self.0[2] / m])
        } else {
            Self([0.0; 3])
        }
    }

    fn neg(self) -> Self {
        Self([-self.0[0], -self.0[1], -self.0[2]])
    }

    fn add(self, o: Self) -> Self {
        Self([self.0[0] + o.0[0], self.0[1] + o.0[1], self.0[2] + o.0[2]])
    }

    fn scale(self, k: f32) -> Self {
        Self([self.0[0] * k, self.0[1] * k, self.0[2] * k])
    }

    fn from_value(v: &Value) -> MluaResult<Self> {
        match v {
            Value::UserData(u) => Ok(*u.borrow::<Self>()?),
            Value::Vector(v) => Ok(Self([v.x(), v.y(), v.z()])),
            _ => Err(mlua::Error::RuntimeError("expected Vector3".into())),
        }
    }
}

impl UserData for RbVec3 {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("X", |_, v| Ok(v.0[0]));
        fields.add_field_method_get("Y", |_, v| Ok(v.0[1]));
        fields.add_field_method_get("Z", |_, v| Ok(v.0[2]));
        fields.add_field_method_get("Magnitude", |_, v| Ok(v.magnitude()));
        fields.add_field_method_get("Unit", |_, v| Ok(v.unit()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("Dot", |_, a, other: Value| {
            Ok(a.dot(Self::from_value(&other)?))
        });
        methods.add_method("Cross", |_, a, other: Value| {
            Ok(a.cross(Self::from_value(&other)?))
        });
        methods.add_method("Lerp", |_, a, (other, alpha): (Value, f32)| {
            let b = Self::from_value(&other)?;
            let t = if alpha.is_finite() { alpha } else { 0.0 };
            Ok(a.add(b.add(a.neg()).scale(t)))
        });
        methods.add_method("FuzzyEq", |_, a, (other, eps): (Value, Option<f32>)| {
            let b = Self::from_value(&other)?;
            let e = eps.unwrap_or(1e-5).abs();
            Ok((0..3).all(|i| (a.0[i] - b.0[i]).abs() <= e))
        });
        methods.add_meta_method(MetaMethod::Add, |_, a, rhs: Value| {
            Ok(a.add(Self::from_value(&rhs)?))
        });
        methods.add_meta_method(MetaMethod::Sub, |_, a, rhs: Value| {
            Ok(a.add(Self::from_value(&rhs)?.neg()))
        });
        methods.add_meta_method(MetaMethod::Unm, |_, a, ()| Ok(a.neg()));
        methods.add_meta_method(MetaMethod::Mul, |_, a, rhs: Value| match rhs {
            Value::Number(k) => Ok(a.scale(k as f32)),
            Value::Integer(k) => Ok(a.scale(k as f32)),
            ref v => {
                let b = Self::from_value(v)?;
                Ok(Self([a.0[0] * b.0[0], a.0[1] * b.0[1], a.0[2] * b.0[2]]))
            }
        });
        methods.add_meta_method(MetaMethod::Div, |_, a, rhs: Value| match rhs {
            Value::Number(k) if k != 0.0 && k.is_finite() => Ok(a.scale(1.0 / k as f32)),
            Value::Integer(k) if k != 0 => Ok(a.scale(1.0 / k as f32)),
            _ => Err(mlua::Error::RuntimeError(
                "Vector3 division expects non-zero number".into(),
            )),
        });
        methods.add_meta_method(MetaMethod::ToString, |_, a, ()| {
            Ok(format!("{}, {}, {}", a.0[0], a.0[1], a.0[2]))
        });
    }
}

#[derive(Debug, Clone, Copy)]
struct RbColor3([f32; 3]);

impl RbColor3 {
    fn clamp(v: [f32; 3]) -> Self {
        Self(v.map(|x| {
            if x.is_finite() {
                x.clamp(0.0, 1.0)
            } else {
                0.0
            }
        }))
    }

    fn to_hsv(self) -> (f32, f32, f32) {
        let [r, g, b] = self.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        let h = if d <= 1e-7 {
            0.0
        } else if max == r {
            ((g - b) / d).rem_euclid(6.0) / 6.0
        } else if max == g {
            ((b - r) / d + 2.0) / 6.0
        } else {
            ((r - g) / d + 4.0) / 6.0
        };
        let s = if max <= 1e-7 { 0.0 } else { d / max };
        (h, s, max)
    }

    fn from_hsv(h: f32, s: f32, v: f32) -> Self {
        if ![h, s, v].iter().all(|x| x.is_finite()) {
            return Self([0.0; 3]);
        }
        let h = h.rem_euclid(1.0) * 6.0;
        let s = s.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let c = v * s;
        let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
        let m = v - c;
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        Self::clamp([r + m, g + m, b + m])
    }
}

impl UserData for RbColor3 {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("R", |_, c| Ok(c.0[0]));
        fields.add_field_method_get("G", |_, c| Ok(c.0[1]));
        fields.add_field_method_get("B", |_, c| Ok(c.0[2]));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("Lerp", |_, a, (other, t): (AnyUserData, f32)| {
            let b = *other.borrow::<Self>()?;
            let t = if t.is_finite() { t } else { 0.0 };
            Ok(Self::clamp([
                a.0[0] + (b.0[0] - a.0[0]) * t,
                a.0[1] + (b.0[1] - a.0[1]) * t,
                a.0[2] + (b.0[2] - a.0[2]) * t,
            ]))
        });
        methods.add_method("ToHex", |_, c, ()| {
            let ch = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
            Ok(format!(
                "{:02x}{:02x}{:02x}",
                ch(c.0[0]),
                ch(c.0[1]),
                ch(c.0[2])
            ))
        });
        methods.add_method("ToHSV", |_, c, ()| Ok(c.to_hsv()));
        methods.add_meta_method(MetaMethod::ToString, |_, c, ()| {
            Ok(format!("{}, {}, {}", c.0[0], c.0[1], c.0[2]))
        });
    }
}

/// Orthonormal frame stored as Roblox basis columns: `right`, `up`, `back`.
/// `LookVector == -back`, matching Roblox's -Z forward convention.
#[derive(Debug, Clone, Copy)]
struct RbCFrame {
    pos: RbVec3,
    right: RbVec3,
    up: RbVec3,
    back: RbVec3,
}

impl RbCFrame {
    fn identity() -> Self {
        Self {
            pos: RbVec3([0.0; 3]),
            right: RbVec3([1.0, 0.0, 0.0]),
            up: RbVec3([0.0, 1.0, 0.0]),
            back: RbVec3([0.0, 0.0, 1.0]),
        }
    }

    fn at(pos: RbVec3) -> Self {
        Self {
            pos: RbVec3(RbVec3::finite(pos.0)),
            ..Self::identity()
        }
    }

    fn vec_to_world(self, v: RbVec3) -> RbVec3 {
        self.right
            .scale(v.0[0])
            .add(self.up.scale(v.0[1]))
            .add(self.back.scale(v.0[2]))
    }

    fn point_to_world(self, v: RbVec3) -> RbVec3 {
        self.pos.add(self.vec_to_world(v))
    }

    fn vec_to_object(self, w: RbVec3) -> RbVec3 {
        RbVec3([self.right.dot(w), self.up.dot(w), self.back.dot(w)])
    }

    fn point_to_object(self, p: RbVec3) -> RbVec3 {
        self.vec_to_object(p.add(self.pos.neg()))
    }

    fn inverse(self) -> Self {
        // Transpose of column basis (right, up, back).
        let r = RbVec3([self.right.0[0], self.up.0[0], self.back.0[0]]);
        let u = RbVec3([self.right.0[1], self.up.0[1], self.back.0[1]]);
        let b = RbVec3([self.right.0[2], self.up.0[2], self.back.0[2]]);
        let inv_rot = Self {
            pos: RbVec3([0.0; 3]),
            right: r,
            up: u,
            back: b,
        };
        Self {
            pos: inv_rot.vec_to_world(self.pos).neg(),
            ..inv_rot
        }
    }

    fn mul(self, o: Self) -> Self {
        Self {
            pos: self.point_to_world(o.pos),
            right: self.vec_to_world(o.right).unit(),
            up: self.vec_to_world(o.up).unit(),
            back: self.vec_to_world(o.back).unit(),
        }
    }

    /// Roblox `CFrame.Angles` uses YXZ intrinsic order: apply Z, then X, then Y.
    fn angles(rx: f32, ry: f32, rz: f32) -> Self {
        let rot = |v: RbVec3| -> RbVec3 {
            let (sx, cx) = rx.sin_cos();
            let (sy, cy) = ry.sin_cos();
            let (sz, cz) = rz.sin_cos();
            let [x0, y0, z0] = v.0;
            // Rz
            let x1 = x0 * cz - y0 * sz;
            let y1 = x0 * sz + y0 * cz;
            let z1 = z0;
            // Rx
            let y2 = y1 * cx - z1 * sx;
            let z2 = y1 * sx + z1 * cx;
            let x2 = x1;
            // Ry
            let x3 = x2 * cy + z2 * sy;
            let z3 = -x2 * sy + z2 * cy;
            RbVec3([x3, y2, z3])
        };
        Self {
            pos: RbVec3([0.0; 3]),
            right: rot(RbVec3([1.0, 0.0, 0.0])),
            up: rot(RbVec3([0.0, 1.0, 0.0])),
            back: rot(RbVec3([0.0, 0.0, 1.0])),
        }
    }

    fn look_at(eye: RbVec3, target: RbVec3, up: RbVec3) -> Self {
        let back = eye.add(target.neg()).unit();
        if back.magnitude() < 0.5 {
            return Self::at(eye);
        }
        let mut right = up.cross(back).unit();
        if right.magnitude() < 0.5 {
            let fallback = if up.0[1].abs() > 0.9 {
                RbVec3([0.0, 0.0, 1.0])
            } else {
                RbVec3([0.0, 1.0, 0.0])
            };
            right = fallback.cross(back).unit();
        }
        let true_up = back.cross(right).unit();
        Self {
            pos: eye,
            right,
            up: true_up,
            back,
        }
    }

    fn from_quat(pos: RbVec3, qx: f32, qy: f32, qz: f32, qw: f32) -> Self {
        let n = (qx * qx + qy * qy + qz * qz + qw * qw).sqrt();
        if !n.is_finite() || n < 1e-6 {
            return Self::at(pos);
        }
        let (x, y, z, w) = (qx / n, qy / n, qz / n, qw / n);
        Self {
            pos,
            right: RbVec3([
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y + z * w),
                2.0 * (x * z - y * w),
            ]),
            up: RbVec3([
                2.0 * (x * y - z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z + x * w),
            ]),
            back: RbVec3([
                2.0 * (x * z + y * w),
                2.0 * (y * z - x * w),
                1.0 - 2.0 * (x * x + y * y),
            ]),
        }
    }

    fn to_quat(self) -> [f32; 4] {
        let m = [
            [self.right.0[0], self.up.0[0], self.back.0[0]],
            [self.right.0[1], self.up.0[1], self.back.0[1]],
            [self.right.0[2], self.up.0[2], self.back.0[2]],
        ];
        let tr = m[0][0] + m[1][1] + m[2][2];
        if tr > 0.0 {
            let s = (tr + 1.0).sqrt() * 2.0;
            [
                (m[2][1] - m[1][2]) / s,
                (m[0][2] - m[2][0]) / s,
                (m[1][0] - m[0][1]) / s,
                0.25 * s,
            ]
        } else if m[0][0] > m[1][1] && m[0][0] > m[2][2] {
            let s = (1.0 + m[0][0] - m[1][1] - m[2][2]).sqrt() * 2.0;
            [
                0.25 * s,
                (m[0][1] + m[1][0]) / s,
                (m[0][2] + m[2][0]) / s,
                (m[2][1] - m[1][2]) / s,
            ]
        } else if m[1][1] > m[2][2] {
            let s = (1.0 + m[1][1] - m[0][0] - m[2][2]).sqrt() * 2.0;
            [
                (m[0][1] + m[1][0]) / s,
                0.25 * s,
                (m[1][2] + m[2][1]) / s,
                (m[0][2] - m[2][0]) / s,
            ]
        } else {
            let s = (1.0 + m[2][2] - m[0][0] - m[1][1]).sqrt() * 2.0;
            [
                (m[0][2] + m[2][0]) / s,
                (m[1][2] + m[2][1]) / s,
                0.25 * s,
                (m[1][0] - m[0][1]) / s,
            ]
        }
    }

    fn lerp(self, other: Self, t: f32) -> Self {
        let t = if t.is_finite() { t } else { 0.0 };
        let pos = RbVec3([
            self.pos.0[0] + (other.pos.0[0] - self.pos.0[0]) * t,
            self.pos.0[1] + (other.pos.0[1] - self.pos.0[1]) * t,
            self.pos.0[2] + (other.pos.0[2] - self.pos.0[2]) * t,
        ]);
        let qa = self.to_quat();
        let mut qb = other.to_quat();
        let dot: f32 = qa.iter().zip(qb.iter()).map(|(a, b)| a * b).sum();
        if dot < 0.0 {
            qb = qb.map(|x| -x);
        }
        let q = [
            qa[0] + (qb[0] - qa[0]) * t,
            qa[1] + (qb[1] - qa[1]) * t,
            qa[2] + (qb[2] - qa[2]) * t,
            qa[3] + (qb[3] - qa[3]) * t,
        ];
        Self::from_quat(pos, q[0], q[1], q[2], q[3])
    }

    fn constructor(args: MultiValue) -> MluaResult<Self> {
        let num = |v: &Value| -> MluaResult<f32> {
            match v {
                Value::Number(n) if n.is_finite() => Ok(*n as f32),
                Value::Integer(i) => Ok(*i as f32),
                _ => Err(mlua::Error::RuntimeError("expected finite number".into())),
            }
        };
        match args.len() {
            0 => Ok(Self::identity()),
            1 => Ok(Self::at(RbVec3::from_value(&args[0])?)),
            2 => {
                let eye = RbVec3::from_value(&args[0])?;
                let target = RbVec3::from_value(&args[1])?;
                Ok(Self::look_at(eye, target, RbVec3([0.0, 1.0, 0.0])))
            }
            3 => Ok(Self::at(RbVec3([
                num(&args[0])?,
                num(&args[1])?,
                num(&args[2])?,
            ]))),
            7 => {
                let pos = RbVec3([num(&args[0])?, num(&args[1])?, num(&args[2])?]);
                Ok(Self::from_quat(
                    pos,
                    num(&args[3])?,
                    num(&args[4])?,
                    num(&args[5])?,
                    num(&args[6])?,
                ))
            }
            12 => {
                // Roblox component order: right (3), up (3), back (3) after position (3).
                let f = |i: usize| num(&args[i]);
                Ok(Self {
                    pos: RbVec3([f(0)?, f(1)?, f(2)?]),
                    right: RbVec3([f(3)?, f(4)?, f(5)?]).unit(),
                    up: RbVec3([f(6)?, f(7)?, f(8)?]).unit(),
                    back: RbVec3([f(9)?, f(10)?, f(11)?]).unit(),
                })
            }
            n => Err(mlua::Error::RuntimeError(format!(
                "CFrame.new supports 0, 1, 2, 3, 7, or 12 arguments (got {n})"
            ))),
        }
    }
}

impl UserData for RbCFrame {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("Position", |_, c| Ok(c.pos));
        fields.add_field_method_get("X", |_, c| Ok(c.pos.0[0]));
        fields.add_field_method_get("Y", |_, c| Ok(c.pos.0[1]));
        fields.add_field_method_get("Z", |_, c| Ok(c.pos.0[2]));
        fields.add_field_method_get("RightVector", |_, c| Ok(c.right));
        fields.add_field_method_get("UpVector", |_, c| Ok(c.up));
        fields.add_field_method_get("LookVector", |_, c| Ok(c.back.neg()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("Inverse", |_, c, ()| Ok(c.inverse()));
        methods.add_method("PointToWorldSpace", |_, c, v: Value| {
            Ok(c.point_to_world(RbVec3::from_value(&v)?))
        });
        methods.add_method("PointToObjectSpace", |_, c, v: Value| {
            Ok(c.point_to_object(RbVec3::from_value(&v)?))
        });
        methods.add_method("VectorToWorldSpace", |_, c, v: Value| {
            Ok(c.vec_to_world(RbVec3::from_value(&v)?))
        });
        methods.add_method("VectorToObjectSpace", |_, c, v: Value| {
            Ok(c.vec_to_object(RbVec3::from_value(&v)?))
        });
        methods.add_method("Lerp", |_, c, (other, t): (AnyUserData, f32)| {
            let b = *other.borrow::<Self>()?;
            Ok(c.lerp(b, t))
        });
        methods.add_method("GetComponents", |_, c, ()| {
            let vals: Vec<Value> = [
                c.pos.0[0],
                c.pos.0[1],
                c.pos.0[2],
                c.right.0[0],
                c.right.0[1],
                c.right.0[2],
                c.up.0[0],
                c.up.0[1],
                c.up.0[2],
                c.back.0[0],
                c.back.0[1],
                c.back.0[2],
            ]
            .into_iter()
            .map(|x| Value::Number(f64::from(x)))
            .collect();
            Ok(MultiValue::from_vec(vals))
        });
        methods.add_meta_method(MetaMethod::Mul, |lua, c, rhs: Value| match &rhs {
            Value::UserData(u) if u.is::<Self>() => Ok(Value::UserData(
                lua.create_userdata(c.mul(*u.borrow::<Self>()?))?,
            )),
            _ => {
                let v = RbVec3::from_value(&rhs)?;
                Ok(Value::UserData(lua.create_userdata(c.point_to_world(v))?))
            }
        });
        methods.add_meta_method(MetaMethod::ToString, |_, c, ()| {
            let v: Vec<String> = [
                c.pos.0[0],
                c.pos.0[1],
                c.pos.0[2],
                c.right.0[0],
                c.right.0[1],
                c.right.0[2],
                c.up.0[0],
                c.up.0[1],
                c.up.0[2],
                c.back.0[0],
                c.back.0[1],
                c.back.0[2],
            ]
            .iter()
            .map(|x| x.to_string())
            .collect();
            Ok(v.join(", "))
        });
    }
}

const TASK_PRELUDE: &str = r##"
local max_tasks, max_resumes = ...
local clock = 0.0
local seq = 0
local deferred: { any } = {}
local timed: { any } = {}
local errors: { string } = {}
local cancelled = setmetatable({}, { __mode = "k" })

local function pack(...): any
    return { n = select("#", ...), ... }
end

local function make_entry(fn_or_co: any, args: any): any
    local t = type(fn_or_co)
    if t ~= "function" and t ~= "thread" then
        error("expected function or thread", 3)
    end
    local co = if t == "thread" then fn_or_co else coroutine.create(fn_or_co)
    return { co = co, args = args, started = false, wake = 0.0, seq = 0 }
end

local function insert_timed(e: any)
    if #timed >= max_tasks then
        error("Luau task limit exceeded", 3)
    end
    local i = #timed + 1
    timed[i] = e
    while i > 1 do
        local a, b = timed[i - 1], timed[i]
        if a.wake < b.wake or (a.wake == b.wake and a.seq <= b.seq) then
            break
        end
        timed[i - 1], timed[i] = b, a
        i -= 1
    end
end

local function schedule_wait(e: any, delay: any)
    local d = if type(delay) == "number" and delay == delay and delay > 0 then delay else 0.0
    seq += 1
    e.seq = seq
    e.wake = clock + d
    insert_timed(e)
end

local function resume_entry(e: any, resume_arg: any): string
    if cancelled[e.co] then
        return "done"
    end
    local guard = table.pack(pcall(function(): (boolean, any)
        if not e.started then
            e.started = true
            return coroutine.resume(e.co, table.unpack(e.args, 1, e.args.n))
        end
        return coroutine.resume(e.co, resume_arg)
    end))
    if not guard[1] then
        if #errors < 32 then
            table.insert(errors, tostring(guard[2]))
        end
        return "done"
    end
    local ok: boolean = guard[2]
    local a: any = guard[3]
    if not ok then
        if #errors < 32 then
            table.insert(errors, tostring(a))
        end
        return "done"
    end
    if coroutine.status(e.co) == "dead" then
        return "done"
    end
    schedule_wait(e, a)
    return "wait"
end

local task = {}
function task.spawn(fn: any, ...: any): thread
    local e = make_entry(fn, pack(...))
    if coroutine.status(e.co) ~= "suspended" then
        error("cannot spawn a non-suspended thread", 2)
    end
    resume_entry(e)
    return e.co
end

function task.defer(fn: any, ...: any): thread
    if #deferred >= max_tasks then
        error("Luau deferred task limit exceeded", 2)
    end
    local e = make_entry(fn, pack(...))
    table.insert(deferred, e)
    return e.co
end

function task.delay(sec: number, fn: any, ...: any): thread
    local d = if type(sec) == "number" and sec == sec and sec > 0 then sec else 0.0
    local e = make_entry(fn, pack(...))
    schedule_wait(e, d)
    return e.co
end

function task.wait(sec: number?): number
    local d = if type(sec) == "number" and sec == sec and sec > 0 then sec else 0.0
    return coroutine.yield(d)
end

function task.cancel(co: thread)
    if type(co) ~= "thread" then
        error("task.cancel expects a thread", 2)
    end
    cancelled[co] = true
    if coroutine.status(co) == "suspended" then
        pcall(coroutine.close, co)
    end
end

local function pop_ready(dt: number): any
    local delta = if type(dt) == "number" and dt == dt and dt > 0 then dt else 0.0
    clock += delta
    local items: { any } = {}
    while #timed > 0 and timed[1].wake <= clock + 1e-9 and #items < max_resumes do
        local e = table.remove(timed, 1)
        if not cancelled[e.co] then
            e.waited = clock - e.wake
            table.insert(items, e)
        end
    end
    local rest: { any } = {}
    for _, e in ipairs(deferred) do
        if not cancelled[e.co] then
            if #items < max_resumes then
                e.wake = clock
                e.waited = delta
                table.insert(items, e)
            else
                table.insert(rest, e)
            end
        end
    end
    deferred = rest
    for _, e in ipairs(items) do
        e.first = not e.started
        e.started = true
    end
    return { items = items, clock = clock, delta = delta }
end

local function requeue(co: thread, delay: any)
    if cancelled[co] or coroutine.status(co) == "dead" then
        return
    end
    local e = { co = co, started = true, wake = 0.0, seq = 0 }
    schedule_wait(e, delay)
end

local function counts(): any
    return { waiting = #timed + #deferred, clock = clock, error_count = #errors }
end

local function record_error(msg: any)
    if #errors < 32 then
        table.insert(errors, tostring(msg))
    end
end

local function drain_errors(): any
    local out = errors
    errors = {}
    return out
end

return task, pop_ready, requeue, counts, record_error, drain_errors
"##;

fn install_math(lua: &Lua) -> MluaResult<()> {
    let g = lua.globals();

    let v3 = lua.create_table()?;
    v3.set(
        "new",
        lua.create_function(|_, (x, y, z): (Option<f32>, Option<f32>, Option<f32>)| {
            let f = |v: Option<f32>| v.filter(|x| x.is_finite()).unwrap_or(0.0);
            Ok(RbVec3([f(x), f(y), f(z)]))
        })?,
    )?;
    v3.set("zero", RbVec3([0.0; 3]))?;
    v3.set("one", RbVec3([1.0; 3]))?;
    v3.set("xAxis", RbVec3([1.0, 0.0, 0.0]))?;
    v3.set("yAxis", RbVec3([0.0, 1.0, 0.0]))?;
    v3.set("zAxis", RbVec3([0.0, 0.0, 1.0]))?;
    v3.set(
        "FromNormalId",
        lua.create_function(|_, id: i32| {
            Ok(match id {
                0 => RbVec3([1.0, 0.0, 0.0]),
                1 => RbVec3([0.0, 1.0, 0.0]),
                2 => RbVec3([0.0, 0.0, 1.0]),
                3 => RbVec3([-1.0, 0.0, 0.0]),
                4 => RbVec3([0.0, -1.0, 0.0]),
                5 => RbVec3([0.0, 0.0, -1.0]),
                _ => RbVec3([0.0; 3]),
            })
        })?,
    )?;
    g.set("Vector3", v3)?;

    let c3 = lua.create_table()?;
    c3.set(
        "new",
        lua.create_function(|_, (r, g, b): (Option<f32>, Option<f32>, Option<f32>)| {
            Ok(RbColor3::clamp([
                r.unwrap_or(0.0),
                g.unwrap_or(0.0),
                b.unwrap_or(0.0),
            ]))
        })?,
    )?;
    c3.set(
        "fromRGB",
        lua.create_function(|_, (r, g, b): (Option<f32>, Option<f32>, Option<f32>)| {
            Ok(RbColor3::clamp([
                r.unwrap_or(0.0) / 255.0,
                g.unwrap_or(0.0) / 255.0,
                b.unwrap_or(0.0) / 255.0,
            ]))
        })?,
    )?;
    c3.set(
        "fromHSV",
        lua.create_function(|_, (h, s, v): (f32, f32, f32)| Ok(RbColor3::from_hsv(h, s, v)))?,
    )?;
    g.set("Color3", c3)?;

    let cf = lua.create_table()?;
    cf.set(
        "new",
        lua.create_function(|_, args: MultiValue| RbCFrame::constructor(args))?,
    )?;
    cf.set("identity", RbCFrame::identity())?;
    let angles_fn = lua.create_function(|_, (rx, ry, rz): (f32, f32, f32)| {
        if [rx, ry, rz].iter().all(|x| x.is_finite()) {
            Ok(RbCFrame::angles(rx, ry, rz))
        } else {
            Ok(RbCFrame::identity())
        }
    })?;
    cf.set("Angles", angles_fn.clone())?;
    cf.set("fromEulerAnglesYXZ", angles_fn.clone())?;
    cf.set("fromEulerAnglesXYZ", angles_fn)?;
    cf.set(
        "fromOrientation",
        lua.create_function(|_, (rx, ry, rz): (f32, f32, f32)| {
            if [rx, ry, rz].iter().all(|x| x.is_finite()) {
                Ok(RbCFrame::angles(rx, ry, rz))
            } else {
                Ok(RbCFrame::identity())
            }
        })?,
    )?;
    cf.set(
        "lookAt",
        lua.create_function(|_, (eye, target, up): (Value, Value, Option<Value>)| {
            let eye = RbVec3::from_value(&eye)?;
            let target = RbVec3::from_value(&target)?;
            let up = match &up {
                Some(v) => RbVec3::from_value(v)?,
                None => RbVec3([0.0, 1.0, 0.0]),
            };
            Ok(RbCFrame::look_at(eye, target, up))
        })?,
    )?;
    g.set("CFrame", cf)?;

    // Small subset of Roblox math helpers commonly used by client scripts.
    let math_lib: Table = g.get("math")?;
    math_lib.set(
        "clamp",
        lua.create_function(|_, (x, lo, hi): (f64, f64, f64)| {
            if !x.is_finite() || !lo.is_finite() || !hi.is_finite() {
                return Err(mlua::Error::RuntimeError(
                    "math.clamp expects finite numbers".into(),
                ));
            }
            if lo > hi {
                return Err(mlua::Error::RuntimeError("math.clamp: min > max".into()));
            }
            Ok(x.clamp(lo, hi))
        })?,
    )?;
    math_lib.set(
        "lerp",
        lua.create_function(|_, (a, b, t): (f64, f64, f64)| {
            if [a, b, t].iter().all(|x| x.is_finite()) {
                Ok(a + (b - a) * t)
            } else {
                Err(mlua::Error::RuntimeError(
                    "math.lerp expects finite numbers".into(),
                ))
            }
        })?,
    )?;
    math_lib.set(
        "map",
        lua.create_function(|_, (x, a0, a1, b0, b1): (f64, f64, f64, f64, f64)| {
            if a1 == a0 || ![x, a0, a1, b0, b1].iter().all(|v| v.is_finite()) {
                return Err(mlua::Error::RuntimeError("math.map invalid range".into()));
            }
            Ok(b0 + (x - a0) * (b1 - b0) / (a1 - a0))
        })?,
    )?;
    Ok(())
}

fn build_vm(
    budget: LuauBudget,
    logs: Arc<Mutex<LogState>>,
) -> Result<(Lua, TaskBridge, Arc<AtomicI64>)> {
    let libs = StdLib::COROUTINE
        | StdLib::TABLE
        | StdLib::STRING
        | StdLib::MATH
        | StdLib::UTF8
        | StdLib::BIT
        | StdLib::BUFFER
        | StdLib::VECTOR;
    let lua = Lua::new_with(libs, LuaOptions::default())
        .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
    lua.set_memory_limit(budget.max_memory_bytes)
        .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;

    install_math(&lua).map_err(|e| RuntimeError::Luau(clean_error(&e)))?;

    for (name, level) in [("print", "info"), ("warn", "warn")] {
        let shared = Arc::clone(&logs);
        let f = lua
            .create_function(move |_, args: MultiValue| {
                let msg = values_to_text(&args);
                if let Ok(mut guard) = shared.lock() {
                    guard.push(level, msg, &budget);
                }
                Ok(())
            })
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        lua.globals()
            .set(name, f)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
    }

    // Defense in depth: remove host/environment capabilities regardless of how
    // the embedded Luau build initializes base globals, before locking globals.
    for dangerous in [
        "os",
        "io",
        "debug",
        "package",
        "require",
        "ffi",
        "jit",
        "loadstring",
        "loadfile",
        "dofile",
        "getgenv",
        "getrenv",
        "newproxy",
    ] {
        lua.globals()
            .set(dangerous, Value::Nil)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
    }

    let cap = (budget.max_instructions_per_call / INTERRUPT_QUANTUM as u64)
        .max(1)
        .min(i64::MAX as u64) as i64;
    let remaining = Arc::new(AtomicI64::new(cap));

    let (task_table, pop_fn, requeue_fn, counts_fn, record_fn, drain_fn): (
        Table,
        Function,
        Function,
        Function,
        Function,
        Function,
    ) = lua
        .load(TASK_PRELUDE)
        .set_name("=rbx_task_prelude")
        .call((budget.max_live_tasks, budget.max_resumes_per_step))
        .map_err(|e| RuntimeError::Luau(format!("task prelude init: {}", clean_error(&e))))?;
    lua.globals()
        .set("task", task_table)
        .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
    let reg = |f: Function| {
        lua.create_registry_value(f)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))
    };
    let bridge = TaskBridge {
        pop: reg(pop_fn)?,
        requeue: reg(requeue_fn)?,
        counts: reg(counts_fn)?,
        record_error: reg(record_fn)?,
        drain: reg(drain_fn)?,
    };

    let for_hook = Arc::clone(&remaining);
    lua.set_interrupt(move |_| {
        let left = for_hook.fetch_sub(1, Ordering::Relaxed);
        if left <= 1 {
            Err(mlua::Error::RuntimeError(
                "instruction budget exceeded".into(),
            ))
        } else {
            Ok(VmState::Continue)
        }
    });

    // Make global environment read-only and lock safe library metatables.
    lua.sandbox(true)
        .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
    Ok((lua, bridge, remaining))
}

impl LuauRuntime {
    pub fn new(budget: LuauBudget) -> Result<Self> {
        let budget = budget.validate()?;
        let logs = Arc::new(Mutex::new(LogState::default()));
        let (lua, bridge, remaining) = build_vm(budget, Arc::clone(&logs))?;
        Ok(Self {
            budget,
            lua,
            bridge,
            remaining,
            logs,
            last_waiting: 0,
            total_errors: 0,
        })
    }

    pub fn budget(&self) -> LuauBudget {
        self.budget
    }

    pub fn last_waiting(&self) -> usize {
        self.last_waiting
    }

    fn tick_quota(&self) -> i64 {
        (self.budget.max_instructions_per_call / INTERRUPT_QUANTUM as u64)
            .max(1)
            .min(i64::MAX as u64) as i64
    }

    fn arm(&self) {
        self.remaining.store(self.tick_quota(), Ordering::Relaxed);
        if let Ok(mut g) = self.logs.lock() {
            let _ = g.drain();
        }
    }

    fn collect_logs(&self) -> (Vec<LogLine>, bool) {
        self.logs
            .lock()
            .map(|mut g| g.drain())
            .unwrap_or_else(|_| (Vec::new(), true))
    }

    fn drain_task_errors(&self) -> Vec<String> {
        let f: Function = match self.lua.registry_value(&self.bridge.drain) {
            Ok(f) => f,
            Err(_) => return Vec::new(),
        };
        match f.call::<Vec<String>>(()) {
            Ok(v) => v
                .into_iter()
                .take(16)
                .map(|s| truncate_chars(&s, MAX_MESSAGE_CHARS))
                .collect(),
            Err(e) => vec![clean_error(&e)],
        }
    }

    /// Compile-only check: never runs top-level code.
    pub fn check_syntax(&self, name: &str, source: &[u8]) -> Result<SyntaxReport> {
        if source.len() > self.budget.max_source_bytes {
            return Err(RuntimeError::LuauBudget(format!(
                "source {} B > {} B cap",
                source.len(),
                self.budget.max_source_bytes
            )));
        }
        let name = clean_name(name);
        let bytecode_like = source.first().is_some_and(|&b| (1..=6).contains(&b));
        self.lua
            .load(source)
            .set_name(name.clone())
            .into_function()
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        Ok(SyntaxReport {
            name,
            bytes: source.len(),
            bytecode_like_input: bytecode_like,
            compiled: true,
        })
    }

    pub fn run_chunk(&mut self, name: &str, source: &str) -> Result<ChunkOutcome> {
        if source.len() > self.budget.max_source_bytes {
            return Err(RuntimeError::LuauBudget(format!(
                "source {} B > {} B cap",
                source.len(),
                self.budget.max_source_bytes
            )));
        }
        let name = clean_name(name);
        self.arm();
        let result = self
            .lua
            .load(source)
            .set_name(name.clone())
            .eval::<MultiValue>();
        let (logs, logs_truncated) = self.collect_logs();
        let task_errors = self.drain_task_errors();
        self.total_errors = self.total_errors.saturating_add(task_errors.len());
        let (ok, returned, error) = match result {
            Ok(vals) => {
                let rendered = if vals.is_empty() {
                    None
                } else {
                    Some(vals.iter().map(format_value).collect::<Vec<_>>().join(", "))
                };
                (
                    task_errors.is_empty(),
                    rendered,
                    task_errors.first().cloned(),
                )
            }
            Err(e) => (false, None, Some(clean_error(&e))),
        };
        Ok(ChunkOutcome {
            name,
            ok,
            returned,
            error,
            logs,
            logs_truncated,
            task_errors,
        })
    }

    /// Advance cooperative `task` coroutines. Each coroutine is resumed across its
    /// own Rust `Thread::resume` boundary with a fresh instruction slice, so a
    /// runaway coroutine fails alone and cannot starve sibling tasks or brick the VM.
    pub fn step_tasks(&mut self, dt_seconds: f64) -> Result<TaskStepSummary> {
        if !dt_seconds.is_finite() || dt_seconds < 0.0 {
            return Err(RuntimeError::InvalidClock(format!(
                "step_tasks dt must be finite and >= 0, got {dt_seconds}"
            )));
        }
        self.arm();
        let pop: Function = self
            .lua
            .registry_value(&self.bridge.pop)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        let requeue: Function = self
            .lua
            .registry_value(&self.bridge.requeue)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        let counts: Function = self
            .lua
            .registry_value(&self.bridge.counts)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        let record: Function = self
            .lua
            .registry_value(&self.bridge.record_error)
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;

        let popped: Table = pop
            .call(dt_seconds.min(60.0))
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        let delta: f64 = popped.get("delta").unwrap_or(0.0);
        let items: Vec<Table> = popped.get("items").unwrap_or_default();
        let mut ran = 0usize;
        let mut finished = 0usize;

        for item in items {
            self.remaining.store(self.tick_quota(), Ordering::Relaxed);
            ran += 1;
            let Ok(co) = item.get::<mlua::Thread>("co") else {
                continue;
            };
            let first: bool = item.get("first").unwrap_or(false);
            let waited: f64 = item.get("waited").unwrap_or(delta);
            let resume_arg = if waited > 0.0 { waited } else { delta };
            let result: MluaResult<Option<f64>> = if first {
                let mut argv = Vec::new();
                if let Ok(args) = item.get::<Table>("args") {
                    let n: usize = args.raw_get("n").unwrap_or(0);
                    for i in 1..=n.min(16) {
                        argv.push(args.raw_get::<Value>(i).unwrap_or(Value::Nil));
                    }
                }
                co.resume(MultiValue::from_vec(argv))
            } else {
                co.resume(resume_arg)
            };
            match result {
                Ok(delay) if co.status() == ThreadStatus::Resumable => {
                    let d = delay.filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0);
                    requeue
                        .call::<()>((co, d))
                        .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
                }
                Ok(_) => finished += 1,
                Err(e) => {
                    finished += 1;
                    let msg = clean_error(&e);
                    let _ = record.call::<()>(msg);
                }
            }
        }

        let (logs, logs_truncated) = self.collect_logs();
        let new_errors = self.drain_task_errors();
        self.total_errors = self.total_errors.saturating_add(new_errors.len());
        let c: Table = counts
            .call(())
            .map_err(|e| RuntimeError::Luau(clean_error(&e)))?;
        let summary = TaskStepSummary {
            ran,
            finished,
            waiting: c.get("waiting").unwrap_or(0),
            clock_seconds: c.get("clock").unwrap_or(0.0),
            error_count: self.total_errors,
            new_errors,
            logs,
            logs_truncated,
        };
        self.last_waiting = summary.waiting;
        let _ = self.lua.gc_collect();
        Ok(summary)
    }

    /// Full VM teardown/rebuild (e.g. after `MemoryError` on a constrained device).
    pub fn reset(&mut self) -> Result<()> {
        let logs = Arc::new(Mutex::new(LogState::default()));
        let (lua, bridge, remaining) = build_vm(self.budget, Arc::clone(&logs))?;
        self.lua = lua;
        self.bridge = bridge;
        self.remaining = remaining;
        self.logs = logs;
        self.last_waiting = 0;
        self.total_errors = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    #[test]
    fn cframe_angles_and_inverse_roundtrip() {
        let cf = RbCFrame {
            pos: RbVec3([3.0, -2.0, 5.0]),
            ..RbCFrame::angles(0.3, -0.8, 0.45)
        };
        let p = RbVec3([1.25, -4.0, 2.5]);
        let world = cf.point_to_world(p);
        let back = cf.point_to_object(world);
        for i in 0..3 {
            assert!((back.0[i] - p.0[i]).abs() < 1e-4);
        }
        let id = cf.mul(cf.inverse());
        assert!(id.pos.magnitude() < 1e-4);
        assert!((id.right.0[0] - 1.0).abs() < 1e-4);
        assert!((id.up.0[1] - 1.0).abs() < 1e-4);
        assert!((id.back.0[2] - 1.0).abs() < 1e-4);
        // Ortonormality
        assert!((cf.right.magnitude() - 1.0).abs() < 1e-5);
        assert!(cf.right.dot(cf.up).abs() < 1e-5);
        assert!(cf.right.cross(cf.up).add(cf.back.neg()).magnitude() < 1e-5);
    }

    #[test]
    fn look_at_uses_negative_z_forward() {
        let cf = RbCFrame::look_at(
            RbVec3([0.0, 0.0, 10.0]),
            RbVec3([0.0, 0.0, 0.0]),
            RbVec3([0.0, 1.0, 0.0]),
        );
        let look = cf.back.neg();
        assert!((look.0[2] + 1.0).abs() < 1e-5);
        let yaw = RbCFrame::angles(0.0, PI / 2.0, 0.0);
        let r = yaw.vec_to_world(RbVec3([0.0, 0.0, 1.0]));
        assert!((r.0[0] - 1.0).abs() < 1e-5 && r.0[2].abs() < 1e-5);
    }
}
