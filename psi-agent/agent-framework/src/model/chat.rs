//! JSON chat-completion protocol, independent of connection and credentials.

use super::{Failure, Response, SendFailure, Usage};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::SystemTime;

pub const MAX_REPLY_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChatOptions {
    pub temperature: Option<f64>,
    pub json_object: bool,
}

impl Default for ChatOptions {
    fn default() -> Self {
        Self {
            temperature: Some(0.0),
            json_object: true,
        }
    }
}

pub fn request(model: &str, output_tokens: usize, messages: Value) -> Value {
    request_with_options(model, output_tokens, messages, ChatOptions::default())
}

/// Builds a non-streaming request. Some compatible endpoints accept JSON
/// decisions through the prompt but reject the response_format parameter.
pub fn request_with_options(
    model: &str,
    output_tokens: usize,
    messages: Value,
    options: ChatOptions,
) -> Value {
    let mut body =
        json!({"model":model,"stream":false,"max_tokens":output_tokens,"messages":messages});
    if let Some(value) = options.temperature {
        // Preserve the original integer zero on the wire, including for strict compatible endpoints.
        body["temperature"] = if value == 0.0 { json!(0) } else { json!(value) };
    }
    if options.json_object {
        body["response_format"] = json!({"type":"json_object"});
    }
    body
}

pub fn check_status(
    status: u16,
    retry_after: Option<&str>,
    now: SystemTime,
) -> Result<(), Failure> {
    match status {
        200..=299 => Ok(()),
        429 => Err(Failure::Throttled(retry_after_seconds(retry_after, now))),
        401 | 403 | 404 => Err(Failure::Configuration),
        408 | 500..=599 => Err(Failure::Temporary),
        415 => Err(Failure::IncompatibleRequest),
        400..=499 => Err(Failure::Rejected),
        _ => Err(Failure::Temporary),
    }
}

/// A 400 or 422 can describe either the request envelope or the user's input.
/// Only structured errors naming a fixed request option establish incompatibility.
pub fn classify_rejection(body: &Value) -> Failure {
    let error = &body["error"];
    let fixed_option = matches!(
        error["param"].as_str(),
        Some("response_format" | "temperature" | "stream")
    );
    let code = error["code"].as_str().or_else(|| error["type"].as_str());
    if fixed_option
        && matches!(
            code,
            None | Some(
                "unsupported_parameter"
                    | "unknown_parameter"
                    | "unsupported_value"
                    | "invalid_request_error"
            )
        )
    {
        Failure::IncompatibleRequest
    } else {
        Failure::Rejected
    }
}

pub fn decode<T: DeserializeOwned>(body: Value) -> Result<Response<T>, SendFailure> {
    decode_with_options(body, ChatOptions::default())
}

pub fn decode_with_options<T: DeserializeOwned>(
    body: Value,
    options: ChatOptions,
) -> Result<Response<T>, SendFailure> {
    let tokens = |field| {
        body["usage"][field]
            .as_u64()
            .and_then(|tokens| i32::try_from(tokens).ok())
    };
    let usage = Usage {
        input: tokens("prompt_tokens"),
        output: tokens("completion_tokens"),
    };
    let invalid_output = SendFailure {
        reason: Failure::Output,
        usage,
    };
    let choice = &body["choices"][0];
    let message = &choice["message"];
    let tool_calls = &message["tool_calls"];
    if choice["finish_reason"] != "stop"
        || !message["function_call"].is_null()
        || !(tool_calls.is_null() || tool_calls.as_array().is_some_and(Vec::is_empty))
    {
        return Err(invalid_output);
    }
    let content = message["content"].as_str().ok_or(invalid_output)?;
    let content = if options.json_object {
        content
    } else {
        fenced_json(content).unwrap_or(content)
    };
    let output = serde_json::from_str(content).map_err(|_| invalid_output)?;
    Ok(Response {
        decision: output,
        usage,
    })
}

fn fenced_json(content: &str) -> Option<&str> {
    let (opening, rest) = content.trim().split_once('\n')?;
    let (json, closing) = rest.rsplit_once('\n')?;
    (matches!(opening.trim_end(), "```json" | "```") && closing.trim() == "```").then_some(json)
}

pub fn retry_after_seconds(value: Option<&str>, now: SystemTime) -> u64 {
    value
        .map(str::trim)
        .and_then(|value| {
            if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
                return value.parse().ok();
            }
            let until = httpdate::parse_http_date(value).ok()?;
            let remaining = until.duration_since(now).unwrap_or_default();
            Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0))
        })
        .unwrap_or(15)
        .min(31_536_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn distinguishes_request_rejection_and_allows_omitting_optional_fields() {
        for status in [400, 413, 422] {
            assert_eq!(
                check_status(status, None, SystemTime::UNIX_EPOCH),
                Err(Failure::Rejected)
            );
        }
        assert_eq!(
            check_status(415, None, SystemTime::UNIX_EPOCH),
            Err(Failure::IncompatibleRequest)
        );
        for status in [401, 403, 404] {
            assert_eq!(
                check_status(status, None, SystemTime::UNIX_EPOCH),
                Err(Failure::Configuration)
            );
        }
        assert_eq!(
            check_status(429, Some("7"), SystemTime::UNIX_EPOCH),
            Err(Failure::Throttled(7))
        );
        let default = request("model", 80, json!([]));
        assert_eq!(default["temperature"], json!(0));
        assert_eq!(default["response_format"]["type"], "json_object");
        let compatible = request_with_options(
            "model",
            80,
            json!([]),
            ChatOptions {
                temperature: None,
                json_object: false,
            },
        );
        assert_eq!(
            compatible,
            json!({"model":"model","stream":false,"max_tokens":80,"messages":[]})
        );
    }

    #[test]
    fn only_rejected_envelope_options_count_as_incompatible() {
        for error in [
            json!({"code":"context_length_exceeded","param":"max_tokens"}),
            json!({"type":"content_policy_violation","param":"response_format"}),
            json!({"type":"invalid_request_error","param":"messages"}),
            json!({"message":"response_format is unsupported"}),
        ] {
            assert_eq!(
                classify_rejection(&json!({"error":error})),
                Failure::Rejected
            );
        }
        assert_eq!(
            classify_rejection(
                &json!({"error":{"code":"unsupported_parameter","param":"response_format"}})
            ),
            Failure::IncompatibleRequest
        );
    }

    #[test]
    fn compatibility_decoding_accepts_one_complete_json_fence() {
        let options = ChatOptions {
            json_object: false,
            ..ChatOptions::default()
        };
        let body = |content| {
            json!({
                "choices":[{"finish_reason":"stop","message":{"content":content}}],
                "usage":{"prompt_tokens":10,"completion_tokens":20}
            })
        };
        for content in [
            r#"{"intent":"inventory"}"#,
            " ```json\r\n{\"intent\":\"inventory\"}\r\n```\n",
            "```\n{\"intent\":\"inventory\"}\n```",
        ] {
            let reply = decode_with_options::<Value>(body(content), options).unwrap();
            assert_eq!(reply.decision["intent"], "inventory");
            assert_eq!(
                reply.usage,
                Usage {
                    input: Some(10),
                    output: Some(20)
                }
            );
        }
        let wrapped = "```json\n{}\n```";
        assert!(decode::<Value>(body(wrapped)).is_err());
        for content in [
            "```json\n{}",
            "```python\n{}\n```",
            "Here is the answer:\n```json\n{}\n```",
            "```json\n{}\n```\nextra",
            "```\n```json\n{}\n```\n```",
        ] {
            let error = decode_with_options::<Value>(body(content), options)
                .err()
                .unwrap();
            assert_eq!(error.reason, Failure::Output);
            assert_eq!(error.usage.output, Some(20));
        }
        let mut tool_call = body(wrapped);
        tool_call["choices"][0]["message"]["tool_calls"] = json!([{"type":"function"}]);
        assert!(decode_with_options::<Value>(tool_call, options).is_err());
    }

    #[test]
    fn model_retry_after_accepts_delay_and_http_date() {
        let instant = httpdate::parse_http_date("Wed, 29 Jan 2025 10:00:00 GMT").unwrap();
        let now = instant + Duration::from_millis(250);
        assert_eq!(retry_after_seconds(Some(" 23 "), now), 23);
        assert_eq!(
            retry_after_seconds(Some("Wed, 29 Jan 2025 10:02:00 GMT"), now),
            120
        );
        assert_eq!(
            retry_after_seconds(Some("Wed, 29 Jan 2025 09:59:00 GMT"), now),
            0
        );
        assert_eq!(retry_after_seconds(Some("+5"), now), 15);
        assert_eq!(retry_after_seconds(None, now), 15);
    }
}
