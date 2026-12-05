//! `rab sync-models` subcommand.
//!
//! Patches live model metadata from a provider's `/models` endpoint into
//! `src/provider/models.json`. Only fields the endpoint reports are touched
//! (display name, context window, max output tokens, input modalities,
//! thinking-level map); cost/compat flags and every other provider stay
//! exactly as they are in the file.
//!
//! Models listed locally but absent from the endpoint are kept (the endpoint
//! may omit deprecated entries), and unknown remote ids are only inserted
//! with `--add-new` so providers that expose huge catalogs (OpenRouter and
//! friends) cannot flood the curated file.
//!
//! Usage:
//!   rab sync-models [--provider <id>] [--path <models.json>] [--add-new] [--dry-run]

use std::time::Duration;

use anyhow::Context;
use serde_json::{Map, Value, json};

use crate::util::tls;

/// Relative path to the built-in catalog, checked against CWD
/// (same convention as `generate-models`).
const OUTPUT_PATH: &str = "src/provider/models.json";

/// Thinking level names written into `thinkingLevelMap`, strongest first.
const LEVEL_NAMES: &[&str] = &["max", "high", "medium", "low", "minimal"];

/// Options parsed from the `sync-models` command line.
#[derive(Debug, Default)]
pub struct SyncOptions {
    /// Sync only this provider id (e.g. "deepseek"). Default: all providers
    /// that have a credential available.
    pub provider: Option<String>,
    /// Catalog file to patch. Default: `src/provider/models.json` in CWD.
    pub path: Option<String>,
    /// Insert remote-only model ids (safe for curated providers like
    /// DeepSeek; avoid for providers with huge catalogs).
    pub add_new: bool,
    /// Report changes without writing the file.
    pub dry_run: bool,
}

/// One model's field-level changes, used for the summary output.
pub(crate) struct ModelChange {
    pub model_id: String,
    pub details: Vec<String>,
}

pub async fn run_sync_models(opts: SyncOptions) -> anyhow::Result<()> {
    let path = match opts.path {
        Some(p) => std::path::PathBuf::from(p),
        None => std::env::current_dir()?.join(OUTPUT_PATH),
    };
    if !path.exists() {
        anyhow::bail!(
            "{} not found.\nRun this from the rab repo root, or pass --path <models.json>.",
            path.display()
        );
    }

    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read {}", path.display()))?;
    let mut root: Value = serde_json::from_str(&content)
        .with_context(|| format!("Failed to parse {}", path.display()))?;

    let auth = crate::provider::auth::AuthStorage::create()?;

    let provider_ids: Vec<String> = root
        .get("providers")
        .and_then(Value::as_object)
        .map(|p| p.keys().cloned().collect())
        .ok_or_else(|| anyhow::anyhow!("{} has no providers object", path.display()))?;

    let mut total_changes = 0usize;
    let mut synced_providers = 0usize;

    for id in provider_ids {
        if let Some(ref filter) = opts.provider
            && *filter != id
        {
            continue;
        }

        let Some(provider) = root
            .get_mut("providers")
            .and_then(|p| p.get_mut(&id))
            .and_then(Value::as_object_mut)
        else {
            continue;
        };

        match sync_one(&id, provider, &auth, opts.add_new).await {
            Ok(changes) if changes.is_empty() => {
                eprintln!("{id}: no metadata changes");
            }
            Ok(changes) => {
                synced_providers += 1;
                total_changes += changes.len();
                for c in &changes {
                    eprintln!("{id}/{}: {}", c.model_id, c.details.join(", "));
                }
            }
            Err(err) => eprintln!("warning: {id}: {err}"),
        }
    }

    if total_changes == 0 {
        println!("No model metadata changes.");
        return Ok(());
    }
    if opts.dry_run {
        println!(
            "Dry run: {total_changes} model(s) in {synced_providers} provider(s) would be updated (file not written)."
        );
        return Ok(());
    }

    let json = serde_json::to_string_pretty(&root)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &json)?;
    println!(
        "Updated {total_changes} model(s) in {synced_providers} provider(s) in {}",
        path.display()
    );
    Ok(())
}

/// Fetch `/models` for one provider and apply the reported metadata.
async fn sync_one(
    provider_id: &str,
    provider: &mut Map<String, Value>,
    auth: &crate::provider::auth::AuthStorage,
    add_new: bool,
) -> anyhow::Result<Vec<ModelChange>> {
    let url = model_list_url(provider)
        .ok_or_else(|| anyhow::anyhow!("no base URL in provider definition"))?;
    let api_key = api_key_for(provider_id, provider, auth)
        .ok_or_else(|| anyhow::anyhow!("no API key (auth.json or env var)"))?;

    let response = tls::reqwest_client()
        .get(&url)
        .bearer_auth(&api_key)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .with_context(|| format!("network error fetching {url}"))?;
    if !response.status().is_success() {
        anyhow::bail!("HTTP {} fetching {}", response.status(), url);
    }
    let remote: Value = response
        .json()
        .await
        .with_context(|| format!("invalid JSON from {url}"))?;
    if remote.get("data").and_then(Value::as_array).is_none() {
        anyhow::bail!("{url} did not return a `data` array");
    }

    Ok(apply_model_metadata(provider, &remote, add_new))
}

/// `<base>/models`, preferring a model-level base URL (usually the `/v1`
/// API root) over the provider-level one.
fn model_list_url(provider: &Map<String, Value>) -> Option<String> {
    let base = provider_base_url(provider)?;
    let base = base.trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return None;
    }
    Some(format!("{base}/models"))
}

/// First model's `baseUrl`, else the provider-level `baseUrl`.
fn provider_base_url(provider: &Map<String, Value>) -> Option<String> {
    provider
        .get("models")
        .and_then(Value::as_array)
        .and_then(|models| {
            models
                .iter()
                .find_map(|m| m.get("baseUrl").and_then(Value::as_str))
        })
        .or_else(|| provider.get("baseUrl").and_then(Value::as_str))
        .map(str::to_string)
}

/// Credential from auth.json, falling back to the provider's declared env var.
fn api_key_for(
    provider_id: &str,
    provider: &Map<String, Value>,
    auth: &crate::provider::auth::AuthStorage,
) -> Option<String> {
    auth.api_key(provider_id)
        .filter(|k| !k.is_empty())
        .or_else(|| {
            let env_var = provider
                .get("env")
                .and_then(|e| e.get("apiKey"))
                .and_then(Value::as_str)?;
            std::env::var(env_var).ok().filter(|k| !k.is_empty())
        })
}

/// Merge the endpoint's model metadata into a provider definition.
///
/// Pure JSON manipulation so it can be unit-tested without network access.
/// Returns one entry per model that actually changed.
pub(crate) fn apply_model_metadata(
    provider: &mut Map<String, Value>,
    remote: &Value,
    add_new: bool,
) -> Vec<ModelChange> {
    let provider_api = provider.get("api").cloned();
    let provider_base = provider_base_url(provider);

    let Some(remote_models) = remote.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    if !provider.contains_key("models") {
        provider.insert("models".into(), json!([]));
    }
    let Some(models) = provider.get_mut("models").and_then(Value::as_array_mut) else {
        return Vec::new();
    };

    let mut changes = Vec::new();
    for item in remote_models {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };

        let mut details = Vec::new();
        match models
            .iter()
            .position(|m| m.get("id").and_then(Value::as_str) == Some(id))
        {
            Some(index) => {
                if let Some(model) = models[index].as_object_mut() {
                    patch_model(model, item, &mut details);
                }
            }
            None => {
                if !add_new {
                    continue;
                }
                let mut entry = json!({ "id": id });
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    entry["name"] = json!(name);
                }
                if let Some(api) = provider_api.clone() {
                    entry["api"] = api;
                }
                if let Some(base) = provider_base.clone() {
                    entry["baseUrl"] = json!(base);
                }
                details.push("added".to_string());
                models.push(entry);
                if let Some(model) = models.last_mut().and_then(Value::as_object_mut) {
                    patch_model(model, item, &mut details);
                }
            }
        }

        if !details.is_empty() {
            changes.push(ModelChange {
                model_id: id.to_string(),
                details,
            });
        }
    }
    changes
}

/// Apply the fields the endpoint reports, recording real differences only.
fn patch_model(model: &mut Map<String, Value>, remote: &Value, details: &mut Vec<String>) {
    if let Some(name) = remote.get("name").and_then(Value::as_str)
        && !name.is_empty()
    {
        assign(model, "name", json!(name), details);
    }
    if let Some(cw) = remote.get("context_window").and_then(Value::as_u64) {
        assign(model, "contextWindow", json!(cw), details);
    }
    if let Some(mt) = remote.get("max_output_tokens").and_then(Value::as_u64) {
        assign(model, "maxTokens", json!(mt), details);
    }
    if let Some(input) = remote.get("input_modalities").and_then(Value::as_array) {
        let modalities: Vec<Value> = input.clone();
        assign(model, "input", Value::Array(modalities), details);
    }
    if let Some(supported) = remote
        .get("effort")
        .and_then(|e| e.get("supported_levels"))
        .and_then(Value::as_array)
    {
        let supported: Vec<&str> = supported.iter().filter_map(Value::as_str).collect();
        assign(
            model,
            "thinkingLevelMap",
            build_thinking_level_map(&supported),
            details,
        );
        assign(model, "reasoning", json!(!supported.is_empty()), details);
    }
}

/// Build a `thinkingLevelMap` from the endpoint's supported effort levels:
/// each known level maps to itself when supported, else to `null`
/// (pi/rab convention for "unsupported").
fn build_thinking_level_map(supported: &[&str]) -> Value {
    let mut map = Map::new();
    for level in LEVEL_NAMES {
        let value = if supported.contains(level) {
            json!(level)
        } else {
            Value::Null
        };
        map.insert((*level).to_string(), value);
    }
    Value::Object(map)
}

/// Assign `value` and record the change when it differs from the current one.
fn assign(model: &mut Map<String, Value>, key: &str, value: Value, details: &mut Vec<String>) {
    let old = model.get(key).cloned();
    if old.as_ref() != Some(&value) {
        details.push(format!(
            "{key}: {} -> {}",
            show(&old),
            show(&Some(value.clone()))
        ));
        model.insert(key.to_string(), value);
    }
}

/// Compact display for a JSON value, used in change summaries.
fn show(value: &Option<Value>) -> String {
    match value {
        Some(v) => v.to_string(),
        None => "<absent>".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider_fixture() -> Map<String, Value> {
        serde_json::from_str::<Value>(
            r#"{
                "api": "openai-completions",
                "baseUrl": "https://api.deepseek.com",
                "env": { "apiKey": "DEEPSEEK_API_KEY" },
                "name": "DeepSeek",
                "models": [
                    {
                        "api": "openai-completions",
                        "baseUrl": "https://api.deepseek.com/v1",
                        "compat": { "thinkingFormat": "deepseek", "supportsReasoningEffort": true },
                        "contextWindow": 65536,
                        "cost": { "input": 0.15, "output": 0.6, "cacheRead": 0.003 },
                        "id": "deepseek-flash",
                        "input": [ "text" ],
                        "maxTokens": 8192,
                        "name": "DeepSeek V4.1 Flash 1017",
                        "reasoning": true,
                        "thinkingLevelMap": {
                            "high": "high", "low": null, "max": "max",
                            "medium": null, "minimal": null
                        }
                    }
                ]
            }"#,
        )
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
    }

    fn remote_fixture() -> Value {
        serde_json::from_str::<Value>(
            r#"{
                "object": "list",
                "data": [
                    {
                        "id": "deepseek-flash",
                        "name": "DeepSeek-V4.1-Flash",
                        "context_window": 1048576,
                        "max_output_tokens": 393216,
                        "input_modalities": ["text", "image"],
                        "effort": { "supported_levels": ["low", "high", "max"], "default_level": "high" }
                    },
                    {
                        "id": "deepseek-v5",
                        "name": "DeepSeek-V5",
                        "context_window": 2097152,
                        "max_output_tokens": 524288,
                        "input_modalities": ["text"],
                        "effort": { "supported_levels": ["high"] }
                    }
                ]
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn patches_reported_fields_and_preserves_cost_and_compat() {
        let mut provider = provider_fixture();
        let changes = apply_model_metadata(&mut provider, &remote_fixture(), false);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].model_id, "deepseek-flash");

        let models = provider["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        let model = &models[0];

        assert_eq!(model["name"], "DeepSeek-V4.1-Flash");
        assert_eq!(model["contextWindow"], 1048576);
        assert_eq!(model["maxTokens"], 393216);
        assert_eq!(model["input"], json!(["text", "image"]));
        assert_eq!(model["reasoning"], true);
        // low is now supported by the live endpoint and must be published.
        assert_eq!(model["thinkingLevelMap"]["low"], "low");
        assert_eq!(model["thinkingLevelMap"]["medium"], Value::Null);
        assert_eq!(model["thinkingLevelMap"]["max"], "max");

        // Untouched: pricing and compat flags survive the patch.
        assert_eq!(model["cost"]["input"], 0.15);
        assert_eq!(model["compat"]["thinkingFormat"], "deepseek");
        assert_eq!(model["baseUrl"], "https://api.deepseek.com/v1");
    }

    #[test]
    fn unknown_remote_ids_require_add_new() {
        let mut provider = provider_fixture();
        let changes = apply_model_metadata(&mut provider, &remote_fixture(), false);
        assert_eq!(changes.len(), 1);
        assert_eq!(provider["models"].as_array().unwrap().len(), 1);

        let mut provider = provider_fixture();
        let changes = apply_model_metadata(&mut provider, &remote_fixture(), true);
        assert_eq!(changes.len(), 2);
        let models = provider["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);
        let added = models
            .iter()
            .find(|m| m["id"] == "deepseek-v5")
            .expect("added model");
        assert_eq!(added["name"], "DeepSeek-V5");
        assert_eq!(added["contextWindow"], 2097152);
        assert_eq!(added["api"], "openai-completions");
        assert_eq!(added["baseUrl"], "https://api.deepseek.com/v1");
        assert!(added.get("cost").is_none());
    }

    #[test]
    fn second_sync_is_idempotent() {
        let mut provider = provider_fixture();
        assert!(!apply_model_metadata(&mut provider, &remote_fixture(), false).is_empty());
        assert!(apply_model_metadata(&mut provider, &remote_fixture(), false).is_empty());
    }

    #[test]
    fn endpoints_without_metadata_change_nothing() {
        // OpenAI-style /models: ids only, no syncable fields.
        let mut provider = provider_fixture();
        let remote: Value =
            serde_json::from_str(r#"{ "data": [ { "id": "deepseek-flash" } ] }"#).unwrap();
        let changes = apply_model_metadata(&mut provider, &remote, false);
        assert!(changes.is_empty());
        assert_eq!(provider["models"][0]["contextWindow"], 65536);
    }

    #[test]
    fn model_list_url_prefers_model_level_base() {
        let provider = provider_fixture();
        assert_eq!(
            model_list_url(&provider).as_deref(),
            Some("https://api.deepseek.com/v1/models")
        );
    }
}
