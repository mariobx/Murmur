//! What the app needs from its host, on the desktop and in a browser.

pub use imp::*;

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::time::Duration;

    pub use tokio::spawn;
    pub use tokio::time;
    pub use tokio_tungstenite::tungstenite::Message;

    pub type Task = tokio::task::JoinHandle<()>;
    type Socket =
        tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

    pub async fn connect_ws(url: &str, owner: bool) -> Result<Socket, String> {
        use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::header};
        let mut request = url.into_client_request().map_err(|e| e.to_string())?;
        if owner && request.uri().host() == Some("127.0.0.1")
            && let Some(key) = agent_key().filter(|k| !k.is_empty())
            && let Ok(mut value) = header::HeaderValue::from_str(&format!("Bearer {key}"))
        {
            value.set_sensitive(true);
            request.headers_mut().insert(header::AUTHORIZATION, value);
        }
        tokio_tungstenite::connect_async(request)
            .await
            .map(|(ws, _)| ws)
            .map_err(|e| e.to_string())
    }

    pub fn http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .connect_timeout(Duration::from_secs(4))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }

    /// For requests that carry the agent token. They go straight to this machine, never through a
    /// proxy or on to another address. Starting an agent and waiting for its replies take longer
    /// than other requests.
    pub fn local_http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(4))
            .build()
            .expect("a client without special options can always be built")
    }

    /// Saves an export next to the database and returns a message for the user.
    pub fn save_export(name: &str, body: &str) -> String {
        let dir = murmur_core::StorageConfig::default()
            .db_path
            .parent()
            .map(|p| p.join("exports"))
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let out_path = dir.join(name);
        match std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&out_path, body)) {
            Ok(()) => format!("Exported traces to {}", out_path.display()),
            Err(err) => format!("Export save failed: {err}"),
        }
    }

    pub fn open_url(url: &str) -> bool {
        #[cfg(target_os = "linux")]
        let mut cmd = {
            let mut c = std::process::Command::new("xdg-open");
            c.arg(url);
            c
        };
        #[cfg(target_os = "macos")]
        let mut cmd = {
            let mut c = std::process::Command::new("open");
            c.arg(url);
            c
        };
        #[cfg(target_os = "windows")]
        let mut cmd = {
            let mut c = std::process::Command::new("rundll32");
            c.args(["url.dll,FileProtocolHandler", url]);
            c
        };
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .is_ok()
    }

    /// The key for agent control. `murmurd` on this machine keeps it in a file.
    pub fn agent_key() -> Option<String> {
        std::fs::read_to_string(murmur_core::AppConfig::agent_key_path()).ok().map(|key| key.trim().to_string())
    }

    /// Nothing to do: the key is in its file.
    pub fn remember_agent_key(_key: Option<&str>) {}

    pub fn read_clipboard() -> Option<String> {
        if let Ok(mut cb) = arboard::Clipboard::new()
            && let Ok(text) = cb.get_text()
            && !text.is_empty()
        {
            return Some(text);
        }
        #[cfg(target_os = "linux")]
        {
            for (bin, args) in [
                ("wl-paste", &["--no-newline", "--type", "text"][..]),
                ("xclip", &["-o", "-selection", "clipboard"][..]),
                ("xsel", &["--clipboard", "--output"][..]),
            ] {
                if let Ok(out) = std::process::Command::new(bin)
                    .args(args)
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    && out.status.success()
                    && let Ok(s) = String::from_utf8(out.stdout)
                    && !s.is_empty()
                {
                    return Some(s);
                }
            }
        }
        None
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use std::future::Future;

    use futures_util::future::{AbortHandle, abortable};
    pub use tokio_tungstenite_wasm::Message;
    use tokio_tungstenite_wasm::WebSocketStream;
    use wasm_bindgen::{JsCast, JsValue};
    pub use wasmtimer::tokio as time;

    pub struct Task(AbortHandle);

    impl Task {
        pub fn abort(&self) {
            self.0.abort();
        }
    }

    pub fn spawn(task: impl Future<Output = ()> + 'static) -> Task {
        let (task, handle) = abortable(task);
        wasm_bindgen_futures::spawn_local(async move {
            let _ = task.await;
        });
        Task(handle)
    }

    pub async fn connect_ws(url: &str, _owner: bool) -> Result<WebSocketStream, String> {
        tokio_tungstenite_wasm::connect(url)
            .await
            .map_err(|e| e.to_string())
    }

    /// The browser applies its own connection limits.
    pub fn http_client() -> reqwest::Client {
        reqwest::Client::new()
    }

    pub fn local_http_client() -> reqwest::Client {
        reqwest::Client::new()
    }

    /// Hands the export to the browser as a download.
    pub fn save_export(name: &str, body: &str) -> String {
        match download(name, body) {
            Ok(()) => format!("Downloaded {name}"),
            Err(_) => "The browser blocked the download".to_string(),
        }
    }

    fn download(name: &str, body: &str) -> Result<(), JsValue> {
        let parts = js_sys::Array::of1(&JsValue::from_str(body));
        let blob = web_sys::Blob::new_with_str_sequence(&parts)?;
        let url = web_sys::Url::create_object_url_with_blob(&blob)?;
        let link: web_sys::HtmlAnchorElement = web_sys::window()
            .and_then(|w| w.document())
            .ok_or(JsValue::NULL)?
            .create_element("a")?
            .dyn_into()?;
        link.set_href(&url);
        link.set_download(name);
        link.click();
        web_sys::Url::revoke_object_url(&url)
    }

    pub fn open_url(url: &str) -> bool {
        web_sys::window().is_some_and(|w| {
            w.open_with_url_and_target_and_features(url, "_blank", "noopener")
                .is_ok()
        })
    }

    const AGENT_KEY: &str = "murmur-agent-key";

    fn storage() -> Option<web_sys::Storage> {
        web_sys::window()?.local_storage().ok()?
    }

    /// The key for agent control that was entered in this browser.
    pub fn agent_key() -> Option<String> {
        storage()?.get_item(AGENT_KEY).ok()?
    }

    /// Keeps the key for the next visit, or forgets it. Only Murmur's own page can read it.
    pub fn remember_agent_key(key: Option<&str>) {
        // Without storage the user enters it again next time.
        if let Some(storage) = storage() {
            let _ = match key {
                Some(key) => storage.set_item(AGENT_KEY, key),
                None => storage.remove_item(AGENT_KEY),
            };
        }
    }

    /// Browsers only offer the clipboard asynchronously, so the paste buttons
    /// cannot use it. Ctrl+V in a text field works.
    pub fn read_clipboard() -> Option<String> {
        None
    }

    /// Address of the daemon that served this page.
    pub fn page_origin() -> Option<String> {
        web_sys::window()?.location().origin().ok()
    }
}
