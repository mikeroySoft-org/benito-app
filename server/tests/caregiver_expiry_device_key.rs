//! Integration: when caregiver access expires, the caregiver's device key stops working too.
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::Bytes;
use chrono::Utc;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-cgexpiry-{}", uuid::Uuid::new_v4()));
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

async fn get(base: &str, path: &str, token: &str) -> (u16, Value) {
    http_json("GET", &format!("{base}{path}"), Some(token), None)
        .await
        .unwrap()
}

/// Registers a parent with a password and creates a family; returns the session token.
async fn parent_with_family(base: &str) -> String {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({ "name": "Parent", "email": "a@example.com", "password": "password123" })),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    let token = body["token"].as_str().unwrap().to_string();
    let (status, body) = http_json(
        "POST",
        &format!("{base}/families"),
        Some(&token),
        Some(json!({ "name": "Family", "child_name": "Baby" })),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
    token
}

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

struct Caregiver {
    device: Device,
    device_id: String,
    user_id: String,
    /// Session issued when the invite was redeemed.
    redeem_token: String,
    /// Session opened with the device key while access was still live.
    device_token: String,
}

impl Caregiver {
    /// Redeems a caregiver invite, then opens one device session. That success shows the key and
    /// signature are good, so a 401 after expiry can only come from the expiry.
    async fn join(base: &str, parent: &str, name: &str) -> Self {
        let (status, invite) = http_json(
            "POST",
            &format!("{base}/families/invites"),
            Some(parent),
            Some(json!({ "role": "caregiver", "access_hours": 4 })),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{invite}");
        let device = Device::new();
        let (status, joined) = http_json(
            "POST",
            &format!("{base}/invites/redeem"),
            None,
            Some(json!({
                "invite_id": invite["id"],
                "secret": invite["secret"],
                "name": name,
                "public_key": device.public_key(),
                "device_name": format!("{name}'s iPhone"),
                "model": "iPhone17,1",
            })),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{joined}");
        let mut caregiver = Self {
            device,
            device_id: joined["device_id"].as_str().unwrap().to_string(),
            user_id: joined["user"]["id"].as_str().unwrap().to_string(),
            redeem_token: joined["token"].as_str().unwrap().to_string(),
            device_token: String::new(),
        };
        // Backdated within the allowed skew, so later timestamps are never replays.
        let (status, body) = caregiver
            .device_session(base, Utc::now().timestamp() - 30)
            .await;
        assert_eq!(status, 200, "{body}");
        caregiver.device_token = body["token"].as_str().unwrap().to_string();
        caregiver
    }

    async fn device_session(&self, base: &str, ts: i64) -> (u16, Value) {
        http_json(
            "POST",
            &format!("{base}/auth/device/session"),
            None,
            Some(json!({
                "device_id": self.device_id,
                "timestamp": ts,
                "signature": self.device.sign(&self.device_id, ts),
            })),
        )
        .await
        .unwrap()
    }

    async fn assert_device_session_rejected(&self, base: &str, ts: i64) {
        let (status, body) = self.device_session(base, ts).await;
        assert_eq!(status, 401, "{body}");
        assert!(body.get("token").is_none(), "{body}");
    }

    /// Fast-forward: ends this caregiver's access window directly in the DB.
    fn expire(&self, dir: &Path) {
        let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
        let changed = conn
            .execute(
                "UPDATE family_members SET expires_at = ?1 WHERE user_id = ?2",
                [
                    (Utc::now() - chrono::Duration::minutes(1)).to_rfc3339(),
                    self.user_id.clone(),
                ],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }
}

#[tokio::test]
async fn expired_caregiver_device_session_is_rejected() {
    let (base, dir) = spawn_server().await;
    let parent = parent_with_family(&base).await;
    let sitter = Caregiver::join(&base, &parent, "Sitter").await;

    sitter.expire(&dir);
    assert_eq!(get(&base, "/me", &sitter.redeem_token).await.0, 401);
    sitter
        .assert_device_session_rejected(&base, Utc::now().timestamp())
        .await;
}

#[tokio::test]
async fn expired_caregiver_is_not_restored_to_the_family() {
    let (base, dir) = spawn_server().await;
    let parent = parent_with_family(&base).await;
    let sitter = Caregiver::join(&base, &parent, "Sitter").await;
    let tokens = [&sitter.redeem_token, &sitter.device_token];
    for token in tokens {
        assert_eq!(get(&base, "/children", token).await.0, 200);
    }

    sitter.expire(&dir);
    assert_eq!(get(&base, "/me", &sitter.redeem_token).await.0, 401);
    sitter
        .assert_device_session_rejected(&base, Utc::now().timestamp())
        .await;

    let (status, members) = get(&base, "/families/members", &parent).await;
    assert_eq!(status, 200, "{members}");
    let members = members.as_array().unwrap();
    assert_eq!(members.len(), 1, "{members:?}");
    assert_ne!(members[0]["user_id"], sitter.user_id.as_str());
    for token in tokens {
        assert_eq!(get(&base, "/children", token).await.0, 401);
    }
}

#[tokio::test]
async fn device_session_after_expiry_without_prior_me_is_rejected() {
    let (base, dir) = spawn_server().await;
    let parent = parent_with_family(&base).await;
    let first = Caregiver::join(&base, &parent, "First").await;
    let second = Caregiver::join(&base, &parent, "Second").await;

    second.expire(&dir);
    let ts = Utc::now().timestamp();
    second.assert_device_session_rejected(&base, ts).await;
    // The first attempt removed the membership, so only the revoked key stops a retry.
    second.assert_device_session_rejected(&base, ts + 1).await;
    assert_eq!(get(&base, "/me", &second.redeem_token).await.0, 401);

    // The other caregiver's access is untouched.
    assert_eq!(get(&base, "/me", &first.redeem_token).await.0, 200);
}

#[tokio::test]
async fn parent_session_still_works_after_caregiver_expiry() {
    let (base, dir) = spawn_server().await;
    let parent = parent_with_family(&base).await;
    let sitter = Caregiver::join(&base, &parent, "Sitter").await;

    sitter.expire(&dir);
    assert_eq!(get(&base, "/me", &sitter.redeem_token).await.0, 401);
    sitter
        .assert_device_session_rejected(&base, Utc::now().timestamp())
        .await;

    let (status, body) = get(&base, "/me", &parent).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["role"], "parent");
}
