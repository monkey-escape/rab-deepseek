//! Provider and model system.
//!
//! Loads a built-in model catalog from `models.json` in this directory,
//! overlays user overrides from `~/.rab/agent/models.json`,
//! and provides the right `StreamProvider` for each model's API protocol.

use std::collections::HashMap;
use std::path::Path;

use anyhow::bail;
use yoagent::provider::model::{CostConfig, ModelConfig};
use yoagent::types::Usage;

use crate::provider::auth::normalize_api_key;
use crate::provider::compat::RabOpenAiCompat;
use crate::provider::models;

/// Status information for a provider (matching pi's AuthStatus interface).
#[derive(Debug, Clone)]
pub struct ProviderAuthStatus {
    pub configured: bool,
    pub source: Option<String>,
    pub label: Option<String>,
}

/// A resolved model ready for use by the agent.
#[derive(Debug, Clone)]
pub struct ResolvedModel {
    /// The yoagent ModelConfig with correct base URL, compat, pricing, etc.
    pub model_config: ModelConfig,
    /// The API key for this provider (from auth.json or env var).
    pub api_key: String,
    /// Rich rab compat flags for this model.
    pub rab_compat: RabOpenAiCompat,
    /// Thinking-level filter map for this model (model_id → supported levels).
    pub thinking_map: Option<HashMap<String, serde_json::Value>>,
    /// 输入模态（如 ["text", "image"]）；空表示 catalog 未声明。
    pub input_modalities: Vec<String>,
}

/// The provider registry — holds all known providers and their models.
pub struct ProviderRegistry {
    entries: Vec<models::ProviderEntry>,
    /// Auth storage for API key lookups.
    auth_storage: crate::provider::auth::AuthStorage,
}

/// Prefer a stored (already normalized by `AuthStorage::api_key`) key over an
/// environment value. This helper only normalizes the env side. Kept pure so
/// fallback behavior is testable without mutating the process environment.
fn choose_api_key(stored: Option<String>, env: Option<String>) -> Option<String> {
    stored.or_else(|| normalize_api_key(env))
}

impl ProviderRegistry {
    /// Load the provider registry from built-in + user models.json.
    pub fn load(agent_dir: &Path) -> anyhow::Result<Self> {
        let builtin_json = include_str!("models.json");
        let builtin = models::load_builtin(builtin_json)?;

        let user_path = agent_dir.join("models.json");
        let user = models::load_user(&user_path)?;

        let entries = models::merge(builtin, user);
        let auth_storage = crate::provider::auth::AuthStorage::create()?;

        Ok(Self {
            entries,
            auth_storage,
        })
    }

    /// Reload from disk (for /reload support).
    pub fn reload(&mut self, agent_dir: &Path) -> anyhow::Result<()> {
        let fresh = Self::load(agent_dir)?;
        self.entries = fresh.entries;
        self.auth_storage = fresh.auth_storage;
        Ok(())
    }

    /// Resolve a model ID (e.g. "deepseek-flash") to a `ResolvedModel`.
    ///
    /// Scans all providers for a matching model ID. If `preferred_provider` is
    /// set, that provider is checked first; otherwise returns the first match.
    /// Also resolves the API key for that provider.
    ///
    /// Accepts both bare ids (`deepseek-flash`) and pi-style provider-qualified
    /// ids (`deepseek/deepseek-flash`). Bare ids win first so real model ids
    /// containing `/` (e.g. `deepseek-ai/DeepSeek-R1`) are never split.
    pub fn resolve(
        &self,
        model_id: &str,
        preferred_provider: Option<&str>,
    ) -> anyhow::Result<ResolvedModel> {
        // Try preferred provider first when specified.
        if let Some(preferred) = preferred_provider
            && let Some(result) = self.resolve_from_provider(model_id, preferred)
        {
            return Ok(result);
        }

        // Bare model id match across all providers (canonical form).
        if let Some(result) = self.resolve_across_providers(model_id) {
            return Ok(result);
        }

        // Accept `provider/model` qualified ids when no bare id matches.
        if let Some((provider_id, bare_model)) = model_id.split_once('/') {
            if let Some(result) = self.resolve_from_provider(bare_model, provider_id) {
                return Ok(result);
            }
            // The named provider may lack the model; fall back to any provider.
            if let Some(result) = self.resolve_across_providers(bare_model) {
                return Ok(result);
            }
        }

        bail!(
            "Unknown model '{}'. Available models: {}",
            model_id,
            self.list_models().join(", ")
        )
    }

    /// Resolve a bare model id against every provider, first match wins.
    fn resolve_across_providers(&self, model_id: &str) -> Option<ResolvedModel> {
        self.entries
            .iter()
            .find_map(|entry| self.resolved_from_entry(entry, model_id))
    }

    /// Resolve from a specific provider. Returns `None` if the provider doesn't
    /// exist or doesn't have the given model.
    fn resolve_from_provider(&self, model_id: &str, provider_id: &str) -> Option<ResolvedModel> {
        let entry = self.entries.iter().find(|e| e.id == provider_id)?;
        self.resolved_from_entry(entry, model_id)
    }

    /// Build a resolved model from one provider entry: locate the model
    /// and resolve its API key (stored key, then environment variable).
    fn resolved_from_entry(
        &self,
        entry: &models::ProviderEntry,
        model_id: &str,
    ) -> Option<ResolvedModel> {
        let model_config = entry.models.iter().find(|m| m.id == model_id)?.clone();
        let env_var = entry.env_var_name();
        // 空白 key 视同缺失，并允许它继续回退到环境变量；所有消费者共享
        // 同一个规范化结果，避免预检通过但实际请求仍发送未 trim 的 key。
        let api_key = choose_api_key(
            self.auth_storage.api_key(&entry.id),
            std::env::var(env_var).ok(),
        )
        .unwrap_or_default();

        Some(ResolvedModel {
            model_config,
            api_key,
            rab_compat: entry.compats.get(model_id).cloned().unwrap_or_default(),
            thinking_map: entry.thinking_maps.get(model_id).cloned(),
            input_modalities: entry
                .input_modalities
                .get(model_id)
                .cloned()
                .unwrap_or_default(),
        })
    }

    /// List all available model IDs (for UI selector and /model command).
    /// Deduplicated: each model ID appears only once even if registered
    /// under multiple providers.
    pub fn list_models(&self) -> Vec<String> {
        let mut model_set = std::collections::BTreeSet::new();
        for entry in &self.entries {
            for m in &entry.models {
                model_set.insert(m.id.clone());
            }
        }
        model_set.into_iter().collect()
    }

    /// List model IDs from providers that have valid authentication.
    /// Used by the model cycle and selector to hide unconfigured providers.
    pub fn list_authenticated_model_ids(&self) -> Vec<String> {
        let mut model_set = std::collections::BTreeSet::new();
        for entry in &self.entries {
            if self.provider_has_auth(&entry.id) {
                for m in &entry.models {
                    model_set.insert(m.id.clone());
                }
            }
        }
        model_set.into_iter().collect()
    }

    /// List all (provider, model_id, model_name) tuples, one per provider entry.
    /// Unlike `list_models()`, the same model ID can appear under multiple
    /// providers. Used by the model selector to show provider-prefixed entries.
    pub fn list_model_provider_tuples(&self) -> Vec<(String, String, String)> {
        let mut result = Vec::new();
        for entry in &self.entries {
            for m in &entry.models {
                result.push((entry.id.clone(), m.id.clone(), m.name.clone()));
            }
        }
        result
    }

    /// Get the provider name for a model ID.
    ///
    /// When `preferred_provider` is set and that provider has the model,
    /// returns the preferred provider. Otherwise returns the first match.
    pub fn provider_for_model(
        &self,
        model_id: &str,
        preferred_provider: Option<&str>,
    ) -> Option<String> {
        // Try preferred provider first.
        if let Some(preferred) = preferred_provider
            && self
                .entries
                .iter()
                .any(|e| e.id == preferred && e.models.iter().any(|m| m.id == model_id))
        {
            return Some(preferred.to_string());
        }

        for entry in &self.entries {
            if entry.models.iter().any(|m| m.id == model_id) {
                return Some(entry.id.clone());
            }
        }
        None
    }

    /// Get the API key for a provider.
    pub fn api_key_for_provider(&self, provider_id: &str) -> Option<String> {
        self.auth_storage.api_key(provider_id)
    }

    /// Count the number of distinct providers in the registry.
    pub fn count_providers(&self) -> usize {
        self.entries.len()
    }

    /// List all provider (id, name) tuples.
    pub fn list_providers(&self) -> Vec<(String, String)> {
        self.entries
            .iter()
            .map(|e| (e.id.clone(), e.name.clone()))
            .collect()
    }

    /// Get the list of provider IDs that have stored credentials.
    pub fn configured_providers(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|e| self.auth_storage.api_key(&e.id).map(|_| e.id.clone()))
            .collect()
    }

    /// Check whether a provider has valid authentication (stored credential or env var).
    pub fn provider_has_auth(&self, provider_id: &str) -> bool {
        if self.auth_storage.api_key(provider_id).is_some() {
            return true;
        }
        // Check env var
        self.entries
            .iter()
            .find(|e| e.id == provider_id)
            .and_then(|e| normalize_api_key(std::env::var(e.env_var_name()).ok()))
            .is_some()
    }

    /// Get auth status for a provider (for UI display).
    pub fn auth_status_for_provider(&self, provider_id: &str) -> ProviderAuthStatus {
        let has_stored = self.auth_storage.api_key(provider_id).is_some();

        // Check env var
        let env_var = self
            .entries
            .iter()
            .find(|e| e.id == provider_id)
            .and_then(|e| {
                let env_name = e.env_var_name();
                normalize_api_key(std::env::var(env_name).ok()).map(|_| env_name.to_string())
            });

        let configured = has_stored || env_var.is_some();
        let (source, label) = if has_stored {
            (Some("stored".to_string()), None)
        } else if let Some(env) = env_var {
            (Some("environment".to_string()), Some(env))
        } else {
            (None, None)
        };

        ProviderAuthStatus {
            configured,
            source,
            label,
        }
    }
}

/// Calculate the USD cost components of a usage record given a model's cost config.
///
/// Matches pi's `calculateCost()` in `packages/ai/src/models.ts`.
/// Returns `(input, output, cache_read, cache_write, total)`.
///
/// Note: pi also handles Anthropic's 1h cache write pricing (cacheWrite1h),
/// but yoagent's Usage struct doesn't expose that field, so it's omitted here.
pub fn calculate_cost(cost_config: &CostConfig, usage: &Usage) -> (f64, f64, f64, f64, f64) {
    let input_cost = (cost_config.input_per_million / 1_000_000.0) * usage.input as f64;
    let output_cost = (cost_config.output_per_million / 1_000_000.0) * usage.output as f64;
    let cache_read_cost =
        (cost_config.cache_read_per_million / 1_000_000.0) * usage.cache_read as f64;
    let cache_write_cost =
        (cost_config.cache_write_per_million / 1_000_000.0) * usage.cache_write as f64;
    let total = input_cost + output_cost + cache_read_cost + cache_write_cost;
    (
        input_cost,
        output_cost,
        cache_read_cost,
        cache_write_cost,
        total,
    )
}

/// Get the agent config directory (~/.rab/agent).
pub fn get_agent_dir() -> std::path::PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join(".rab").join("agent"))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp/.rab/agent"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a registry from the built-in catalog only (no user overrides).
    fn registry() -> ProviderRegistry {
        let dir = std::env::temp_dir().join("rab_registry_test_agent_dir");
        std::fs::create_dir_all(&dir).expect("create temp agent dir");
        ProviderRegistry::load(&dir).expect("load builtin models")
    }

    /// A one-provider registry with an isolated auth backend and env var.
    fn test_registry(env_var: &str, auth_json: &str) -> ProviderRegistry {
        let mut r = registry();
        let mc = ModelConfig::custom(
            yoagent::provider::model::ApiProtocol::OpenAiCompletions,
            "test-provider".to_string(),
            "https://test.invalid/v1".to_string(),
            "test-model".to_string(),
            "Test Model".to_string(),
        );
        r.entries = vec![crate::provider::models::ProviderEntry {
            id: "test-provider".into(),
            name: "Test".into(),
            models: vec![mc],
            compats: Default::default(),
            thinking_maps: Default::default(),
            input_modalities: Default::default(),
            env_var_hint: Some(env_var.into()),
        }];
        r.auth_storage = crate::provider::auth::AuthStorage::in_memory_with(auth_json);
        r
    }

    #[test]
    fn resolve_bare_model_id() {
        let r = registry();
        let resolved = r.resolve("deepseek-flash", Some("deepseek")).unwrap();
        assert_eq!(resolved.model_config.id, "deepseek-flash");
        assert_eq!(resolved.model_config.provider, "deepseek");
    }

    #[test]
    fn resolve_provider_qualified_model_id() {
        let r = registry();
        let resolved = r.resolve("deepseek/deepseek-flash", None).unwrap();
        assert_eq!(resolved.model_config.id, "deepseek-flash");
        assert_eq!(resolved.model_config.provider, "deepseek");
    }

    #[test]
    fn resolve_keeps_slash_bearing_bare_ids() {
        // A model id containing '/' must match verbatim, not be split into
        // "provider/rest". The DeepSeek-only catalog has no slash-bearing
        // ids, so use a synthetic entry instead of the live catalog.
        let mut r = registry();
        let mc = ModelConfig::custom(
            yoagent::provider::model::ApiProtocol::OpenAiCompletions,
            "test-provider".to_string(),
            "https://test.invalid/v1".to_string(),
            "vendor/model-x".to_string(),
            "Vendor Model X".to_string(),
        );
        r.entries = vec![crate::provider::models::ProviderEntry {
            id: "test-provider".into(),
            name: "Test".into(),
            models: vec![mc],
            compats: Default::default(),
            thinking_maps: Default::default(),
            input_modalities: Default::default(),
            env_var_hint: None,
        }];
        let resolved = r.resolve("vendor/model-x", None).unwrap();
        assert_eq!(resolved.model_config.id, "vendor/model-x");
        assert_eq!(resolved.model_config.provider, "test-provider");
    }

    #[test]
    fn resolved_api_key_is_trimmed() {
        let r = test_registry(
            "RAB_TEST_UNSET_KEY",
            r#"{"test-provider":{"type":"api_key","key":"  sk-test  \r\n"}}"#,
        );
        let resolved = r.resolve("test-model", None).unwrap();
        assert_eq!(resolved.api_key, "sk-test");
        assert!(r.provider_has_auth("test-provider"));
        assert_eq!(r.configured_providers(), vec!["test-provider".to_string()]);
    }

    #[test]
    fn choose_api_key_prefers_stored_and_normalizes_env() {
        assert_eq!(
            choose_api_key(Some("stored".into()), Some("  env  \n".into())).as_deref(),
            Some("stored")
        );
        assert_eq!(
            choose_api_key(None, Some("  env  \n".into())).as_deref(),
            Some("env")
        );
        assert_eq!(choose_api_key(None, Some("  ".into())), None);
    }

    #[test]
    fn blank_stored_key_is_not_configured() {
        let r = test_registry(
            "RAB_TEST_UNSET_KEY",
            r#"{"test-provider":{"type":"api_key","key":"   \r\n"}}"#,
        );
        assert!(r.api_key_for_provider("test-provider").is_none());
        assert!(r.configured_providers().is_empty());
    }

    #[test]
    fn resolve_unknown_model_lists_available() {
        let r = registry();
        let err = r.resolve("no-such-model", None).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("Unknown model 'no-such-model'"));
        assert!(msg.contains("deepseek-flash"));
    }
}
