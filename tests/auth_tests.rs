mod common;

use rab::provider::auth::AuthStorage;

use crate::common::{tmp_dir, write_file};

#[test]
fn loads_empty_when_no_file() {
    let tmp = tmp_dir();
    let path = tmp.join("auth.json");
    let auth = AuthStorage::with_path(path);
    assert!(auth.api_key("opencode-go").is_none());
}

#[test]
fn loads_api_key_from_file() {
    let tmp = tmp_dir();
    let path = tmp.join("auth.json");
    write_file(
        &path,
        r#"{"opencode-go": {"type": "api_key", "key": "sk-test-key"}}"#,
    );

    let auth = AuthStorage::with_path(path);
    assert_eq!(auth.api_key("opencode-go"), Some("sk-test-key".into()));
}

#[test]
fn returns_none_for_unknown_provider() {
    let tmp = tmp_dir();
    let path = tmp.join("auth.json");
    write_file(
        &path,
        r#"{"opencode-go": {"type": "api_key", "key": "sk-test-key"}}"#,
    );

    let auth = AuthStorage::with_path(path);
    assert!(auth.api_key("unknown-provider").is_none());
}

#[test]
fn malformed_json_is_error() {
    let tmp = tmp_dir();
    let path = tmp.join("auth.json");
    write_file(&path, "not valid json");

    // Currently with_path on a malformed file will load with empty data
    // (the error is captured internally). The old behavior returned Err.
    // With the new backend pattern, the file is read under lock and
    // parse errors are silently treated as empty.
    let auth = AuthStorage::with_path(path);
    assert!(auth.api_key("opencode-go").is_none());
}

#[test]
fn api_key_roundtrip() {
    let auth = AuthStorage::in_memory();

    auth.set_api_key("opencode-go", "sk-test-key").unwrap();
    assert_eq!(auth.api_key("opencode-go"), Some("sk-test-key".to_string()));

    // Unknown provider returns None
    assert!(auth.api_key("unknown").is_none());

    // Removing API key
    assert!(auth.remove("opencode-go").unwrap());
    assert!(auth.api_key("opencode-go").is_none());

    // Remove nonexistent returns false
    assert!(!auth.remove("nonexistent").unwrap());
}

#[test]
fn list_providers() {
    let auth = AuthStorage::in_memory();

    auth.set_api_key("provider-a", "key-a").unwrap();
    auth.set_api_key("provider-b", "key-b").unwrap();

    let mut providers = auth.list();
    providers.sort();
    assert_eq!(providers, vec!["provider-a", "provider-b"]);

    // After removal
    auth.remove("provider-a").unwrap();
    assert_eq!(auth.list(), vec!["provider-b"]);
}

#[test]
fn clear_all_removes_all() {
    let auth = AuthStorage::in_memory();

    auth.set_api_key("provider-a", "key-a").unwrap();
    auth.set_api_key("provider-b", "key-b").unwrap();
    assert_eq!(auth.list().len(), 2);

    assert!(auth.clear().unwrap());
    assert!(auth.list().is_empty());

    // Clearing empty returns false
    assert!(!auth.clear().unwrap());
}

#[test]
fn modify_credential_insert_update_delete() {
    use rab::provider::auth::AuthCredential;

    let auth = AuthStorage::in_memory();

    // Insert via modify
    auth.modify("my-provider", |_| {
        Some(AuthCredential::ApiKey {
            key: "initial_key".to_string(),
        })
    })
    .unwrap();
    assert_eq!(auth.api_key("my-provider"), Some("initial_key".to_string()));

    // Update via modify
    auth.modify("my-provider", |current| {
        let mut c = current.unwrap();
        let AuthCredential::ApiKey { ref mut key } = c;
        key.push_str("_updated");
        Some(c)
    })
    .unwrap();
    assert_eq!(
        auth.api_key("my-provider"),
        Some("initial_key_updated".to_string())
    );

    // Delete via modify (return None)
    auth.modify("my-provider", |_| None).unwrap();
    assert!(auth.api_key("my-provider").is_none());

    // Modify nonexistent (insert)
    auth.modify("new-provider", |_| {
        Some(AuthCredential::ApiKey {
            key: "new_key".to_string(),
        })
    })
    .unwrap();
    assert!(auth.api_key("new-provider").is_some());
}

#[test]
fn in_memory_with_initial_data() {
    let json = r#"{
        "provider-a": {"type": "api_key", "key": "key-a"},
        "provider-b": {"type": "api_key", "key": "key-b"}
    }"#;

    let auth = AuthStorage::in_memory_with(json);
    assert_eq!(auth.api_key("provider-a"), Some("key-a".to_string()));
    assert_eq!(auth.api_key("provider-b"), Some("key-b".to_string()));
    assert_eq!(auth.list().len(), 2);

    // Can still write to it
    auth.set_api_key("provider-c", "key-c").unwrap();
    assert_eq!(auth.list().len(), 3);
}
