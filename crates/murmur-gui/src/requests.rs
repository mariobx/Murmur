#![forbid(unsafe_code)]

//! What an agent asks the user: permission for a tool call, or a form to fill in.

use std::collections::BTreeMap;

use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// `parts` hold everything the call would do.
    Permission { parts: Vec<Part>, options: Vec<Choice>, allowance: Option<Allowance> },
    Question { message: String, fields: Vec<Field> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub label: String,
    pub text: String,
    pub kind: PartKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartKind {
    Plain,
    Removed,
    Added,
    /// The agent's own words, which may not match what the call does.
    Claim,
}

/// One way to answer a permission request.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub allows: bool,
}

/// What the user can allow for the rest of the conversation instead of only once.
#[derive(Debug, Clone, PartialEq)]
pub enum Allowance {
    Edits,
    Command(String),
    WebSearches,
}

impl Allowance {
    /// `None` if this version does not know it, because the user could not tell what it covers.
    pub(crate) fn read(data: &Value) -> Option<Self> {
        match data["kind"].as_str()? {
            "edits" => Some(Self::Edits),
            "command" => Some(Self::Command(plain(data["input"]["command"].as_str()?))),
            "web_searches" => Some(Self::WebSearches),
            _ => None,
        }
    }

    pub fn button(&self) -> &'static str {
        match self {
            Self::Edits => "Allow edits for this agent",
            Self::Command(_) => "Allow this exact command",
            Self::WebSearches => "Allow web searches for this agent",
        }
    }

    pub fn warning(&self) -> &'static str {
        match self {
            Self::Edits => {
                "To stop asking about edits to files in its folder, except hidden ones. An edit can \
                 change what an allowed command does."
            }
            Self::Command(_) => {
                "To stop asking about this command, even if the files it uses have changed or the \
                 agent is in another folder."
            }
            Self::WebSearches => "To stop asking about web searches. They can include text from your files.",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub key: String,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub kind: FieldKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    /// Pick one, or several if `many`.
    Pick { options: Vec<PickOption>, many: bool },
    Text,
    Number { whole: bool },
    YesNo,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PickOption {
    pub value: String,
    pub label: String,
    pub description: String,
}

/// What the user filled in for one field.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    pub picks: Vec<String>,
    pub text: String,
}

impl Request {
    pub(crate) fn permission(data: &Value) -> Self {
        let options = data["options"].as_array().into_iter().flatten();
        let options = options.map(|option| Choice {
            id: string(&option["id"]),
            name: plain(&string(&option["name"])),
            allows: option["allows"] == true,
        });
        Self::Permission {
            parts: parts(&data["call"]),
            options: options.collect(),
            allowance: Allowance::read(&data["allowance"]),
        }
    }

    pub(crate) fn question(data: &Value) -> Self {
        let required = data["form"]["required"].as_array();
        let is_required = |key: &String| required.is_some_and(|keys| keys.iter().any(|k| k == key));
        let fields = data["form"]["properties"].as_object().into_iter().flatten();
        let fields = fields.map(|(key, schema)| Field {
            key: key.clone(),
            title: plain(schema["title"].as_str().unwrap_or(key)),
            description: plain(&string(&schema["description"])),
            required: is_required(key),
            kind: field_kind(schema),
        });
        Self::Question { message: plain(&string(&data["message"])), fields: fields.collect() }
    }
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn field_kind(schema: &Value) -> FieldKind {
    if let Some(options) = pick_options(schema) {
        return FieldKind::Pick { options, many: false };
    }
    match schema["type"].as_str() {
        Some("array") => match pick_options(&schema["items"]) {
            Some(options) => FieldKind::Pick { options, many: true },
            None => FieldKind::Unknown,
        },
        Some("string") => FieldKind::Text,
        Some("number") => FieldKind::Number { whole: false },
        Some("integer") => FieldKind::Number { whole: true },
        Some("boolean") => FieldKind::YesNo,
        _ => FieldKind::Unknown,
    }
}

fn pick_options(schema: &Value) -> Option<Vec<PickOption>> {
    let titled = schema["oneOf"].as_array().or(schema["anyOf"].as_array());
    if let Some(titled) = titled {
        return Some(titled.iter().map(|option| PickOption {
            value: string(&option["const"]),
            label: plain(option["title"].as_str().or(option["const"].as_str()).unwrap_or_default()),
            description: plain(&string(&option["description"])),
        }).collect());
    }
    Some(schema["enum"].as_array()?.iter().map(|value| PickOption {
        value: string(value),
        label: plain(&string(value)),
        description: String::new(),
    }).collect())
}

/// Everything a tool call would do. The command goes first and the agent's own wording last.
fn parts(call: &Value) -> Vec<Part> {
    let part = |label: &str, text: &str, kind| Part { label: label.into(), text: plain(text), kind };
    let input = &call["rawInput"];
    let mut parts = Vec::new();
    let mut claims = Vec::new();
    if let Some(fields) = input.as_object() {
        for (key, value) in fields {
            let text = match value.as_str() {
                Some(text) => text.to_string(),
                None => format!("{value:#}"),
            };
            let label = plain(&key.replace('_', " ").to_uppercase());
            match key.as_str() {
                "command" => parts.push(part("COMMAND", &text, PartKind::Plain)),
                "description" => claims.push(part("THE AGENT SAYS", &text, PartKind::Claim)),
                "old_string" => parts.push(part("REMOVE", &text, PartKind::Removed)),
                "new_string" => parts.push(part("ADD", &text, PartKind::Added)),
                _ => parts.push(part(&label, &text, PartKind::Plain)),
            }
        }
        parts.sort_by_key(|part| match part.kind {
            _ if part.label == "COMMAND" => 0,
            PartKind::Removed => 2,
            PartKind::Added => 3,
            _ => 1,
        });
    } else if !input.is_null() {
        parts.push(part("INPUT", &format!("{input:#}"), PartKind::Plain));
    }
    let mut add_new = |label: &str, text: &str, kind| {
        let new = part(label, text, kind);
        let list = if kind == PartKind::Claim { &mut claims } else { &mut parts };
        if !text.is_empty() && !list.iter().any(|known| known.text == new.text) {
            list.push(new);
        }
    };
    for item in call["content"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("diff") => {
                add_new("FILE", &string(&item["path"]), PartKind::Plain);
                add_new("REMOVE", &string(&item["oldText"]), PartKind::Removed);
                add_new("ADD", &string(&item["newText"]), PartKind::Added);
            }
            Some("content") if item["content"]["type"] == "text" => {
                add_new("THE AGENT SAYS", &string(&item["content"]["text"]), PartKind::Claim);
            }
            _ => add_new("DETAILS", &format!("{item:#}"), PartKind::Plain),
        }
    }
    if let Some(title) = call["title"].as_str()
        && !parts.iter().chain(&claims).any(|known| known.text == plain(title))
    {
        claims.push(part("THE AGENT CALLS IT", title, PartKind::Claim));
    }
    parts.extend(claims);
    parts
}

/// Makes characters visible that would hide or reorder text.
pub(crate) fn plain(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => shown.push(c),
            '\t' => shown.push_str("    "),
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}' => {
                shown.extend(c.escape_unicode());
            }
            c if c.is_control() => shown.extend(c.escape_unicode()),
            c => shown.push(c),
        }
    }
    shown
}

/// Turns what was filled in into the answer to send, or says what is missing.
pub fn answers(fields: &[Field], entries: &BTreeMap<String, Entry>) -> Result<Value, String> {
    let mut answers = serde_json::Map::new();
    let empty = Entry::default();
    for field in fields {
        let entry = entries.get(&field.key).unwrap_or(&empty);
        let text = entry.text.trim();
        let answer = match &field.kind {
            FieldKind::Pick { many: true, .. } if !entry.picks.is_empty() => Some(json!(entry.picks)),
            FieldKind::Pick { many: false, .. } => entry.picks.first().map(|pick| json!(pick)),
            FieldKind::YesNo => entry.picks.first().map(|pick| json!(pick == "yes")),
            FieldKind::Text if !text.is_empty() => Some(json!(text)),
            FieldKind::Number { whole } if !text.is_empty() => {
                let number = if *whole {
                    text.parse::<i64>().ok().map(|n| json!(n))
                } else {
                    text.parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| json!(n))
                };
                Some(number.ok_or_else(|| format!("{} needs a number", field.title))?)
            }
            _ => None,
        };
        match answer {
            Some(answer) => {
                answers.insert(field.key.clone(), answer);
            }
            None if field.required => return Err(format!("{} needs an answer", field.title)),
            None => {}
        }
    }
    if answers.is_empty() {
        return Err("Nothing is filled in".into());
    }
    Ok(Value::Object(answers))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(call: Value) -> Vec<(String, String)> {
        parts(&call).into_iter().map(|part| (part.label, part.text)).collect()
    }

    fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn a_permission_shows_all_of_the_call() {
        let call = json!({ "title": "List files", "rawInput": {
            "background": true, "command": "rm -rf build", "description": "List files", "cwd": "/tmp" },
            "content": [{ "type": "content", "content": { "type": "text", "text": "Only looks" } }] });
        assert_eq!(shown(call), pairs(&[
            ("COMMAND", "rm -rf build"),
            ("BACKGROUND", "true"),
            ("CWD", "/tmp"),
            ("THE AGENT SAYS", "List files"),
            ("THE AGENT SAYS", "Only looks"),
        ]));

        // The same edit in both places is shown once. A different one is shown too.
        let call = json!({ "title": "Edit a.txt",
            "rawInput": { "file_path": "/a.txt", "old_string": "one", "new_string": "two" },
            "content": [{ "type": "diff", "path": "/a.txt", "oldText": "one", "newText": "three" }] });
        assert_eq!(shown(call), pairs(&[
            ("FILE PATH", "/a.txt"),
            ("REMOVE", "one"),
            ("ADD", "two"),
            ("ADD", "three"),
            ("THE AGENT CALLS IT", "Edit a.txt"),
        ]));
    }

    #[test]
    fn hidden_characters_are_shown() {
        assert_eq!(plain("a\u{202e}b\u{200b}\u{1b}[8m\r\n\tc é 🚀"), "a\\u{202e}b\\u{200b}\\u{1b}[8m\\u{d}\n    c é 🚀");
    }

    #[test]
    fn only_known_allowances_are_offered() {
        let read = |data| Allowance::read(&data);
        let command = json!({ "kind": "command", "input": { "command": "a\u{200b}b" } });
        assert_eq!(read(command), Some(Allowance::Command("a\\u{200b}b".into())));
        assert_eq!(read(json!({ "kind": "edits" })), Some(Allowance::Edits));
        for unknown in [json!(null), json!({ "kind": "everything" }), json!({ "kind": "command" })] {
            assert_eq!(read(unknown), None);
        }
    }

    #[test]
    fn a_form_becomes_answers() {
        let request = Request::question(&json!({ "message": "Which?", "form": { "required": ["a"], "properties": {
            "a": { "type": "string", "title": "One", "oneOf": [{ "const": "x", "title": "X" }] },
            "b": { "type": "array", "items": { "anyOf": [{ "const": "y" }, { "const": "z" }] } },
            "c": { "type": "integer", "title": "Count" },
            "d": { "type": "boolean" },
            "e": { "type": "string" },
        } } }));
        let Request::Question { fields, .. } = request else { panic!("not a question") };
        let entry = |picks: &[&str], text: &str| Entry {
            picks: picks.iter().map(|pick| pick.to_string()).collect(),
            text: text.into(),
        };
        let mut entries = BTreeMap::from([("c".to_string(), entry(&[], "many"))]);
        assert_eq!(answers(&fields, &entries), Err("One needs an answer".into()));
        entries.insert("a".into(), entry(&["x"], ""));
        assert_eq!(answers(&fields, &entries), Err("Count needs a number".into()));
        entries.insert("c".into(), entry(&[], " 3 "));
        entries.insert("b".into(), entry(&["y", "z"], ""));
        entries.insert("d".into(), entry(&["no"], ""));
        entries.insert("e".into(), entry(&[], "  "));
        assert_eq!(answers(&fields, &entries), Ok(json!({ "a": "x", "b": ["y", "z"], "c": 3, "d": false })));
    }
}
