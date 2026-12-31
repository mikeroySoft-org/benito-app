//! Integration: `/sync` fanout for event delete, event edit, and family `state` actions.
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use p256::ecdsa::SigningKey;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-sync-family-{}", uuid::Uuid::new_v4()));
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
    extra_headers: &[(&str, &str)],
) -> Result<(u16, Value), BoxError> {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut builder = Request::builder().method(method).uri(url);
    builder = builder.header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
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

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_json(ws: &mut Socket) -> Value {
    let frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("frame timeout")
        .expect("socket closed")
        .expect("socket error");
    let Message::Text(text) = frame else {
        panic!("expected text, got {frame:?}");
    };
    serde_json::from_str(&text).expect("JSON frame")
}

/// Opens an authenticated socket. The server subscribes it before sending `hello`, so every
/// broadcast after this returns reaches it.
async fn authenticated(base: &str, token: &str, client_id: &str) -> Socket {
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(format!("{}/sync", base.replacen("http", "ws", 1))),
    )
    .await
    .expect("connect timeout")
    .expect("connect failed");
    ws.send(Message::Text(
        json!({"type":"auth", "payload":{"token":token, "client_id":client_id}}).to_string(),
    ))
    .await
    .unwrap();
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello", "{hello}");
    ws
}

struct Account {
    token: String,
    user_id: Value,
}

/// Ada and Bob are parents in one family; Olive is a parent in another.
struct Household {
    base: String,
    ada: Account,
    bob: Account,
    olive: Account,
    child_id: Value,
    invite_code: Value,
}

impl Household {
    async fn new() -> Self {
        let (base, _dir) = spawn_server().await;
        let ada = register(&base, "Ada").await;
        let bob = register(&base, "Bob").await;
        let olive = register(&base, "Olive").await;
        let created = family(&base, &ada.token).await;
        family(&base, &olive.token).await;
        let home = Self {
            base,
            ada,
            bob,
            olive,
            child_id: created["child"]["id"].clone(),
            invite_code: created["family"]["invite_code"].clone(),
        };
        home.join(&home.bob).await;
        home
    }

    /// Connects Bob's socket and the outsider's, in that order.
    async fn sockets(&self) -> (Socket, Socket) {
        (
            authenticated(&self.base, &self.bob.token, "bob-phone").await,
            authenticated(&self.base, &self.olive.token, "olive-phone").await,
        )
    }

    async fn call(&self, method: &str, path: &str, by: &Account, body: Option<Value>) -> Value {
        ok_json(&self.base, method, path, Some(&by.token), body, &[]).await
    }

    async fn join(&self, account: &Account) {
        self.call(
            "POST",
            "/families/join",
            account,
            Some(json!({"invite_code": self.invite_code})),
        )
        .await;
    }

    async fn create_diaper(&self) -> Value {
        self.call(
            "POST",
            "/events",
            &self.ada,
            Some(json!({"child_id": self.child_id, "type": "diaper", "subtype": "wet"})),
        )
        .await
    }
}

async fn ok_json(
    base: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    extra_headers: &[(&str, &str)],
) -> Value {
    let (status, body) = http_json(method, &format!("{base}{path}"), token, body, extra_headers)
        .await
        .unwrap();
    assert_eq!(status, 200, "{method} {path}: {body}");
    body
}

async fn register(base: &str, name: &str) -> Account {
    let email = format!("{}@example.com", name.to_lowercase());
    let body = ok_json(
        base,
        "POST",
        "/auth/register",
        None,
        Some(json!({ "name": name, "email": email, "password": "password123" })),
        &[],
    )
    .await;
    assert!(body["user"]["id"].is_string(), "{body}");
    Account {
        token: body["token"].as_str().unwrap().to_string(),
        user_id: body["user"]["id"].clone(),
    }
}

async fn family(base: &str, token: &str) -> Value {
    ok_json(
        base,
        "POST",
        "/families",
        Some(token),
        Some(json!({"name": "Family", "child_name": "Sam"})),
        &[],
    )
    .await
}

fn assert_state(frame: &Value, action: &str, key: &str, value: &Value) {
    assert!(value.is_string(), "expected {key} is missing: {value}");
    assert_eq!(frame["type"], "state", "{frame}");
    assert_eq!(frame["payload"]["action"], action, "{frame}");
    assert_eq!(&frame["payload"][key], value, "{frame}");
}

async fn assert_silent(ws: &mut Socket) {
    assert!(
        tokio::time::timeout(Duration::from_secs(1), ws.next())
            .await
            .is_err(),
        "other family received a frame or disconnected"
    );
}

#[tokio::test]
async fn sync_event_delete_fans_out_then_refetch() {
    let home = Household::new().await;
    let event = home.create_diaper().await;
    let (mut bob, mut outsider) = home.sockets().await;
    ok_json(
        &home.base,
        "DELETE",
        &format!("/events/{}", event["id"].as_str().unwrap()),
        Some(&home.ada.token),
        None,
        &[("X-Client-Id", "ada-phone")],
    )
    .await;
    let deleted = next_json(&mut bob).await;
    assert_eq!(deleted["type"], "event.delete", "{deleted}");
    assert_eq!(deleted["payload"]["id"], event["id"], "{deleted}");
    assert_eq!(deleted["payload"]["child_id"], home.child_id, "{deleted}");
    assert_eq!(deleted["client_id"], "ada-phone", "{deleted}");
    let refetch = next_json(&mut bob).await;
    assert_state(&refetch, "refetch", "child_id", &home.child_id);
    assert_silent(&mut outsider).await;
}

#[tokio::test]
async fn sync_event_patch_fans_out_upsert() {
    let home = Household::new().await;
    let event = home.create_diaper().await;
    let (mut bob, mut outsider) = home.sockets().await;
    home.call(
        "PATCH",
        &format!("/events/{}", event["id"].as_str().unwrap()),
        &home.ada,
        Some(json!({"notes": "changed at grandma's"})),
    )
    .await;
    let upsert = next_json(&mut bob).await;
    assert_eq!(upsert["type"], "event.upsert", "{upsert}");
    assert_eq!(upsert["payload"]["id"], event["id"], "{upsert}");
    assert_eq!(
        upsert["payload"]["notes"], "changed at grandma's",
        "{upsert}"
    );
    assert_silent(&mut outsider).await;
}

#[tokio::test]
async fn sync_child_added_fans_out() {
    let home = Household::new().await;
    let (mut bob, mut outsider) = home.sockets().await;
    let child = home
        .call("POST", "/children", &home.ada, Some(json!({"name": "Max"})))
        .await;
    let frame = next_json(&mut bob).await;
    assert_state(&frame, "child_added", "child_id", &child["id"]);
    assert_silent(&mut outsider).await;
}

#[tokio::test]
async fn sync_member_joined_fans_out() {
    let home = Household::new().await;
    let cleo = register(&home.base, "Cleo").await;
    let (mut bob, mut outsider) = home.sockets().await;
    home.join(&cleo).await;
    let frame = next_json(&mut bob).await;
    assert_state(&frame, "member_joined", "user_id", &cleo.user_id);
    assert_silent(&mut outsider).await;
}

#[tokio::test]
async fn sync_member_left_fans_out() {
    let home = Household::new().await;
    let cleo = register(&home.base, "Cleo").await;
    home.join(&cleo).await;
    let (mut bob, mut outsider) = home.sockets().await;
    home.call("POST", "/families/leave", &cleo, None).await;
    let frame = next_json(&mut bob).await;
    assert_state(&frame, "member_left", "user_id", &cleo.user_id);
    assert_silent(&mut outsider).await;
}

#[tokio::test]
async fn sync_invite_rotated_fans_out() {
    let home = Household::new().await;
    let (mut bob, mut outsider) = home.sockets().await;
    let rotated = home
        .call("POST", "/families/invite/rotate", &home.ada, None)
        .await;
    assert_ne!(rotated["invite_code"], home.invite_code, "{rotated}");
    let frame = next_json(&mut bob).await;
    assert_state(
        &frame,
        "invite_rotated",
        "invite_code",
        &rotated["invite_code"],
    );
    assert_silent(&mut outsider).await;
}

#[tokio::test]
async fn sync_member_removed_fans_out() {
    let home = Household::new().await;
    let invite = home
        .call(
            "POST",
            "/families/invites",
            &home.ada,
            Some(json!({"role": "caregiver"})),
        )
        .await;
    let (mut bob, mut outsider) = home.sockets().await;
    let joined = ok_json(
        &home.base,
        "POST",
        "/invites/redeem",
        None,
        Some(json!({
            "invite_id": invite["id"],
            "secret": invite["secret"],
            "name": "Caregiver",
            "public_key": device_public_key(),
            "device_name": "Caregiver's iPhone",
            "model": "iPhone17,1",
        })),
        &[],
    )
    .await;
    let caregiver_id = &joined["user"]["id"];
    let frame = next_json(&mut bob).await;
    assert_state(&frame, "member_joined", "user_id", caregiver_id);
    assert_eq!(frame["payload"]["role"], "caregiver", "{frame}");

    home.call(
        "DELETE",
        &format!("/families/members/{}", caregiver_id.as_str().unwrap()),
        &home.ada,
        None,
    )
    .await;
    let frame = next_json(&mut bob).await;
    assert_state(&frame, "member_removed", "user_id", caregiver_id);
    assert_silent(&mut outsider).await;
}

fn device_public_key() -> String {
    loop {
        let bytes: [u8; 32] = rand::random();
        if let Ok(key) = SigningKey::from_slice(&bytes) {
            return STANDARD.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        }
    }
}
