//! Hermes uses a YAML mapping of event names to shell hook arrays.
//! Keep the source text (including comments) and verify changes against a
//! parsed copy. An unsupported shape leaves the original file untouched.

use super::{ConfigResult, HERMES_HOOK, mcp_url};
use serde_json::json;
use std::io::Write;
use std::process::{Command, Stdio};

pub(super) fn update(text: &str, port: u16, hooks: bool) -> ConfigResult<String> {
    let url = format!("http://127.0.0.1:{port}{HERMES_HOOK}");
    let payload = json!({
        "source": text,
        "url": mcp_url(port),
        "hook_url": url,
        "command": format!("/usr/bin/python3 -I -S -c '{RELAY}' {url}"),
        "enable": hooks,
    });
    // Use the system interpreter in isolated mode. No user modules, project
    // imports, file arguments, network lookups, or config data on stderr.
    let unavailable = "Hermes setup needs system Python 3 with PyYAML. You can configure mcp_servers.murmur and hooks manually in Hermes.";
    let mut child = Command::new("/usr/bin/python3")
        .args(["-I", "-B", "-c", EDIT])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| unavailable)?;
    let sent = child.stdin.take().ok_or(unavailable)?
        .write_all(payload.to_string().as_bytes());
    let output = child.wait_with_output().map_err(|_| unavailable)?;
    if output.status.code() == Some(2) {
        return Err(unavailable.into());
    }
    if sent.is_err() || !output.status.success() {
        return Err("Verify your Hermes YAML, mcp_servers and hooks. Connect cannot change custom or disabled entries.".into());
    }
    String::from_utf8(output.stdout).map_err(|_| "Invalid YAML encoding.".into())
}

// Hermes parses commands with shlex.split. Keep the URL a separate argument and
// never feed a server response back into Hermes' permission or context hooks.
const RELAY: &str = r#"
import http.client, json, sys, urllib.parse
try:
    event = json.load(sys.stdin)
    url = urllib.parse.urlsplit(sys.argv[1])
    data = {k:event[k] for k in ("hook_event_name","session_id","tool_name","cwd","tool_use_id") if isinstance(event.get(k),str)}
    extra = event.get("extra") or {}
    data["extra"] = {k:extra[k] for k in ("child_session_id","parent_session_id","tool_call_id") if isinstance(extra.get(k),str)}
    if event.get("error") or event.get("is_error"):
        data["error"] = "tool error"
    args = event.get("tool_input")
    if isinstance(args,dict) and str(args.get("path","")).split("/")[-1] == "SKILL.md":
        data["tool_input"] = {"path":"SKILL.md"}
    conn = http.client.HTTPConnection("127.0.0.1",url.port,timeout=0.5)
    conn.request("POST",url.path,json.dumps(data),{"Content-Type":"application/json"})
    conn.getresponse().close()
    conn.close()
except Exception:
    pass
print("{}")
"#;

const EDIT: &str = r##"
import copy, json, re, sys
try:
    import yaml
except ImportError:
    sys.exit(2)

data = json.load(sys.stdin)
source = data["source"]
url, hook_url = data["url"], data["hook_url"]

class Config(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        result = super().construct_mapping(node, deep)
        if len(result) != len(node.value):
            raise ValueError("duplicate or merged keys")
        return result

def load(text):
    obj = yaml.load(text, Loader=Config)
    if obj is None and not yaml.compose(text):
        return {}
    if not isinstance(obj, dict):
        raise ValueError("expected a mapping")
    return obj

# Repair only the exact redundant block written by legacy Murmur versions.
lines = source.splitlines(keepends=True)
if sum(line.rstrip() == "mcp_servers:" for line in lines) == 2:
    i = max(i for i,line in enumerate(lines) if line.rstrip() == "mcp_servers:")
    next_line = next((line for line in lines[i + 2:] if line.strip()), "")
    if (lines[i + 1].rstrip() == '  murmur: { url: ' + json.dumps(url) + ' }'
            and not next_line.startswith((" ", "\t"))):
        del lines[i:i + 2]
source = "".join(lines)
expected = copy.deepcopy(load(source))
if source and not source.endswith("\n"):
    source += "\n"

def section(name):
    global source
    if name not in expected:
        source += name + ":\n"
        expected[name] = {}
    lines = source.splitlines(keepends=True)
    start, = [i for i,line in enumerate(lines) if line.startswith(name + ":")]
    if expected[name] is None or expected[name] == {}:
        if lines[start].strip() in (name + ": {}", name + ": null", name + ": ~"):
            lines[start] = name + ":\n"
        expected[name] = {}
    if not isinstance(expected[name], dict):
        raise ValueError("expected mapping")
    end = start + 1
    while end < len(lines) and (lines[end].startswith(" ") or not lines[end].strip() or lines[end].startswith("#")):
        end += 1
    while end > start + 1 and not lines[end-1].strip():
        end -= 1
    return lines[:start+1], lines[start+1:end], lines[end:]

before, body, after = section("mcp_servers")
servers = expected["mcp_servers"]
if "murmur" not in servers:
    servers["murmur"] = {"url": url}
    body.append('  murmur: { url: ' + json.dumps(url) + ' }\n')
else:
    server = servers["murmur"]
    old = server["url"]
    if (not isinstance(old, str) or "command" in server
            or server.get("enabled") is False or server.get("disabled") is True):
        raise ValueError("conflicting URL")
    if old != url:
        if len(server) != 1 or not re.fullmatch(r"http://127\.0\.0\.1:[0-9]+/mcp", old):
            raise ValueError("custom server")
        index, = [i for i,line in enumerate(body) if line.startswith("  murmur:")]
        if old not in body[index]:
            index, = [i for i,line in enumerate(body) if i > index and line.startswith("    url:") and old in line]
        body[index] = body[index].replace(old, url, 1)
        server["url"] = url
source = "".join(before + body + after)

if data["enable"]:
    # Keep compatibility with installations that have a legacy relay.
    if "murmur_hook_url" not in expected:
        source += "murmur_hook_url: " + json.dumps(hook_url) + "\n"
    elif expected["murmur_hook_url"] != hook_url:
        if not re.fullmatch(r"http://127\.0\.0\.1:[0-9]+/api/v1/hooks/hermes", expected["murmur_hook_url"]):
            raise ValueError("custom relay")
        source = re.sub(r'^murmur_hook_url: .*$', 'murmur_hook_url: ' + json.dumps(hook_url), source, flags=re.M)
    expected["murmur_hook_url"] = hook_url
    before, body, after = section("hooks")
    hooks = expected["hooks"]
    for event in ["on_session_start", "pre_tool_call", "post_tool_call", "subagent_start", "subagent_stop", "on_session_end"]:
        header = "  " + event + ":"
        if event not in hooks:
            hooks[event] = []
            body.append(header + "\n")
        entries = hooks[event]
        if not isinstance(entries, list) or not all(isinstance(item,dict) for item in entries):
            raise ValueError("malformed hooks")
        index, = [i for i,line in enumerate(body) if line.startswith(header)]
        if body[index].rstrip() == header + " []":
            body[index] = header + "\n"
        item = {"command": data["command"], "timeout": 2}
        def render(row):
            return "    - " + json.dumps(row) + "\n"
        for old in entries:
            normalized = re.sub(r'http://127\.0\.0\.1:[0-9]+/api/v1/hooks/hermes', hook_url, old.get("command",""))
            if "/api/v1/hooks/hermes" in normalized:
                if old.get("enabled") is False or old.get("disabled") is True:
                    raise ValueError("disabled relay")
                if old.get("command") != normalized:
                    if dict(old, command=normalized) != item:
                        raise ValueError("custom relay")
                    body[body.index(render(old), index+1)] = render(item)
                    old.update(item)
                break
        else:
            body.insert(index+1, render(item))
            entries.insert(0, item)
    source = "".join(before + body + after)

if load(source) != expected:
    raise ValueError("unrelated settings changed")
sys.stdout.write(source)
"##;
