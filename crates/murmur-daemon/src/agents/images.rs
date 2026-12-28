//! Only inline PNG data may cross the local chat API. Never open a supplied path or URL.
use std::fmt;

use agent_client_protocol::v1::schema::{ContentBlock, ImageContent};
use axum::{Json, extract::rejection::JsonRejection, response::{IntoResponse, Response}};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Deserializer, de::{Error, SeqAccess, Visitor}};

const PREFIX: &str = "data:image/png;base64,";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_IMAGES: usize = 16;
const MAX_BYTES: usize = 12 * 1024 * 1024;
/// Base64 expands 12 MiB to 16 MiB. Leave space for message text and JSON framing.
pub(super) const BODY_LIMIT: usize = 19 * 1024 * 1024;
pub(super) const LOCAL_ONLY: &str = "Images can only be sent from this machine.";

/// Never expose a rejected JSON value in a chat error. The GUI expects JSON even on failure.
pub(super) fn invalid(error: JsonRejection) -> Response {
    let message = "Invalid chat request. Send up to 16 inline PNG images totaling at most 12 MiB.";
    (error.status(), Json(serde_json::json!({"ok":false,"error":message}))).into_response()
}

#[derive(Default)]
pub(super) struct Images(Vec<String>);

impl<'de> Deserialize<'de> for Images {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct InlinePngs;
        impl<'de> Visitor<'de> for InlinePngs {
            type Value = Images;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array of up to 16 PNG data URLs")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Images, A::Error> {
                let mut images = Vec::new();
                let mut remaining = MAX_BYTES;
                while let Some(url) = seq.next_element::<String>()? {
                    if images.len() >= MAX_IMAGES {
                        return Err(A::Error::custom("Send at most 16 images per message."));
                    }
                    let data = url.strip_prefix(PREFIX)
                        .ok_or_else(|| A::Error::custom("Only inline PNG images are supported."))?;
                    let bytes = STANDARD.decode(data)
                        .map_err(|_| A::Error::custom("Invalid base64 image data."))?;
                    if !bytes.starts_with(PNG) {
                        return Err(A::Error::custom("Invalid PNG signature."));
                    }
                    remaining = remaining.checked_sub(bytes.len())
                        .ok_or_else(|| A::Error::custom("Images exceed the 12 MiB total limit."))?;
                    images.push(url);
                }
                Ok(Images(images))
            }
        }
        deserializer.deserialize_seq(InlinePngs)
    }
}

impl Images {
    pub(super) fn urls(&self) -> &[String] {
        &self.0
    }

    pub(super) fn into_blocks(self) -> impl Iterator<Item = ContentBlock> {
        self.0.into_iter().map(|mut url| {
            url.drain(..PREFIX.len());
            ContentBlock::Image(ImageContent::new(url, "image/png"))
        })
    }
}

pub(super) fn history(mut text: String, count: usize) -> String {
    if count > 0 {
        if text.trim().is_empty() {
            text.clear();
        } else {
            text.push('\n');
        }
        let suffix = if count == 1 { "" } else { "s" };
        text.push_str(&format!("[{count} image{suffix}]"));
    }
    text
}

#[cfg(test)]
pub(super) const SAMPLE: &str = "data:image/png;base64,iVBORw0KGgo=";

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(urls: &[&str]) -> bool {
        serde_json::from_value::<Images>(serde_json::json!(urls)).is_ok()
    }

    #[test]
    fn only_bounded_inline_pngs() {
        assert!(valid(&[SAMPLE; MAX_IMAGES]));
        assert!(!valid(&[SAMPLE; MAX_IMAGES + 1]));
        for bad in ["file:///tmp/pic.png", "https://example.com/pic.png",
            "data:image/jpeg;base64,iVBORw0KGgo=", "data:image/png;base64,YWJj",
            "data:image/png;base64,iVBORw0KGgo=?", "data:image/png;base64,"] {
            assert!(!valid(&[SAMPLE, bad]));
        }
    }

    #[test]
    fn decoded_limit_is_per_message() {
        let mut bytes = PNG.to_vec();
        bytes.resize(MAX_BYTES / 2, 0);
        let url = format!("{PREFIX}{}", STANDARD.encode(bytes));
        assert!(valid(&[&url, &url]));
        assert!(!valid(&[&url, &url, SAMPLE]));
    }
}
