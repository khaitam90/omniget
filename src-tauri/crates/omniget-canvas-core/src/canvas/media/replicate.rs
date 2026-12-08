//! Replicate as a media provider: one key, hundreds of models.
//!
//! [`super::gemini::GeminiTransport`] reaches a single model of Google's.
//! This one reaches a catalogue: the models of Replicate's own curated
//! collections, each with the inputs its authors published, so a new model
//! shows up here the day Replicate lists it, with no change to this file.
//!
//! Replicate answers with a public URL, so the result travels the same way as
//! the shipped CLI provider's and needs no `result_bytes`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Map, Value};

use super::schema::{self, GenRequest, JobStatus, ModelSchema, ModelSummary, ParamSpec, Spend};
use super::transport::MediaTransport;

const DEFAULT_BASE: &str = "https://api.replicate.com/v1";
const HOST: &str = "https://api.replicate.com";
const TIMEOUT: Duration = Duration::from_secs(120);
const MAX_MODELS: usize = 120;
const MAX_REFERENCE: u64 = 25 * 1024 * 1024;

/// Replicate's own curated lists, by the kind of media they make.
const COLLECTIONS: &[(&str, &str)] = &[("image", "text-to-image")];

/// A model's kind, learned while listing and kept for `schema`, which gets
/// only the model name.
static KINDS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Inputs that carry media rather than a setting. They become reference
/// images, not parameters, exactly as the shipped provider treats them.
const MEDIA_INPUTS: &[&str] = &[
    "image",
    "images",
    "mask",
    "video",
    "audio",
    "reference",
    "file",
    "upload",
    "frame",
    "subject",
];

fn is_media_input(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    MEDIA_INPUTS.iter().any(|w| l.contains(w))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Replicate is not one of the chat providers the key store names, so a key
/// for it is saved as the OpenAI-compatible kind with Replicate's own address.
/// Either way of naming it is recognised.
fn replicate_key(k: &omniget_core::core::tools::ai_keys::KeyView) -> bool {
    k.has_key && (k.kind == "replicate" || points_at_replicate(&k.base_url))
}

fn points_at_replicate(base: &str) -> bool {
    base.trim().starts_with(HOST)
}

pub struct ReplicateTransport {
    key: String,
    base: String,
}

impl ReplicateTransport {
    /// The Replicate key the person saved, from the key store or from the app's
    /// own AI screen when its endpoint points at Replicate.
    pub fn configured() -> Option<Self> {
        let stored = omniget_core::core::tools::ai_keys::list()
            .into_iter()
            .find(replicate_key)
            .and_then(|v| omniget_core::core::tools::ai_keys::entry_with_secret(&v.id).ok())
            .filter(|e| !e.key.trim().is_empty());
        if let Some(entry) = stored {
            return Some(Self::new(entry.key, &entry.base_url));
        }
        let (_, key, base) = super::app_connection()?;
        if !points_at_replicate(&base) {
            return None;
        }
        Some(Self::new(key, &base))
    }

    fn new(key: String, base_url: &str) -> Self {
        let base = base_url.trim().trim_end_matches('/');
        Self {
            key,
            base: if base.is_empty() {
                DEFAULT_BASE.to_string()
            } else {
                base.to_string()
            },
        }
    }

    fn client(&self) -> Result<reqwest::Client, String> {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| "PROVIDER_CLIENT_UNAVAILABLE".to_string())
    }

    async fn get(&self, path: &str) -> Result<Value, String> {
        let res = self
            .client()?
            .get(format!("{}/{path}", self.base))
            .bearer_auth(&self.key)
            .send()
            .await
            .map_err(|e| format!("PROVIDER_UNREACHABLE: {e}"))?;
        read_json(res).await
    }

    async fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        let res = self
            .client()?
            .post(format!("{}/{path}", self.base))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("PROVIDER_UNREACHABLE: {e}"))?;
        read_json(res).await
    }
}

async fn read_json(res: reqwest::Response) -> Result<Value, String> {
    let code = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    if !(200..300).contains(&code) {
        return Err(provider_error(code, &text));
    }
    serde_json::from_str(&text).map_err(|_| "PROVIDER_BAD_RESPONSE".to_string())
}

fn provider_error(code: u16, body: &str) -> String {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let detail = parsed
        .as_ref()
        .and_then(|v| {
            v["detail"]
                .as_str()
                .or_else(|| v["title"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.chars().take(200).collect());
    match code {
        400 | 422 => format!("PROVIDER_REQUEST_REJECTED: {detail}"),
        401 | 403 => format!("PROVIDER_KEY_REJECTED: {detail}"),
        404 => format!("PROVIDER_MODEL_UNAVAILABLE: {detail}"),
        402 => format!("PROVIDER_OUT_OF_CREDIT: {detail}"),
        429 => format!("PROVIDER_RATE_LIMITED: {detail}"),
        _ => format!("PROVIDER_FAILED: {code} {detail}"),
    }
}

/// `owner/name`, the form Replicate uses everywhere.
fn full_name(m: &Value) -> Option<String> {
    let owner = m["owner"].as_str()?;
    let name = m["name"].as_str()?;
    let full = format!("{owner}/{name}");
    schema::model_id(&full).then_some(full)
}

/// The published inputs of a model, as parameters the person can set.
/// A media input is not a parameter: it says the model takes references.
fn params_of(raw: &Value) -> (Vec<ParamSpec>, bool) {
    let input = &raw["latest_version"]["openapi_schema"]["components"]["schemas"]["Input"];
    let required: Vec<&str> = input["required"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = input["properties"].as_object() else {
        return (Vec::new(), false);
    };
    let mut out = Vec::new();
    let mut references = false;
    let mut ordered: Vec<(i64, &String, &Value)> = props
        .iter()
        .map(|(k, v)| (v["x-order"].as_i64().unwrap_or(i64::MAX), k, v))
        .collect();
    ordered.sort_by_key(|(order, k, _)| (*order, (*k).clone()));
    for (_, name, spec) in ordered {
        if is_media_input(name) {
            references = true;
            continue;
        }
        // the prompt travels on its own, not as a parameter
        if name == "prompt" || !schema::identifier(name) {
            continue;
        }
        let options: Vec<String> = spec["enum"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| match v {
                        Value::String(s) => Some(s.clone()),
                        other if other.is_number() => Some(other.to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let ty = match spec["type"].as_str() {
            Some("integer") | Some("number") => "number",
            Some("boolean") => "boolean",
            _ => "string",
        };
        out.push(ParamSpec {
            name: name.clone(),
            ty: ty.to_string(),
            default: spec["default"].clone(),
            required: required.contains(&name.as_str()),
            options,
            editable: true,
        });
    }
    (out, references)
}

/// Replicate reports one URL, or a list of them.
fn first_output(out: &Value) -> Option<String> {
    match out {
        Value::String(s) if s.starts_with("https://") => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(first_output),
        Value::Object(o) => o.get("url").and_then(first_output),
        _ => None,
    }
}

fn job_of(raw: &Value, model_hint: &str) -> JobStatus {
    let raw_status = raw["status"].as_str().unwrap_or("starting").to_string();
    let model = raw["model"]
        .as_str()
        .filter(|m| schema::model_id(m))
        .unwrap_or(model_hint)
        .to_string();
    JobStatus {
        id: raw["id"].as_str().unwrap_or_default().to_string(),
        status: schema::normalize_status(&raw_status).to_string(),
        raw_status,
        model: model.clone(),
        name: model,
        prompt: raw["input"]["prompt"].as_str().unwrap_or("").to_string(),
        created_at: raw["created_at"].as_str().unwrap_or("").to_string(),
        result_url: first_output(&raw["output"]),
    }
}

#[async_trait]
impl MediaTransport for ReplicateTransport {
    async fn models(&self, kind: &str) -> Result<Vec<ModelSummary>, String> {
        let Some((_, slug)) = COLLECTIONS.iter().find(|(k, _)| *k == kind) else {
            return Ok(Vec::new());
        };
        let raw = self.get(&format!("collections/{slug}")).await?;
        let listed = raw["models"].as_array().cloned().unwrap_or_default();
        let mut kinds = lock(&KINDS);
        let mut out = Vec::new();
        for m in listed.iter().take(MAX_MODELS) {
            let Some(model) = full_name(m) else { continue };
            kinds.insert(model.clone(), kind.to_string());
            out.push(ModelSummary {
                model: model.clone(),
                name: model,
                kind: kind.to_string(),
            });
        }
        Ok(out)
    }

    async fn schema(&self, model: &str) -> Result<ModelSchema, String> {
        if !schema::model_id(model) {
            return Err("PROVIDER_INVALID_MODEL".into());
        }
        let raw = self.get(&format!("models/{model}")).await?;
        let (params, references) = params_of(&raw);
        let kind = lock(&KINDS)
            .get(model)
            .cloned()
            .unwrap_or_else(|| "image".to_string());
        Ok(ModelSchema {
            model: model.to_string(),
            name: model.to_string(),
            kind,
            params,
            references,
        })
    }

    /// Replicate prices a run by the hardware seconds it takes, which is only
    /// known afterwards, so there is nothing to quote. It bills the key on its
    /// own dashboard.
    async fn cost(&self, _schema: &ModelSchema, _req: &GenRequest) -> Result<f64, String> {
        Ok(0.0)
    }

    async fn upload(&self, file: &Path) -> Result<String, String> {
        if !file.is_absolute() || !file.is_file() {
            return Err("PROVIDER_INVALID_REFERENCE".into());
        }
        let big = std::fs::metadata(file)
            .map(|m| m.len() > MAX_REFERENCE)
            .unwrap_or(true);
        if big {
            return Err("PROVIDER_INVALID_REFERENCE".into());
        }
        let bytes = std::fs::read(file).map_err(|_| "PROVIDER_INVALID_REFERENCE".to_string())?;
        let mime = super::sniff_image(&bytes).ok_or("PROVIDER_INVALID_REFERENCE")?;
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "reference".to_string());
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(name)
            .mime_str(mime)
            .map_err(|_| "PROVIDER_INVALID_REFERENCE".to_string())?;
        let form = reqwest::multipart::Form::new().part("content", part);
        let res = self
            .client()?
            .post(format!("{}/files", self.base))
            .bearer_auth(&self.key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| format!("PROVIDER_UNREACHABLE: {e}"))?;
        let raw = read_json(res).await?;
        raw["urls"]["get"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_string)
            .ok_or_else(|| "PROVIDER_BAD_RESPONSE".to_string())
    }

    async fn submit(
        &self,
        schema: &ModelSchema,
        req: &GenRequest,
    ) -> Result<Option<String>, String> {
        if !schema::model_id(&req.model) || req.model != schema.model {
            return Err("PROVIDER_INVALID_MODEL".into());
        }
        let mut input = Map::new();
        input.insert("prompt".to_string(), json!(req.prompt));
        for (k, v) in &req.params {
            if schema.params.iter().any(|p| p.name == *k) {
                input.insert(k.clone(), v.clone());
            }
        }
        if !req.references.is_empty() {
            // the first media input of the model takes the reference
            let slot = media_slot(&req.model);
            input.insert(slot, json!(req.references[0]));
        }
        let path = format!("models/{}/predictions", req.model);
        let body = json!({ "input": Value::Object(input) });
        let raw = self.post(&path, body).await?;
        let id = raw["id"].as_str().unwrap_or_default().to_string();
        if !schema::identifier(&id) {
            return Err("PROVIDER_BAD_RESPONSE".into());
        }
        Ok(Some(id))
    }

    async fn status(&self, id: &str) -> Result<JobStatus, String> {
        if !schema::identifier(id) {
            return Err("PROVIDER_INVALID_JOB".into());
        }
        let raw = self.get(&format!("predictions/{id}")).await?;
        Ok(job_of(&raw, ""))
    }

    async fn recent(&self, size: u32) -> Result<Vec<JobStatus>, String> {
        let raw = self.get("predictions").await?;
        let list = raw["results"].as_array().cloned().unwrap_or_default();
        Ok(list
            .iter()
            .take(size as usize)
            .map(|r| job_of(r, ""))
            .collect())
    }

    /// Replicate bills this key on its own dashboard, so there is no balance
    /// to read here. The name is what the reference cache is kept under.
    async fn balance(&self) -> Result<(Option<f64>, String), String> {
        Ok((None, "replicate".to_string()))
    }

    async fn spends(&self) -> Result<Vec<Spend>, String> {
        Ok(Vec::new())
    }
}

/// The input name a reference image goes into. Most image-to-image models on
/// Replicate call it `image`; the few that differ are named here.
fn media_slot(model: &str) -> String {
    match model {
        m if m.contains("flux-kontext") => "input_image".to_string(),
        m if m.contains("nano-banana") => "image_input".to_string(),
        _ => "image".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_models_full_name_needs_both_halves() {
        let m = json!({ "owner": "black-forest-labs", "name": "flux-1.1-pro" });
        assert_eq!(
            full_name(&m).as_deref(),
            Some("black-forest-labs/flux-1.1-pro")
        );
        assert_eq!(full_name(&json!({ "owner": "x" })), None);
        assert_eq!(full_name(&json!({ "name": "../etc" })), None);
    }

    #[test]
    fn media_inputs_become_references_not_parameters() {
        let raw = json!({ "latest_version": { "openapi_schema": { "components": {
            "schemas": { "Input": {
                "required": ["prompt"],
                "properties": {
                    "prompt": { "type": "string", "x-order": 0 },
                    "image": { "type": "string", "x-order": 1 },
                    "aspect_ratio": {
                        "type": "string",
                        "default": "1:1",
                        "enum": ["1:1", "16:9"],
                        "x-order": 2
                    },
                    "num_outputs": { "type": "integer", "default": 1, "x-order": 3 }
                }
            } }
        } } } });
        let (params, references) = params_of(&raw);
        assert!(references, "an image input means references");
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["aspect_ratio", "num_outputs"]);
        assert_eq!(params[0].options, vec!["1:1", "16:9"]);
        assert_eq!(params[1].ty, "number");
    }

    #[test]
    fn parameters_keep_the_order_their_authors_gave() {
        let raw = json!({ "latest_version": { "openapi_schema": { "components": {
            "schemas": { "Input": { "properties": {
                "zebra": { "type": "string", "x-order": 1 },
                "alpha": { "type": "string", "x-order": 9 }
            } } }
        } } } });
        let (params, _) = params_of(&raw);
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["zebra", "alpha"]);
    }

    #[test]
    fn a_result_is_found_in_a_string_a_list_or_an_object() {
        let url = "https://replicate.delivery/x/out.png";
        assert_eq!(first_output(&json!(url)).as_deref(), Some(url));
        assert_eq!(first_output(&json!([url])).as_deref(), Some(url));
        assert_eq!(first_output(&json!({ "url": url })).as_deref(), Some(url));
        assert_eq!(first_output(&json!("ftp://nope")), None);
        assert_eq!(first_output(&Value::Null), None);
    }

    #[test]
    fn a_running_job_reads_as_progress_and_a_done_one_as_completed() {
        let running = job_of(&json!({ "id": "abc", "status": "processing" }), "owner/m");
        assert_eq!(running.status, "running");
        assert_eq!(running.model, "owner/m");
        let done = job_of(
            &json!({
                "id": "abc",
                "status": "succeeded",
                "output": ["https://replicate.delivery/x/out.png"],
                "input": { "prompt": "a cat" }
            }),
            "owner/m",
        );
        assert_eq!(done.status, "completed");
        assert_eq!(done.prompt, "a cat");
        assert!(done.result_url.is_some());
    }

    #[test]
    fn a_rejected_key_and_an_empty_wallet_read_differently() {
        let body = r#"{"detail":"Unauthenticated"}"#;
        let rejected = provider_error(401, body);
        let broke = provider_error(402, body);
        assert!(rejected.starts_with("PROVIDER_KEY_REJECTED"));
        assert!(broke.starts_with("PROVIDER_OUT_OF_CREDIT"));
    }

    #[test]
    fn a_key_counts_as_replicate_by_its_address_too() {
        assert!(points_at_replicate("https://api.replicate.com/v1"));
        assert!(points_at_replicate("  https://api.replicate.com/v1  "));
        assert!(!points_at_replicate("https://api.openai.com/v1"));
        assert!(!points_at_replicate("https://evil.test/api.replicate.com"));
    }
}
