#![forbid(unsafe_code)]

use chrono::{Datelike, TimeZone, Utc};
#[cfg(test)]
use chrono::Timelike;
use serde::{Deserialize, Serialize};

/// Trigger mechanism for a scheduled, continuous, or hook-observed task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTriggerKind {
    #[default]
    #[serde(alias = "Cron")]
    Cron,
    #[serde(alias = "ConditionCheck")]
    ConditionCheck,
    #[serde(alias = "OneShot")]
    OneShot,
    #[serde(alias = "Daemon")]
    Daemon,
    #[serde(alias = "ExternalHook")]
    ExternalHook,
}

impl TaskTriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::ConditionCheck => "condition_check",
            Self::OneShot => "one_shot",
            Self::Daemon => "daemon",
            Self::ExternalHook => "external_hook",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "cron" | "recurring" | "schedule" => Some(Self::Cron),
            "condition" | "condition_check" | "watch" | "on_failure" => Some(Self::ConditionCheck),
            "once" | "one_shot" | "oneshot" | "timer" => Some(Self::OneShot),
            "daemon" | "continuous" | "background" => Some(Self::Daemon),
            "external" | "external_hook" | "hook" => Some(Self::ExternalHook),
            _ => None,
        }
    }
}

/// Execution action performed when a scheduled task wakes up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskActionKind {
    #[default]
    #[serde(alias = "Shell")]
    Shell,
    #[serde(alias = "ModelPrompt")]
    ModelPrompt,
    #[serde(alias = "OrchestrateFile")]
    OrchestrateFile,
    #[serde(alias = "External")]
    External,
}

impl TaskActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::ModelPrompt => "model_prompt",
            Self::OrchestrateFile => "orchestrate_file",
            Self::External => "external",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "shell" | "cmd" | "command" => Some(Self::Shell),
            "model" | "model_prompt" | "prompt" | "llm" => Some(Self::ModelPrompt),
            "orchestrate" | "orchestrate_file" | "code" => Some(Self::OrchestrateFile),
            "external" | "hook" => Some(Self::External),
            _ => None,
        }
    }
}

/// Lifecycle state of a glassed-out Task Orb on the Swarm canvas.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOrbState {
    #[default]
    #[serde(alias = "Armed")]
    Armed,
    #[serde(alias = "Waiting")]
    Waiting,
    #[serde(alias = "Running")]
    Running,
    #[serde(alias = "Paused")]
    Paused,
    #[serde(alias = "Done")]
    Done,
    #[serde(alias = "Failed")]
    Failed,
    #[serde(alias = "Killed")]
    Killed,
}

impl TaskOrbState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Armed => "armed",
            Self::Waiting => "waiting",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Killed => "killed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "armed" | "scheduled" | "standby" => Some(Self::Armed),
            "waiting" | "pending" | "idle" => Some(Self::Waiting),
            "running" | "active" | "firing" => Some(Self::Running),
            "paused" => Some(Self::Paused),
            "done" | "completed" | "ok" => Some(Self::Done),
            "failed" | "error" => Some(Self::Failed),
            "killed" | "cancelled" | "canceled" | "stopped" => Some(Self::Killed),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Killed)
    }

    pub fn is_sleeping(self) -> bool {
        matches!(self, Self::Armed | Self::Waiting | Self::Paused)
    }
}

/// Persistent or hook-observed scheduled / continuous task rendered as a glassed-out Task Orb
/// tethered to its originating Orchestrator Core or Subagent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduledTaskRecord {
    pub id: String,
    pub name: String,
    pub orchestrator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub trigger_kind: TaskTriggerKind,
    pub action_kind: TaskActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron_expr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_match_pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_file: Option<String>,
    pub timeout_secs: u64,
    pub state: TaskOrbState,
    /// One-shot tasks/builds flash done or fail and fade out after ~8s; recurring crons and
    /// daemons stay tethered in glassed-out standby until killed.
    pub ephemeral_oneshot: bool,
    /// True when observed via external harness hooks rather than executed by `murmurd`.
    pub is_external: bool,
    /// Vendor command identity, independent of the RPC that started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_task_id: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok: Option<bool>,
    #[serde(default)]
    pub last_output: String,
    pub run_count: u64,
}

impl Default for ScheduledTaskRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            orchestrator: "Orchestrator".to_string(),
            parent_request_id: None,
            workspace: None,
            trigger_kind: TaskTriggerKind::Cron,
            action_kind: TaskActionKind::Shell,
            cron_expr: None,
            check_cmd: None,
            check_match_pattern: None,
            command: None,
            prompt: None,
            model: None,
            target_file: None,
            timeout_secs: 120,
            state: TaskOrbState::Armed,
            ephemeral_oneshot: false,
            is_external: false,
            vendor_task_id: None,
            created_at_ms: 0,
            updated_at_ms: 0,
            last_run_at_ms: None,
            next_run_at_ms: None,
            last_ok: None,
            last_output: String::new(),
            run_count: 0,
        }
    }
}

impl ScheduledTaskRecord {
    pub fn cadence_label(&self) -> String {
        if let Some(expr) = self.cron_expr.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return expr.to_string();
        }
        match self.trigger_kind {
            TaskTriggerKind::Daemon => "daemon".to_string(),
            TaskTriggerKind::OneShot => "once".to_string(),
            TaskTriggerKind::ExternalHook => "hook".to_string(),
            TaskTriggerKind::ConditionCheck => "check".to_string(),
            TaskTriggerKind::Cron => "cron".to_string(),
        }
    }
}

/// Request to create or update a scheduled/continuous task via REST, CLI, or MCP.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScheduleTaskRequest {
    pub id: Option<String>,
    pub name: String,
    pub orchestrator: Option<String>,
    pub parent_request_id: Option<String>,
    pub workspace: Option<String>,
    pub trigger_kind: TaskTriggerKind,
    pub action_kind: TaskActionKind,
    pub cron_expr: Option<String>,
    pub check_cmd: Option<String>,
    pub check_match_pattern: Option<String>,
    pub command: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub target_file: Option<String>,
    pub timeout_secs: Option<u64>,
    pub ephemeral_oneshot: Option<bool>,
    pub delay_secs: Option<u64>,
}

/// Mutation request for a single task (`run_now`, `pause`, `resume`, `kill`, `delete`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskActionRequest {
    pub action: String,
}

/// Response returned by `GET /api/v1/tasks`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasksListResponse {
    pub global_paused: bool,
    pub tasks: Vec<ScheduledTaskRecord>,
}

/// Response returned by `POST /api/v1/tasks` and `POST /api/v1/tasks/{id}/action`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskActionResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<ScheduledTaskRecord>,
}

fn parse_duration_ms(raw: &str) -> Option<i64> {
    let s = raw.trim().to_ascii_lowercase();
    let s = s.strip_prefix("@every").map(str::trim).unwrap_or(&s);
    if s == "@hourly" {
        return Some(3_600_000);
    }
    if s == "@daily" {
        return Some(86_400_000);
    }
    if s.len() < 2 {
        return None;
    }
    let (num_part, unit) = s.split_at_checked(s.len() - 1)?;
    let n: i64 = num_part.trim().parse().ok()?;
    if n <= 0 {
        return None;
    }
    let mult = match unit {
        "s" => 1_000_i64,
        "m" => 60_000_i64,
        "h" => 3_600_000_i64,
        "d" => 86_400_000_i64,
        _ => return None,
    };
    n.checked_mul(mult)
}

fn parse_cron_field(field: &str, min: u32, max: u32) -> Result<Vec<bool>, String> {
    let mut allowed = vec![false; (max + 1) as usize];
    for part in field.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(format!("empty cron segment in '{field}'"));
        }
        let (range_part, step) = if let Some((lhs, rhs)) = trimmed.split_once('/') {
            let st: u32 = rhs
                .trim()
                .parse()
                .map_err(|_| format!("invalid cron step '{rhs}'"))?;
            if st == 0 {
                return Err("cron step must be > 0".to_string());
            }
            (lhs.trim(), st)
        } else {
            (trimmed, 1)
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let s: u32 = a
                .trim()
                .parse()
                .map_err(|_| format!("invalid cron range start '{a}'"))?;
            let e: u32 = b
                .trim()
                .parse()
                .map_err(|_| format!("invalid cron range end '{b}'"))?;
            (s, e)
        } else {
            let v: u32 = range_part
                .parse()
                .map_err(|_| format!("invalid cron number '{range_part}'"))?;
            if trimmed.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };

        // Validate before mapping Sunday to 0 so ranges like 5-7 remain ascending.
        let weekday = min == 0 && max == 6;
        let upper = if weekday { 7 } else { max };
        let end = if weekday && start == 7 && range_part == "7" { 7 } else { end };
        if start < min || end > upper || start > end {
            return Err(format!(
                "cron value '{trimmed}' out of range [{min}..={upper}]"
            ));
        }
        let mut cur = start;
        while cur <= end {
            let index = if weekday && cur == 7 { 0 } else { cur as usize };
            allowed[index] = true;
            cur = cur.saturating_add(step);
        }
    }
    if !allowed.iter().any(|&v| v) {
        return Err(format!("cron field '{field}' matched no values"));
    }
    Ok(allowed)
}

/// Computes the next UTC epoch millisecond timestamp strictly after `now_ms` for either
/// duration shorthand (`"30s"`, `"5m"`, `"@every 5m"`, `"@hourly"`, `"@daily"`) or a standard
/// 5-field UTC cron expression (`"*/5 * * * *"`, `"0 9 * * 1-5"`).
pub fn compute_next_run_ms(expr: &str, now_ms: i64) -> Result<i64, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("schedule expression cannot be empty".to_string());
    }
    if let Some(delta) = parse_duration_ms(trimmed) {
        return now_ms.checked_add(delta).ok_or_else(|| "schedule time out of range".into());
    }

    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!(
            "expected 5-field cron or interval (e.g. '*/5 * * * *' or '5m'), got '{trimmed}'"
        ));
    }
    let mins = parse_cron_field(fields[0], 0, 59)?;
    let hours = parse_cron_field(fields[1], 0, 23)?;
    let doms = parse_cron_field(fields[2], 1, 31)?;
    let months = parse_cron_field(fields[3], 1, 12)?;
    let dows = parse_cron_field(fields[4], 0, 6)?;

    // Cron matches either day field when both are restricted. A wildcard
    // (including */n) requires both. Search by date, not minute, so Feb 29
    // can cross the eight-year leap-day gap around non-leap centuries.
    let either_day = !fields[2].starts_with('*') && !fields[4].starts_with('*');
    let now = Utc.timestamp_millis_opt(now_ms).single().ok_or("schedule time out of range")?;
    let mut date = now.date_naive();
    for _ in 0..=8 * 366 {
        let dom = doms[date.day() as usize];
        let dow = dows[date.weekday().num_days_from_sunday() as usize];
        let day_matches = if either_day { dom || dow } else { dom && dow };
        if months[date.month() as usize] && day_matches {
            for (hour, _) in hours.iter().enumerate().filter(|(_, yes)| **yes) {
                for (minute, _) in mins.iter().enumerate().filter(|(_, yes)| **yes) {
                    let Some(at) = date.and_hms_opt(hour as u32, minute as u32, 0) else { continue };
                    let ms = at.and_utc().timestamp_millis();
                    if ms > now_ms { return Ok(ms); }
                }
            }
        }
        date = date.succ_opt().ok_or("schedule time out of range")?;
    }
    Err(format!("no matching calendar date for '{trimmed}'"))
}

/// Formats remaining time until `next_run_at_ms` concisely (`"due"`, `"42s"`, `"4m12s"`, `"2h15m"`, `"1d3h"`).
pub fn format_countdown(next_run_at_ms: i64, now_ms: i64) -> String {
    let diff_ms = next_run_at_ms.saturating_sub(now_ms);
    if diff_ms <= 0 {
        return "due".to_string();
    }
    let total_secs = (diff_ms + 999) / 1_000;
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins < 60 {
        return if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m{secs}s")
        };
    }
    let hours = mins / 60;
    let rem_m = mins % 60;
    if hours < 24 {
        return if rem_m == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h{rem_m}m")
        };
    }
    let days = hours / 24;
    let rem_h = hours % 24;
    if rem_h == 0 {
        format!("{days}d")
    } else {
        format!("{days}d{rem_h}h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_next_run_handles_cron_and_intervals() {
        // 2026-12-25 12:02:30 UTC
        let now_ms = Utc
            .with_ymd_and_hms(2026, 12, 25, 12, 2, 30)
            .single()
            .unwrap()
            .timestamp_millis();

        let next_5m = compute_next_run_ms("*/5 * * * *", now_ms).unwrap();
        let dt5 = Utc.timestamp_millis_opt(next_5m).single().unwrap();
        assert_eq!((dt5.hour(), dt5.minute()), (12, 5));

        let next_20m = compute_next_run_ms("*/20 * * * *", now_ms).unwrap();
        let dt20 = Utc.timestamp_millis_opt(next_20m).single().unwrap();
        assert_eq!((dt20.hour(), dt20.minute()), (12, 20));

        let next_list = compute_next_run_ms("15,45 12 * * *", now_ms).unwrap();
        let dt_list = Utc.timestamp_millis_opt(next_list).single().unwrap();
        assert_eq!((dt_list.hour(), dt_list.minute()), (12, 15));

        let next_9am = compute_next_run_ms("0 9 * * *", now_ms).unwrap();
        let dt9 = Utc.timestamp_millis_opt(next_9am).single().unwrap();
        assert_eq!((dt9.day(), dt9.hour(), dt9.minute()), (26, 9, 0));

        assert_eq!(compute_next_run_ms("@every 5m", now_ms).unwrap(), now_ms + 300_000);
        assert_eq!(compute_next_run_ms("45s", now_ms).unwrap(), now_ms + 45_000);
        assert_eq!(compute_next_run_ms("@hourly", now_ms).unwrap(), now_ms + 3_600_000);

        assert!(compute_next_run_ms("bad cron", now_ms).is_err());
        assert!(compute_next_run_ms("*/0 * * * *", now_ms).is_err());
    }

    #[test]
    fn cron_uses_calendar_days_and_checked_intervals() {
        let at = |y, m, d| Utc.with_ymd_and_hms(y, m, d, 9, 0, 0).unwrap().timestamp_millis();
        let fri = at(2026, 12, 25);
        assert_eq!(compute_next_run_ms("0 9 * * 6-7", at(2026, 12, 26)), Ok(at(2026, 12, 27)));
        assert_eq!(compute_next_run_ms("0 9 1 * 1", fri), Ok(at(2026, 12, 28)));
        assert_eq!(compute_next_run_ms("0 9 1 * 1", at(2026, 12, 28)), Ok(at(2027, 1, 1)));
        assert_eq!(compute_next_run_ms("0 9 29 2 *", at(2096, 2, 29)), Ok(at(2104, 2, 29)));
        assert!(compute_next_run_ms("0 9 31 2 *", fri).is_err());
        assert!(compute_next_run_ms("5分", fri).is_err());
        assert!(compute_next_run_ms("1m", i64::MAX).is_err());
    }

    #[test]
    fn format_countdown_and_serde_roundtrip() {
        assert_eq!(format_countdown(1_000, 1_000), "due");
        assert_eq!(format_countdown(43_000, 1_000), "42s");
        assert_eq!(format_countdown(253_000, 1_000), "4m12s");
        assert_eq!(format_countdown(8_101_000, 1_000), "2h15m");
        assert_eq!(format_countdown(97_201_000, 1_000), "1d3h");

        let rec = ScheduledTaskRecord {
            id: "task-1".to_string(),
            name: "Log Scanner".to_string(),
            orchestrator: "Antigravity · Local-AI-Dash".to_string(),
            trigger_kind: TaskTriggerKind::ConditionCheck,
            action_kind: TaskActionKind::ModelPrompt,
            cron_expr: Some("*/5 * * * *".to_string()),
            state: TaskOrbState::Armed,
            ..Default::default()
        };
        assert_eq!(rec.cadence_label(), "*/5 * * * *");
        let json = serde_json::to_string(&rec).unwrap();
        let back: ScheduledTaskRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rec);
        assert_eq!(TaskTriggerKind::parse("condition-check"), Some(TaskTriggerKind::ConditionCheck));
        assert_eq!(TaskActionKind::parse("model_prompt"), Some(TaskActionKind::ModelPrompt));
        assert_eq!(TaskOrbState::parse("paused"), Some(TaskOrbState::Paused));
    }
}
