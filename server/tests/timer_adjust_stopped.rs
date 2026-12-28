//! Integration: `PATCH /timers/{id}` rejects a stopped timer without moving its start or
//! broadcasting.
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn spawn_server() -> String {
    let dir = std::env::temp_dir().join(format!("benito-adjust-stopped-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let state = benito_server::app_state(db_path.to_str().unwrap(), "test-secret").unwrap();
    let app = benito_server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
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

/// `POST` that must succeed; returns the response body.
async fn post(base: &str, token: Option<&str>, path: &str, body: Value) -> Value {
    let (status, body) = http_json("POST", &format!("{base}{path}"), token, Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "POST {path}: {body}");
    body
}

async fn register(base: &str, email: &str) -> String {
    let body = post(
        base,
        None,
        "/auth/register",
        json!({ "name": "Parent", "email": email, "password": "password123" }),
    )
    .await;
    body["token"].as_str().unwrap().to_string()
}

async fn create_family(base: &str, token: &str) -> Value {
    post(
        base,
        Some(token),
        "/families",
        json!({ "name": "F", "child_name": "Sam" }),
    )
    .await
}

async fn start_sleep(base: &str, token: &str, child_id: &Value) -> Value {
    post(
        base,
        Some(token),
        "/timers",
        json!({ "child_id": child_id, "kind": "sleep" }),
    )
    .await
}

/// Stops the timer. On a stopped timer this is idempotent and returns the stored row.
async fn stop(base: &str, token: &str, timer: &Value) -> Value {
    let path = format!("/timers/{}/stop", timer["id"].as_str().unwrap());
    let stopped = post(base, Some(token), &path, json!({})).await;
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    stopped
}

/// `PATCH /timers/{id}` moving the start to 10 minutes ago, valid for an active timer.
async fn adjust(base: &str, token: &str, timer: &Value) -> (u16, Value) {
    let started_at = Utc::now() - chrono::Duration::minutes(10);
    http_json(
        "PATCH",
        &format!("{base}/timers/{}", timer["id"].as_str().unwrap()),
        Some(token),
        Some(json!({ "started_at": started_at.to_rfc3339() })),
    )
    .await
    .unwrap()
}

/// A server with one parent whose `sleep` timer has been stopped.
struct StoppedSleep {
    base: String,
    token: String,
    child_id: Value,
    timer: Value,
}

impl StoppedSleep {
    async fn new() -> Self {
        let base = spawn_server().await;
        let token = register(&base, "a@example.com").await;
        let child_id = create_family(&base, &token).await["child"]["id"].clone();
        let started = start_sleep(&base, &token, &child_id).await;
        let timer = stop(&base, &token, &started).await;
        assert_eq!(timer["started_at"], started["started_at"], "{timer}");
        Self {
            base,
            token,
            child_id,
            timer,
        }
    }

    /// The stored timer, read back through a second stop, is exactly as the first stop left it.
    async fn assert_timer_unchanged(&self) {
        let stored = stop(&self.base, &self.token, &self.timer).await;
        assert_eq!(stored, self.timer);
    }
}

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
        json!({ "type": "auth", "payload": { "token": token, "client_id": client_id } })
            .to_string(),
    ))
    .await
    .unwrap();
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello", "{hello}");
    ws
}

async fn assert_silent(ws: &mut Socket, who: &str) {
    if let Ok(frame) = tokio::time::timeout(Duration::from_secs(1), ws.next()).await {
        panic!("{who} received a frame or disconnected: {frame:?}");
    }
}

#[tokio::test]
async fn adjust_stopped_timer_conflicts() {
    let sleep = StoppedSleep::new().await;
    let (status, body) = adjust(&sleep.base, &sleep.token, &sleep.timer).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "timer is not active", "{body}");
}

#[tokio::test]
async fn adjust_stopped_timer_leaves_start_unchanged() {
    let sleep = StoppedSleep::new().await;
    let (status, body) = adjust(&sleep.base, &sleep.token, &sleep.timer).await;
    assert_eq!(status, 409, "{body}");
    sleep.assert_timer_unchanged().await;

    let child_id = sleep.child_id.as_str().unwrap();
    let (status, events) = http_json(
        "GET",
        &format!("{}/events?child_id={child_id}", sleep.base),
        Some(&sleep.token),
        None,
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{events}");
    let events = events.as_array().unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["type"], "sleep", "{events:?}");
    assert_eq!(
        events[0]["started_at"], sleep.timer["started_at"],
        "{events:?}"
    );
}

#[tokio::test]
async fn rejected_adjust_of_stopped_timer_is_not_broadcast() {
    let base = spawn_server().await;
    let token_a = register(&base, "a@example.com").await;
    let token_b = register(&base, "b@example.com").await;
    let family = create_family(&base, &token_a).await;
    post(
        &base,
        Some(&token_b),
        "/families/join",
        json!({ "invite_code": family["family"]["invite_code"] }),
    )
    .await;
    let started = start_sleep(&base, &token_a, &family["child"]["id"]).await;

    // Connected after the start, so the stop's frames are the only ones to drain.
    let mut ws_a = authenticated(&base, &token_a, "a-phone").await;
    let mut ws_b = authenticated(&base, &token_b, "b-phone").await;
    let timer = stop(&base, &token_a, &started).await;
    for ws in [&mut ws_a, &mut ws_b] {
        for expected in ["timer.stop", "state", "event.upsert", "state"] {
            let frame = next_json(ws).await;
            assert_eq!(frame["type"], expected, "{frame}");
        }
    }

    let (status, body) = adjust(&base, &token_a, &timer).await;
    assert_eq!(status, 409, "{body}");
    tokio::join!(
        assert_silent(&mut ws_a, "parent A"),
        assert_silent(&mut ws_b, "parent B"),
    );
}

#[tokio::test]
async fn adjust_stopped_timer_is_family_scoped() {
    let sleep = StoppedSleep::new().await;
    let other = register(&sleep.base, "other@example.com").await;
    create_family(&sleep.base, &other).await;
    let (status, body) = adjust(&sleep.base, &other, &sleep.timer).await;
    assert_eq!(status, 401, "{body}");
    sleep.assert_timer_unchanged().await;
}
