#![forbid(unsafe_code)]

//! What the user can allow an agent to do again without asking.
//!
//! Nobody can tell a safe command from a destructive one by reading it, so this only covers what
//! can be checked exactly. Everything else keeps asking.

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Allowance {
    /// Changing files in the agent's folder.
    Edits,
    /// Exactly this command, with the same options.
    Command { input: Value },
    WebSearches,
}

impl Allowance {
    /// What would have to be allowed for this call to go ahead, if that is possible at all.
    /// `tool` is the tool's name as the adapter gave it, because the call is the agent's own words.
    pub(super) fn covering(tool: &str, call: &Value, folder: &Path) -> Option<Self> {
        let input = &call["rawInput"];
        let edits = |path: &str| {
            let path = Path::new(input[path].as_str()?);
            is_plain_file_in(path, folder).then_some(Self::Edits)
        };
        match tool {
            "Edit" | "Write" => edits("file_path"),
            "NotebookEdit" => edits("notebook_path"),
            "Bash" => {
                input["command"].as_str()?;
                let mut input = input.clone();
                // The agent words this differently each time, and it changes nothing.
                input.as_object_mut()?.remove("description");
                Some(Self::Command { input })
            }
            "WebSearch" => Some(Self::WebSearches),
            _ => None,
        }
    }
}

/// Whether this is a file in the folder, or a new one, wherever links lead. Hidden files and
/// folders are left out: they hold settings, some of which run commands, and `.git`.
fn is_plain_file_in(path: &Path, folder: &Path) -> bool {
    let hidden = |part: Component| part.as_os_str().to_string_lossy().starts_with('.');
    real_path(path).is_some_and(|real| {
        real != folder && real.starts_with(folder) && !real.components().any(hidden) && !is_shared(&real)
    })
}

/// The path without links. The last parts may not exist yet.
fn real_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    for known in path.ancestors() {
        match known.symlink_metadata() {
            Ok(_) => {
                let rest = path.strip_prefix(known).ok()?;
                let known = known.canonicalize().ok()?;
                // Joining nothing would add a slash at the end.
                return Some(if rest.as_os_str().is_empty() { known } else { known.join(rest) });
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}

/// Whether the file has another name, which may be outside the folder.
#[cfg(unix)]
fn is_shared(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    path.metadata().is_ok_and(|file| file.nlink() > 1)
}

#[cfg(not(unix))]
fn is_shared(_: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use serde_json::json;

    use super::*;

    #[test]
    fn edits_stay_in_the_folder() {
        // The usual name of a temporary folder starts with a dot.
        let root = tempfile::Builder::new().prefix("allow").tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let folder = root.join("site");
        fs::create_dir_all(folder.join("src")).unwrap();
        fs::create_dir_all(folder.join(".git")).unwrap();
        fs::create_dir_all(root.join("site-2")).unwrap();
        for file in ["site/src/a.rs", "site/.env", "site/.git/config", "outside", "site-2/b"] {
            fs::write(root.join(file), "").unwrap();
        }
        symlink(root.join("outside"), folder.join("link")).unwrap();
        symlink(&root, folder.join("up")).unwrap();
        symlink(root.join("missing"), folder.join("dangling")).unwrap();
        symlink(".git", folder.join("git")).unwrap();
        symlink("src/a.rs", folder.join("inside")).unwrap();
        fs::hard_link(root.join("outside"), folder.join("twin")).unwrap();

        let covered = |tool: &str, key: &str, path: String| {
            let call = json!({ "rawInput": { key: path } });
            Allowance::covering(tool, &call, &folder) == Some(Allowance::Edits)
        };
        let at = |path: &str| folder.join(path).to_string_lossy().into_owned();
        for path in ["src/a.rs", "new.txt", "new/folder/file.rs", "inside", "a..b"] {
            assert!(covered("Edit", "file_path", at(path)), "{path}");
        }
        assert!(covered("Write", "file_path", at("new.txt")));
        assert!(covered("NotebookEdit", "notebook_path", at("a.ipynb")));
        for path in [
            "link", "up/outside", "up/new", "dangling", "dangling/new", "git/config", "git/hooks/new",
            "twin", ".env", ".git/config", ".claude/settings.json", "src/.hidden/new", "src/../a.rs",
            "../outside", "../site-2/b", "", "src/a.rs/below",
        ] {
            assert!(!covered("Edit", "file_path", at(path)), "{path}");
        }
        assert!(!covered("Edit", "file_path", "src/a.rs".into()));
        assert!(!covered("Edit", "file_path", "/etc/passwd".into()));
        assert!(!covered("Edit", "path", at("src/a.rs")));
        // The agent works in a hidden folder itself.
        let call = json!({ "rawInput": { "file_path": at(".git/config") } });
        assert_eq!(Allowance::covering("Edit", &call, &folder.join(".git")), None);
    }

    #[test]
    fn a_command_has_to_be_the_same() {
        let of = |input: Value| Allowance::covering("Bash", &json!({ "rawInput": input }), Path::new("/x"));
        let test = of(json!({ "command": "npm test", "description": "Run the tests" }));
        assert!(test.is_some());
        assert_eq!(of(json!({ "command": "npm test", "description": "Again" })), test);
        for other in [
            json!({ "command": "npm test " }),
            json!({ "command": "npm test; rm -rf /" }),
            json!({ "command": "npm test", "run_in_background": true }),
            json!({ "command": "npm test", "dangerouslyDisableSandbox": true }),
        ] {
            assert_ne!(of(other.clone()), test, "{other}");
        }
        assert_eq!(of(json!({ "script": "npm test" })), None);
    }

    #[test]
    fn everything_else_asks() {
        let call = json!({ "rawInput": { "command": "x", "file_path": "/x/a", "query": "x" } });
        let of = |tool| Allowance::covering(tool, &call, Path::new("/x"));
        assert_eq!(of("WebSearch"), Some(Allowance::WebSearches));
        for tool in ["WebFetch", "Agent", "Skill", "mcp__files__Edit", "ExitPlanMode", "PowerShell", ""] {
            assert_eq!(of(tool), None, "{tool}");
        }
    }
}
