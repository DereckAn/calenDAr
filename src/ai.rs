//! One AI request with a JSON answer, over plain HTTPS (#77). Two formats:
//! OpenAI-style chat completions (OpenRouter, Kimi and most others) and
//! Anthropic's Messages API.

use std::time::Duration;

use serde_json::{Value, json};

const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2026-10-21";
/// On a safety decline the API re-runs the request on a fallback model.
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

const OPENROUTER: &str = "https://openrouter.ai/";
const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";
const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash-1214";
const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";

/// Shown where an AI feature is off.
pub const NO_KEY: &str = "Set AI_API_KEY or ANTHROPIC_API_KEY";

const MAX_TOKENS: u32 = 16000;

#[derive(Debug, PartialEq)]
enum Api {
    Anthropic,
    /// Chat completions at this URL.
    Chat {
        url: String,
        /// OpenRouter only: use just the hosts that don't keep the data.
        private_only: bool,
    },
}

pub struct Ai {
    client: reqwest::Client,
    api: Api,
    key: String,
    model: String,
}

impl Ai {
    /// From the settings `var` reads. AI_API_KEY wins over ANTHROPIC_API_KEY;
    /// None when both are empty: AI features are off.
    pub fn from_env(var: impl Fn(&str) -> String) -> Option<Self> {
        let or = |name: &str, default: &str| match var(name).trim() {
            "" => default.to_string(),
            v => v.to_string(),
        };
        let (api, key, model) = match or("AI_API_KEY", "") {
            key if !key.is_empty() => {
                let base = or("AI_BASE_URL", DEFAULT_BASE_URL);
                let api = Api::Chat {
                    url: format!("{}/chat/completions", base.trim_end_matches('/')),
                    // Anything but a clear "false" keeps the data private.
                    private_only: or("AI_PRIVATE_HOSTS_ONLY", "true") != "false",
                };
                (api, key, or("AI_MODEL", DEFAULT_MODEL))
            }
            _ => match or("ANTHROPIC_API_KEY", "") {
                key if !key.is_empty() => (
                    Api::Anthropic,
                    key,
                    or("ANTHROPIC_MODEL", DEFAULT_ANTHROPIC_MODEL),
                ),
                _ => return None,
            },
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .expect("HTTP client");
        Some(Self {
            client,
            api,
            key,
            model,
        })
    }

    /// "deepseek/… at https://openrouter.ai/…", for the startup log.
    pub fn describe(&self) -> String {
        let url = match &self.api {
            Api::Anthropic => ANTHROPIC_URL,
            Api::Chat { url, .. } => url,
        };
        format!("{} at {url}", self.model)
    }

    /// One request whose answer must match `schema`; returns the parsed JSON.
    pub async fn json(&self, system: &str, user: &str, schema: Value) -> Result<Value, String> {
        let (req, body) = match &self.api {
            Api::Anthropic => {
                let mut req = self
                    .client
                    .post(ANTHROPIC_URL)
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", ANTHROPIC_VERSION);
                if has_fallbacks(&self.model) {
                    req = req.header("anthropic-beta", FALLBACK_BETA);
                }
                (req, anthropic_body(&self.model, system, user, schema))
            }
            Api::Chat { url, private_only } => (
                self.client.post(url).bearer_auth(&self.key),
                chat_body(url, *private_only, &self.model, system, user, schema),
            ),
        };
        let res = req
            .header("content-type", "application/json")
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
        match self.api {
            Api::Anthropic => parse_anthropic(&text),
            Api::Chat { .. } => parse_chat(&text),
        }
    }
}

fn chat_body(
    url: &str,
    private_only: bool,
    model: &str,
    system: &str,
    user: &str,
    schema: Value,
) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": user },
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": { "name": "answer", "strict": true, "schema": schema },
        },
    });
    // OpenRouter picks among many hosts; other APIs don't know this field.
    if url.starts_with(OPENROUTER) {
        // Only hosts that enforce the schema.
        body["provider"] = json!({ "require_parameters": true });
        if private_only {
            // No training on it, and nothing kept.
            body["provider"]["data_collection"] = json!("deny");
            body["provider"]["zdr"] = json!(true);
        }
    }
    body
}

/// The JSON in a chat completion.
fn parse_chat(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad answer: {e}"))?;
    let choice = &v["choices"][0];
    // OpenRouter reports errors while answering inside a 200.
    for e in [&v["error"], &choice["error"]] {
        if !e.is_null() {
            return Err(e["message"].as_str().unwrap_or("unknown error").into());
        }
    }
    match choice["finish_reason"].as_str() {
        Some("length") => return Err(CUT_OFF.into()),
        Some("content_filter") => return Err(DECLINED.into()),
        _ => {}
    }
    let message = &choice["message"];
    if message["refusal"].as_str().is_some_and(|r| !r.is_empty()) {
        return Err(DECLINED.into());
    }
    parse_json(message["content"].as_str().unwrap_or_default())
}

const DECLINED: &str = "the model declined to answer";
const CUT_OFF: &str = "the answer was cut off";

fn parse_json(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("answer isn't the JSON asked for: {e}"))
}

/// Models that take `fallbacks: "default"`.
fn has_fallbacks(model: &str) -> bool {
    matches!(
        model,
        "claude-opus-5-5" | "claude-opus-5" | "claude-fable-5-1" | "claude-fable-5-2"
    )
}

fn anthropic_body(model: &str, system: &str, user: &str, schema: Value) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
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

/// The JSON in a Messages API answer's text blocks.
fn parse_anthropic(body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad answer: {e}"))?;
    match v["stop_reason"].as_str() {
        Some("refusal") => return Err(DECLINED.into()),
        Some("max_tokens") => return Err(CUT_OFF.into()),
        _ => {}
    }
    let text: String = v["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    parse_json(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_anthropic_request() {
        let b = anthropic_body("claude-opus-5-5", "sys", "hi", json!({"type": "object"}));
        assert_eq!(b["model"], "claude-opus-5-5");
        assert_eq!(b["messages"][0]["content"], "hi");
        assert_eq!(b["output_config"]["format"]["type"], "json_schema");
        assert_eq!(b["fallbacks"], "default");
        let b = anthropic_body("claude-haiku-5-5", "sys", "hi", json!({}));
        assert!(b.get("fallbacks").is_none());
    }

    #[test]
    fn reads_the_anthropic_answer() {
        let ok = r#"{"stop_reason":"end_turn","content":[
            {"type":"thinking","thinking":""},
            {"type":"text","text":"{\"verdict\":"},{"type":"text","text":"\"ok\"}"}]}"#;
        assert_eq!(parse_anthropic(ok).unwrap(), json!({"verdict": "ok"}));
        let refused = r#"{"stop_reason":"refusal","content":[]}"#;
        assert!(parse_anthropic(refused).unwrap_err().contains("declined"));
        let not_json = r#"{"stop_reason":"end_turn","content":[{"type":"text","text":"hi"}]}"#;
        assert!(parse_anthropic(not_json).is_err());
        assert_eq!(
            api_error(401, r#"{"error":{"message":"invalid x-api-key"}}"#),
            "HTTP 401: invalid x-api-key"
        );
        assert_eq!(api_error(502, "Bad gateway"), "HTTP 502: Bad gateway");
    }

    fn env(vars: &'static [(&str, &str)]) -> Option<Ai> {
        Ai::from_env(|name| {
            let found = vars.iter().find(|v| v.0 == name);
            found.map_or_else(String::new, |v| v.1.into())
        })
    }

    #[test]
    fn picks_the_api_from_the_settings() {
        assert!(env(&[]).is_none());
        assert!(env(&[("AI_API_KEY", " "), ("ANTHROPIC_API_KEY", "")]).is_none());

        // Only a key: DeepSeek on OpenRouter, private hosts. It wins over
        // Anthropic's.
        let ai = env(&[("AI_API_KEY", " k "), ("ANTHROPIC_API_KEY", "a")]).unwrap();
        assert_eq!(ai.key, "k");
        assert_eq!(ai.model, "deepseek/deepseek-v4.1-flash-1214");
        assert_eq!(
            ai.api,
            Api::Chat {
                url: "https://openrouter.ai/api/v1/chat/completions".into(),
                private_only: true
            }
        );

        let ai = env(&[
            ("AI_API_KEY", "k"),
            ("AI_BASE_URL", "https://api.moonshot.ai/v1/"),
            ("AI_MODEL", "kimi-k3.1-pro"),
            ("AI_PRIVATE_HOSTS_ONLY", "false"),
        ])
        .unwrap();
        assert_eq!(ai.model, "kimi-k3.1-pro");
        assert_eq!(
            ai.api,
            Api::Chat {
                url: "https://api.moonshot.ai/v1/chat/completions".into(),
                private_only: false
            }
        );

        let ai = env(&[("ANTHROPIC_API_KEY", "a")]).unwrap();
        assert_eq!(
            (ai.api, ai.model.as_str()),
            (Api::Anthropic, "claude-opus-5-5")
        );
    }

    #[test]
    fn builds_the_chat_request() {
        let body = |url, private| chat_body(url, private, "m", "sys", "hi", json!({"a": 1}));
        let b = body("https://openrouter.ai/api/v1/chat/completions", true);
        assert_eq!(b["messages"][0]["content"], "sys");
        assert_eq!(b["messages"][1]["content"], "hi");
        let schema = &b["response_format"]["json_schema"];
        assert_eq!(
            (&schema["strict"], &schema["schema"]["a"]),
            (&json!(true), &json!(1))
        );
        assert_eq!(
            b["provider"],
            json!({ "require_parameters": true, "data_collection": "deny", "zdr": true })
        );
        let b = body("https://openrouter.ai/api/v1/chat/completions", false);
        assert_eq!(b["provider"], json!({ "require_parameters": true }));
        let b = body("https://api.moonshot.ai/v1/chat/completions", true);
        assert!(b.get("provider").is_none(), "OpenRouter only");
    }

    #[test]
    fn reads_the_chat_answer() {
        let answer = |finish: &str, message: Value| {
            json!({ "choices": [{ "finish_reason": finish, "message": message }] }).to_string()
        };
        let ok = answer("stop", json!({ "content": "{\"a\": 1}", "refusal": null }));
        assert_eq!(parse_chat(&ok).unwrap(), json!({ "a": 1 }));
        for (body, want) in [
            (answer("length", json!({ "content": "{\"a\"" })), "cut off"),
            (
                answer("content_filter", json!({ "content": "" })),
                "declined",
            ),
            (answer("stop", json!({ "refusal": "I can't" })), "declined"),
            (
                answer("stop", json!({ "content": "Sure!" })),
                "isn't the JSON",
            ),
            (answer("stop", json!({ "content": null })), "isn't the JSON"),
            ("{}".into(), "isn't the JSON"),
            ("<html>".into(), "bad answer"),
            (
                json!({ "error": { "message": "host is down" } }).to_string(),
                "host is down",
            ),
            (
                json!({ "choices": [{ "error": { "message": "overloaded" } }] }).to_string(),
                "overloaded",
            ),
        ] {
            let got = parse_chat(&body).unwrap_err();
            assert!(got.contains(want), "{body}: {got}");
        }
    }
}
