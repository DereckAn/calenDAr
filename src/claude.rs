//! The Claude Messages API over plain HTTPS (no official Rust SDK).

use std::time::Duration;

use serde_json::{Value, json};

const URL: &str = "https://api.anthropic.com/v1/messages";
const VERSION: &str = "2026-10-21";
/// On a safety decline the API re-runs the request on a fallback model.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub struct Claude {
    client: reqwest::Client,
    key: String,
    pub model: String,
}

impl Claude {
    /// None when the key is empty: AI features are off.
    pub fn from_env(key: &str, model: &str) -> Option<Self> {
        if key.trim().is_empty() {
            return None;
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .expect("HTTP client");
        Some(Self {
            client,
            key: key.trim().into(),
            model: model.into(),
        })
    }

    /// One request whose answer must match `schema`; returns the parsed JSON.
    pub async fn json(&self, system: &str, user: &str, schema: Value) -> Result<Value, String> {
        let mut req = self
            .client
            .post(URL)
            .header("x-api-key", &self.key)
            .header("anthropic-version", VERSION)
            .header("content-type", "application/json");
        if has_fallbacks(&self.model) {
            req = req.header("anthropic-beta", FALLBACK_BETA);
        }
        let body = request_body(&self.model, system, user, schema);
        let res = req
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| format!("request failed: {e}"))?;
        let status = res.status();
        let text = res
            .text()
            .await
            .map_err(|e| format!("reading the answer failed: {e}"))?;
        if !status.is_success() {
            return Err(api_error(status.as_u16(), &text));
        }
        parse_answer(&text)
    }
}

/// Models that take `fallbacks: "default"`.
fn has_fallbacks(model: &str) -> bool {
    matches!(
        model,
        "claude-opus-5-5" | "claude-opus-5" | "claude-fable-5-1" | "claude-fable-5-2"
    )
}

fn request_body(model: &str, system: &str, user: &str, schema: Value) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": 16000,
        "system": system,
        "messages": [{ "role": "user", "content": user }],
        "output_config": {
            "effort": "medium",
            "format": { "type": "json_schema", "schema": schema },
        },
    });
    if has_fallbacks(model) {
        body["fallbacks"] = json!("default");
    }
    body
}

/// "HTTP 401: invalid x-api-key", from the API's error body when it has one.
fn api_error(status: u16, body: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(String::from))
        .unwrap_or_else(|| body.chars().take(200).collect());
    format!("HTTP {status}: {msg}")
}

/// The JSON in the answer's text blocks.
fn parse_answer(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad answer: {e}"))?;
    match v["stop_reason"].as_str() {
        Some("refusal") => return Err("Claude declined to answer".into()),
        Some("max_tokens") => return Err("the answer was cut off".into()),
        _ => {}
    }
    let text: String = v["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    serde_json::from_str(&text).map_err(|e| format!("answer isn't the JSON asked for: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_request() {
        let b = request_body("claude-opus-5-5", "sys", "hi", json!({"type": "object"}));
        assert_eq!(b["model"], "claude-opus-5-5");
        assert_eq!(b["messages"][0]["content"], "hi");
        assert_eq!(b["output_config"]["format"]["type"], "json_schema");
        assert_eq!(b["fallbacks"], "default");
        let b = request_body("claude-haiku-5-5", "sys", "hi", json!({}));
        assert!(b.get("fallbacks").is_none());
        assert!(Claude::from_env(" ", "m").is_none());
    }

    #[test]
    fn reads_the_answer() {
        let ok = r#"{"stop_reason":"end_turn","content":[
            {"type":"thinking","thinking":""},
            {"type":"text","text":"{\"verdict\":"},{"type":"text","text":"\"ok\"}"}]}"#;
        assert_eq!(parse_answer(ok).unwrap(), json!({"verdict": "ok"}));
        let refused = r#"{"stop_reason":"refusal","content":[]}"#;
        assert!(parse_answer(refused).unwrap_err().contains("declined"));
        let not_json = r#"{"stop_reason":"end_turn","content":[{"type":"text","text":"hi"}]}"#;
        assert!(parse_answer(not_json).is_err());
        assert_eq!(
            api_error(401, r#"{"error":{"message":"invalid x-api-key"}}"#),
            "HTTP 401: invalid x-api-key"
        );
        assert_eq!(api_error(502, "Bad gateway"), "HTTP 502: Bad gateway");
    }
}
