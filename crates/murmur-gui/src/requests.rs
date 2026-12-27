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
    /// Pick one, or several if `many`. Only open choices accept `Entry::text`.
    Pick { options: Vec<PickOption>, many: bool, allow_custom: bool },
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
    match schema["type"].as_str() {
        Some("array") => pick_kind(&schema["items"], true),
        Some("string") | None => pick_kind(schema, false),
        Some("number") => FieldKind::Number { whole: false },
        Some("integer") => FieldKind::Number { whole: true },
        Some("boolean") => FieldKind::YesNo,
        _ => FieldKind::Unknown,
    }
}

fn option(value: &str, label: Option<&str>, description: Option<&str>) -> PickOption {
    PickOption {
        value: value.into(),
        label: plain(label.unwrap_or(value)),
        description: plain(description.unwrap_or_default()),
    }
}

/// Some agents send parallel labels, others annotate each value with a titled const.
fn enum_options(schema: &Value, values: &[Value]) -> Vec<PickOption> {
    let titled = schema["oneOf"].as_array().or(schema["anyOf"].as_array());
    values.iter().enumerate().filter_map(|(i, value)| {
        let value = value.as_str()?;
        let details = titled.and_then(|items| items.iter().find(|item| item["const"] == value));
        let label = details.and_then(|item| item["title"].as_str()).or(schema["enumNames"][i].as_str());
        let description = details.and_then(|item| item["description"].as_str())
            .or(schema["enumDescriptions"][i].as_str());
        Some(option(value, label, description))
    }).collect()
}

fn pick_kind(schema: &Value, many: bool) -> FieldKind {
    let mut options = Vec::new();
    let mut allow_custom = false;
    // A declared enum remains authoritative even with examples or a more permissive anyOf.
    if let Some(values) = schema["enum"].as_array() {
        options = enum_options(schema, values);
    } else if let Some(value) = schema["const"].as_str() {
        options.push(option(value, schema["title"].as_str(), schema["description"].as_str()));
    } else if let Some(items) = schema["oneOf"].as_array().or(schema["anyOf"].as_array()) {
        for item in items {
            if let Some(value) = item["const"].as_str() {
                options.push(option(value, item["title"].as_str(), item["description"].as_str()));
            } else if let Some(values) = item["enum"].as_array() {
                if let [Value::String(value)] = values.as_slice() && item["title"].is_string() {
                    options.push(option(value, item["title"].as_str(), item["description"].as_str()));
                } else {
                    options.extend(enum_options(item, values));
                }
            } else if schema["oneOf"].is_null() && open_string(item) && unrestricted(schema) {
                allow_custom = true;
            }
        }
    } else if schema["type"] == "string" {
        if let Some(examples) = schema["examples"].as_array() && open_string(schema) {
            options.extend(examples.iter().filter_map(Value::as_str).map(|s| option(s, None, None)));
        }
        allow_custom = true;
    }
    if !options.is_empty() {
        FieldKind::Pick { options, many, allow_custom }
    } else if allow_custom && !many {
        FieldKind::Text
    } else {
        FieldKind::Unknown
    }
}

/// An anyOf branch with an unrestricted string permits answers outside its sibling options.
fn open_string(schema: &Value) -> bool {
    schema["type"] == "string" && schema.get("anyOf").is_none() && unrestricted(schema)
}

fn unrestricted(schema: &Value) -> bool {
    ["enum", "const", "oneOf", "allOf", "not", "$ref", "pattern", "minLength", "maxLength", "format"]
        .iter().all(|key| schema.get(*key).is_none())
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

/// Check one page without requiring answers to later questions.
pub(crate) fn validate_field(field: &Field, entry: &Entry) -> Result<(), String> {
    field_answer(field, entry).map(|_| ())
}

fn field_answer(field: &Field, entry: &Entry) -> Result<Option<Value>, String> {
    let text = entry.text.trim();
    let answer = match &field.kind {
        FieldKind::Pick { options, many, allow_custom } => {
            if (!*allow_custom && !text.is_empty())
                || entry.picks.iter().any(|pick| !options.iter().any(|option| &option.value == pick))
            {
                return Err(format!("{} needs a listed option", field.title));
            }
            if *many {
                let mut values: Vec<_> = entry.picks.iter().map(String::as_str).collect();
                if !text.is_empty() && !values.contains(&text) {
                    values.push(text);
                }
                (!values.is_empty()).then(|| json!(values))
            } else {
                match (entry.picks.as_slice(), text.is_empty()) {
                    ([], true) => None,
                    ([], false) => Some(json!(text)),
                    ([pick], true) => Some(json!(pick)),
                    _ => return Err(format!("{} needs only one answer", field.title)),
                }
            }
        }
        FieldKind::YesNo => match entry.picks.as_slice() {
            [] => None,
            [pick] if pick == "yes" || pick == "no" => Some(json!(pick == "yes")),
            _ => return Err(format!("{} needs yes or no", field.title)),
        },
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
    if answer.is_none() && field.required {
        return Err(format!("{} needs an answer", field.title));
    }
    Ok(answer)
}

/// Turns what was filled in into the answer to send, or says what is missing.
pub fn answers(fields: &[Field], entries: &BTreeMap<String, Entry>) -> Result<Value, String> {
    let mut answers = serde_json::Map::new();
    let empty = Entry::default();
    for field in fields {
        let entry = entries.get(&field.key).unwrap_or(&empty);
        if let Some(answer) = field_answer(field, entry)? {
            answers.insert(field.key.clone(), answer);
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

    fn field(schema: Value, required: bool) -> Field {
        Field {
            key: "task".into(),
            title: "Task".into(),
            description: String::new(),
            required,
            kind: field_kind(&schema),
        }
    }

    fn entry(picks: &[&str], text: &str) -> Entry {
        Entry { picks: picks.iter().map(|s| s.to_string()).collect(), text: text.into() }
    }

    #[test]
    fn examples_are_suggestions_and_optional_blanks_can_advance() {
        let mut task = field(json!({"type":"string", "examples":["build", "test"]}), false);
        let FieldKind::Pick { options, many: false, allow_custom: true } = &task.kind else { panic!() };
        assert_eq!(options, &[option("build", None, None), option("test", None, None)]);
        assert_eq!(validate_field(&task, &Entry::default()), Ok(()));
        task.required = true;
        assert_eq!(validate_field(&task, &entry(&[], "  ")), Err("Task needs an answer".into()));
        assert!(validate_field(&task, &entry(&["build"], "review")).is_err());
        assert_eq!(field_answer(&task, &entry(&["test"], "")), Ok(Some(json!("test"))));
        let entries = BTreeMap::from([("task".into(), entry(&[], " review changes "))]);
        assert_eq!(answers(&[task], &entries), Ok(json!({"task":"review changes"})));
    }

    #[test]
    fn open_any_of_appends_custom_text_to_multi_select_without_blank_options() {
        let task = field(json!({"type":"array", "items":{"anyOf":[
            {"const":"b", "title":"Build", "description":"Compile first"},
            {"type":"string"}, {"type":"string", "enum":["test", "run"]}
        ]}}), true);
        let FieldKind::Pick { options, many: true, allow_custom: true } = &task.kind else { panic!() };
        assert_eq!(options, &[
            option("b", Some("Build"), Some("Compile first")),
            option("test", None, None), option("run", None, None),
        ]);
        let filled = entry(&["run", "b"], "review");
        assert_eq!(field_answer(&task, &filled), Ok(Some(json!(["run", "b", "review"]))));
        assert_eq!(field_answer(&task, &entry(&[], "review")), Ok(Some(json!(["review"]))));
        assert_eq!(field_answer(&task, &entry(&["b"], "b")), Ok(Some(json!(["b"]))));
    }

    #[test]
    fn strict_enums_keep_wire_order_and_labels_and_reject_unlisted_answers() {
        let task = field(json!({
            "type":"string", "enum":["z", "a", "raw"], "enumNames":["Z", "A", "Raw"],
            "enumDescriptions":["Last", "First"], "examples":["other"],
            "anyOf":[{"const":"a", "title":"Alpha", "description":"First option"}, {"type":"string"}]
        }), true);
        let FieldKind::Pick { options, many: false, allow_custom: false } = &task.kind else { panic!() };
        assert_eq!(options, &[
            option("z", Some("Z"), Some("Last")),
            option("a", Some("Alpha"), Some("First option")),
            option("raw", Some("Raw"), None),
        ]);
        assert_eq!(field_answer(&task, &entry(&["a"], "")), Ok(Some(json!("a"))));
        for invalid in [entry(&["other"], ""), entry(&[], "other"), entry(&["z","a"], "")] {
            assert!(validate_field(&task, &invalid).is_err());
            assert!(answers(std::slice::from_ref(&task), &BTreeMap::from([("task".into(), invalid)])).is_err());
        }
    }

    #[test]
    fn titled_choices_and_constrained_alternatives_stay_closed() {
        for schema in [
            json!({"type":"string", "oneOf":[{"const":"x", "title":"X", "description":"Details"}]}),
            json!({"anyOf":[{"enum":["x"], "title":"X", "description":"Details"}, {"type":"number"}]}),
            json!({"type":"array", "items":{"anyOf":[
                {"const":"x", "title":"X", "description":"Details"}, {"type":"string", "pattern":"^x"}
            ]}}),
        ] {
            let FieldKind::Pick { options, allow_custom: false, .. } = field_kind(&schema) else { panic!() };
            assert_eq!(options, [option("x", Some("X"), Some("Details"))]);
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
