#![forbid(unsafe_code)]

use std::fs;
use std::path::{Component, Path, PathBuf};

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .and_then(|p| fs::canonicalize(&p).ok())
}

/// Finds the folder a job may write in: the top of the git repository that
/// contains `raw`, or `raw` itself if `exact` is set or there is no repository.
pub fn resolve_workspace_root(raw: &str, exact: bool) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("workspace root path must not be empty".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.exists() {
        return Err(format!("workspace root does not exist: {}", trimmed));
    }
    let canon = fs::canonicalize(&path)
        .map_err(|e| format!("cannot canonicalize workspace root: {}", e))?;
    if !canon.is_dir() {
        return Err(format!("workspace root is not a directory: {}", canon.display()));
    }
    // reject filesystem root
    if canon.parent().is_none() {
        return Err("refusing to jail to filesystem root".to_string());
    }
    // reject raw $HOME itself
    if let Some(home) = home_dir()
        && canon == home
    {
        return Err("refusing to jail to $HOME".to_string());
    }
    if exact {
        // Protected files are recognised by their path from the root, so a root
        // inside .git would expose its hooks and config.
        if canon.components().any(|c| c.as_os_str() == ".git") {
            return Err("refusing to jail to a folder inside .git".to_string());
        }
        return Ok(canon);
    }
    // walk up ancestors for .git
    let mut dir = Some(canon.as_path());
    while let Some(d) = dir {
        let git = d.join(".git");
        if git.exists() {
            // reject if git root is filesystem root
            if d.parent().is_none() {
                return Err("refusing to jail to filesystem root".to_string());
            }
            return Ok(d.to_path_buf());
        }
        dir = d.parent();
    }
    Ok(canon)
}

fn is_sensitive(path: &Path, canon_root: &Path) -> bool {
    let rel = match path.strip_prefix(canon_root) {
        Ok(r) => r,
        Err(_) => return true,
    };
    let comps: Vec<_> = rel.components().collect();
    for (i, c) in comps.iter().enumerate() {
        if let Component::Normal(name) = c {
            let name = name.to_string_lossy();
            if name == ".ssh" {
                return true;
            }
            if name == ".env" {
                return true;
            }
            if name == "secrets.env" {
                return true;
            }
            if name == ".git"
                && let Some(Component::Normal(next)) = comps.get(i + 1)
            {
                let next = next.to_string_lossy();
                if next == "config" || next == "hooks" {
                    return true;
                }
            }
        }
    }
    false
}

pub fn resolve_jailed_path(workspace_root: &Path, candidate: &str) -> Result<PathBuf, String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err("candidate path must not be empty".to_string());
    }
    let canon_root = fs::canonicalize(workspace_root)
        .map_err(|e| format!("cannot canonicalize workspace root: {}", e))?;
    if !canon_root.is_dir() {
        return Err("workspace root is not a directory".to_string());
    }

    let raw_path = PathBuf::from(trimmed);
    let joined = if raw_path.is_absolute() {
        raw_path
    } else {
        canon_root.join(&raw_path)
    };

    // Walk upward to deepest existing ancestor
    let mut tail: Vec<Component> = Vec::new();
    let mut cursor = joined.as_path();
    loop {
        if cursor.exists() {
            break;
        }
        let comp = match cursor.components().next_back() {
            Some(c) => c,
            None => break,
        };
        match comp {
            Component::Normal(_) => tail.push(comp),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("path escapes workspace root: {}", candidate));
            }
            Component::CurDir => {
                // skip, just move up
            }
        }
        cursor = match cursor.parent() {
            Some(p) => p,
            None => break,
        };
    }

    let existing_ancestor = fs::canonicalize(cursor)
        .map_err(|e| format!("cannot canonicalize ancestor: {}", e))?;
    if !existing_ancestor.starts_with(&canon_root) {
        return Err(format!("path escapes workspace root: {}", candidate));
    }

    // Re-attach remaining normal path components, rejecting any non-normal components
    let mut result = existing_ancestor;
    for comp in tail.into_iter().rev() {
        match comp {
            Component::Normal(name) => result.push(name),
            _ => return Err(format!("path escapes workspace root: {}", candidate)),
        }
    }

    // Sensitive path check
    if is_sensitive(&result, &canon_root) {
        return Err(format!("path is sensitive/protected: {}", candidate));
    }

    Ok(result)
}

fn extract_doc_comments<'a>(lines: &[&'a str], idx: usize) -> Vec<&'a str> {
    let mut docs = Vec::new();
    let mut i = idx;
    while i > 0 {
        i -= 1;
        let line = lines[i].trim();
        if line.starts_with("///") {
            docs.push(lines[i]);
        } else if line.is_empty() || line.starts_with("//") {
            continue;
        } else {
            break;
        }
    }
    docs.reverse();
    docs
}

fn extract_rust(source: &str, max_bytes: usize) -> String {
    let mut result = String::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        // pub struct, pub enum, pub trait, pub type, pub const, pub(crate)
        if trimmed.starts_with("pub struct")
            || trimmed.starts_with("pub enum")
            || trimmed.starts_with("pub trait")
            || trimmed.starts_with("pub type")
            || trimmed.starts_with("pub const")
            || trimmed.starts_with("pub(crate) struct")
            || trimmed.starts_with("pub(crate) enum")
            || trimmed.starts_with("pub(crate) fn")
        {
            let docs = extract_doc_comments(&lines, i);
            for d in &docs {
                result.push_str(d);
                result.push('\n');
            }
            result.push_str(line);
            result.push('\n');
            // If it's struct/enum/trait, try to capture brace body up to 60 lines
            if (trimmed.starts_with("pub struct")
                || trimmed.starts_with("pub enum")
                || trimmed.starts_with("pub trait")
                || trimmed.starts_with("pub(crate) struct")
                || trimmed.starts_with("pub(crate) enum"))
                && line.contains('{')
            {
                let mut brace_count = 0;
                let mut j = i;
                let mut captured = 0;
                while j < lines.len() && captured < 60 {
                    let l = lines[j];
                    for ch in l.chars() {
                        if ch == '{' {
                            brace_count += 1;
                        } else if ch == '}' {
                            brace_count -= 1;
                        }
                    }
                    if j > i {
                        result.push_str(l);
                        result.push('\n');
                    }
                    captured += 1;
                    if brace_count == 0 {
                        break;
                    }
                    j += 1;
                }
            }
            i += 1;
            continue;
        }
        // top-level pub fn
        if trimmed.starts_with("pub fn ") || trimmed.starts_with("pub async fn ") {
            let docs = extract_doc_comments(&lines, i);
            for d in &docs {
                result.push_str(d);
                result.push('\n');
            }
            let mut sig = String::new();
            let mut k = i;
            let mut found_brace = false;
            while k < lines.len() {
                sig.push_str(lines[k]);
                sig.push('\n');
                if lines[k].contains('{') {
                    found_brace = true;
                    break;
                }
                k += 1;
            }
            if found_brace {
                if let Some(pos) = sig.rfind('{') {
                    let head = sig[..pos].trim_end();
                    result.push_str(head);
                    result.push_str(" { ... }\n");
                }
            } else {
                result.push_str(&sig);
            }
            i = k + 1;
            continue;
        }
        // impl ... { headers with pub fn signatures
        if trimmed.starts_with("impl") && trimmed.ends_with('{') {
            result.push_str(line);
            result.push('\n');
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j].trim();
                if l.starts_with("pub fn") || l.starts_with("pub async fn") || l.starts_with("fn ") {
                    // capture signature up to {
                    let mut sig = String::new();
                    let mut k = j;
                    let mut found_brace = false;
                    while k < lines.len() {
                        sig.push_str(lines[k]);
                        sig.push('\n');
                        if lines[k].contains('{') {
                            found_brace = true;
                            break;
                        }
                        k += 1;
                    }
                    if found_brace {
                        if let Some(pos) = sig.rfind('{') {
                            let head = sig[..pos].trim_end();
                            result.push_str(head);
                            result.push_str(" { ... }\n");
                        }
                    } else {
                        result.push_str(&sig);
                    }
                    j = k + 1;
                } else if l.starts_with('}') {
                    break;
                } else {
                    j += 1;
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    if result.len() > max_bytes {
        let mut truncated = String::new();
        for ch in result.chars() {
            if truncated.len() + ch.len_utf8() > max_bytes {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str("\n// ... (truncated)");
        truncated
    } else {
        result
    }
}

fn extract_python(source: &str, max_bytes: usize) -> String {
    let mut result = String::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        // class headers
        if trimmed.starts_with("class ") && trimmed.ends_with(':') {
            result.push_str(line);
            result.push('\n');
            // capture method signatures only, omitting method bodies
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j];
                let lt = l.trim();
                if !l.starts_with(' ') && !l.starts_with('\t') && !l.is_empty() {
                    break;
                }
                if lt.starts_with("def ") || lt.starts_with("async def ") {
                    let mut sig = String::new();
                    let mut k = j;
                    let mut found_colon = false;
                    while k < lines.len() {
                        sig.push_str(lines[k]);
                        sig.push('\n');
                        if lines[k].trim().ends_with(':') {
                            found_colon = true;
                            break;
                        }
                        k += 1;
                    }
                    if found_colon {
                        result.push_str(&sig);
                    }
                    j = k + 1;
                    continue;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        // def / async def
        if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
            // capture signature up to ):
            let mut sig = String::new();
            let mut j = i;
            let mut found_colon = false;
            while j < lines.len() {
                sig.push_str(lines[j]);
                sig.push('\n');
                if lines[j].trim().ends_with(':') {
                    found_colon = true;
                    break;
                }
                j += 1;
            }
            if found_colon {
                result.push_str(&sig);
            }
            i = j + 1;
            continue;
        }
        // ALL_CAPS constants
        if trimmed.contains('=') && !trimmed.starts_with(' ') && !trimmed.starts_with('\t') {
            let var_name = trimmed.split('=').next().unwrap_or("").trim();
            if var_name.chars().all(|c| c.is_uppercase() || c == '_' || c.is_ascii_digit())
                && !var_name.is_empty()
            {
                result.push_str(line);
                result.push('\n');
            }
        }
        // TypeAlias / Literal
        if trimmed.starts_with("TypeAlias") || trimmed.starts_with("Literal") {
            result.push_str(line);
            result.push('\n');
        }
        i += 1;
    }
    if result.len() > max_bytes {
        let mut truncated = String::new();
        for ch in result.chars() {
            if truncated.len() + ch.len_utf8() > max_bytes {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str("\n// ... (truncated)");
        truncated
    } else {
        result
    }
}

fn extract_typescript(source: &str, max_bytes: usize) -> String {
    let mut result = String::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        // export interface / export type / export enum
        if trimmed.starts_with("export interface")
            || trimmed.starts_with("export type")
            || trimmed.starts_with("export enum")
        {
            result.push_str(line);
            result.push('\n');
            if line.contains('{') {
                let mut brace_count = 0;
                let mut j = i;
                let mut captured = 0;
                while j < lines.len() && captured < 60 {
                    let l = lines[j];
                    for ch in l.chars() {
                        if ch == '{' {
                            brace_count += 1;
                        } else if ch == '}' {
                            brace_count -= 1;
                        }
                    }
                    if j > i {
                        result.push_str(l);
                        result.push('\n');
                    }
                    captured += 1;
                    if brace_count == 0 {
                        break;
                    }
                    j += 1;
                }
            }
            i += 1;
            continue;
        }
        // export class headers + method signatures
        if trimmed.starts_with("export class") {
            result.push_str(line);
            result.push('\n');
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j].trim();
                if l.starts_with("export function")
                    || l.starts_with("export async function")
                    || l.starts_with("export const")
                {
                    result.push_str(lines[j]);
                    result.push('\n');
                } else if l.starts_with('}') {
                    break;
                }
                j += 1;
            }
            i = j;
            continue;
        }
        // export function / export async function
        if trimmed.starts_with("export function") || trimmed.starts_with("export async function") {
            let mut sig = String::new();
            let mut j = i;
            let mut found_brace = false;
            while j < lines.len() {
                sig.push_str(lines[j]);
                sig.push('\n');
                if lines[j].contains('{') {
                    found_brace = true;
                    break;
                }
                j += 1;
            }
            if found_brace {
                if let Some(pos) = sig.rfind('{') {
                    let head = sig[..pos].trim_end();
                    result.push_str(head);
                    result.push_str(" { ... }\n");
                }
            } else {
                result.push_str(&sig);
            }
            i = j + 1;
            continue;
        }
        // export const
        if trimmed.starts_with("export const") {
            result.push_str(line);
            result.push('\n');
        }
        i += 1;
    }
    if result.len() > max_bytes {
        let mut truncated = String::new();
        for ch in result.chars() {
            if truncated.len() + ch.len_utf8() > max_bytes {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str("\n// ... (truncated)");
        truncated
    } else {
        result
    }
}

fn extract_go(source: &str, max_bytes: usize) -> String {
    let mut result = String::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        // type ... struct / type ... interface
        if trimmed.starts_with("type ") && (trimmed.contains(" struct") || trimmed.contains(" interface")) {
            result.push_str(line);
            result.push('\n');
            if line.contains('{') {
                let mut brace_count = 0;
                let mut j = i;
                let mut captured = 0;
                while j < lines.len() && captured < 60 {
                    let l = lines[j];
                    for ch in l.chars() {
                        if ch == '{' {
                            brace_count += 1;
                        } else if ch == '}' {
                            brace_count -= 1;
                        }
                    }
                    if j > i {
                        result.push_str(l);
                        result.push('\n');
                    }
                    captured += 1;
                    if brace_count == 0 {
                        break;
                    }
                    j += 1;
                }
            }
            i += 1;
            continue;
        }
        // exported func signatures
        if trimmed.starts_with("func ")
            && trimmed.chars().nth(5).is_some_and(|c| c.is_uppercase())
        {
            let mut sig = String::new();
            let mut j = i;
            let mut found_brace = false;
            while j < lines.len() {
                sig.push_str(lines[j]);
                sig.push('\n');
                if lines[j].contains('{') {
                    found_brace = true;
                    break;
                }
                j += 1;
            }
            if found_brace {
                if let Some(pos) = sig.rfind('{') {
                    let head = sig[..pos].trim_end();
                    result.push_str(head);
                    result.push_str(" { ... }\n");
                }
            } else {
                result.push_str(&sig);
            }
            i = j + 1;
            continue;
        }
        // const blocks
        if trimmed.starts_with("const ") {
            result.push_str(line);
            result.push('\n');
            let mut j = i + 1;
            while j < lines.len() {
                let l = lines[j].trim();
                if l.starts_with('(') || l.starts_with(')') || l.starts_with("const") {
                    result.push_str(lines[j]);
                    result.push('\n');
                } else if l.starts_with("var") || l.starts_with("type") || l.starts_with("func") {
                    break;
                } else {
                    result.push_str(lines[j]);
                    result.push('\n');
                }
                j += 1;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    if result.len() > max_bytes {
        let mut truncated = String::new();
        for ch in result.chars() {
            if truncated.len() + ch.len_utf8() > max_bytes {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str("\n// ... (truncated)");
        truncated
    } else {
        result
    }
}

fn extract_c(source: &str, max_bytes: usize) -> String {
    let mut result = String::new();
    let lines: Vec<&str> = source.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        // struct / enum / typedef definitions
        if trimmed.starts_with("struct ") || trimmed.starts_with("enum ") || trimmed.starts_with("typedef ") {
            result.push_str(line);
            result.push('\n');
            if line.contains('{') {
                let mut brace_count = 0;
                let mut j = i;
                let mut captured = 0;
                while j < lines.len() && captured < 60 {
                    let l = lines[j];
                    for ch in l.chars() {
                        if ch == '{' {
                            brace_count += 1;
                        } else if ch == '}' {
                            brace_count -= 1;
                        }
                    }
                    if j > i {
                        result.push_str(l);
                        result.push('\n');
                    }
                    captured += 1;
                    if brace_count == 0 {
                        break;
                    }
                    j += 1;
                }
            }
            i += 1;
            continue;
        }
        // non-static function prototypes/headers
        if !trimmed.starts_with("static ") && trimmed.contains('(') && trimmed.contains(')') && (trimmed.ends_with(';') || trimmed.ends_with('{')) {
            let mut sig = String::new();
            let mut j = i;
            let mut found_end = false;
            while j < lines.len() {
                sig.push_str(lines[j]);
                sig.push('\n');
                if lines[j].trim().ends_with(';') || lines[j].trim().ends_with('{') {
                    found_end = true;
                    break;
                }
                j += 1;
            }
            if found_end {
                if sig.trim().ends_with('{')
                    && let Some(pos) = sig.rfind('{')
                {
                    sig.truncate(pos);
                    sig.push_str(" { ... }\n");
                }
                result.push_str(&sig);
            }
            i = j + 1;
            continue;
        }
        i += 1;
    }
    if result.len() > max_bytes {
        let mut truncated = String::new();
        for ch in result.chars() {
            if truncated.len() + ch.len_utf8() > max_bytes {
                break;
            }
            truncated.push(ch);
        }
        truncated.push_str("\n// ... (truncated)");
        truncated
    } else {
        result
    }
}

pub fn extract_api_signatures(path: &Path, source: &str, max_bytes: usize) -> String {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "rs" => extract_rust(source, max_bytes),
        "py" | "pyi" => extract_python(source, max_bytes),
        "ts" | "tsx" | "js" | "jsx" => extract_typescript(source, max_bytes),
        "go" => extract_go(source, max_bytes),
        "c" | "h" | "cpp" | "hpp" | "cc" => extract_c(source, max_bytes),
        _ => {
            let mut s = String::new();
            for ch in source.chars() {
                if s.len() + ch.len_utf8() > max_bytes {
                    break;
                }
                s.push(ch);
            }
            if s.len() < source.len() {
                s.push_str("\n// ... (truncated)");
            }
            s
        }
    }
}

/// Strip DeepSeek DSML XML tool/function wrapper tags (`<｜DSML｜...>`, `<|DSML|...>`,
/// `</|DSML|>`, `</｜DSML｜>`) cleanly using exact char boundaries.
fn strip_dsml_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        let next_lt = rest.find('<');
        let Some(pos) = next_lt else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let is_dsml = tail.starts_with("<｜DSML｜")
            || tail.starts_with("</｜DSML｜")
            || tail.starts_with("<|DSML|")
            || tail.starts_with("</|DSML|");
        if is_dsml {
            if let Some(gt) = tail.find('>') {
                rest = &tail[gt + 1..];
                continue;
            } else {
                break;
            }
        }
        // Advance past '<' safely (ASCII 1 byte).
        out.push('<');
        rest = &tail[1..];
    }
    out
}

/// Whether a line holds nothing but the name of a common language.
fn is_language_tag(line: &str) -> bool {
    const TAGS: &[&str] = &[
        "bash", "c", "cpp", "csharp", "css", "go", "html", "java", "javascript", "js", "json",
        "jsx", "kotlin", "php", "python", "ruby", "rust", "sh", "sql", "swift", "toml", "ts",
        "tsx", "typescript", "yaml",
    ];
    let line = line.trim();
    TAGS.iter().any(|t| line.eq_ignore_ascii_case(t))
}

pub fn extract_code_from_response(raw: &str, markdown: bool) -> String {
    let mut owned = strip_dsml_tags(raw);

    // Strip <think>...</think> XML blocks cleanly using ASCII case folding so
    // byte offsets remain exact UTF-8 char boundaries for every valid `&str`.
    loop {
        let lower = owned.to_ascii_lowercase();
        if let Some(start) = lower.find("<think>") {
            if let Some(rel_end) = lower[start + 7..].find("</think>") {
                let end = start + 7 + rel_end + 8;
                owned.replace_range(start..end, "");
                continue;
            } else {
                owned.truncate(start);
                break;
            }
        }
        break;
    }

    let mut text = owned.as_str();

    // Strip leading "thinking" preamble before first fenced block
    let lower = text.to_ascii_lowercase();
    if lower.trim_start().starts_with("thinking") {
        if let Some(fence_pos) = text.find("```") {
            text = &text[fence_pos..];
        } else {
            text = "";
        }
    }

    if markdown {
        // Strip outer ```markdown ... ``` wrapper if entire response is wrapped
        let trimmed = text.trim();
        if trimmed.starts_with("```markdown") && trimmed.ends_with("```") {
            let inner = &trimmed[11..trimmed.len() - 3].trim();
            return inner.to_string();
        }
        return text.trim().to_string();
    }

    // Extract code from longest/primary fenced code block
    let mut best_block = String::new();
    let mut in_block = false;
    let mut current_block = String::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if line.trim_start().starts_with("```") {
            if in_block {
                // end of block
                if current_block.len() > best_block.len() {
                    best_block = current_block;
                }
                current_block = String::new();
                in_block = false;
            } else {
                in_block = true;
                // Small models sometimes put the language on the line below a bare fence.
                if line.trim() == "```" && lines.peek().is_some_and(|l| is_language_tag(l)) {
                    let mut rest = lines.clone();
                    rest.next();
                    // Keep it when more names follow: then it is a list, not a tag.
                    if rest
                        .next()
                        .is_some_and(|l| !l.trim_start().starts_with("```") && !is_language_tag(l))
                    {
                        lines.next();
                    }
                }
                // skip the ```lang line
                continue;
            }
        } else if in_block {
            if !current_block.is_empty() {
                current_block.push('\n');
            }
            current_block.push_str(line);
        }
    }
    // If still in block at end, capture it
    if in_block && current_block.len() > best_block.len() {
        best_block = current_block;
    }

    if best_block.is_empty() {
        text.trim().to_string()
    } else {
        best_block.trim().to_string()
    }
}

/// Apply one or more `<<<<<<< SEARCH\n...\n=======\n...\n>>>>>>> REPLACE` blocks to `original`.
pub fn apply_search_replace_blocks(original: &str, raw_response: &str) -> Result<String, String> {
    let mut cleaned = strip_dsml_tags(raw_response);
    loop {
        let lower = cleaned.to_ascii_lowercase();
        if let Some(start) = lower.find("<think>") {
            if let Some(rel_end) = lower[start + 7..].find("</think>") {
                let end = start + 7 + rel_end + 8;
                cleaned.replace_range(start..end, "");
                continue;
            } else {
                cleaned.truncate(start);
                break;
            }
        }
        break;
    }

    let mut blocks: Vec<(String, String)> = Vec::new();
    let lines: Vec<&str> = cleaned.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let t = lines[i].trim();
        if t.starts_with("<<<<<<< SEARCH") {
            i += 1;
            let mut search_lines: Vec<&str> = Vec::new();
            while i < lines.len() && lines[i].trim() != "=======" {
                search_lines.push(lines[i]);
                i += 1;
            }
            if i >= lines.len() {
                return Err("malformed SEARCH/REPLACE block: missing ======= separator".to_string());
            }
            i += 1; // skip =======
            let mut replace_lines: Vec<&str> = Vec::new();
            while i < lines.len() && !lines[i].trim().starts_with(">>>>>>> REPLACE") {
                replace_lines.push(lines[i]);
                i += 1;
            }
            if i >= lines.len() {
                return Err(
                    "malformed SEARCH/REPLACE block: missing >>>>>>> REPLACE terminator".to_string(),
                );
            }
            blocks.push((search_lines.join("\n"), replace_lines.join("\n")));
        }
        i += 1;
    }

    if blocks.is_empty() {
        return Err(
            "no SEARCH/REPLACE blocks found; emit <<<<<<< SEARCH / ======= / >>>>>>> REPLACE hunks"
                .to_string(),
        );
    }

    let use_crlf = original.contains("\r\n");
    let mut current = if use_crlf {
        original.replace("\r\n", "\n")
    } else {
        original.to_string()
    };

    for (idx, (search, replace)) in blocks.iter().enumerate() {
        if search.is_empty() {
            return Err(format!("patch block {} has empty SEARCH section", idx + 1));
        }
        let matches: Vec<_> = current.match_indices(search).collect();
        if matches.is_empty() {
            let preview = search.lines().next().unwrap_or("").trim();
            return Err(format!(
                "patch block {} SEARCH text not found in target file (starts with: {:?})",
                idx + 1,
                preview
            ));
        }
        if matches.len() > 1 {
            return Err(format!(
                "patch block {} SEARCH text matched {} locations; include more surrounding lines for a unique match",
                idx + 1,
                matches.len()
            ));
        }
        let (pos, _) = matches[0];
        let mut updated = String::with_capacity(current.len() + replace.len());
        updated.push_str(&current[..pos]);
        updated.push_str(replace);
        updated.push_str(&current[pos + search.len()..]);
        current = updated;
    }

    if use_crlf {
        Ok(current.replace('\n', "\r\n"))
    } else {
        Ok(current)
    }
}

/// Detect destructive partial-stub overwrites on existing >100-line files before writing to disk.
pub fn detect_destructive_stub_overwrite(original: &str, proposed: &str) -> Option<String> {
    let orig_lines = original.lines().count();
    if orig_lines <= 100 {
        return None;
    }
    let prop_lines = proposed.lines().count();
    let min_lines = (orig_lines * 40) / 100;

    // Detect explicit stub omission markers inside comments/ellipses.
    const STUB_MARKERS: &[&str] = &[
        "existing body unchanged",
        "existing code unchanged",
        "existing implementation unchanged",
        "rest of file unchanged",
        "rest of the file unchanged",
        "remaining code unchanged",
        "unchanged lines omitted",
        "omitted for brevity",
        "... existing ",
        "... unchanged",
        "... rest of ",
        "... remaining ",
    ];
    for line in proposed.lines() {
        let lower = line.trim().to_ascii_lowercase();
        let looks_like_comment_or_ellipsis = lower.starts_with('#')
            || lower.starts_with("//")
            || lower.starts_with("/*")
            || lower.starts_with('*')
            || lower.contains("...");
        if looks_like_comment_or_ellipsis
            && STUB_MARKERS.iter().any(|m| lower.contains(m))
        {
            return Some(format!(
                "refused destructive stub overwrite on {orig_lines}-line file: found placeholder {:?}; output the complete file without placeholders (or use edit_mode='patch')",
                line.trim()
            ));
        }
    }

    if prop_lines < min_lines {
        return Some(format!(
            "refused destructive overwrite: original file has {orig_lines} lines but output only has {prop_lines} lines (<40%); output the complete file or pass allow_shrink=true / edit_mode='patch'"
        ));
    }

    None
}

/// Detect unfenced LLM refusal prose so a model refusal never overwrites a real source file.
pub fn detect_refusal_prose(raw_response: &str, extracted: &str, markdown: bool) -> Option<String> {
    if markdown || raw_response.contains("```") {
        return None;
    }
    let lower = extracted.trim().to_ascii_lowercase();
    const REFUSAL_PHRASES: &[&str] = &[
        "i cannot complete this request",
        "i can't complete this request",
        "i cannot fulfill this request",
        "the file content provided is truncated",
        "please provide the complete, untruncated",
        "please provide the full file",
        "as an ai language model",
    ];
    for phrase in REFUSAL_PHRASES {
        if lower.contains(phrase) {
            return Some(format!(
                "refused to write LLM refusal prose ({phrase:?}) to target file"
            ));
        }
    }
    None
}

/// Extract header/imports context plus the target 1-indexed inclusive `[start_line, end_line]`
/// slice (with read-only surrounding lines) for surgical large-file editing.
pub fn build_line_slice_sections(
    original: &str,
    start_line: usize,
    end_line: usize,
) -> Result<(String, String), String> {
    let lines: Vec<&str> = original.lines().collect();
    let total = lines.len();
    if total == 0 {
        return Err("target_lines cannot be used on an empty file".to_string());
    }
    if start_line == 0 || end_line < start_line || end_line > total {
        return Err(format!(
            "target_lines [{start_line}, {end_line}] out of range for {total}-line file (must be 1..={total})"
        ));
    }

    // Header/imports context (first up to 60 lines before the slice, capped at 4 KB).
    let header_end = (start_line - 1).min(60);
    let mut header = String::new();
    for (idx, line) in lines[..header_end].iter().enumerate() {
        let formatted = format!("{:>4}: {line}\n", idx + 1);
        if header.len() + formatted.len() > 4 * 1024 {
            break;
        }
        header.push_str(&formatted);
    }

    let ctx_before_start = start_line.saturating_sub(1).saturating_sub(5);
    let ctx_before_end = start_line - 1;
    let ctx_after_start = end_line;
    let ctx_after_end = (end_line + 5).min(total);

    let mut slice_buf = String::new();
    if ctx_before_start < ctx_before_end {
        slice_buf.push_str("## Read-only context above target slice\n");
        for (i, line) in lines[ctx_before_start..ctx_before_end].iter().enumerate() {
            slice_buf.push_str(&format!("{:>4}: {line}\n", ctx_before_start + i + 1));
        }
    }
    slice_buf.push_str(&format!(
        "## Editable target slice (lines {start_line}..={end_line} — output ONLY the replacement for these lines)\n"
    ));
    for line in &lines[start_line - 1..end_line] {
        slice_buf.push_str(line);
        slice_buf.push('\n');
    }
    if ctx_after_start < ctx_after_end {
        slice_buf.push_str("## Read-only context below target slice\n");
        for (i, line) in lines[ctx_after_start..ctx_after_end].iter().enumerate() {
            slice_buf.push_str(&format!("{:>4}: {line}\n", ctx_after_start + i + 1));
        }
    }

    Ok((header, slice_buf))
}

/// Splice replacement text cleanly into 1-indexed inclusive `[start_line, end_line]` of `original`,
/// preserving untouched lines, CRLF/LF line endings, and trailing newline verbatim.
pub fn splice_line_slice(
    original: &str,
    start_line: usize,
    end_line: usize,
    replacement: &str,
) -> Result<String, String> {
    let use_crlf = original.contains("\r\n");
    let had_trailing_nl = original.ends_with('\n');
    let normalized = if use_crlf {
        original.replace("\r\n", "\n")
    } else {
        original.to_string()
    };
    let lines: Vec<&str> = normalized.lines().collect();
    let total = lines.len();
    if start_line == 0 || end_line < start_line || end_line > total {
        return Err(format!(
            "target_lines [{start_line}, {end_line}] out of range for {total}-line file"
        ));
    }

    let clean_rep = replacement.replace("\r\n", "\n");
    let rep_lines: Vec<&str> = clean_rep.lines().collect();

    let mut out_lines: Vec<&str> = Vec::with_capacity(total + rep_lines.len());
    out_lines.extend_from_slice(&lines[..start_line - 1]);
    out_lines.extend_from_slice(&rep_lines);
    out_lines.extend_from_slice(&lines[end_line..]);

    let sep = if use_crlf { "\r\n" } else { "\n" };
    let mut joined = out_lines.join(sep);
    if had_trailing_nl && !joined.is_empty() {
        joined.push_str(sep);
    }
    Ok(joined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn create_temp_dir() -> PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("murmur_test_{}_{}", std::process::id(), n));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exact_workspace_stays_in_the_given_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = fs::canonicalize(tmp.path()).unwrap();
        let demo = repo.join("demo");
        let hooks = repo.join(".git/hooks");
        fs::create_dir_all(&demo).unwrap();
        fs::create_dir_all(&hooks).unwrap();

        assert_eq!(resolve_workspace_root(demo.to_str().unwrap(), false), Ok(repo.clone()));
        assert_eq!(resolve_workspace_root(demo.to_str().unwrap(), true), Ok(demo.clone()));
        assert!(resolve_jailed_path(&demo, "../outside.txt").is_err());
        assert!(resolve_workspace_root(hooks.to_str().unwrap(), true).is_err());
        assert!(resolve_workspace_root(repo.join(".git").to_str().unwrap(), true).is_err());
    }

    #[test]
    fn test_resolve_jailed_path_normal() {
        let tmp = create_temp_dir();
        let root = tmp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let result = resolve_jailed_path(&root, "subdir/newfile.txt");
        assert!(result.is_ok());
        // On macOS the folder for temporary files is behind a link.
        let expected = fs::canonicalize(&root).unwrap().join("subdir/newfile.txt");
        assert_eq!(result.unwrap(), expected);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_jailed_path_escape_dotdot() {
        let tmp = create_temp_dir();
        let root = tmp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let result = resolve_jailed_path(&root, "../escape");
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_jailed_path_absolute_escape() {
        let tmp = create_temp_dir();
        let root = tmp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let result = resolve_jailed_path(&root, "/etc/passwd");
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_jailed_path_symlink_escape() {
        let tmp = create_temp_dir();
        let root = tmp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let outside = tmp.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let link = root.join("link_to_outside");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, &link).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_dir(&outside, &link).unwrap();
        }
        let result = resolve_jailed_path(&root, "link_to_outside");
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_jailed_path_sensitive_git_hooks() {
        let tmp = create_temp_dir();
        let root = tmp.join("workspace");
        fs::create_dir_all(root.join(".git/hooks")).unwrap();
        let result = resolve_jailed_path(&root, ".git/hooks/pre-commit");
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_jailed_path_sensitive_secrets_env() {
        let tmp = create_temp_dir();
        let root = tmp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let result = resolve_jailed_path(&root, "secrets.env");
        assert!(result.is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_extract_api_signatures_rust() {
        let source = r#"
/// A test struct
pub struct Foo {
    pub x: i32,
    pub y: String,
}

pub enum Bar {
    A,
    B(i32),
}

pub fn do_something(x: i32) -> i32 {
    x + 1
}

impl Foo {
    pub fn new(x: i32) -> Self {
        Foo { x, y: String::new() }
    }
}
"#;
        let path = PathBuf::from("test.rs");
        let result = extract_api_signatures(&path, source, 2000);
        assert!(result.contains("pub struct Foo {"));
        assert!(result.contains("pub enum Bar {"));
        assert!(result.contains("pub fn do_something(x: i32) -> i32 { ... }"));
        assert!(result.contains("pub fn new(x: i32) -> Self { ... }"));
        // function bodies should be omitted
        assert!(!result.contains("x + 1"));
    }

    #[test]
    fn test_extract_api_signatures_python() {
        let source = r#"
class MyClass:
    def __init__(self, x: int):
        self.x = x

    async def process(self, data: str) -> str:
        return data.upper()

CONSTANT_VALUE = 42
"#;
        let path = PathBuf::from("test.py");
        let result = extract_api_signatures(&path, source, 2000);
        assert!(result.contains("class MyClass:"));
        assert!(result.contains("def __init__(self, x: int):"));
        assert!(result.contains("async def process(self, data: str) -> str:"));
        assert!(result.contains("CONSTANT_VALUE = 42"));
        assert!(!result.contains("return data.upper()"));
    }

    #[test]
    fn test_extract_api_signatures_typescript() {
        let source = r#"
export interface User {
    id: number;
    name: string;
}

export function greet(name: string): string {
    return `Hello ${name}`;
}

export const MAX_COUNT = 100;
"#;
        let path = PathBuf::from("test.ts");
        let result = extract_api_signatures(&path, source, 2000);
        assert!(result.contains("export interface User {"));
        assert!(result.contains("export function greet(name: string): string { ... }"));
        assert!(result.contains("export const MAX_COUNT = 100;"));
        assert!(!result.contains("return `Hello ${name}`;"));
    }

    #[test]
    fn test_extract_api_signatures_go() {
        let source = r#"
type Point struct {
    X int
    Y int
}

func NewPoint(x int, y int) Point {
    return Point{X: x, Y: y}
}

const (
    MaxRetries = 3
    Timeout    = 30
)
"#;
        let path = PathBuf::from("test.go");
        let result = extract_api_signatures(&path, source, 2000);
        assert!(result.contains("type Point struct {"));
        assert!(result.contains("func NewPoint(x int, y int) Point { ... }"));
        assert!(result.contains("const ("));
        assert!(!result.contains("return Point{X: x, Y: y}"));
    }

    #[test]
    fn test_extract_api_signatures_c() {
        let source = r#"
struct Point {
    int x;
    int y;
};

int add(int a, int b);
"#;
        let path = PathBuf::from("test.h");
        let result = extract_api_signatures(&path, source, 2000);
        assert!(result.contains("struct Point {"));
        assert!(result.contains("int add(int a, int b);"));
    }

    #[test]
    fn test_extract_code_from_response_thinking_block() {
        let input = "thinking\nSome reasoning here\n```\ncode block\n```\n";
        let result = extract_code_from_response(input, false);
        assert_eq!(result, "code block");
    }

    #[test]
    fn test_extract_code_from_response_multiple_blocks() {
        let input = "```python\nfirst\n```\n```rust\nsecond\n```";
        let result = extract_code_from_response(input, false);
        assert_eq!(result, "second");
    }

    #[test]
    fn test_extract_code_from_response_no_block() {
        let input = "just some text";
        let result = extract_code_from_response(input, false);
        assert_eq!(result, "just some text");
    }

    #[test]
    fn test_extract_code_from_response_language_below_fence() {
        let code = "def f():\n    return 1";
        for tag in ["python", "Python", " python "] {
            let input = format!("```\n{tag}\n{code}\n```");
            assert_eq!(extract_code_from_response(&input, false), code);
        }
        // Real content stays: a lone word, a list of names, code under a tagged fence.
        for (input, want) in [
            ("```\npython\n```", "python"),
            ("```\npython\nrust\n```", "python\nrust"),
            ("```sh\npython\necho done\n```", "python\necho done"),
        ] {
            assert_eq!(extract_code_from_response(input, false), want);
        }
    }

    #[test]
    fn test_extract_code_from_response_markdown_wrapper() {
        let input = "```markdown\n# Hello\n\nSome content\n```";
        let result = extract_code_from_response(input, true);
        assert_eq!(result, "# Hello\n\nSome content");
    }

    #[test]
    fn test_extract_code_from_response_markdown_no_wrapper() {
        let input = "# Hello\n\nSome content";
        let result = extract_code_from_response(input, true);
        assert_eq!(result, "# Hello\n\nSome content");
    }

    #[test]
    fn test_extract_code_from_response_unicode_casefold_expansion_closed_think() {
        let input = "\u{0130}<think>hidden</think>\n```rust\nfn ok() {}\n```";
        assert_eq!(extract_code_from_response(input, false), "fn ok() {}");
        // Exact minimized fuzz reproducer for replace_range OOB at former line 739.
        assert_eq!(
            extract_code_from_response("\u{0130}<think></think>", false),
            "\u{0130}"
        );
    }

    #[test]
    fn test_extract_code_from_response_unicode_casefold_expansion_unclosed_think() {
        let input = "\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}<think>\u{20ac}";
        assert_eq!(
            extract_code_from_response(input, false),
            "\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}\u{0130}"
        );
    }

    #[test]
    fn test_extract_code_from_response_unicode_casefold_shrink_kelvin() {
        let input = "\u{212a}<THINK>drop</THINK>\n```rust\nlet x = 1;\n```";
        assert_eq!(extract_code_from_response(input, false), "let x = 1;");
    }

    #[test]
    fn test_extract_code_strips_deepseek_dsml_tags() {
        let input = "<｜DSML｜function_calls>```python\ndef add(a, b):\n    return a + b\n```</|DSML|>";
        assert_eq!(
            extract_code_from_response(input, false),
            "def add(a, b):\n    return a + b"
        );
    }

    #[test]
    fn test_apply_search_replace_blocks_success_and_errors() {
        let orig = "fn a() -> i32 {\n    1\n}\n\nfn b() -> i32 {\n    2\n}\n";
        let patch = concat!(
            "<think>plan</think>\n",
            "<<<<<<< SEARCH\n",
            "fn a() -> i32 {\n    1\n}\n",
            "=======\n",
            "fn a() -> i32 {\n    10\n}\n",
            ">>>>>>> REPLACE\n",
            "<<<<<<< SEARCH\n",
            "    2\n",
            "=======\n",
            "    20\n",
            ">>>>>>> REPLACE\n"
        );
        let updated = apply_search_replace_blocks(orig, patch).expect("patch applies");
        assert!(updated.contains("10"));
        assert!(updated.contains("20"));

        // Missing match fails cleanly without corrupting file
        let bad = "<<<<<<< SEARCH\nfn nope() {}\n=======\nfn yes() {}\n>>>>>>> REPLACE";
        assert!(apply_search_replace_blocks(orig, bad).is_err());
    }

    #[test]
    fn test_detect_destructive_stub_overwrite() {
        let orig = (0..150)
            .map(|i| format!("def f{i}(): return {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let stub = "def f0(): return 99\n# ... existing body unchanged ...\ndef f149(): return 149\n";
        assert!(detect_destructive_stub_overwrite(&orig, stub).is_some());

        let shrunk = (0..30)
            .map(|i| format!("def f{i}(): return {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(detect_destructive_stub_overwrite(&orig, &shrunk).is_some());

        // Full edited file passes cleanly
        let full = orig.replace("return 0", "return 999");
        assert!(detect_destructive_stub_overwrite(&orig, &full).is_none());

        // Small <=100 line files are never blocked by shrink guard
        let small = "a\nb\nc\n";
        assert!(detect_destructive_stub_overwrite(small, "a\n").is_none());
    }

    #[test]
    fn test_detect_refusal_prose() {
        let refusal = "I cannot complete this request. The file content provided is truncated in the middle.";
        assert!(detect_refusal_prose(refusal, refusal, false).is_some());
        // Markdown mode or fenced code is not blocked
        assert!(detect_refusal_prose(refusal, refusal, true).is_none());
        let fenced = "```python\nmsg = 'I cannot complete this request'\n```";
        assert!(detect_refusal_prose(fenced, "msg = 'I cannot complete this request'", false).is_none());
    }

    #[test]
    fn test_line_slice_sections_and_splice() {
        let orig = "from __future__ import annotations\n\ndef a():\n    return 1\n\ndef b():\n    return 2\n\ndef c():\n    return 3\n";
        let (hdr, slice) = build_line_slice_sections(orig, 6, 7).expect("slice");
        assert!(hdr.contains("from __future__ import annotations"));
        assert!(slice.contains("def b():"));
        assert!(slice.contains("return 2"));

        let spliced = splice_line_slice(orig, 6, 7, "def b():\n    return 222").expect("splice");
        assert!(spliced.starts_with("from __future__ import annotations\n"));
        assert!(spliced.contains("def a():\n    return 1"));
        assert!(spliced.contains("def b():\n    return 222"));
        assert!(spliced.contains("def c():\n    return 3\n"));
        assert!(build_line_slice_sections(orig, 0, 2).is_err());
        assert!(build_line_slice_sections(orig, 5, 999).is_err());
    }
}
