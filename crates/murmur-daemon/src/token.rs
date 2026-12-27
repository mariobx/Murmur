#![forbid(unsafe_code)]

//! What agent control requests need: a token, or on this machine the local key.
//!
//! The token is created with `murmurd --new-agent-token` and cannot be set through the API. Only
//! its hash is stored.
//!
//! `murmurd` creates the local key by itself, and the desktop app reads it. Without it, anything an
//! agent runs could approve that agent's next request. An agent that goes looking can still read
//! the key, because it runs as the same user.

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use axum::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest, Sha256};

/// The stored hash, or nothing if no usable token is set. Then every request is refused.
#[derive(Clone, Default)]
pub struct AgentToken {
    hash: Option<String>,
    /// The file it was read from.
    path: PathBuf,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn hash(token: &str) -> String {
    hex(&Sha256::digest(token))
}

fn random() -> io::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(hex(&bytes))
}

fn write_private(path: &Path, line: &str) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    // Temporary files can only be read by their owner, and that stays so after the rename.
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    writeln!(file, "{line}")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn is_private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path).is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

/// The local key in `path`. Makes a new one if there is none, or if others could have read it.
pub fn local_key(path: &Path) -> io::Result<String> {
    if is_private(path) {
        let known = std::fs::read_to_string(path)?;
        let known = known.trim();
        if known.len() == 64 && known.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(known.to_string());
        }
    }
    let key = random()?;
    write_private(path, &key)?;
    Ok(key)
}

impl AgentToken {
    /// `agent-token.sha256`, next to `config.toml`.
    pub fn default_path() -> PathBuf {
        // A test that reads the user's own token passes or fails depending on the computer.
        #[cfg(test)]
        panic!("tests must use a token file of their own");
        #[cfg(not(test))]
        murmur_core::AppConfig::default_config_path().with_file_name("agent-token.sha256")
    }

    /// Makes a new random token, stores its hash in `path` and returns the token.
    pub fn create(path: &Path) -> io::Result<String> {
        let token = random()?;
        write_private(path, &hash(&token))?;
        Ok(token)
    }

    /// Accepts this secret, whatever is in any file.
    pub fn of(secret: &str) -> Self {
        Self { hash: Some(hash(secret)), path: PathBuf::new() }
    }

    pub fn load(path: &Path) -> Self {
        let stored = std::fs::read_to_string(path).unwrap_or_default();
        let stored = stored.trim();
        let valid = stored.len() == 64 && stored.bytes().all(|b| b.is_ascii_hexdigit());
        Self { hash: valid.then(|| stored.to_ascii_lowercase()), path: path.into() }
    }

    /// Comparing hashes means the time this takes says nothing useful about the token.
    pub fn matches(&self, token: &str) -> bool {
        self.hash.as_ref().is_some_and(|stored| *stored == hash(token))
    }

    /// Reads the file again before checking, so that a new token, or deleting the file, takes
    /// effect without restarting `murmurd`.
    pub fn check_hot(&self, headers: &HeaderMap) -> Result<(), Response> {
        Self::load(&self.path).check(headers)
    }

    /// Refuses a request unless it has exactly one `Authorization: Bearer <token>` header and the
    /// token is right.
    pub fn check(&self, headers: &HeaderMap) -> Result<(), Response> {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let token = match (values.next(), values.next()) {
            (Some(value), None) => value.to_str().ok().and_then(|value| value.split_once(' ')),
            _ => None,
        };
        if token.is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer") && self.matches(token)
        }) {
            return Ok(());
        }
        let (status, error) = if self.hash.is_some() {
            (StatusCode::UNAUTHORIZED, "agent control needs a valid token")
        } else {
            (
                StatusCode::FORBIDDEN,
                "agent control is off; create a token with murmurd --new-agent-token, then restart murmurd",
            )
        };
        Err((status, Json(serde_json::json!({ "ok": false, "error": error }))).into_response())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(token: &AgentToken, values: &[&str]) -> StatusCode {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(header::AUTHORIZATION, value.parse().unwrap());
        }
        token.check(&headers).map_or_else(|refusal| refusal.status(), |()| StatusCode::OK)
    }

    #[test]
    fn only_the_right_token_is_accepted() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("murmur/token");
        let secret = AgentToken::create(&path).unwrap();
        let token = AgentToken::load(&path);
        let right = format!("Bearer {secret}");
        assert_eq!(status(&token, &[&right]), StatusCode::OK);
        assert_eq!(status(&token, &[&format!("bearer {secret}")]), StatusCode::OK);

        let (stored, short) = (hash(&secret), &right[..right.len() - 1]);
        for wrong in [
            "", "Bearer", "Bearer ", "Bearer wrong", short, &secret, &format!("Basic {secret}"),
            &format!("Bearer {stored}"), &format!("{right} "),
        ] {
            assert_eq!(status(&token, &[wrong]), StatusCode::UNAUTHORIZED, "{wrong:?}");
        }
        assert_eq!(status(&token, &[]), StatusCode::UNAUTHORIZED);
        assert_eq!(status(&token, &[&right, &right]), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn without_a_usable_token_everything_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("token");
        assert_eq!(status(&AgentToken::load(&path), &["Bearer "]), StatusCode::FORBIDDEN);
        for broken in ["", "\n", "abc", &"z".repeat(64), &"a".repeat(65)] {
            std::fs::write(&path, broken).unwrap();
            let token = AgentToken::load(&path);
            assert_eq!(status(&token, &["Bearer "]), StatusCode::FORBIDDEN, "{broken:?}");
            assert!(!token.matches(broken));
        }
    }

    #[test]
    fn the_local_key_stays_until_others_could_read_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("murmur/key");
        let key = local_key(&path).unwrap();
        assert_eq!(local_key(&path).unwrap(), key);
        assert_eq!(status(&AgentToken::of(&key), &[&format!("Bearer {key}")]), StatusCode::OK);
        assert_eq!(status(&AgentToken::of(&key), &["Bearer wrong"]), StatusCode::UNAUTHORIZED);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            mode(0o644);
            let new = local_key(&path).unwrap();
            assert_ne!(new, key);
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(&path, "").unwrap();
        assert_eq!(local_key(&path).unwrap().len(), 64);
    }

    #[test]
    fn a_new_token_replaces_the_old_one_and_is_not_stored() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("token");
        let old = AgentToken::create(&path).unwrap();
        let running = AgentToken::load(&path);
        let new = AgentToken::create(&path).unwrap();
        assert!(running.matches(&old) && !running.matches(&new));
        assert!(AgentToken::load(&path).matches(&new) && !AgentToken::load(&path).matches(&old));

        let hot = |token: &str| {
            let headers = HeaderMap::from_iter([(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap())]);
            running.check_hot(&headers).map_or_else(|refusal| refusal.status(), |()| StatusCode::OK)
        };
        assert_eq!((hot(&new), hot(&old)), (StatusCode::OK, StatusCode::UNAUTHORIZED));
        assert!(!std::fs::read_to_string(&path).unwrap().contains(&new));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!((hot(&new), hot(&old)), (StatusCode::FORBIDDEN, StatusCode::FORBIDDEN));
    }
}
