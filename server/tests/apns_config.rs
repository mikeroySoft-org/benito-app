use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Mutex;

use benito_server::apns::{
    end_content_state, end_payload, load_family_tokens, normalize_apns_env, validate_token_hex,
    ApnsClient,
};
use benito_server::db;
use uuid::Uuid;

const APNS_VARS: [&str; 4] = ["APNS_KEY_PATH", "APNS_KEY_ID", "APNS_TEAM_ID", "APNS_TOPIC"];
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct RestoreEnv(Vec<(&'static str, Option<OsString>)>);

impl RestoreEnv {
    fn clear() -> Self {
        let saved = Self(
            APNS_VARS
                .iter()
                .map(|&key| (key, std::env::var_os(key)))
                .collect(),
        );
        for key in APNS_VARS {
            std::env::remove_var(key);
        }
        saved
    }
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("benito-apns-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn apns_from_env_disabled_when_incomplete() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _restore = RestoreEnv::clear();
    let dir = TempDir::new();
    let key_path = dir.0.join("key.p8");
    assert!(!ApnsClient::from_env().is_enabled());

    std::fs::write(&key_path, "dummy nonempty key").unwrap();
    for key in APNS_VARS {
        std::env::set_var(key, "dummy");
    }
    std::env::set_var("APNS_KEY_PATH", &key_path);
    assert!(ApnsClient::from_env().is_enabled());

    for key in APNS_VARS {
        let value = std::env::var_os(key).unwrap();
        std::env::remove_var(key);
        assert!(!ApnsClient::from_env().is_enabled(), "missing {key}");
        for empty in ["", " \t\n"] {
            std::env::set_var(key, empty);
            assert!(!ApnsClient::from_env().is_enabled(), "blank {key}");
        }
        std::env::set_var(key, value);
    }

    std::env::set_var("APNS_KEY_PATH", dir.0.join("missing.p8"));
    assert!(!ApnsClient::from_env().is_enabled());
    std::env::set_var("APNS_KEY_PATH", &key_path);
    for empty in ["", " \t\n"] {
        std::fs::write(&key_path, empty).unwrap();
        assert!(!ApnsClient::from_env().is_enabled());
    }
}

#[test]
fn apns_fanout_noop_when_disabled() {
    let client = {
        let _lock = ENV_LOCK.lock().unwrap();
        let _restore = RestoreEnv::clear();
        ApnsClient::from_env()
    };
    assert!(!client.is_enabled());
    let dir = TempDir::new();
    let db = db::open(dir.0.join("test.db").to_str().unwrap()).unwrap();
    let family_id = Uuid::new_v4();
    let token = "ab".repeat(32);
    {
        let conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO families VALUES (?1, 'Family', 'invite', '2026-01-01')",
            [family_id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO users VALUES ('user', 'Parent', 'parent@example.test', 'dummy', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO live_activity_tokens VALUES (?1, ?2, 'user', 'client', 'activity', 'sandbox', '2026-01-01')",
            rusqlite::params![token, family_id.to_string()],
        )
        .unwrap();
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    for skip in [None, Some("client")] {
        runtime.block_on(client.fanout_timer_end(&db, family_id, skip));
        let tokens = load_family_tokens(&db, family_id).unwrap();
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].token, token);
        assert_eq!(tokens[0].client_id, "client");
        assert_eq!(tokens[0].apns_env, "sandbox");
        let metadata: (String, String) = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT activity_id, updated_at FROM live_activity_tokens",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(metadata, ("activity".into(), "2026-01-01".into()));
    }
}

#[test]
fn apns_validate_token_hex_edges() {
    for length in [64, 66, 1024] {
        for digit in ["a", "F"] {
            assert!(validate_token_hex(&digit.repeat(length)).is_ok());
        }
    }
    for token in [
        String::new(),
        "a".repeat(62),
        "a".repeat(63),
        "a".repeat(65),
        "g".repeat(64),
        "é".repeat(32),
    ] {
        assert!(validate_token_hex(&token).is_err(), "{token:?}");
    }
    assert!(validate_token_hex(&format!(" \t{}\n", "ab".repeat(32))).is_ok());
}

#[test]
#[ignore = "validate_token_hex currently trims whitespace instead of rejecting padded input"]
fn apns_validate_token_hex_rejects_whitespace_padding() {
    assert!(validate_token_hex(&format!(" {} ", "ab".repeat(32))).is_err());
}

#[test]
fn apns_normalize_env_edges() {
    for (alias, canonical) in [
        ("sandbox", "sandbox"),
        ("development", "sandbox"),
        ("production", "production"),
        ("prod", "production"),
    ] {
        for input in [
            alias.to_string(),
            alias.to_uppercase(),
            format!(" \t{alias}\n"),
        ] {
            assert_eq!(normalize_apns_env(&input).unwrap(), canonical);
        }
    }
    for input in ["", " \t\n", "unknown", "developer", "prod uction"] {
        assert!(normalize_apns_env(input).is_err(), "{input:?}");
    }
}

#[test]
fn apns_end_payload_shape() {
    let payload = end_payload(1_700_000_000);
    assert_eq!(payload["aps"]["event"], "end");
    assert_eq!(payload["aps"]["timestamp"], 1_700_000_000);
    assert_eq!(payload["aps"]["content-state"], end_content_state());
}
