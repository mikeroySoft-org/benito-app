//! Integration: a device public key bound to one account is rejected for any other account.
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
    let dir = std::env::temp_dir().join(format!("benito-devowner-{}", uuid::Uuid::new_v4()));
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
use base64::engine::general_purpose::STANDARD;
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
    let (status, body) = signup_response(base, device).await;
    assert_eq!(status, 200, "{body}");
    body
}

fn assert_key_conflict(response: (u16, Value)) {
    assert_eq!(response.0, 409, "{}", response.1);
    assert_eq!(response.1["error"], "device key belongs to another account");
}

async fn signup_response(base: &str, device: &Device) -> (u16, Value) {
    http_json(
        "POST",
        &format!("{base}/auth/device/signup"),
        None,
        Some(json!({"name": "Alex", "public_key": device.public_key()})),
    )
    .await
    .unwrap()
}

async fn attach(base: &str, token: &str, device: &Device) -> (u16, Value) {
    http_json(
        "POST",
        &format!("{base}/devices"),
        Some(token),
        Some(json!({"public_key": device.public_key(), "device_name": "Other phone"})),
    )
    .await
    .unwrap()
}

async fn redeem(base: &str, invite: &Value, device: &Device) -> (u16, Value) {
    http_json(
        "POST",
        &format!("{base}/invites/redeem"),
        None,
        Some(json!({
            "invite_id": invite["id"],
            "secret": invite["secret"],
            "name": "Mallory",
            "public_key": device.public_key(),
            "device_name": "Other phone",
        })),
    )
    .await
    .unwrap()
}

async fn get(base: &str, token: &str, path: &str) -> Value {
    let (status, body) = http_json("GET", &format!("{base}{path}"), Some(token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "{body}");
    body
}

/// Registers a password account and returns its token.
async fn register(base: &str, email: &str) -> String {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({"name": "Parent", "email": email, "password": "password123"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
    body["token"].as_str().unwrap().to_string()
}

/// Registers a parent with a family and one pending invite; returns `(token, invite)`.
async fn parent_with_invite(base: &str) -> (String, Value) {
    let token = register(base, "parent@example.com").await;
    let (status, body) = http_json(
        "POST",
        &format!("{base}/families"),
        Some(&token),
        Some(json!({"name": "Family", "child_name": "Baby"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
    let (status, invite) = http_json(
        "POST",
        &format!("{base}/families/invites"),
        Some(&token),
        Some(json!({})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{invite}");
    (token, invite)
}

/// `(users, devices)` row counts.
fn counts(conn: &rusqlite::Connection) -> (i64, i64) {
    conn.query_row(
        "SELECT (SELECT COUNT(*) FROM users), (SELECT COUNT(*) FROM devices)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

/// Every column of the device row, after checking it belongs to `account`.
fn owned_device_row(
    conn: &rusqlite::Connection,
    account: &Value,
) -> Vec<(String, rusqlite::types::Value)> {
    conn.query_row(
        "SELECT * FROM devices WHERE id = ?1 AND user_id = ?2",
        [
            account["device_id"].as_str().unwrap(),
            account["user"]["id"].as_str().unwrap(),
        ],
        |r| {
            let columns = r.as_ref().column_names();
            columns
                .into_iter()
                .map(|name| Ok((name.to_string(), r.get(name)?)))
                .collect()
        },
    )
    .unwrap()
}

#[tokio::test]
async fn device_signup_rejects_key_owned_by_another_account() {
    let (base, dir) = spawn_server().await;
    let device = Device::new();
    let owner = signup(&base, &device).await;
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let row = owned_device_row(&conn, &owner);
    assert_eq!(counts(&conn), (1, 1));

    assert_key_conflict(signup_response(&base, &device).await);

    assert_eq!(counts(&conn), (1, 1));
    assert_eq!(owned_device_row(&conn, &owner), row);
}

#[tokio::test]
async fn register_device_rejects_key_owned_by_another_account() {
    let (base, dir) = spawn_server().await;
    let device = Device::new();
    let owner = signup(&base, &device).await;
    let other = register(&base, "other@example.com").await;
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let row = owned_device_row(&conn, &owner);

    assert_key_conflict(attach(&base, &other, &device).await);

    assert_eq!(counts(&conn), (2, 1));
    assert_eq!(owned_device_row(&conn, &owner), row);
    assert_eq!(get(&base, &other, "/me").await["has_device_key"], false);
}

#[tokio::test]
async fn invite_redeem_rejects_key_owned_by_another_account() {
    let (base, dir) = spawn_server().await;
    let device = Device::new();
    let owner = signup(&base, &device).await;
    let (parent, invite) = parent_with_invite(&base).await;
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let row = owned_device_row(&conn, &owner);

    assert_key_conflict(redeem(&base, &invite, &device).await);

    assert_eq!(counts(&conn), (2, 1));
    assert_eq!(owned_device_row(&conn, &owner), row);
    let pending = get(&base, &parent, "/families/invites").await;
    assert_eq!(pending.as_array().unwrap().len(), 1, "{pending}");
    assert_eq!(pending[0]["id"], invite["id"]);
    let members = get(&base, &parent, "/families/members").await;
    assert_eq!(members.as_array().unwrap().len(), 1, "{members}");
    assert_eq!(members[0]["is_you"], true);
}

#[tokio::test]
async fn original_owner_can_still_open_a_device_session() {
    let (base, _dir) = spawn_server().await;
    let device = Device::new();
    let owner = signup(&base, &device).await;
    let (parent, invite) = parent_with_invite(&base).await;
    assert_key_conflict(signup_response(&base, &device).await);
    assert_key_conflict(attach(&base, &parent, &device).await);
    assert_key_conflict(redeem(&base, &invite, &device).await);

    let device_id = owner["device_id"].as_str().unwrap();
    let (status, session) = device_session(&base, &device, device_id, Utc::now().timestamp()).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["device_id"], device_id);
    assert_eq!(session["user"]["id"], owner["user"]["id"]);
    let me = get(&base, session["token"].as_str().unwrap(), "/me").await;
    assert_eq!(me["user"]["id"], owner["user"]["id"]);
}
