//! Integration: `/sync` fanout for timer pause, resume and start adjustment.
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-sync-timer-{}", uuid::Uuid::new_v4()));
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

/// Registers a parent and returns the session token.
async fn register(base: &str, name: &str) -> String {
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
    body["token"].as_str().unwrap().to_string()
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

async fn assert_silent(ws: &mut Socket, who: &str) {
    if let Ok(frame) = tokio::time::timeout(Duration::from_secs(1), ws.next()).await {
        panic!("{who} received a frame or disconnected: {frame:?}");
    }
}

/// Ada and Bob are parents in one family; Olive is a parent in another. All three are
/// connected, and Ada has started a `sleep` timer whose frames are already drained.
struct RunningSleep {
    base: String,
    ada_token: String,
    ada: Socket,
    bob: Socket,
    olive: Socket,
    child_id: Value,
    timer: Value,
}

impl RunningSleep {
    async fn new() -> Self {
        let (base, _dir) = spawn_server().await;
        let ada_token = register(&base, "Ada").await;
        let bob_token = register(&base, "Bob").await;
        let olive_token = register(&base, "Olive").await;
        let created = family(&base, &ada_token).await;
        family(&base, &olive_token).await;
        ok_json(
            &base,
            "POST",
            "/families/join",
            Some(&bob_token),
            Some(json!({"invite_code": created["family"]["invite_code"]})),
            &[],
        )
        .await;
        let ada = authenticated(&base, &ada_token, "ada-phone").await;
        let bob = authenticated(&base, &bob_token, "bob-phone").await;
        let olive = authenticated(&base, &olive_token, "olive-phone").await;
        let child_id = created["child"]["id"].clone();
        assert!(child_id.is_string(), "{created}");
        let timer = ok_json(
            &base,
            "POST",
            "/timers",
            Some(&ada_token),
            Some(json!({"child_id": child_id, "kind": "sleep"})),
            &[],
        )
        .await;
        let mut sleep = Self {
            base,
            ada_token,
            ada,
            bob,
            olive,
            child_id,
            timer,
        };
        let started = sleep.timer.clone();
        sleep.assert_fanout(&started, None).await;
        sleep
    }

    /// `/timers/{id}` followed by `action` (empty, `/pause` or `/resume`).
    fn path(&self, action: &str) -> String {
        format!("/timers/{}{action}", self.timer["id"].as_str().unwrap())
    }

    /// Ada changes the timer; returns the response body.
    async fn change(
        &self,
        method: &str,
        action: &str,
        body: Option<Value>,
        extra_headers: &[(&str, &str)],
    ) -> Value {
        ok_json(
            &self.base,
            method,
            &self.path(action),
            Some(&self.ada_token),
            body,
            extra_headers,
        )
        .await
    }

    /// Both parents receive `timer.upsert` carrying the timer the request returned, then
    /// `state` `refetch` for its child. Returns Bob's `timer.upsert` payload.
    async fn assert_fanout(&mut self, response: &Value, client_id: Option<&str>) -> Value {
        let client_id = json!(client_id);
        let mut payload = Value::Null;
        for ws in [&mut self.ada, &mut self.bob] {
            let upsert = next_json(ws).await;
            assert_eq!(upsert["type"], "timer.upsert", "{upsert}");
            assert_eq!(upsert["payload"]["id"], self.timer["id"], "{upsert}");
            assert_eq!(&upsert["payload"], response, "{upsert}");
            assert_eq!(upsert["client_id"], client_id, "{upsert}");
            let refetch = next_json(ws).await;
            assert_eq!(refetch["type"], "state", "{refetch}");
            assert_eq!(refetch["payload"]["action"], "refetch", "{refetch}");
            assert_eq!(refetch["payload"]["child_id"], self.child_id, "{refetch}");
            assert_eq!(refetch["client_id"], client_id, "{refetch}");
            payload = upsert["payload"].clone();
        }
        payload
    }

    /// No socket has another frame. Olive's is never drained, so this covers her whole test.
    async fn assert_no_more_frames(&mut self) {
        tokio::join!(
            assert_silent(&mut self.ada, "ada"),
            assert_silent(&mut self.bob, "bob"),
            assert_silent(&mut self.olive, "other family"),
        );
    }
}

#[tokio::test]
async fn sync_timer_pause_fans_out_upsert_then_refetch() {
    let mut sleep = RunningSleep::new().await;
    let response = sleep
        .change("POST", "/pause", None, &[("X-Client-Id", "ada-phone")])
        .await;
    let timer = sleep.assert_fanout(&response, Some("ada-phone")).await;
    assert_eq!(timer["state"], "paused", "{timer}");
    assert!(timer["paused_at"].is_string(), "{timer}");
    sleep.assert_no_more_frames().await;
}

#[tokio::test]
async fn sync_timer_resume_fans_out_upsert_then_refetch() {
    let mut sleep = RunningSleep::new().await;
    let paused = sleep.change("POST", "/pause", None, &[]).await;
    sleep.assert_fanout(&paused, None).await;
    let response = sleep.change("POST", "/resume", None, &[]).await;
    let timer = sleep.assert_fanout(&response, None).await;
    assert_eq!(timer["state"], "running", "{timer}");
    assert_eq!(timer.get("paused_at"), Some(&Value::Null), "{timer}");
    sleep.assert_no_more_frames().await;
}

#[tokio::test]
async fn sync_timer_adjust_fans_out_upsert_then_refetch() {
    let mut sleep = RunningSleep::new().await;
    let started_at = Utc::now() - chrono::Duration::minutes(10);
    let response = sleep
        .change(
            "PATCH",
            "",
            Some(json!({"started_at": started_at.to_rfc3339()})),
            &[],
        )
        .await;
    let timer = sleep.assert_fanout(&response, None).await;
    let received: DateTime<Utc> = timer["started_at"].as_str().unwrap().parse().unwrap();
    assert_eq!(received, started_at, "{timer}");
    assert_eq!(timer["state"], "running", "{timer}");
    sleep.assert_no_more_frames().await;
}

#[tokio::test]
async fn sync_rejected_timer_pause_is_not_broadcast() {
    let mut sleep = RunningSleep::new().await;
    let paused = sleep.change("POST", "/pause", None, &[]).await;
    sleep.assert_fanout(&paused, None).await;
    let (status, body) = http_json(
        "POST",
        &format!("{}{}", sleep.base, sleep.path("/pause")),
        Some(&sleep.ada_token),
        None,
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 409, "{body}");
    sleep.assert_no_more_frames().await;
}
