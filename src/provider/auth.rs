//! Auth storage — read/write `~/.rab/agent/auth.json`.
//!
//! Pi-compatible credential store with file locking.
//! Inspired by pi's `AuthStorage` + `AuthStorageBackend` pattern.
//!
//! Format (pi-compatible):
//! ```json
//! { "deepseek": { "type": "api_key", "key": "sk-..." } }
//! ```

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

// ── Credential types ─────────────────────────────────────────────

/// Credential for a provider (mirrors pi's auth.json schema).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AuthCredential {
    #[serde(rename = "api_key")]
    ApiKey { key: String },
}

// ── Backend enum (pi's AuthStorageBackend pattern) ────────────

/// Pluggable storage backend for `AuthStorage`.
///
/// Every access (read or write) goes through `with_lock`, ensuring
/// atomic read-modify-write semantics. This prevents the race where
/// a lock-free read observes a truncated/partial file during a write.
pub enum AuthStorageBackend {
    File(FileAuthStorageBackend),
    InMemory(InMemoryAuthStorageBackend),
}

impl AuthStorageBackend {
    /// Execute `f` under exclusive lock.
    ///
    /// * `current` — current raw file content (`None` if file doesn't exist / empty).
    /// * Return — `(T, Option<String>)` where the second element is the new
    ///   content to write, or `None` to leave the file unchanged.
    fn with_lock<T>(
        &self,
        f: impl FnOnce(Option<String>) -> (T, Option<String>),
    ) -> std::io::Result<T> {
        match self {
            AuthStorageBackend::File(b) => b.with_lock(f),
            AuthStorageBackend::InMemory(b) => Ok(b.with_lock(f)),
        }
    }
}

// ── File backend ──────────────────────────────────────────────

/// File-based backend backed by `~/.rab/agent/auth.json` (or a custom path).
///
/// Uses `fs2` for exclusive file locking. Every access (read and write) is
/// performed under the lock, preventing the race condition where a concurrent
/// read observes a truncated or partially-written file.
pub struct FileAuthStorageBackend {
    path: PathBuf,
}

impl FileAuthStorageBackend {
    /// Create a new file backend at the given path.
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Create a file backend at the default `~/.rab/agent/auth.json`.
    pub fn default_path() -> anyhow::Result<PathBuf> {
        let dir = directories::BaseDirs::new().context("Could not determine home directory")?;
        Ok(dir.home_dir().join(".rab").join("agent").join("auth.json"))
    }

    fn with_exclusive_lock<T>(
        &self,
        f: impl FnOnce(&mut std::fs::File) -> T,
    ) -> std::io::Result<T> {
        use fs2::FileExt;

        // Ensure parent dir exists (best effort; open will surface real errors).
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        // Open or create the auth file. HOME 只读、无权限、磁盘满时返回错误，
        // 由调用方降级处理，不再 panic。
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(&self.path)?;

        // Retry loop for lock acquisition (pi-compatible)
        let mut attempts = 0;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => break,
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    attempts += 1;
                    if attempts >= 200 {
                        break; // Give up and proceed anyway
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e),
            }
        }

        let result = f(&mut file);
        let _ = file.unlock();
        Ok(result)
    }
}

impl FileAuthStorageBackend {
    fn with_lock<T>(
        &self,
        f: impl FnOnce(Option<String>) -> (T, Option<String>),
    ) -> std::io::Result<T> {
        use std::io::{Read, Seek, Write};

        self.with_exclusive_lock(|file| -> std::io::Result<T> {
            // Read current content through the locked handle
            let content = {
                let mut s = String::new();
                let _ = file.rewind();
                match file.read_to_string(&mut s) {
                    Ok(_) if s.is_empty() => None,
                    Ok(_) => Some(s),
                    Err(_) => None,
                }
            };

            let (result, next) = f(content);
            if let Some(new_content) = next {
                // Write through the already-open handle to avoid a second
                // open which would cause a sharing violation on Windows.
                // 写入错误必须上报：静默失败会让调用方以为凭据已保存，
                // 而 set_len 失败后追加写入还会截断/污染 JSON。
                file.set_len(0)?;
                file.rewind()?;
                file.write_all(new_content.as_bytes())?;
                file.flush()?;
            }
            Ok(result)
        })?
    }
}

// ── In-memory backend (for testing) ────────────────────────────

/// In-memory backend for testing. Never touches the filesystem.
pub struct InMemoryAuthStorageBackend {
    data: Mutex<Option<String>>,
}

impl InMemoryAuthStorageBackend {
    /// Create an empty in-memory backend.
    pub fn new() -> Self {
        Self {
            data: Mutex::new(None),
        }
    }

    /// Create an in-memory backend seeded with initial data.
    pub fn with_data(data: &str) -> Self {
        Self {
            data: Mutex::new(Some(data.to_string())),
        }
    }

    fn with_lock<T>(&self, f: impl FnOnce(Option<String>) -> (T, Option<String>)) -> T {
        let mut guard = self.data.lock().unwrap();
        let (result, next) = f(guard.clone());
        if let Some(new_content) = next {
            *guard = Some(new_content);
        }
        result
    }
}

impl Default for InMemoryAuthStorageBackend {
    fn default() -> Self {
        Self::new()
    }
}

// ── AuthStorage ────────────────────────────────────────────────

/// Credential store backed by a pluggable `AuthStorageBackend`.
///
/// All read/write operations go through the backend's `with_lock`,
/// ensuring atomic read-modify-write semantics.
///
/// # Examples
///
/// ```ignore
/// // File-backed (real usage)
/// let storage = AuthStorage::create()?;
///
/// // In-memory (testing)
/// let storage = AuthStorage::in_memory();
/// storage.set("my-provider", AuthCredential::ApiKey { key: "sk-..." });
/// ```
pub struct AuthStorage {
    backend: AuthStorageBackend,
    // Cache: populated on construction / reload, updated on writes.
    cache: Mutex<HashMap<String, AuthCredential>>,
}

impl AuthStorage {
    /// Create a file-backed `AuthStorage` at the default path.
    pub fn create() -> anyhow::Result<Self> {
        let path = FileAuthStorageBackend::default_path()?;
        Ok(Self::from_backend(AuthStorageBackend::File(
            FileAuthStorageBackend::new(path),
        )))
    }

    /// Create a file-backed `AuthStorage` at an explicit path.
    pub fn with_path(path: PathBuf) -> Self {
        Self::from_backend(AuthStorageBackend::File(FileAuthStorageBackend::new(path)))
    }

    /// Create an in-memory `AuthStorage` (for testing).
    pub fn in_memory() -> Self {
        Self::from_backend(AuthStorageBackend::InMemory(
            InMemoryAuthStorageBackend::new(),
        ))
    }

    /// Create an in-memory `AuthStorage` seeded with a JSON string (for testing).
    pub fn in_memory_with(data: &str) -> Self {
        Self::from_backend(AuthStorageBackend::InMemory(
            InMemoryAuthStorageBackend::with_data(data),
        ))
    }

    /// Create an `AuthStorage` from a custom backend.
    pub fn from_backend(backend: AuthStorageBackend) -> Self {
        let storage = Self {
            backend,
            cache: Mutex::new(HashMap::new()),
        };
        storage.reload();
        storage
    }

    // ── Load / reload ──────────────────────────────────────────

    /// Reload credentials from the backend.
    /// All reads go through `with_lock`, ensuring we never see partial writes.
    pub fn reload(&self) {
        let result: std::io::Result<anyhow::Result<HashMap<String, AuthCredential>>> =
            self.backend.with_lock(|content| {
                let data = match content {
                    Some(c) if !c.is_empty() => {
                        serde_json::from_str(&c).with_context(|| "Failed to parse auth.json")
                    }
                    _ => Ok(HashMap::new()),
                };
                (data, None)
            });

        match result {
            Ok(Ok(data)) => *self.cache.lock().unwrap() = data,
            Ok(Err(err)) => eprintln!("warning: auth.json 解析失败：{err}"),
            Err(err) => eprintln!(
                "warning: 无法读取 auth 配置（{}）：{err}",
                self.backend_path_display()
            ),
        }
    }

    /// Best-effort path for diagnostics (file backend only).
    fn backend_path_display(&self) -> String {
        match &self.backend {
            AuthStorageBackend::File(backend) => backend.path.display().to_string(),
            AuthStorageBackend::InMemory(_) => "<in-memory>".to_string(),
        }
    }

    // ── Read operations (from cache) ───────────────────────────

    /// Get the normalized API key for a provider. Returns None if not configured
    /// or the stored value is empty/whitespace-only.
    pub fn api_key(&self, provider: &str) -> Option<String> {
        self.cache
            .lock()
            .unwrap()
            .get(provider)
            .and_then(|cred| match cred {
                AuthCredential::ApiKey { key } => normalize_api_key(Some(key.clone())),
            })
    }

    /// Get all stored credentials.
    pub fn all_credentials(&self) -> HashMap<String, AuthCredential> {
        self.cache.lock().unwrap().clone()
    }

    /// Get raw credential for a provider.
    pub fn get(&self, provider: &str) -> Option<AuthCredential> {
        self.cache.lock().unwrap().get(provider).cloned()
    }

    /// List all providers with stored credentials.
    pub fn list(&self) -> Vec<String> {
        self.cache.lock().unwrap().keys().cloned().collect()
    }

    // ── Write operations (through backend lock) ────────────────

    /// Set an API key credential for a provider.
    pub fn set_api_key(&self, provider: &str, api_key: &str) -> anyhow::Result<()> {
        let k = normalize_api_key(Some(api_key.to_string()))
            .ok_or_else(|| anyhow::anyhow!("API key 不能为空"))?;
        let p = provider.to_string();
        self.modify_all(move |auth| {
            let mut map = auth;
            map.insert(p, AuthCredential::ApiKey { key: k });
            map
        })
    }

    /// Remove a provider's credential. Returns true if something was removed.
    pub fn remove(&self, provider: &str) -> anyhow::Result<bool> {
        let p = provider.to_string();
        let removed = self.backend.with_lock(|current| {
            let data: HashMap<String, AuthCredential> = match &current {
                Some(c) if !c.is_empty() => match serde_json::from_str(c) {
                    Ok(d) => d,
                    Err(e) => return (Err(anyhow::Error::from(e)), None),
                },
                _ => HashMap::new(),
            };
            let mut updated = data;
            let removed = updated.remove(&p).is_some();
            if removed {
                let next = if updated.is_empty() {
                    // Write empty object, not empty file, to keep valid JSON
                    Some("{}".to_string())
                } else {
                    Some(serde_json::to_string_pretty(&updated).unwrap())
                };
                (Ok(removed), next)
            } else {
                (Ok(false), None)
            }
        })??;
        if removed {
            self.reload();
        }
        Ok(removed)
    }

    /// Remove all credentials. Returns true if anything was removed.
    pub fn clear(&self) -> anyhow::Result<bool> {
        let cleared = self.backend.with_lock(|current| {
            let data: HashMap<String, AuthCredential> = match &current {
                Some(c) if !c.is_empty() => match serde_json::from_str(c) {
                    Ok(d) => d,
                    Err(e) => return (Err(anyhow::Error::from(e)), None),
                },
                _ => HashMap::new(),
            };
            let had = !data.is_empty();
            if had {
                (Ok(true), Some("{}".to_string()))
            } else {
                (Ok(false), None)
            }
        })??;
        if cleared {
            self.reload();
        }
        Ok(cleared)
    }

    /// Atomically modify a provider's credential (pi-compatible `CredentialStore.modify()`).
    /// `f` receives the current credential (None if missing), returns the new
    /// credential, or None to delete the entry.
    pub fn modify(
        &self,
        provider: &str,
        f: impl FnOnce(Option<AuthCredential>) -> Option<AuthCredential>,
    ) -> anyhow::Result<()> {
        let p = provider.to_string();
        let result = self.backend.with_lock(|current| {
            let mut data: HashMap<String, AuthCredential> = match &current {
                Some(c) if !c.is_empty() => match serde_json::from_str(c) {
                    Ok(d) => d,
                    Err(e) => return (Err(anyhow::Error::from(e)), None),
                },
                _ => HashMap::new(),
            };

            let current_cred = data.get(&p).cloned();
            let next = f(current_cred);
            let changed = match &next {
                Some(cred) => {
                    data.insert(p.clone(), cred.clone());
                    true
                }
                None => data.remove(&p).is_some(),
            };

            if changed {
                let content = serde_json::to_string_pretty(&data).unwrap();
                (Ok(()), Some(content))
            } else {
                (Ok(()), None)
            }
        });

        result??;
        self.reload();
        Ok(())
    }

    // ── Internal helpers ───────────────────────────────────────

    /// Internal: replace all credentials (used by `set_api_key`).
    fn modify_all(
        &self,
        f: impl FnOnce(HashMap<String, AuthCredential>) -> HashMap<String, AuthCredential>,
    ) -> anyhow::Result<()> {
        self.backend.with_lock(|current| {
            let data: HashMap<String, AuthCredential> = match &current {
                Some(c) if !c.is_empty() => match serde_json::from_str(c) {
                    Ok(d) => d,
                    Err(e) => return (Err(anyhow::Error::from(e)), None),
                },
                _ => HashMap::new(),
            };
            let updated = f(data);
            let content = serde_json::to_string_pretty(&updated).unwrap();
            (Ok(()), Some(content))
        })??;

        self.reload();
        Ok(())
    }
}

// ── Free functions (backward-compatible thin wrappers) ──────────

use std::sync::OnceLock;

fn default_storage() -> &'static AuthStorage {
    static STORAGE: OnceLock<AuthStorage> = OnceLock::new();
    STORAGE.get_or_init(|| AuthStorage::create().unwrap_or_else(|_| AuthStorage::in_memory()))
}

/// Login a provider by storing its API key in auth.json.
pub fn login(provider: &str, api_key: &str) -> anyhow::Result<()> {
    default_storage().set_api_key(provider, api_key)
}

/// Logout a provider by removing its credential from auth.json.
/// If `provider` is `None`, clears all credentials.
/// Returns true if something was actually removed.
pub fn logout(provider: Option<&str>) -> anyhow::Result<bool> {
    match provider {
        Some(p) => default_storage().remove(p),
        None => default_storage().clear(),
    }
}

/// List all providers that have credentials stored.
pub fn list_logged_in() -> anyhow::Result<Vec<String>> {
    Ok(default_storage().list())
}

/// Read a credential from auth.json. Returns None if the provider has no stored credential.
pub fn read_credential(provider: &str) -> anyhow::Result<Option<AuthCredential>> {
    Ok(default_storage().get(provider))
}

/// Atomically modify a single provider's credential (pi-compatible `CredentialStore.modify()`).
pub fn modify_credential(
    provider: &str,
    f: impl FnOnce(Option<AuthCredential>) -> Option<AuthCredential>,
) -> anyhow::Result<()> {
    default_storage().modify(provider, f)
}

/// Normalize an API key candidate: trim whitespace and treat empty as absent.
pub(crate) fn normalize_api_key(value: Option<String>) -> Option<String> {
    value
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

/// 启动预检：DeepSeek key 缺失或只有空白时返回可操作的中文错误。
///
/// 这里只做本地检查，不访问网络；非空但无效的 key 仍由首次请求的 401 暴露。
pub fn require_deepseek_api_key(api_key: &str) -> anyhow::Result<()> {
    if !api_key.trim().is_empty() {
        return Ok(());
    }
    let auth_path = FileAuthStorageBackend::default_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "~/.rab/agent/auth.json".to_string());
    anyhow::bail!(
        "未配置 DeepSeek API key，已阻止启动。\n\
         请设置环境变量 DEEPSEEK_API_KEY，或写入 {auth_path}：\n\
         export DEEPSEEK_API_KEY=sk-...\n\
         {{\"deepseek\": {{\"type\": \"api_key\", \"key\": \"sk-...\"}}}}\n\
         配置后重新运行 rab。"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_deepseek_api_key_rejects_empty_or_whitespace() {
        for key in ["", "   ", "\n\t"] {
            let err = require_deepseek_api_key(key).unwrap_err().to_string();
            assert!(err.contains("DEEPSEEK_API_KEY"), "err={err}");
            assert!(err.contains("auth.json"), "err={err}");
            assert!(err.contains("\"deepseek\""), "err={err}");
        }
    }

    #[test]
    fn require_deepseek_api_key_accepts_nonempty() {
        require_deepseek_api_key("sk-test").unwrap();
    }

    #[test]
    fn api_key_is_trimmed_and_blank_is_missing() {
        let storage = AuthStorage::in_memory_with(
            r#"{"deepseek":{"type":"api_key","key":"  sk-test  \r\n"}}"#,
        );
        assert_eq!(storage.api_key("deepseek").as_deref(), Some("sk-test"));

        let blank =
            AuthStorage::in_memory_with(r#"{"deepseek":{"type":"api_key","key":"   \r\n"}}"#);
        assert!(blank.api_key("deepseek").is_none());
    }

    #[test]
    fn set_api_key_rejects_blank_input() {
        let storage = AuthStorage::in_memory();
        assert!(storage.set_api_key("deepseek", "   \r\n").is_err());
        assert!(storage.api_key("deepseek").is_none());
    }

    /// 打开/加锁失败时返回错误与空缓存，不得 panic。
    #[test]
    fn unopenable_auth_path_returns_error_instead_of_panicking() {
        let tmp = tempfile::tempdir().unwrap();
        // 父路径是普通文件 → open(auth.json) 必然失败（即使以 root 运行）。
        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let path = blocker.join("auth.json");

        let storage = AuthStorage::with_path(path);
        assert!(storage.api_key("deepseek").is_none());
        assert!(storage.set_api_key("deepseek", "sk-test").is_err());
        assert!(storage.remove("deepseek").is_err());
    }
}
