use crate::transport::https;
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use psi_agent_framework::model::chat::ChatOptions;
use reqwest::{Client, RequestBuilder, Url, header::HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    OpenaiCompatible,
    OpencodeGo,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    kind: Kind,
    url: String,
    api_key: String,
    #[serde(default)]
    chat: ChatOptions,
}

#[derive(PartialEq)]
pub(super) struct Provider {
    name: Option<String>,
    kind: Kind,
    url: Url,
    key: String,
    chat: ChatOptions,
}

impl Provider {
    pub(super) fn managed(name: &str, definition: Definition, origins: &[String]) -> Result<Self> {
        let url =
            https(&definition.url).map_err(|_| anyhow::anyhow!("invalid provider HTTPS URL"))?;
        ensure!(
            origins.contains(&url.origin().ascii_serialization()),
            "provider origin is outside the local allowlist"
        );
        if definition.kind == Kind::OpencodeGo {
            ensure!(
                url.origin().ascii_serialization() == "https://opencode.ai"
                    && url.path().starts_with("/inference/go/")
                    && url.path().ends_with("/chat/completions"),
                "invalid OpenCode Go endpoint"
            );
        }
        Self::new(
            Some(name.into()),
            definition.kind,
            url,
            definition.api_key,
            definition.chat,
        )
    }

    pub(super) fn local(url: Url, key: String, chat: ChatOptions) -> Result<Self> {
        let kind =
            if url.host_str() == Some("opencode.ai") && url.path().starts_with("/inference/go/") {
                Kind::OpencodeGo
            } else {
                Kind::OpenaiCompatible
            };
        ensure!(!key.trim().is_empty(), "missing local model key");
        Self::new(None, kind, url, key, chat)
    }

    fn new(
        name: Option<String>,
        kind: Kind,
        url: Url,
        key: String,
        chat: ChatOptions,
    ) -> Result<Self> {
        let key = key.trim();
        ensure!(
            key.len() <= 4096
                && key.bytes().all(|byte| byte.is_ascii_graphic())
                && HeaderValue::from_str(key).is_ok(),
            "invalid provider key"
        );
        ensure!(
            chat.temperature
                .is_none_or(|value| value.is_finite() && value >= 0.0),
            "invalid provider chat temperature"
        );
        Ok(Self {
            name,
            kind,
            url,
            key: key.into(),
            chat,
        })
    }

    pub(super) fn enabled(&self) -> bool {
        !self.key.is_empty()
    }

    pub(super) fn destination_fingerprint(&self, model: &str) -> String {
        let target = (self.name.as_deref(), self.kind, self.url.as_str(), model);
        let endpoint = if self.chat == ChatOptions::default() {
            serde_json::to_vec(&target)
        } else {
            serde_json::to_vec(&(target, self.chat))
        }
        .expect("serializable model destination");
        crate::auth::fingerprint(endpoint)
    }

    pub(super) fn chat_options(&self) -> ChatOptions {
        self.chat
    }

    pub(super) fn target(&self, model: &str) -> (String, String, Vec<u8>) {
        (
            self.url.to_string(),
            model.into(),
            crate::auth::digest(self.key.as_bytes()),
        )
    }

    pub(super) fn encode_chat(&self, model: &str, mut body: Value) -> String {
        if self.kind == Kind::OpencodeGo && matches!(model, "glm-5.3-flash" | "deepseek-v4.1-flash")
        {
            body["thinking"] = json!({"type": "disabled"});
        }
        body.to_string()
    }

    pub(super) fn classification_output_tokens(&self, model: &str) -> usize {
        if self.kind == Kind::OpencodeGo && model == "deepseek-v4.1-flash" {
            return 256;
        }
        80
    }

    pub(super) fn request(
        &self,
        http: &Client,
        body: String,
        conversation: Option<Uuid>,
    ) -> RequestBuilder {
        let request = http
            .post(self.url.clone())
            .bearer_auth(&self.key)
            .header("Content-Type", "application/json")
            .body(body);
        match self.kind {
            Kind::OpenaiCompatible => request,
            Kind::OpencodeGo => {
                let session = conversation
                    .map(|id| URL_SAFE_NO_PAD.encode(crate::auth::digest(id.as_bytes())))
                    .unwrap_or_else(|| "psi-agent-health".into());
                request.header("x-opencode-session", session)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_provider_requires_an_approved_origin() {
        let provider = || Definition {
            kind: Kind::OpenaiCompatible,
            url: "https://example.org/v1/chat/completions".into(),
            api_key: "test-key".into(),
            chat: ChatOptions::default(),
        };
        assert!(Provider::managed("test", provider(), &[]).is_err());
        assert!(Provider::managed("test", provider(), &["https://example.net".into()]).is_err());
        assert!(Provider::managed("test", provider(), &["https://example.org".into()]).is_ok());
    }

    #[test]
    fn chat_options_are_part_of_the_pinned_destination() {
        let make = |chat| {
            Provider::local(
                Url::parse("https://example.org/v1/chat/completions").unwrap(),
                "test-key".into(),
                chat,
            )
            .unwrap()
        };
        let defaults = make(ChatOptions::default());
        let custom = make(ChatOptions {
            temperature: None,
            json_object: false,
        });
        assert_ne!(
            defaults.destination_fingerprint("model"),
            custom.destination_fingerprint("model")
        );
        assert_eq!(custom.chat_options().temperature, None);
        assert!(!custom.chat_options().json_object);
    }

    #[test]
    fn disables_thinking_for_opencode_flash_classification() {
        let go = Provider::local(
            Url::parse("https://opencode.ai/inference/go/openai/v1/chat/completions").unwrap(),
            "test-key".into(),
            ChatOptions::default(),
        )
        .unwrap();
        let compatible = Provider::local(
            Url::parse("https://example.org/v1/chat/completions").unwrap(),
            "test-key".into(),
            ChatOptions::default(),
        )
        .unwrap();
        let body = json!({"max_tokens": 80, "response_format": {"type": "json_object"}});
        for model in ["glm-5.3-flash", "deepseek-v4.1-flash"] {
            let encoded: Value =
                serde_json::from_str(&go.encode_chat(model, body.clone())).unwrap();
            assert_eq!(encoded["thinking"], json!({"type": "disabled"}));
            assert_eq!(encoded["max_tokens"], body["max_tokens"]);
            assert_eq!(encoded["response_format"], body["response_format"]);
            assert_eq!(
                compatible.encode_chat(model, body.clone()),
                body.to_string()
            );
        }
        assert_eq!(go.classification_output_tokens("glm-5.3-flash"), 80);
        assert_eq!(go.classification_output_tokens("deepseek-v4.1-flash"), 256);
        assert_eq!(
            compatible.classification_output_tokens("deepseek-v4.1-flash"),
            80
        );
        assert_eq!(
            go.encode_chat("other-model", body.clone()),
            body.to_string()
        );
    }
}
