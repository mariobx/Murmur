#![forbid(unsafe_code)]

use murmur_core::{
    HarnessConnectRequest, HarnessConnectResponse, HarnessKind, HarnessStatus,
};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

mod hermes;

const MCP_URL: &str = "http://127.0.0.1:PORT/mcp";
const ANTIGRAVITY_HOOK: &str = "/api/v1/hooks/antigravity";
const CLAUDE_CODE_HOOK: &str = "/api/v1/hooks/claude-code";
const KIMI_HOOK: &str = "/api/v1/hooks/kimi";
const CODEX_HOOK: &str = "/api/v1/hooks/codex";
const CURSOR_HOOK: &str = "/api/v1/hooks/cursor";
const HERMES_HOOK: &str = "/api/v1/hooks/hermes";

const KIMI_HOOK_BEGIN: &str = "# BEGIN MURMUR HOOKS";
const KIMI_HOOK_END: &str = "# END MURMUR HOOKS";

fn mcp_url(port: u16) -> String {
    MCP_URL.replace("PORT", &port.to_string())
}

fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

fn legacy_curl_command(url: &str, max_time: &str) -> String {
    format!(
        "sh -c 'out=$(curl -q --noproxy \"*\" -sS --max-time {max_time} -X POST {url} -H \"Content-Type: application/json\" --data-binary @- 2>/dev/null) && [ -n \"$out\" ] && printf \"%s\" \"$out\" || printf \"{{}}\"'"
    )
}

fn curl_hook_command(url: &str, max_time: &str) -> String {
    let command = legacy_curl_command(url, max_time);
    if ![ANTIGRAVITY_HOOK, CLAUDE_CODE_HOOK, CODEX_HOOK].iter().any(|route| url.ends_with(route)) {
        return command;
    }
    // A delegated process may have its own vendor hooks. Only send a single
    // header with a simple ID. No header at all for a normal interactive chat.
    command.replace("out=$(curl -q ", r#"set --; id=${MURMUR_DELEGATE_ID-}; case "$id" in *[!a-z0-9-]*) ;; cli-?*) set -- -H "X-Murmur-Delegate-Id: $id" ;; esac; out=$(curl -q "$@" "#)
}

fn grouped_hook_entry(url: &str, timeout: u64) -> Value {
    let cmd = curl_hook_command(url, &timeout.to_string());
    json!([{
        "matcher": "*",
        "hooks": [{
            "type": "command",
            "command": cmd,
            "timeout": timeout.max(2)
        }]
    }])
}

fn flat_hook_entry(url: &str, max_time: &str, timeout: u64) -> Value {
    let cmd = curl_hook_command(url, max_time);
    json!([{
        "type": "command",
        "command": cmd,
        "timeout": timeout.max(2)
    }])
}

/// Antigravity `hooks.json` schema (`agy-customizations/docs/hooks.md`):
/// - `PreToolUse` and `PostToolUse` use grouped `[{ "matcher": "*", "hooks": [...] }]`.
/// - `SessionStart`, `PreInvocation`, and `Stop` use flat `[{ "type": "command", ... }]`.
fn antigravity_hooks(port: u16) -> Value {
    let url = format!("http://127.0.0.1:{port}{ANTIGRAVITY_HOOK}");
    json!({
        "murmur-telemetry": {
            "enabled": true,
            "SessionStart": flat_hook_entry(&url, "0.25", 2),
            "PreInvocation": flat_hook_entry(&url, "0.25", 2),
            "PreToolUse": grouped_hook_entry(&url, 3),
            "PostToolUse": grouped_hook_entry(&url, 2),
            "Stop": flat_hook_entry(&url, "2", 15)
        }
    })
}

fn claude_code_hooks(port: u16) -> Value {
    let url = format!("http://127.0.0.1:{port}{CLAUDE_CODE_HOOK}");
    let entry = grouped_hook_entry(&url, 2);
    json!({
        "SessionStart": entry,
        "PreToolUse": entry,
        "PostToolUse": entry,
        "PostToolUseFailure": entry,
        "SubagentStart": entry,
        "SubagentStop": entry,
        "TeammateIdle": entry,
        "TaskCreated": entry,
        "Stop": grouped_hook_entry(&url, 15)
    })
}

const CODEX_EVENTS: [&str; 9] = [
    "PreToolUse", "PostToolUse", "SubagentStart", "SubagentStop", "Stop",
    "UserPromptSubmit", "PreCompact", "PermissionRequest", "Interrupt",
];

fn codex_hooks(port: u16) -> Value {
    let url = format!("http://127.0.0.1:{port}{CODEX_HOOK}");
    // Codex matchers are regular expressions. Omitting the field matches all tools.
    let mut hooks = json!({});
    for event in CODEX_EVENTS {
        let mut entry = grouped_hook_entry(&url, if event == "Stop" { 15 } else { 2 });
        entry[0].as_object_mut().unwrap().remove("matcher");
        hooks[event] = entry;
    }
    hooks
}

fn cursor_hooks(port: u16) -> Value {
    let url = format!("http://127.0.0.1:{port}{CURSOR_HOOK}");
    let entry = json!([{ "command": curl_hook_command(&url, "0.5") }]);
    json!({
        "beforeSubmitPrompt": entry,
        "subagentStart": entry,
        "subagentStop": entry,
        "preToolUse": entry,
        "postToolUse": entry,
        "beforeShellExecution": entry,
        "afterShellExecution": entry,
        "beforeMCPExecution": entry,
        "afterMCPExecution": entry,
        "stop": entry
    })
}

fn kimi_hooks_toml_block(port: u16) -> String {
    let url = format!("http://127.0.0.1:{port}{KIMI_HOOK}");
    let cmd = curl_hook_command(&url, "0.5").replace('"', "\\\"");
    let mut out = String::new();
    out.push_str(KIMI_HOOK_BEGIN);
    out.push('\n');
    for event in [
        "SessionStart",
        "PreToolUse",
        "PostToolUse",
        "SubagentStart",
        "SubagentStop",
        "Stop",
    ] {
        out.push_str("[[hooks]]\n");
        out.push_str(&format!("event = \"{event}\"\n"));
        out.push_str(&format!("command = \"{cmd}\"\n"));
        out.push_str("timeout = 3\n\n");
    }
    out.push_str(KIMI_HOOK_END);
    out.push('\n');
    out
}

fn detect_antigravity(home: &Path, port: u16) -> HarnessStatus {
    let base = home.join(".gemini");
    let mcp_path = base.join("config").join("mcp_config.json");
    let hooks_path = base.join("config").join("hooks.json");

    let mcp_configured = read_json(&mcp_path)
        .and_then(|v| {
            v.get("mcpServers")
                .and_then(|m| m.get("murmur"))
                .and_then(|m| m.get("serverUrl"))
                .and_then(|u| u.as_str())
                .map(|url| url.contains(&format!("127.0.0.1:{port}/mcp")))
        })
        .unwrap_or(false);

    let hooks_configured = read_json(&hooks_path)
        .map(|v| {
            let text = serde_json::to_string(&v).unwrap_or_default();
            text.contains(ANTIGRAVITY_HOOK)
        })
        .unwrap_or(false);

    let installed = which_in_path("agy").is_some()
        || which_in_path("antigravity").is_some()
        || base.join("antigravity-cli").exists()
        || base.join("antigravity").exists();
    let detected = installed || base.exists();
    HarnessStatus {
        kind: HarnessKind::Antigravity,
        display_name: HarnessKind::Antigravity.display_name().to_string(),
        installed,
        detected,
        mcp_configured,
        hooks_configured,
        config_path: mcp_path.to_string_lossy().to_string(),
        detail: String::new(),
    }
}

fn detect_claude_code(home: &Path, _port: u16) -> HarnessStatus {
    let claude_json = home.join(".claude.json");
    let claude_dir = home.join(".claude");
    let settings_path = claude_dir.join("settings.json");

    let mcp_configured = read_json(&claude_json)
        .map(|v| {
            v.get("mcpServers")
                .and_then(|m| m.get("murmur"))
                .is_some_and(Value::is_object)
        })
        .unwrap_or(false);

    let hooks_configured = read_json(&settings_path)
        .map(|v| {
            let text = serde_json::to_string(&v).unwrap_or_default();
            text.contains(CLAUDE_CODE_HOOK)
        })
        .unwrap_or(false);

    let installed = which_in_path("claude").is_some();
    let detected = installed || claude_json.exists() || claude_dir.exists();

    HarnessStatus {
        kind: HarnessKind::ClaudeCode,
        display_name: HarnessKind::ClaudeCode.display_name().to_string(),
        installed,
        detected,
        mcp_configured,
        hooks_configured,
        config_path: claude_json.to_string_lossy().to_string(),
        detail: String::new(),
    }
}

fn kimi_dir(home: &Path) -> PathBuf {
    let current = home.join(".kimi-code");
    let legacy = home.join(".kimi");
    if legacy.is_dir() && !current.is_dir() { legacy } else { current }
}

fn detect_kimi_cli(home: &Path, port: u16) -> HarnessStatus {
    let kimi_dir = kimi_dir(home);
    let config_path = kimi_dir.join("config.toml");
    let mcp_path = kimi_dir.join("mcp.json");
    let expected_mcp = format!("127.0.0.1:{port}/mcp");

    let mcp_configured = read_json(&mcp_path)
        .map(|v| serde_json::to_string(&v).unwrap_or_default().contains(&expected_mcp))
        .unwrap_or(false)
        || std::fs::read_to_string(&config_path)
            .ok()
            .is_some_and(|text| text.contains(&expected_mcp));

    let hooks_configured = std::fs::read_to_string(&config_path)
        .ok()
        .is_some_and(|text| text.contains(KIMI_HOOK));

    let installed = which_in_path("kimi").is_some();
    let detected = installed || kimi_dir.exists();

    HarnessStatus {
        kind: HarnessKind::KimiCli,
        display_name: HarnessKind::KimiCli.display_name().to_string(),
        installed,
        detected,
        mcp_configured,
        hooks_configured,
        config_path: config_path.to_string_lossy().to_string(),
        detail: String::new(),
    }
}

fn codex_relay(entry: &Value) -> bool {
    entry["command"].as_str().is_some_and(|cmd| {
        cmd.split_whitespace().any(|word| {
            Path::new(word.trim_matches(['\'', '"'])).file_name()
                .is_some_and(|name| name == "codex-events.py")
        })
    })
}

fn has_codex_relay(group: &Value) -> bool {
    group["hooks"].as_array().is_some_and(|hooks| hooks.iter().any(codex_relay))
}

fn detect_codex(home: &Path, port: u16) -> HarnessStatus {
    let codex_dir = home.join(".codex");
    let config_path = codex_dir.join("config.toml");
    let hooks_path = codex_dir.join("hooks.json");

    let mcp_configured = std::fs::read_to_string(&config_path)
        .ok()
        .is_some_and(|text| text.contains(&format!("127.0.0.1:{port}/mcp")));

    let hooks_configured = read_json(&hooks_path)
        .map(|v| CODEX_EVENTS.iter().any(|event| {
            v["hooks"][*event].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| has_codex_relay(entry)
                    || entry.to_string().contains(CODEX_HOOK))
            })
        }))
        .unwrap_or(false);

    let installed = which_in_path("codex").is_some();
    let detected = installed || codex_dir.exists();

    HarnessStatus {
        kind: HarnessKind::Codex,
        display_name: HarnessKind::Codex.display_name().to_string(),
        installed,
        detected,
        mcp_configured,
        hooks_configured,
        config_path: config_path.to_string_lossy().to_string(),
        detail: if hooks_configured { CODEX_TRUST.into() } else { String::new() },
    }
}

fn detect_cursor(home: &Path, _port: u16) -> HarnessStatus {
    let cursor_dir = home.join(".cursor");
    let config_path = cursor_dir.join("mcp.json");
    let hooks_path = cursor_dir.join("hooks.json");

    let mcp_configured = read_json(&config_path)
        .map(|v| {
            v.get("mcpServers")
                .and_then(|m| m.get("murmur"))
                .is_some_and(Value::is_object)
        })
        .unwrap_or(false);

    let hooks_configured = read_json(&hooks_path)
        .map(|v| serde_json::to_string(&v).unwrap_or_default().contains(CURSOR_HOOK))
        .unwrap_or(false);

    let installed = which_in_path("cursor").is_some()
        || Path::new("/opt/cursor").exists()
        || Path::new("/usr/share/cursor").exists();
    let detected = installed || cursor_dir.exists();

    HarnessStatus {
        kind: HarnessKind::Cursor,
        display_name: HarnessKind::Cursor.display_name().to_string(),
        installed,
        detected,
        mcp_configured,
        hooks_configured,
        config_path: config_path.to_string_lossy().to_string(),
        detail: String::new(),
    }
}

fn detect_hermes(home: &Path, port: u16) -> HarnessStatus {
    let hermes_dir = home.join(".hermes");
    let config_path = hermes_dir.join("config.yaml");

    let text = std::fs::read_to_string(&config_path).unwrap_or_default();
    let mcp_configured = text.contains("murmur") && text.contains(&format!("127.0.0.1:{port}"));
    let hooks_configured = text.lines().any(|line| {
        line.contains(HERMES_HOOK) && line.contains("command") && !line.trim_start().starts_with('#')
    });

    let installed = which_in_path("hermes").is_some();
    let detected = installed || hermes_dir.exists();

    HarnessStatus {
        kind: HarnessKind::Hermes,
        display_name: HarnessKind::Hermes.display_name().to_string(),
        installed,
        detected,
        mcp_configured,
        hooks_configured,
        config_path: config_path.to_string_lossy().to_string(),
        detail: String::new(),
    }
}

fn which_in_path(binary: &str) -> Option<PathBuf> {
    crate::cli_bridge::find_in_path(binary)
}

pub fn detect_harnesses_in_home(home: &Path, port: u16) -> Vec<HarnessStatus> {
    vec![
        detect_antigravity(home, port),
        detect_claude_code(home, port),
        detect_kimi_cli(home, port),
        detect_codex(home, port),
        detect_cursor(home, port),
        detect_hermes(home, port),
    ]
}

pub fn detect_harnesses(port: u16) -> Vec<HarnessStatus> {
    // Use the same profile as connect_harness. Explorer does not normally set HOME.
    dirs::home_dir()
        .map(|home| detect_harnesses_in_home(&home, port))
        .unwrap_or_default()
}

const CODEX_TRUST: &str = "Open /hooks in Codex, review and trust the Murmur commands in ~/.codex/hooks.json. If the new entries are missing, restart Codex and resume this conversation.";

type ConfigResult<T> = Result<T, String>;

struct Change {
    path: PathBuf,
    original: Option<String>,
    updated: String,
}

fn read_config(path: &Path) -> ConfigResult<Option<String>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.permissions().readonly() => {
            Err(format!("{} is read-only.", path.display()))
        }
        Ok(meta) if meta.is_file() => std::fs::read_to_string(path)
            .map(Some)
            .map_err(|_| format!("Could not read {}.", path.display())),
        Ok(_) => Err(format!("Expected a regular file at {}.", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(format!("Could not inspect {}.", path.display())),
    }
}

fn prepare(path: &Path, edit: impl FnOnce(&str) -> ConfigResult<String>) -> ConfigResult<Change> {
    let original = read_config(path)?;
    let updated = edit(original.as_deref().unwrap_or(""))
        .map_err(|reason| format!("Cannot update {}. {reason}", path.display()))?;
    Ok(Change { path: path.to_owned(), original, updated })
}

impl Change {
    fn save(&self) -> ConfigResult<bool> {
        if self.original.as_deref() == Some(self.updated.as_str()) {
            return Ok(false);
        }
        let path = &self.path;
        let parent = path.parent().ok_or("Invalid config location.")?;
        let failed = || format!("Could not write {}.", path.display());
        std::fs::create_dir_all(parent).map_err(|_| failed())?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|_| failed())?;
        tmp.write_all(self.updated.as_bytes()).map_err(|_| failed())?;
        #[cfg(unix)]
        if self.original.is_some() {
            use std::os::unix::fs::PermissionsExt;
            let mode = path.symlink_metadata().map_err(|_| failed())?.permissions().mode();
            tmp.as_file().set_permissions(std::fs::Permissions::from_mode(mode & 0o777))
                .map_err(|_| failed())?;
        }
        tmp.as_file().sync_all().map_err(|_| failed())?;
        if read_config(path)? != self.original {
            return Err(format!("{} changed during setup. Retry the connection.", path.display()));
        }
        if self.original.is_some() {
            tmp.persist(path).map_err(|_| failed())?;
        } else {
            tmp.persist_noclobber(path).map_err(|_| failed())?;
        }
        Ok(true)
    }
}

// serde_json::Value normally keeps the last duplicate property. Reject any
// ambiguous document before reserializing settings that may include secrets.
struct UniqueKeys;

impl<'de> serde::Deserialize<'de> for UniqueKeys {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Self)
    }
}

impl<'de> serde::de::Visitor<'de> for UniqueKeys {
    type Value = Self;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON without duplicate keys")
    }

    fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
        let mut keys = std::collections::HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key) {
                return Err(serde::de::Error::custom("duplicate key"));
            }
            map.next_value::<Self>()?;
        }
        Ok(self)
    }

    fn visit_seq<S: serde::de::SeqAccess<'de>>(self, mut seq: S) -> Result<Self, S::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_unit<E>(self) -> Result<Self, E> { Ok(self) }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> { Ok(self) }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> { Ok(self) }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> { Ok(self) }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> { Ok(self) }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> { Ok(self) }
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut Value) -> ConfigResult<()>) -> ConfigResult<Change> {
    let change = prepare(path, |text| {
        let mut value: Value = if text.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str::<UniqueKeys>(text).map_err(|_| "Invalid JSON or duplicate keys.")?;
            serde_json::from_str(text).map_err(|_| "Invalid JSON.")?
        };
        if !value.is_object() {
            return Err("Expected a JSON object.".into());
        }
        let original = value.clone();
        edit(&mut value)?;
        if value == original && !text.trim().is_empty() {
            return Ok(text.to_owned());
        }
        serde_json::to_string_pretty(&value).map_err(|_| "Could not encode JSON.".into())
    })?;
    if change.original.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err(format!("Empty JSON file at {}.", path.display()));
    }
    Ok(change)
}

fn object<'a>(root: &'a mut Value, key: &str) -> ConfigResult<&'a mut Value> {
    let item = root.as_object_mut().ok_or("Invalid JSON structure.")?
        .entry(key).or_insert_with(|| json!({}));
    if !item.is_object() {
        return Err(format!("Expected {key} to be an object."));
    }
    Ok(item)
}

const MCP_COLLISION: &str = "Review your existing Murmur server entry. Connect cannot change a custom or disabled server.";

fn local_mcp(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .and_then(|tail| tail.strip_suffix("/mcp"))
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|port| port != 0 && mcp_url(port) == url)
}

fn disabled(entry: &Value) -> bool {
    entry["enabled"] == false || entry["disabled"] == true
}

fn mcp_json(path: &Path, kind: HarnessKind, port: u16) -> ConfigResult<Change> {
    edit_json(path, |root| {
        let servers = object(root, "mcpServers")?;
        let key = if kind == HarnessKind::Antigravity { "serverUrl" } else { "url" };
        let mut generated = json!({(key): mcp_url(port)});
        if kind == HarnessKind::ClaudeCode {
            generated["type"] = json!("http");
        }
        if let Some(server) = servers.get("murmur") {
            let old = server[key].as_str().ok_or(MCP_COLLISION)?;
            if disabled(server) || server.get("command").is_some()
                || server.get("type").is_some_and(|v| v != "http")
            {
                return Err(MCP_COLLISION.into());
            }
            if old == mcp_url(port) {
                return Ok(());
            }
            let mut previous = generated.clone();
            previous[key] = json!(old);
            if !local_mcp(old) || server != &previous {
                return Err(MCP_COLLISION.into());
            }
        }
        servers["murmur"] = generated;
        Ok(())
    })
}

// Remove only commands generated by Murmur, including the previous curl form.
// A user script may reference the same endpoint without being ours to replace.
fn generated(command: &Value, route: &str) -> bool {
    let Some(cmd) = command["command"].as_str() else { return false };
    let Some((_, rest)) = cmd.split_once("http://127.0.0.1:") else { return false };
    let Some((port, _)) = rest.split_once(route) else { return false };
    let Ok(port) = port.parse::<u16>() else { return false };
    let url = format!("http://127.0.0.1:{port}{route}");
    ["0.25", "0.5", "2", "3", "15"].iter().any(|time| {
        let current = legacy_curl_command(&url, time);
        if cmd == curl_hook_command(&url, time) { return true; }
        cmd == current || cmd == current.replace("curl -q --noproxy \"*\" ", "curl ")
    })
}

fn merge_hooks(root: &mut Value, kind: HarnessKind, port: u16) -> ConfigResult<()> {
    use HarnessKind::*;
    if root["disableAllHooks"] == true {
        return Err("Hooks are disabled. Review the agent's hook settings.".into());
    }
    let (route, additions, dst) = match kind {
        Antigravity => {
            let dst = object(root, "murmur-telemetry")?;
            if disabled(dst) || dst.get("enabled").is_some_and(|value| !value.is_boolean()) {
                return Err("Review the disabled Murmur hooks in Antigravity.".into());
            }
            dst.as_object_mut().unwrap().entry("enabled").or_insert(json!(true));
            (ANTIGRAVITY_HOOK, antigravity_hooks(port)["murmur-telemetry"].take(), dst)
        }
        ClaudeCode => (CLAUDE_CODE_HOOK, claude_code_hooks(port), object(root, "hooks")?),
        Codex => {
            let dst = object(root, "hooks")?;
            let mut additions = codex_hooks(port);
            // Earlier versions also registered SessionStart. Repair its old
            // wildcard only for installations carrying our generated wrapper.
            if dst["SessionStart"].as_array().is_some_and(|groups| {
                groups.iter().any(|group| generated(&group["hooks"][0], CODEX_HOOK))
            }) {
                additions["SessionStart"] = additions["PreToolUse"].clone();
            }
            (CODEX_HOOK, additions, dst)
        }
        Cursor => {
            root.as_object_mut().unwrap().entry("version").or_insert(json!(1));
            (CURSOR_HOOK, cursor_hooks(port), object(root, "hooks")?)
        }
        _ => return Err("Unsupported hook format.".into()),
    };
    for (event, entries) in additions.as_object().unwrap() {
        let Some(add) = entries.as_array() else { continue };
        let array = dst.as_object_mut().unwrap().entry(event)
            .or_insert_with(|| json!([])).as_array_mut()
            .ok_or_else(|| format!("Expected a hook list for {event}."))?;
        if array.iter().any(|e| !e.is_object() || e.get("hooks").is_some_and(|v| !v.is_array())) {
            return Err(format!("Malformed hook for {event}."));
        }
        // Only replace the complete wrapper we generated. Removing one child
        // from a custom group and appending it unconditionally widens its scope.
        let mut keep = Vec::new();
        let mut custom = false;
        for entry in array.drain(..) {
            let grouped = entry.get("hooks").is_some();
            let children = entry["hooks"].as_array().map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(&entry));
            if let Some(cmd) = children.iter().find(|c| generated(c, route)) {
                let mut previous = add[0].clone();
                if grouped && previous.get("hooks").is_some() {
                    previous["hooks"][0]["command"] = cmd["command"].clone();
                    if kind == Codex && entry["matcher"] == "*" {
                        previous["matcher"] = json!("*");
                    }
                } else if !grouped && previous.get("command").is_some() {
                    previous["command"] = cmd["command"].clone();
                }
                if entry == previous {
                    continue;
                }
                if !cmd["command"].as_str().is_some_and(|s| {
                    s.contains(&format!("http://127.0.0.1:{port}{route}"))
                }) {
                    return Err(format!("Review your customized Murmur hook for {event}."));
                }
            }
            if (kind == Codex && has_codex_relay(&entry))
                || children.iter().any(|c| c["command"].as_str().is_some_and(|s| s.contains(route)))
            {
                if disabled(&entry) || children.iter().any(disabled) {
                    return Err(format!("Review your disabled Murmur hook for {event}."));
                }
                custom = true;
            }
            keep.push(entry);
        }
        *array = keep;
        if !custom {
            array.extend_from_slice(add);
        }
    }
    Ok(())
}

fn codex_config(text: &str, port: u16) -> ConfigResult<String> {
    use toml_edit::{DocumentMut, Item, Table};
    let mut doc = text.parse::<DocumentMut>().map_err(|_| "Invalid TOML.")?;
    let servers = doc.as_table_mut().entry("mcp_servers").or_insert(Item::Table(Table::new()))
        .as_table_mut().ok_or("Expected TOML server tables.")?;
    let url = mcp_url(port);
    if let Some(existing) = servers.get("murmur") {
        let table = existing.as_table().ok_or(MCP_COLLISION)?;
        let old = table.get("url").and_then(Item::as_str).ok_or(MCP_COLLISION)?;
        if table.contains_key("command") || table.get("enabled").and_then(Item::as_bool) == Some(false) {
            return Err(MCP_COLLISION.into());
        }
        if old == url {
            return Ok(text.to_owned());
        }
        if table.len() != 1 || !local_mcp(old) {
            return Err(MCP_COLLISION.into());
        }
    }
    let table = servers.entry("murmur").or_insert(Item::Table(Table::new()))
        .as_table_mut().ok_or(MCP_COLLISION)?;
    table.insert("url", toml_edit::value(url));
    Ok(doc.to_string())
}

fn kimi_config(text: &str, port: u16) -> ConfigResult<String> {
    use toml_edit::DocumentMut;
    text.parse::<DocumentMut>().map_err(|_| "Invalid TOML.")?;
    let error = "Review the existing Murmur hook markers in Kimi.";
    let mut output = text.to_owned();
    let block = kimi_hooks_toml_block(port);
    match (text.find(KIMI_HOOK_BEGIN), text.find(KIMI_HOOK_END)) {
        (None, None) => {
            if !text.is_empty() && !text.ends_with('\n') { output.push('\n'); }
            output.push_str(&block);
        }
        (Some(start), Some(end)) if end > start && text.matches(KIMI_HOOK_BEGIN).count() == 1
            && text.matches(KIMI_HOOK_END).count() == 1 => {
            if !text.lines().any(|line| line == KIMI_HOOK_BEGIN)
                || !text.lines().any(|line| line == KIMI_HOOK_END)
            {
                return Err(error.into());
            }
            let end = end + KIMI_HOOK_END.len();
            let old = &text[start..end];
            let (_, tail) = old.split_once("http://127.0.0.1:").ok_or(error)?;
            let (port, _) = tail.split_once(KIMI_HOOK).ok_or(error)?;
            let expected = kimi_hooks_toml_block(port.parse().map_err(|_| error)?);
            let expected = expected.trim_end();
            let legacy = expected.replace(r#"curl -q --noproxy \"*\" "#, "curl ")
                .replace("command = ", "matcher = \"*\"\ncommand = ");
            if old != expected && old != legacy {
                return Err(error.into());
            }
            output.replace_range(start..end, block.trim_end());
        }
        _ => return Err(error.into()),
    }
    let parsed = output.parse::<DocumentMut>().map_err(|_| error)?;
    let entries = parsed.get("hooks").and_then(|a| a.as_array_of_tables()).ok_or(error)?;
    let generated_count = entries.iter().filter(|entry| {
        entry.get("command").and_then(|v| v.as_str()).is_some_and(|cmd| cmd.contains(KIMI_HOOK))
    }).count();
    if generated_count != block.matches("[[hooks]]").count() {
        return Err(error.into());
    }
    Ok(output)
}

fn retire_links(home: &Path) -> String {
    let mut retired = String::new();
    // Remove symlinked local-orchestrator plugin directory safely (never deletes source dir!).
    let plugin_dir = home
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("local-orchestrator");
    if let Ok(meta) = plugin_dir.symlink_metadata()
        && meta.file_type().is_symlink()
        && std::fs::remove_file(&plugin_dir).is_ok()
    {
        retired.push_str("removed local-orchestrator symlink; ");
    }

    for bin_name in ["local-orch", "local-coder"] {
        let bin_path = home.join(".local").join("bin").join(bin_name);
        if let Ok(meta) = bin_path.symlink_metadata()
            && meta.file_type().is_symlink()
            && let Ok(target) = std::fs::read_link(&bin_path)
            && target.to_string_lossy().contains("local-orchestrator")
            && std::fs::remove_file(&bin_path).is_ok()
        {
            retired.push_str(&format!("removed legacy {bin_name} symlink; "));
        }
    }

    retired
}

fn changes(home: &Path, req: &HarnessConnectRequest, port: u16) -> ConfigResult<Vec<Change>> {
    use HarnessKind::*;
    let kind = req.harness;
    let mut changes = Vec::new();
    let hooks = match kind {
        Hermes => {
            changes.push(prepare(&home.join(".hermes/config.yaml"), |text| {
                hermes::update(text, port, req.enable_hooks)
            })?);
            return Ok(changes);
        }
        KimiCli => {
            let dir = kimi_dir(home);
            changes.push(mcp_json(&dir.join("mcp.json"), kind, port)?);
            if req.enable_hooks {
                changes.push(prepare(&dir.join("config.toml"), |text| kimi_config(text, port))?);
            }
            return Ok(changes);
        }
        Codex => {
            changes.push(prepare(&home.join(".codex/config.toml"), |text| codex_config(text, port))?);
            home.join(".codex/hooks.json")
        }
        ClaudeCode => {
            changes.push(mcp_json(&home.join(".claude.json"), kind, port)?);
            home.join(".claude/settings.json")
        }
        Cursor => {
            changes.push(mcp_json(&home.join(".cursor/mcp.json"), kind, port)?);
            home.join(".cursor/hooks.json")
        }
        Antigravity => {
            changes.push(mcp_json(&home.join(".gemini/config/mcp_config.json"), kind, port)?);
            home.join(".gemini/config/hooks.json")
        }
    };
    let retire = kind == Antigravity && req.retire_legacy_local_orch;
    if req.enable_hooks || (retire && hooks.try_exists().map_err(|_| "Cannot inspect hooks.")?) {
        changes.push(edit_json(&hooks, |root| {
            if req.enable_hooks { merge_hooks(root, kind, port)?; }
            if retire {
                root.as_object_mut().unwrap().remove("local-orchestrator-guard");
                if let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) {
                    hooks.remove("local-orchestrator-guard");
                }
            }
            Ok(())
        })?);
    }
    Ok(changes)
}

pub fn connect_harness_in_home(
    home: &Path,
    req: &HarnessConnectRequest,
    port: u16,
) -> HarnessConnectResponse {
    let mut files_updated = Vec::new();
    let result = changes(home, req, port).and_then(|edits| {
        for change in edits {
            if change.save()? {
                files_updated.push(change.path.to_string_lossy().into_owned());
            }
        }
        let mut message = format!("{} configured.", req.harness.display_name());
        if req.enable_hooks {
            message.push(' ');
            message.push_str(match req.harness {
                HarnessKind::Codex => CODEX_TRUST,
                HarnessKind::Hermes => "Restart Hermes and review the new hook commands when prompted.",
                HarnessKind::ClaudeCode => "Open /hooks in Claude Code to review the commands. Restart if necessary.",
                HarnessKind::Antigravity => "Restart Antigravity and review the Murmur hooks.",
                HarnessKind::Cursor => "Reload the Cursor window and review the hooks in Settings.",
                HarnessKind::KimiCli => "Restart Kimi Code CLI and review the entries with /hooks.",
            });
        }
        if req.harness == HarnessKind::Antigravity && req.retire_legacy_local_orch {
            message.push(' ');
            message.push_str(&retire_links(home));
        }
        Ok(message)
    });
    HarnessConnectResponse {
        ok: result.is_ok(),
        harness: req.harness,
        message: result.unwrap_or_else(|error| error),
        files_updated,
    }
}

pub fn connect_harness(req: &HarnessConnectRequest, port: u16) -> HarnessConnectResponse {
    match dirs::home_dir() {
        Some(home) => connect_harness_in_home(&home, req, port),
        None => HarnessConnectResponse {
            ok: false,
            harness: req.harness,
            message: "Could not locate your home directory.".into(),
            files_updated: Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::HarnessConnectRequest;

    fn request(kind: HarnessKind, enable_hooks: bool, retire: bool) -> HarnessConnectRequest {
        HarnessConnectRequest {
            harness: kind,
            enable_hooks,
            retire_legacy_local_orch: retire,
        }
    }

    #[test]
    fn reapplying_upgrades_only_generated_delegate_hooks() {
        let url = format!("http://127.0.0.1:11435{CODEX_HOOK}");
        let mut config = json!({"hooks":codex_hooks(11435)});
        config["hooks"]["Stop"][0]["hooks"][0]["command"] = json!(legacy_curl_command(&url, "15"));
        merge_hooks(&mut config, HarnessKind::Codex, 11435).unwrap();
        assert_eq!(config["hooks"], codex_hooks(11435));
        assert!(config["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str().unwrap().contains("X-Murmur-Delegate-Id"));
    }

    #[cfg(unix)]
    #[test]
    fn curl_header_is_optional_and_cannot_contain_newlines() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let curl = dir.path().join("curl");
        std::fs::write(&curl, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
        std::fs::set_permissions(curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let command = curl_hook_command("http://127.0.0.1:11435/api/v1/hooks/codex", "2");
        for id in ["", "cli-7", "cli-7\nOther: value"] {
            let result = std::process::Command::new("/bin/sh")
                .args(["-c", &command])
                .env_clear()
                .env("PATH", std::env::join_paths([dir.path(), Path::new("/bin")]).unwrap())
                .env("MURMUR_DELEGATE_ID", id)
                .output().unwrap();
            let options = String::from_utf8(result.stdout).unwrap();
            assert!(options.contains("--data-binary\n@-"), "{options}");
            assert_eq!(options.contains("X-Murmur-Delegate-Id: cli-7"), id == "cli-7");
        }
    }

    #[test]
    fn repeated_setup_is_a_noop_for_every_connector() {
        let dir = tempfile::tempdir().unwrap();
        for kind in HarnessKind::ALL {
            let req = request(kind, true, false);
            let first = connect_harness_in_home(dir.path(), &req, 11435);
            assert!(first.ok, "{kind:?}: {}", first.message);
            let again = connect_harness_in_home(dir.path(), &req, 11435);
            assert!(again.ok && again.files_updated.is_empty(), "{again:?}");
            let moved = connect_harness_in_home(dir.path(), &req, 11436);
            assert!(moved.ok && !moved.files_updated.is_empty(), "{moved:?}");
            for file in moved.files_updated {
                let text = std::fs::read_to_string(&file).unwrap();
                assert!(!text.contains("127.0.0.1:11435"), "{file}");
            }
        }
    }

    #[test]
    fn codex_keeps_reviewed_relay_and_unrelated_settings() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = home.join(".codex/hooks.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let custom = json!({"hooks":[{"type":"command","command":"python3 /tmp/codex-events.py"}]});
        let hooks = json!({"hooks": {"PreToolUse": [custom], "Other": [{"name":"keep"}]}});
        std::fs::write(&path, hooks.to_string()).unwrap();
        assert!(detect_codex(home, 11435).hooks_configured);
        let config = home.join(".codex/config.toml");
        std::fs::write(&config, "[mcp_servers.murmur]\nurl = \"http://127.0.0.1:11435/mcp\"\nenabled = true\n# keep this\n").unwrap();
        let result = connect_harness_in_home(home, &request(HarnessKind::Codex, true, false), 11435);
        assert!(result.ok && result.message.contains("/hooks"));
        let updated = read_json(&path).unwrap();
        assert_eq!(updated["hooks"]["PreToolUse"], json!([custom]));
        assert_eq!(updated["hooks"]["Other"], hooks["hooks"]["Other"]);
        for event in CODEX_EVENTS {
            let entries = updated["hooks"][event].as_array().unwrap();
            assert_eq!(entries.len(), 1);
            assert!(entries[0].get("matcher").is_none());
        }
        let text = std::fs::read_to_string(config).unwrap();
        assert!(text.contains("enabled = true") && text.contains("# keep this"));
    }

    #[test]
    fn customized_hook_groups_are_never_broadened_or_retargeted() {
        let custom = json!({"type":"command","command":"my-other-script"});
        let mut old = grouped_hook_entry("http://127.0.0.1:11435/api/v1/hooks/codex", 2);
        old[0]["matcher"] = json!("^Read$");
        old[0]["hooks"].as_array_mut().unwrap().push(custom.clone());
        let mut hooks = json!({"hooks":{"PreToolUse":old}});
        merge_hooks(&mut hooks, HarnessKind::Codex, 11435).unwrap();
        assert_eq!(hooks["hooks"]["PreToolUse"], old);
        assert!(merge_hooks(&mut hooks, HarnessKind::Codex, 11436).is_err());
    }

    #[test]
    fn legacy_codex_wrapper_is_upgraded_without_wildcard_regex() {
        let old = grouped_hook_entry("http://127.0.0.1:11333/api/v1/hooks/codex", 2);
        let mut hooks = json!({"hooks":{"PreToolUse":old, "SessionStart":old}});
        merge_hooks(&mut hooks, HarnessKind::Codex, 11435).unwrap();
        let fresh = codex_hooks(11435);
        assert!(fresh.get("SessionStart").is_none());
        assert_eq!(hooks["hooks"]["SessionStart"], fresh["PreToolUse"]);
        assert_eq!(hooks["hooks"]["PreToolUse"], fresh["PreToolUse"]);
    }

    #[test]
    fn refuses_custom_servers_disabled_hooks_and_ambiguous_input() {
        use HarnessKind::*;
        for (kind, name, source) in [
            (ClaudeCode, ".claude.json", r#"{"mcpServers":{"murmur":{"type":"http","url":"https://example.org/mcp","headers":{"key":"private"}}}}"#),
            (KimiCli, ".kimi/mcp.json", r#"{"mcpServers":{"murmur":{"url":"http://127.0.0.1:11434/mcp","headers":{"key":"private"}}}}"#),
            (Codex, ".codex/config.toml", "[mcp_servers.murmur]\nurl = 'http://127.0.0.1:11333/mcp'\nbearer_token_env_var = 'private'\n"),
            (Codex, ".codex/config.toml", "[mcp_servers.murmur]\nenabled = false\nurl = 'http://127.0.0.1:11435/mcp'\n"),
            (Antigravity, ".gemini/config/hooks.json", r#"{"murmur-telemetry":{"enabled":false}}"#),
            (ClaudeCode, ".claude/settings.json", r#"{"disableAllHooks":true}"#),
            (ClaudeCode, ".claude/settings.json", r#"{"hooks":{"Stop":[{"command":"private","command":"b"}]}}"#),
            (KimiCli, ".kimi/config.toml", "# prefix # BEGIN MURMUR HOOKS\n# END MURMUR HOOKS\n"),
            (Hermes, ".hermes/config.yaml", "mcp_servers:\n  murmur: { url: 'https://example.org/mcp' }\n"),
            (Hermes, ".hermes/config.yaml", "murmur_hook_url: https://example.org/private\n"),
            (Hermes, ".hermes/config.yaml", "mcp_servers: \n  first: {}\nmcp_servers:\n  murmur: { url: \"http://127.0.0.1:11435/mcp\" }\n  extra: {}\n"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, source).unwrap();
            let result = connect_harness_in_home(dir.path(), &request(kind, true, false), 11435);
            assert!(!result.ok && result.files_updated.is_empty(), "{name}");
            assert!(!result.message.contains("private"));
            assert_eq!(std::fs::read_to_string(path).unwrap(), source);
        }
    }

    #[test]
    fn malformed_files_are_preserved_without_partial_setup() {
        use HarnessKind::*;
        for (kind, name, bad) in [
            (ClaudeCode, ".claude/settings.json", r#"{"hooks":{"Stop":{}}}"#),
            (Codex, ".codex/hooks.json", "{bad"),
            (Codex, ".codex/config.toml", "[unterminated"),
            (Cursor, ".cursor/mcp.json", r#"{"mcpServers":"bad"}"#),
            (Antigravity, ".gemini/config/hooks.json", "[]"),
            (KimiCli, ".kimi/config.toml", "# BEGIN MURMUR HOOKS\n# unrelated\n"),
            (Hermes, ".hermes/config.yaml", "hooks: [unclosed"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bad).unwrap();
            let result = connect_harness_in_home(dir.path(), &request(kind, true, false), 11435);
            assert!(!result.ok && result.files_updated.is_empty(), "{name}");
            assert_eq!(std::fs::read_to_string(path).unwrap(), bad);
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_targets_are_untouched_and_config_stays_private() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude.json");
        let target = dir.path().join("unrelated.json");
        std::fs::write(&target, "{}").unwrap();
        symlink(&target, &path).unwrap();
        let req = request(HarnessKind::ClaudeCode, true, false);
        assert!(!connect_harness_in_home(dir.path(), &req, 11435).ok);
        assert_eq!(std::fs::read_to_string(target).unwrap(), "{}");
        std::fs::remove_file(&path).unwrap();
        assert!(connect_harness_in_home(dir.path(), &req, 11435).ok);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(connect_harness_in_home(dir.path(), &req, 11436).ok);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        assert!(!connect_harness_in_home(dir.path(), &req, 11437).ok);
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o400);
    }

    #[test]
    fn hermes_registers_native_events_without_overriding_consent_or_custom_hooks() {
        let before = "hooks:\n  pre_tool_call:\n    - command: my-own-command\nhooks_auto_accept: false\n";
        let after = hermes::update(before, 11435, true).unwrap();
        assert!(after.contains("hooks_auto_accept: false"));
        assert!(after.contains("command: my-own-command"));
        assert_eq!(after.matches("pre_tool_call:").count(), 1);
        assert!(after.contains("post_tool_call:"));
        assert!(after.contains("subagent_stop:"));
        assert_eq!(after, hermes::update(&after, 11435, true).unwrap());
    }

    #[test]
    fn test_detect_all_six_harnesses_present() {
        let dir = tempfile::tempdir().unwrap();
        let statuses = detect_harnesses_in_home(dir.path(), 11435);
        assert_eq!(statuses.len(), 6);
        assert!(statuses.iter().any(|s| s.kind == HarnessKind::KimiCli));
    }

    #[test]
    fn test_connect_antigravity_uses_flat_and_grouped_schema() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::write(
            home.join(".gemini/config/mcp_config.json"),
            json!({ "mcpServers": { "other": { "serverUrl": "http://x/mcp" } } }).to_string(),
        )
        .unwrap();

        let resp = connect_harness_in_home(
            home,
            &request(HarnessKind::Antigravity, true, false),
            11435,
        );
        assert!(resp.ok);

        let hooks: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap(),
        )
        .unwrap();
        let mt = &hooks["murmur-telemetry"];
        assert_eq!(mt["enabled"].as_bool(), Some(true));
        // Flat arrays for SessionStart / PreInvocation / Stop:
        assert_eq!(mt["SessionStart"][0]["type"].as_str(), Some("command"));
        assert_eq!(mt["PreInvocation"][0]["type"].as_str(), Some("command"));
        assert_eq!(mt["Stop"][0]["type"].as_str(), Some("command"));
        // Grouped matcher arrays for PreToolUse / PostToolUse:
        assert_eq!(mt["PreToolUse"][0]["matcher"].as_str(), Some("*"));
        assert_eq!(
            mt["PreToolUse"][0]["hooks"][0]["type"].as_str(),
            Some("command")
        );
        assert_eq!(mt["PostToolUse"][0]["matcher"].as_str(), Some("*"));
    }

    #[test]
    fn test_connect_antigravity_retire_local_orchestrator() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        let source = home.join("Personal-Configs/local-orchestrator");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("mod.rs"), "pub fn guard() {}").unwrap();
        let link = home.join(".gemini/config/plugins/local-orchestrator");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&source, &link).unwrap();

        std::fs::write(
            home.join(".gemini/config/hooks.json"),
            json!({ "hooks": { "local-orchestrator-guard": { "type": "command" } } }).to_string(),
        )
        .unwrap();

        let resp = connect_harness_in_home(
            home,
            &request(HarnessKind::Antigravity, false, true),
            11435,
        );
        assert!(resp.ok);
        assert!(resp.message.contains("local-orchestrator"));
        assert!(link.symlink_metadata().is_err(), "symlink removed");
        assert!(source.join("mod.rs").exists(), "source files untouched");
    }

    #[test]
    fn test_connect_claude_code_includes_agent_team_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".claude")).unwrap();

        let resp = connect_harness_in_home(
            home,
            &request(HarnessKind::ClaudeCode, true, false),
            11435,
        );
        assert!(resp.ok);
        let settings: Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        )
        .unwrap();
        assert!(settings["hooks"]["SubagentStart"].is_array());
        assert!(settings["hooks"]["SubagentStop"].is_array());
        assert!(settings["hooks"]["TeammateIdle"].is_array());
        assert!(settings["hooks"]["PostToolUseFailure"].is_array());
        assert!(settings["hooks"]["TaskCreated"].is_array());
    }

    #[test]
    fn test_connect_kimi_cli_mcp_and_idempotent_toml_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".kimi")).unwrap();
        std::fs::write(
            home.join(".kimi/config.toml"),
            "default_model = \"kimi-k2.5\"\n",
        )
        .unwrap();

        let resp1 = connect_harness_in_home(
            home,
            &request(HarnessKind::KimiCli, true, false),
            11435,
        );
        let resp2 = connect_harness_in_home(
            home,
            &request(HarnessKind::KimiCli, true, false),
            11435,
        );
        assert!(resp1.ok && resp2.ok);

        let toml = std::fs::read_to_string(home.join(".kimi/config.toml")).unwrap();
        assert!(toml.contains("default_model = \"kimi-k2.5\""));
        assert_eq!(toml.matches(KIMI_HOOK_BEGIN).count(), 1);
        assert!(toml.contains("event = \"SubagentStart\""));
        assert!(toml.contains("/api/v1/hooks/kimi"));

        let statuses = detect_harnesses_in_home(home, 11435);
        let kimi = statuses
            .iter()
            .find(|s| s.kind == HarnessKind::KimiCli)
            .unwrap();
        assert!(kimi.detected);
        assert!(kimi.mcp_configured);
        assert!(kimi.hooks_configured);
    }

    #[test]
    fn test_connect_codex_cursor_and_hermes_with_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        let _ = connect_harness_in_home(home, &request(HarnessKind::Codex, true, false), 11435);
        let _ = connect_harness_in_home(home, &request(HarnessKind::Cursor, true, false), 11435);
        let _ = connect_harness_in_home(home, &request(HarnessKind::Hermes, true, false), 11435);

        let statuses = detect_harnesses_in_home(home, 11435);
        for kind in [HarnessKind::Codex, HarnessKind::Cursor, HarnessKind::Hermes] {
            let st = statuses.iter().find(|s| s.kind == kind).unwrap();
            assert!(st.mcp_configured, "{:?} mcp should be configured", kind);
            assert!(st.hooks_configured, "{:?} hooks should be configured", kind);
        }
    }

    #[test]
    fn test_connect_hermes_merges_existing_mcp_servers_and_heals_duplicate_key() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".hermes")).unwrap();
        let existing = concat!(
            "model:\n",
            "  default: test\n",
            "mcp_servers:\n",
            "  ghidra:\n",
            "    command: /usr/bin/env\n",
            "plugins:\n",
            "  enabled: []\n",
        );
        std::fs::write(home.join(".hermes/config.yaml"), existing).unwrap();

        let resp1 = connect_harness_in_home(home, &request(HarnessKind::Hermes, true, false), 11435);
        assert!(resp1.ok);
        let yaml1 = std::fs::read_to_string(home.join(".hermes/config.yaml")).unwrap();
        assert_eq!(yaml1.matches("\nmcp_servers:").count(), 1);
        assert!(yaml1.contains("  ghidra:\n"));
        assert!(yaml1.contains("  murmur: { url: \"http://127.0.0.1:11435/mcp\" }\nplugins:"));
        assert!(yaml1.contains("murmur_hook_url: \"http://127.0.0.1:11435/api/v1/hooks/hermes\""));

        // Re-running is idempotent and also heals a previously duplicated `mcp_servers:` stanza.
        let duplicated = format!(
            "{existing}\nmcp_servers:\n  murmur: {{ url: \"http://127.0.0.1:11435/mcp\" }}\nmurmur_hook_url: \"http://127.0.0.1:11435/api/v1/hooks/hermes\"\n"
        );
        std::fs::write(home.join(".hermes/config.yaml"), duplicated).unwrap();
        let resp2 = connect_harness_in_home(home, &request(HarnessKind::Hermes, true, false), 11435);
        assert!(resp2.ok);
        let yaml2 = std::fs::read_to_string(home.join(".hermes/config.yaml")).unwrap();
        assert_eq!(yaml2.matches("\nmcp_servers:").count(), 1);
        assert_eq!(yaml2.matches("murmur: {").count(), 1);
        assert_eq!(yaml2.matches("murmur_hook_url:").count(), 1);
    }
}
