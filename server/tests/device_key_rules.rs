//! Integration: device-key authentication failure and normalization rules.
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-devrules-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let state = benito_server::app_state(db_path.to_str().unwrap(), "test-secret").unwrap();
    let app = benito_server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    (format!("http://{addr}"), dir)
}

async fn http_json(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<(u16, Value), BoxError> {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut builder = Request::builder().method(method).uri(url);
    builder = builder.header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let body_bytes = match body {
        Some(v) => Bytes::from(serde_json::to_vec(&v)?),
        None => Bytes::new(),
    };
    let req = builder.body(Full::new(body_bytes))?;
    let res = client.request(req).await?;
    let status = res.status().as_u16();
    let collected = res.into_body().collect().await?.to_bytes();
    let val = if collected.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&collected).unwrap_or(Value::String(
            String::from_utf8_lossy(&collected).into_owned(),
        ))
    };
    Ok((status, val))
}
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};

struct Device {
    key: SigningKey,
}

impl Device {
    fn new() -> Self {
        loop {
            let bytes: [u8; 32] = rand::random();
            if let Ok(key) = SigningKey::from_slice(&bytes) {
                return Self { key };
            }
        }
    }

    fn public_key(&self) -> String {
        STANDARD.encode(self.key.verifying_key().to_encoded_point(false).as_bytes())
    }

    fn sign(&self, device_id: &str, ts: i64) -> String {
        let msg = format!("benito-device-auth:v1:{device_id}:{ts}");
        let sig: Signature = self.key.sign(msg.as_bytes());
        STANDARD.encode(sig.to_der().as_bytes())
    }
}

async fn device_session(base: &str, device: &Device, device_id: &str, ts: i64) -> (u16, Value) {
    http_json(
        "POST",
        &format!("{base}/auth/device/session"),
        None,
        Some(json!({ "device_id": device_id, "timestamp": ts, "signature": device.sign(device_id, ts) })),
    )
    .await
    .unwrap()
}

async fn signup(base: &str, device: &Device) -> Value {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/device/signup"),
        None,
        Some(json!({"name": "Alex", "public_key": device.public_key()})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
    body
}

fn assert_error(response: (u16, Value), status: u16, message: &str) {
    assert_eq!(response.0, status, "{}", response.1);
    assert_eq!(response.1["error"], message);
}

#[tokio::test]
async fn device_session_rejects_clock_skew() {
    let (base, _dir) = spawn_server().await;
    let device = Device::new();
    let account = signup(&base, &device).await;
    let id = account["device_id"].as_str().unwrap();
    for offset in [-301, 301] {
        let ts = Utc::now().timestamp() + offset;
        assert_error(
            device_session(&base, &device, id, ts).await,
            400,
            "timestamp out of range; check the phone's clock",
        );
    }
    let (status, body) = device_session(&base, &device, id, Utc::now().timestamp() - 60).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn device_session_rejects_unknown_device_and_bad_signature() {
    let (base, dir) = spawn_server().await;
    let device = Device::new();
    let account = signup(&base, &device).await;
    let id = account["device_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let last_auth_ts = || {
        conn.query_row(
            "SELECT last_auth_ts FROM devices WHERE id = ?1",
            [id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    let before = last_auth_ts();
    let ts = Utc::now().timestamp() - 60;
    assert_error(
        device_session(&base, &device, &uuid::Uuid::new_v4().to_string(), ts).await,
        401,
        "unauthorized",
    );
    assert_eq!(last_auth_ts(), before);
    assert_error(
        device_session(&base, &Device::new(), id, ts).await,
        401,
        "unauthorized",
    );
    assert_eq!(last_auth_ts(), before);
    assert_error(
        http_json(
            "POST",
            &format!("{base}/auth/device/session"),
            None,
            Some(json!({"device_id": id, "timestamp": ts + 1, "signature": device.sign(id, ts)})),
        )
        .await
        .unwrap(),
        401,
        "unauthorized",
    );
    assert_eq!(last_auth_ts(), before);
    let (status, body) = device_session(&base, &device, id, ts + 2).await;
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn invalid_public_key_is_rejected_without_creating_user() {
    let (base, dir) = spawn_server().await;
    let account = signup(&base, &Device::new()).await;
    let token = account["token"].as_str().unwrap();
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let counts = || {
        conn.query_row(
            "SELECT (SELECT COUNT(*) FROM users), (SELECT COUNT(*) FROM devices)",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    let before = counts();
    for key in [
        "not-a-key".to_owned(),
        STANDARD.encode(rand::random::<[u8; 10]>()),
    ] {
        for (path, bearer) in [("/auth/device/signup", None), ("/devices", Some(token))] {
            assert_error(
                http_json(
                    "POST",
                    &format!("{base}{path}"),
                    bearer,
                    Some(json!({"name": "Rejected", "public_key": key})),
                )
                .await
                .unwrap(),
                400,
                "public_key must be base64 X9.63 P-256",
            );
            assert_eq!(counts(), before);
        }
    }
}

#[tokio::test]
async fn register_device_requires_auth() {
    let (base, _dir) = spawn_server().await;
    let device = Device::new();
    for token in [None, Some("bogus-bearer")] {
        assert_error(
            http_json(
                "POST",
                &format!("{base}/devices"),
                token,
                Some(json!({"public_key": device.public_key()})),
            )
            .await
            .unwrap(),
            401,
            "unauthorized",
        );
    }
}

#[tokio::test]
async fn revoked_key_cannot_be_reregistered() {
    let (base, dir) = spawn_server().await;
    let device = Device::new();
    let account = signup(&base, &device).await;
    let id = account["device_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    assert_eq!(
        conn.execute(
            "UPDATE devices SET revoked_at = ?1 WHERE id = ?2",
            rusqlite::params![Utc::now().to_rfc3339(), id],
        )
        .unwrap(),
        1
    );
    assert_error(
        http_json(
            "POST",
            &format!("{base}/devices"),
            account["token"].as_str(),
            Some(json!({"public_key": device.public_key()})),
        )
        .await
        .unwrap(),
        403,
        "device was removed; generate a new key",
    );
    assert_error(
        device_session(&base, &device, id, Utc::now().timestamp()).await,
        401,
        "unauthorized",
    );
}

#[tokio::test]
async fn same_key_in_different_encodings_is_one_device() {
    let (base, dir) = spawn_server().await;
    let device = Device::new();
    let account = signup(&base, &device).await;
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    for key in [
        STANDARD.encode(device.key.verifying_key().to_encoded_point(true).as_bytes()),
        URL_SAFE_NO_PAD.encode(
            device
                .key
                .verifying_key()
                .to_encoded_point(false)
                .as_bytes(),
        ),
    ] {
        let (status, body) = http_json(
            "POST",
            &format!("{base}/devices"),
            account["token"].as_str(),
            Some(json!({"public_key": key})),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["device_id"], account["device_id"]);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }
}

#[tokio::test]
async fn signup_names_are_trimmed_and_defaulted() {
    let (base, dir) = spawn_server().await;
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    for (name, device_name, expected_name, expected_device) in [
        ("   ".to_owned(), "   ", "Parent".to_owned(), "iPhone"),
        (
            "  Alex  ".to_owned(),
            "  Alex's phone  ",
            "Alex".to_owned(),
            "Alex's phone",
        ),
        ("é".repeat(100), "Phone", "é".repeat(60), "Phone"),
    ] {
        let (status, body) = http_json(
            "POST",
            &format!("{base}/auth/device/signup"),
            None,
            Some(json!({"name": name, "device_name": device_name, "public_key": Device::new().public_key()})),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["user"]["name"], expected_name);
        let stored: (String, String) = conn.query_row(
            "SELECT users.name, devices.name FROM devices JOIN users ON users.id = devices.user_id WHERE devices.id = ?1",
            [body["device_id"].as_str().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!(stored, (expected_name, expected_device.to_owned()));
    }
}
