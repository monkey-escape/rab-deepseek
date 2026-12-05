//! `rab generate-models` subcommand.
//!
//! Fetches https://models.dev/api.json, applies pi-style corrections,
//! and writes `provider/src/models.json` in the repo root.
//!
//! All-or-nothing: any error aborts before writing.

use crate::util::tls;
use serde_json::Value;

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
/// Relative path to the models catalog, checked against CWD.
const OUTPUT_PATH: &str = "src/provider/models.json";

/// Describes a target provider for model generation.
struct ProviderInfo {
    /// Key used in models.json (e.g. "openai").
    key: &'static str,
    /// Key in the models.dev API JSON (e.g. "openai").
    models_dev_key: &'static str,
    /// Human-readable display name.
    name: &'static str,
    /// Default base URL (may be overridden per-model).
    base_url: &'static str,
    /// Default API type when npm is absent / unrecognised.
    /// Empty means "detect from npm".
    default_api: &'static str,
    /// Environment variable for the API key.
    env_var: &'static str,
    /// Provider-level HTTP headers.
    headers: &'static [(&'static str, &'static str)],
}

const TARGET_PROVIDERS: &[ProviderInfo] = &[ProviderInfo {
    key: "deepseek",
    models_dev_key: "deepseek",
    name: "DeepSeek",
    base_url: "https://api.deepseek.com",
    default_api: "openai-completions",
    env_var: "DEEPSEEK_API_KEY",
    headers: &[],
}];

/// Run the generate. Called from main.rs when args contain "generate-models".
pub async fn run_generate_models() -> anyhow::Result<()> {
    // 1. Fetch models.dev
    eprintln!("Fetching {} ...", MODELS_DEV_URL);
    let raw = fetch(MODELS_DEV_URL).await?;
    let root: Value = serde_json::from_str(&raw)
        .map_err(|e| anyhow::anyhow!("Failed to parse models.dev response: {}", e))?;

    // 2. Resolve output path and verify it exists (safety guard)
    let output_path = std::env::current_dir()?.join(OUTPUT_PATH);
    if !output_path.exists() {
        anyhow::bail!(
            "{} not found.\nRun this from the rab repo root, or specify a project that has the built-in catalog.\n  cargo run -- generate-models",
            output_path.display()
        );
    }

    // 3. Read existing file (preserve user edits to other providers)
    let mut output: Value = if output_path.exists() {
        let content = std::fs::read_to_string(&output_path)?;
        serde_json::from_str(&content).unwrap_or(Value::Object(serde_json::Map::new()))
    } else {
        Value::Object(serde_json::Map::new())
    };

    if !output.is_object() {
        output = Value::Object(serde_json::Map::new());
    }

    // 4. Process each target provider — all processing inside a block
    //    so the mutable borrow on `output` drops before the write below.
    let total: usize = {
        let obj = output
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("output is not an object"))?;

        if !obj.contains_key("providers") {
            obj.insert("providers".into(), Value::Object(serde_json::Map::new()));
        }

        let providers_obj = obj["providers"]
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("providers is not an object"))?;

        for info in TARGET_PROVIDERS {
            let Some(models_map) = root
                .get(info.models_dev_key)
                .and_then(|s| s.get("models"))
                .and_then(|m| m.as_object())
            else {
                eprintln!(
                    "Warning: No models for '{}' (key '{}') in models.dev. Skipping.",
                    info.key, info.models_dev_key
                );
                continue;
            };

            let models: Vec<Value> = models_map
                .iter()
                .filter(|(_, v)| {
                    v.get("tool_call").and_then(|x| x.as_bool()) == Some(true)
                        && v.get("status").and_then(|x| x.as_str()) != Some("deprecated")
                })
                .map(|(model_id, model_val)| build_model_entry(info, model_id, model_val))
                .collect::<Result<Vec<_>, _>>()?;

            let mut provider_entry = serde_json::json!({
                "name": info.name,
                "baseUrl": info.base_url,
                "api": info.default_api,
                "env": { "apiKey": info.env_var },
                "models": models
            });
            if !info.headers.is_empty() {
                let headers_obj: serde_json::Map<String, Value> = info
                    .headers
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), Value::String((*v).to_string())))
                    .collect();
                provider_entry["headers"] = Value::Object(headers_obj);
            }

            providers_obj.insert(info.key.to_string(), provider_entry);
        }

        // DeepSeek-only fork: drop every provider that is not a target so
        // stale entries from earlier catalogs cannot linger.
        providers_obj.retain(|k, _| TARGET_PROVIDERS.iter().any(|t| t.key == k));

        // Count total models
        providers_obj
            .values()
            .filter_map(|p| p.get("models").and_then(|m| m.as_array()))
            .map(|m| m.len())
            .sum()
    }; // mutable borrow on `output` ends here

    // 5. Write back (only reached if all processing succeeded)
    let json = serde_json::to_string_pretty(&output)?;
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output_path, &json)?;

    eprintln!(
        "Wrote {} models across {} providers to {}",
        total,
        TARGET_PROVIDERS.len(),
        output_path.display()
    );
    Ok(())
}

fn build_model_entry(
    info: &ProviderInfo,
    model_id: &str,
    model_val: &Value,
) -> anyhow::Result<Value> {
    let obj = model_val
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("Model '{}' is not an object", model_id))?;

    let npm = obj
        .get("provider")
        .and_then(|p| p.get("npm"))
        .and_then(|v| v.as_str());

    let (api, base_url) = resolve_api_and_base_url(info, model_id, npm, obj);
    let reasoning = obj
        .get("reasoning")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut input: Vec<Value> = vec!["text".into()];
    if let Some(mods) = obj
        .get("modalities")
        .and_then(|m| m.get("input"))
        .and_then(|m| m.as_array())
        && mods.iter().any(|m| m.as_str() == Some("image"))
    {
        input.push("image".into());
    }

    let input_cost = obj
        .get("cost")
        .and_then(|c| c.get("input"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let output_cost = obj
        .get("cost")
        .and_then(|c| c.get("output"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let cache_read = obj
        .get("cost")
        .and_then(|c| c.get("cache_read"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let cache_write = obj
        .get("cost")
        .and_then(|c| c.get("cache_write"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let context_window = obj
        .get("limit")
        .and_then(|l| l.get("context"))
        .and_then(|v| v.as_u64())
        .unwrap_or(4096);
    let max_tokens = obj
        .get("limit")
        .and_then(|l| l.get("output"))
        .and_then(|v| v.as_u64())
        .unwrap_or(4096);

    let mut entry = serde_json::json!({
        "id": model_id,
        "name": obj.get("name").and_then(|v| v.as_str()).unwrap_or(model_id),
        "api": api,
        "reasoning": reasoning,
        "input": input,
        "cost": {
            "input": input_cost,
            "output": output_cost,
            "cacheRead": cache_read,
            "cacheWrite": cache_write
        },
        "contextWindow": context_window,
        "maxTokens": max_tokens
    });

    if let Some(bu) = base_url {
        entry["baseUrl"] = Value::String(bu);
    }

    apply_corrections(info, model_id, &mut entry, api, reasoning, obj, npm);

    Ok(entry)
}

/// Determine the API identifier and optional base URL override for a model.
/// DeepSeek-only fork: always the provider's default API at `{base}/v1`.
fn resolve_api_and_base_url<'a>(
    info: &ProviderInfo,
    _model_id: &str,
    _npm: Option<&str>,
    _obj: &'a serde_json::Map<String, Value>,
) -> (&'a str, Option<String>) {
    let base_path = info.base_url;
    let base = if base_path.ends_with("/v1") {
        base_path.to_string()
    } else {
        format!("{}/v1", base_path)
    };
    (info.default_api, Some(base))
}

/// Apply DeepSeek corrections to a model entry.
fn apply_corrections(
    _info: &ProviderInfo,
    model_id: &str,
    entry: &mut Value,
    api: &str,
    _reasoning: bool,
    _obj: &serde_json::Map<String, Value>,
    _npm: Option<&str>,
) {
    if api != "openai-completions" {
        return;
    }
    // Official DeepSeek ids are now `deepseek-flash` / `deepseek-v4-pro`
    // (legacy deepseek-chat / deepseek-reasoner / deepseek-v4-flash retired).
    if model_id == "deepseek-flash" || model_id.contains("deepseek-v4") {
        entry["compat"] = serde_json::json!({
            "supportsStore": false,
            "supportsDeveloperRole": false,
            "supportsReasoningEffort": true,
            "supportsUsageInStreaming": true,
            "supportsThinkingControl": true,
            "maxTokensField": "max_tokens",
            "requiresToolResultName": false,
            "requiresAssistantAfterToolResult": false,
            "requiresReasoningContentOnAssistantMessages": true,
            "thinkingFormat": "deepseek",
        });
        entry["thinkingLevelMap"] = serde_json::json!({
            "minimal": null, "low": "low", "medium": null, "high": "high", "max": "max"
        });
    }
}

async fn fetch(url: &str) -> anyhow::Result<String> {
    let response = tls::reqwest_client()
        .get(url)
        .send()
        .await
        .map_err(|e| anyhow::anyhow!("Network error fetching {}: {}", url, e))?;

    if !response.status().is_success() {
        anyhow::bail!("HTTP {} fetching {}", response.status(), url);
    }

    response
        .text()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to read response body: {}", e))
}
