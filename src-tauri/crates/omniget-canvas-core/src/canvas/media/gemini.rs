//! Google Gemini as a media provider.
//!
//! The provider the Canvas shipped with is a third-party CLI that has to be
//! installed and logged in separately. This one talks to Gemini's own HTTP API
//! with a key from the app's key store, so generating an image needs no extra
//! program on the machine.
//!
//! Gemini answers with the image inline rather than a public URL, so the bytes
//! come back through [`MediaTransport::result_bytes`] instead of `result_url`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Map, Value};

use super::schema::{GenRequest, JobStatus, ModelSchema, ModelSummary, ParamSpec, Spend};
use super::transport::MediaTransport;

const DEFAULT_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
const MAX_RESULT: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(180);

const ASPECTS: &[&str] = &[
    "1:1", "2:3", "3:2", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9",
];

/// Gemini's own names for the models that answer with an image, best first.
/// Everything the canvas shows is derived from the name, so adding one here
/// is the whole change.
const MODELS: &[&str] = &[
    "gemini-3.1-flash-image",
    "gemini-3-pro-image",
    "gemini-3.1-flash-lite-image",
    "gemini-2.5-flash-image",
];

/// A canvas id carries no dots: `schema::identifier` rejects them.
fn canvas_id(real: &str) -> String {
    real.replace('.', "")
}

fn real_model(id: &str) -> Option<&'static str> {
    MODELS.iter().copied().find(|r| canvas_id(r) == id)
}

/// "gemini-3.1-flash-image" reads as "Gemini 3.1 Flash Image".
fn label(id: &str) -> String {
    let Some(real) = real_model(id) else {
        return "Gemini image".to_string();
    };
    real.split('-')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

type Bytes = LazyLock<Mutex<HashMap<String, (Vec<u8>, String)>>>;

/// Reference images, by the id `upload` handed out.
static REFS: Bytes = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Finished results, by job id.
static DONE: Bytes = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Jobs of this run of the app. Gemini finishes inside `submit`, so a job is
/// never left pending across a restart.
static JOBS: LazyLock<Mutex<HashMap<String, JobStatus>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct GeminiTransport {
    key: String,
    base: String,
}

impl GeminiTransport {
    /// The Gemini key the person saved, from the key store or from the app's
    /// own AI screen; none when they have not added one yet.
    pub fn configured() -> Option<Self> {
        let stored = omniget_core::core::tools::ai_keys::list()
            .into_iter()
            .find(|k| k.kind == "gemini" && k.has_key)
            .and_then(|v| omniget_core::core::tools::ai_keys::entry_with_secret(&v.id).ok())
            .filter(|e| !e.key.trim().is_empty());
        if let Some(entry) = stored {
            return Some(Self {
                key: entry.key,
                base: native_base(&entry.base_url),
            });
        }
        let (kind, key, base) = super::app_connection()?;
        if kind != "gemini" {
            return None;
        }
        Some(Self {
            key,
            base: native_base(&base),
        })
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| "PROVIDER_CLIENT_UNAVAILABLE".to_string())?;
        let res = client
            .post(format!("{}/{path}", self.base))
            .header("x-goog-api-key", &self.key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("PROVIDER_UNREACHABLE: {e}"))?;
        let code = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        if !(200..300).contains(&code) {
            return Err(provider_error(code, &text));
        }
        serde_json::from_str(&text).map_err(|_| "PROVIDER_BAD_RESPONSE".to_string())
    }
}

/// The key store holds the OpenAI-compatible base url for chat; the native
/// media API lives one level up, without the `/openai` suffix.
fn native_base(saved: &str) -> String {
    let s = saved.trim().trim_end_matches('/');
    let s = s.strip_suffix("/openai").unwrap_or(s);
    if s.is_empty() {
        DEFAULT_BASE.to_string()
    } else {
        s.to_string()
    }
}

fn provider_error(code: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| body.chars().take(200).collect());
    match code {
        400 => format!("PROVIDER_REQUEST_REJECTED: {detail}"),
        401 | 403 => format!("PROVIDER_KEY_REJECTED: {detail}"),
        404 => format!("PROVIDER_MODEL_UNAVAILABLE: {detail}"),
        429 => format!("PROVIDER_RATE_LIMITED: {detail}"),
        _ => format!("PROVIDER_FAILED: {code} {detail}"),
    }
}

/// Why no image came back: a safety block reads as a refusal, not a crash.
fn refusal(raw: &Value) -> String {
    let why = raw["candidates"][0]["finishReason"]
        .as_str()
        .or_else(|| raw["promptFeedback"]["blockReason"].as_str())
        .unwrap_or("the answer held no image");
    format!("PROVIDER_NO_IMAGE: {why}")
}

fn inline_image(raw: &Value) -> Result<(Vec<u8>, String), String> {
    let Some(parts) = raw["candidates"][0]["content"]["parts"].as_array() else {
        return Err(refusal(raw));
    };
    for p in parts {
        let d = if p.get("inlineData").is_some() {
            &p["inlineData"]
        } else {
            &p["inline_data"]
        };
        let Some(b64) = d["data"].as_str() else {
            continue;
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|_| "PROVIDER_BAD_RESPONSE".to_string())?;
        if bytes.len() > MAX_RESULT {
            return Err("PROVIDER_RESULT_TOO_LARGE".into());
        }
        let mime = super::sniff_image(&bytes)
            .map(str::to_string)
            .ok_or("PROVIDER_RESULT_NOT_AN_IMAGE")?;
        return Ok((bytes, mime));
    }
    Err(refusal(raw))
}

#[async_trait]
impl MediaTransport for GeminiTransport {
    async fn models(&self, kind: &str) -> Result<Vec<ModelSummary>, String> {
        if kind != "image" {
            return Ok(Vec::new());
        }
        Ok(MODELS
            .iter()
            .map(|real| {
                let id = canvas_id(real);
                ModelSummary {
                    name: label(&id),
                    model: id,
                    kind: "image".to_string(),
                }
            })
            .collect())
    }

    async fn schema(&self, model: &str) -> Result<ModelSchema, String> {
        if real_model(model).is_none() {
            return Err("PROVIDER_INVALID_MODEL".into());
        }
        Ok(ModelSchema {
            model: model.to_string(),
            name: label(model),
            kind: "image".to_string(),
            params: vec![ParamSpec {
                name: "aspect_ratio".to_string(),
                ty: "string".to_string(),
                default: json!("1:1"),
                required: false,
                options: ASPECTS.iter().map(|s| (*s).to_string()).collect(),
                editable: true,
            }],
            references: true,
        })
    }

    /// Google bills this key on its own console, so there is nothing to
    /// reserve here. The ledger still records the job.
    async fn cost(&self, _schema: &ModelSchema, _req: &GenRequest) -> Result<f64, String> {
        Ok(0.0)
    }

    async fn upload(&self, file: &Path) -> Result<String, String> {
        if !file.is_absolute() || !file.is_file() {
            return Err("PROVIDER_INVALID_REFERENCE".into());
        }
        let bytes = std::fs::read(file).map_err(|_| "PROVIDER_INVALID_REFERENCE".to_string())?;
        if bytes.len() > MAX_RESULT {
            return Err("PROVIDER_INVALID_REFERENCE".into());
        }
        let mime = super::sniff_image(&bytes).ok_or("PROVIDER_INVALID_REFERENCE")?;
        let id = uuid::Uuid::new_v4().to_string();
        lock(&REFS).insert(id.clone(), (bytes, mime.to_string()));
        Ok(id)
    }

    async fn submit(
        &self,
        schema: &ModelSchema,
        req: &GenRequest,
    ) -> Result<Option<String>, String> {
        let real = real_model(&req.model).ok_or("PROVIDER_INVALID_MODEL")?;
        let mut parts = vec![json!({ "text": req.prompt })];
        {
            let refs = lock(&REFS);
            for id in &req.references {
                let (bytes, mime) = refs.get(id).ok_or("PROVIDER_INVALID_REFERENCE")?;
                parts.push(json!({
                    "inline_data": {
                        "mime_type": mime,
                        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                    }
                }));
            }
        }
        let mut image_config = Map::new();
        if let Some(a) = req.params.get("aspect_ratio").and_then(Value::as_str) {
            if ASPECTS.contains(&a) {
                image_config.insert("aspectRatio".to_string(), json!(a));
            }
        }
        let body = json!({
            "contents": [{ "parts": parts }],
            "generationConfig": {
                "responseModalities": ["IMAGE"],
                "imageConfig": Value::Object(image_config),
            }
        });
        let raw = self
            .post(&format!("models/{real}:generateContent"), body)
            .await?;
        let (bytes, mime) = inline_image(&raw)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        lock(&DONE).insert(id.clone(), (bytes, mime));
        lock(&JOBS).insert(
            id.clone(),
            JobStatus {
                id: id.clone(),
                status: "completed".to_string(),
                raw_status: "done".to_string(),
                model: req.model.clone(),
                name: schema.name.clone(),
                prompt: req.prompt.clone(),
                created_at: crate::canvas::model::now_rfc3339(),
                result_url: None,
            },
        );
        Ok(Some(id))
    }

    async fn status(&self, id: &str) -> Result<JobStatus, String> {
        lock(&JOBS)
            .get(id)
            .cloned()
            .ok_or_else(|| "PROVIDER_OUTCOME_UNKNOWN: that job is not from this run".to_string())
    }

    async fn recent(&self, size: u32) -> Result<Vec<JobStatus>, String> {
        let jobs = lock(&JOBS);
        let mut out: Vec<JobStatus> = jobs.values().cloned().collect();
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out.truncate(size as usize);
        Ok(out)
    }

    /// Google bills this key on its own console, so there is no balance to
    /// read here. The name is what the reference cache is kept under.
    async fn balance(&self) -> Result<(Option<f64>, String), String> {
        Ok((None, "gemini".to_string()))
    }

    async fn spends(&self) -> Result<Vec<Spend>, String> {
        Ok(Vec::new())
    }

    async fn result_bytes(&self, job: &str) -> Result<Option<(Vec<u8>, String)>, String> {
        Ok(lock(&DONE).get(job).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::media::schema;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n_rest_of_a_tiny_file";

    #[test]
    fn every_model_id_is_a_canvas_identifier() {
        for real in MODELS {
            let id = canvas_id(real);
            assert!(
                schema::identifier(&id),
                "{id} would be rejected by the canvas"
            );
            assert_eq!(real_model(&id), Some(*real));
        }
        assert_eq!(label("gemini-31-flash-image"), "Gemini 3.1 Flash Image");
        assert_eq!(label("gemini-3-pro-image"), "Gemini 3 Pro Image");
        assert_eq!(label("nope"), "Gemini image");
    }

    #[test]
    fn the_native_base_drops_the_openai_suffix() {
        assert_eq!(native_base(""), DEFAULT_BASE);
        assert_eq!(
            native_base("https://generativelanguage.googleapis.com/v1beta/openai"),
            "https://generativelanguage.googleapis.com/v1beta"
        );
        assert_eq!(
            native_base("https://proxy.test/v1/"),
            "https://proxy.test/v1"
        );
    }

    #[test]
    fn an_inline_image_comes_back_with_its_real_mime() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(PNG);
        let raw = json!({
            "candidates": [{ "content": { "parts": [
                { "text": "here you go" },
                { "inlineData": { "mimeType": "image/jpeg", "data": b64 } }
            ] } }]
        });
        let (bytes, mime) = inline_image(&raw).expect("an image");
        assert_eq!(bytes, PNG);
        // sniffed, not taken from the provider's word for it
        assert_eq!(mime, "image/png");
    }

    #[test]
    fn a_safety_block_reads_as_a_refusal() {
        let raw = json!({ "promptFeedback": { "blockReason": "SAFETY" } });
        let e = inline_image(&raw).expect_err("no image");
        assert!(e.starts_with("PROVIDER_NO_IMAGE"), "{e}");
        assert!(e.contains("SAFETY"), "{e}");
    }

    #[test]
    fn text_only_answers_are_a_refusal_too() {
        let raw = json!({
            "candidates": [{ "finishReason": "STOP", "content": { "parts": [{ "text": "no" }] } }]
        });
        let e = inline_image(&raw).expect_err("no image");
        assert!(e.contains("STOP"), "{e}");
    }

    #[test]
    fn a_rejected_key_says_so() {
        let body = r#"{"error":{"message":"API key not valid"}}"#;
        assert!(provider_error(403, body).starts_with("PROVIDER_KEY_REJECTED"));
        assert!(provider_error(429, body).starts_with("PROVIDER_RATE_LIMITED"));
    }
}

// ---------------------------------------------------------------------------
// Plain text chat.
//
// `generateContent` is the same endpoint for words as for pictures, so the key
// already saved for images can hold a conversation without any new setup. The
// model list is asked of the API rather than hardcoded: Google renames and
// retires text models faster than a constant here could follow.

/// A text model, as the key's own account may use it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextModel {
    pub id: String,
    pub label: String,
}

/// One turn of a conversation. `role` is "user" or "model".
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Turn {
    pub role: String,
    pub text: String,
}

/// Can this model hold a conversation? The list also carries image, embedding
/// and speech models, which answer other endpoints.
fn is_text_model(id: &str, methods: &[String]) -> bool {
    methods.iter().any(|m| m == "generateContent")
        && ![
            "image",
            "embedding",
            "tts",
            "audio",
            "vision",
            "aqa",
            "live",
        ]
        .iter()
        .any(|w| id.contains(w))
}

/// Newest first, as far as a name can tell: Gemini numbers its families, and a
/// name with no number (`gemini-pro`) is an older alias, so it sorts last.
fn newest_first(a: &TextModel, b: &TextModel) -> std::cmp::Ordering {
    let numbered = |id: &str| {
        id.strip_prefix("gemini-")
            .and_then(|rest| rest.chars().next())
            .is_some_and(|c| c.is_ascii_digit())
    };
    numbered(&b.id)
        .cmp(&numbered(&a.id))
        .then_with(|| b.id.cmp(&a.id))
}

fn parse_models(raw: &Value) -> Vec<TextModel> {
    let empty = Vec::new();
    let mut out: Vec<TextModel> = raw["models"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .filter_map(|m| {
            let id = m["name"].as_str()?.strip_prefix("models/")?.to_string();
            let methods: Vec<String> = m["supportedGenerationMethods"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            if !is_text_model(&id, &methods) {
                return None;
            }
            let label = m["displayName"].as_str().unwrap_or(&id).to_string();
            Some(TextModel { id, label })
        })
        .collect();
    out.sort_by(newest_first);
    out
}

/// The words of an answer, or why there are none.
fn answer_text(raw: &Value) -> Result<String, String> {
    let text: String = raw["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    if text.trim().is_empty() {
        let why = raw["candidates"][0]["finishReason"]
            .as_str()
            .or_else(|| raw["promptFeedback"]["blockReason"].as_str())
            .unwrap_or("the answer held no words");
        return Err(format!("PROVIDER_NO_ANSWER: {why}"));
    }
    Ok(text)
}

impl GeminiTransport {
    async fn get(&self, path: &str) -> Result<Value, String> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| "PROVIDER_CLIENT_UNAVAILABLE".to_string())?;
        let res = client
            .get(format!("{}/{path}", self.base))
            .header("x-goog-api-key", &self.key)
            .send()
            .await
            .map_err(|e| format!("PROVIDER_UNREACHABLE: {e}"))?;
        let code = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        if !(200..300).contains(&code) {
            return Err(provider_error(code, &text));
        }
        serde_json::from_str(&text).map_err(|_| "PROVIDER_BAD_RESPONSE".to_string())
    }

    /// The text models this key may use, newest first.
    pub async fn text_models(&self) -> Result<Vec<TextModel>, String> {
        Ok(parse_models(&self.get("models?pageSize=200").await?))
    }

    /// One answer to the conversation so far. The whole conversation goes with
    /// every turn, so nothing has to be kept on this side.
    pub async fn say(&self, model: &str, turns: &[Turn]) -> Result<String, String> {
        if turns.is_empty() {
            return Err("PROVIDER_REQUEST_REJECTED: nothing to say".into());
        }
        let contents: Vec<Value> = turns
            .iter()
            .map(|t| {
                json!({
                    "role": if t.role == "model" { "model" } else { "user" },
                    "parts": [{ "text": t.text }],
                })
            })
            .collect();
        let raw = self
            .post(
                &format!("models/{model}:generateContent"),
                json!({ "contents": contents }),
            )
            .await?;
        answer_text(&raw)
    }
}

#[cfg(test)]
mod chat_tests {
    use super::*;

    #[test]
    fn only_the_models_that_talk_are_offered() {
        let raw = json!({ "models": [
            { "name": "models/gemini-2.5-flash", "displayName": "Gemini 2.5 Flash",
              "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/gemini-3.1-flash-image", "displayName": "image one",
              "supportedGenerationMethods": ["generateContent"] },
            { "name": "models/text-embedding-004", "displayName": "embed",
              "supportedGenerationMethods": ["embedContent"] },
            { "name": "models/gemini-3-pro", "displayName": "Gemini 3 Pro",
              "supportedGenerationMethods": ["generateContent", "countTokens"] },
            { "name": "models/gemini-pro", "displayName": "old alias",
              "supportedGenerationMethods": ["generateContent"] },
        ]});
        let ids: Vec<String> = parse_models(&raw).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["gemini-3-pro", "gemini-2.5-flash", "gemini-pro"]);
    }

    #[test]
    fn an_answer_is_its_parts_joined() {
        let raw = json!({ "candidates": [{ "content": { "parts": [
            { "text": "Chào" }, { "text": " Sếp" },
        ]}}]});
        assert_eq!(answer_text(&raw).unwrap(), "Chào Sếp");
    }

    #[test]
    fn a_blocked_answer_says_why() {
        let raw = json!({ "promptFeedback": { "blockReason": "SAFETY" } });
        assert_eq!(answer_text(&raw).unwrap_err(), "PROVIDER_NO_ANSWER: SAFETY");
    }
}
