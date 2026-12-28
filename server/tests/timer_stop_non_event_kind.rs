//! Integration: stopping a timer kind that does not auto-log creates no event.
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "benito-timer-stop-non-event-{}",
        uuid::Uuid::new_v4()
    ));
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

async fn post(base: &str, token: &str, path: &str, body: Value) -> Value {
    let (status, body) = http_json(
        "POST",
        &format!("{base}{path}"),
        Some(token),
        Some(body),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "POST {path}: {body}");
    body
}

/// Registers a parent and returns the session token.
async fn register(base: &str, email: &str) -> String {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({"name": "Parent", "email": email, "password": "password123"})),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    body["token"].as_str().unwrap().to_owned()
}

async fn family(base: &str, token: &str) -> Value {
    post(
        base,
        token,
        "/families",
        json!({"name": "Family", "child_name": "Sam"}),
    )
    .await
}

async fn parent_with_child(base: &str) -> (String, String) {
    let token = register(base, "parent@example.com").await;
    let created = family(base, &token).await;
    (token, created["child"]["id"].as_str().unwrap().to_owned())
}

async fn start_timer(base: &str, token: &str, child_id: &str, kind: &str) -> Value {
    post(
        base,
        token,
        "/timers",
        json!({"child_id": child_id, "kind": kind}),
    )
    .await
}

async fn stop(base: &str, token: &str, timer: &Value, extra_headers: &[(&str, &str)]) -> Value {
    let (status, stopped) = http_json(
        "POST",
        &format!("{base}/timers/{}/stop", timer["id"].as_str().unwrap()),
        Some(token),
        Some(json!({})),
        extra_headers,
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "stop: {stopped}");
    assert_eq!(stopped["id"], timer["id"], "{stopped}");
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert!(stopped["stopped_at"].is_string(), "{stopped}");
    stopped
}

async fn assert_no_events(base: &str, token: &str, child_id: &str) {
    let (status, events) = http_json(
        "GET",
        &format!("{base}/events?child_id={child_id}"),
        Some(token),
        None,
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "events: {events}");
    assert_eq!(events, json!([]));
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

#[tokio::test]
async fn stop_pump_timer_creates_no_event() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base).await;
    let timer = start_timer(&base, &token, &child_id, "pump").await;
    stop(&base, &token, &timer, &[]).await;
    assert_no_events(&base, &token, &child_id).await;
}

#[tokio::test]
async fn stop_normalizes_non_event_kind_and_creates_no_event() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base).await;
    let timer = start_timer(&base, &token, &child_id, " Pump ").await;
    assert_eq!(timer["kind"], "pump", "{timer}");
    let stopped = stop(&base, &token, &timer, &[]).await;
    assert_eq!(stopped["kind"], "pump", "{stopped}");
    assert_no_events(&base, &token, &child_id).await;
}

#[tokio::test]
async fn second_stop_of_pump_timer_creates_no_event() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base).await;
    let timer = start_timer(&base, &token, &child_id, "pump").await;
    let first = stop(&base, &token, &timer, &[]).await;
    let second = stop(&base, &token, &timer, &[]).await;
    assert_eq!(second, first);
    assert_no_events(&base, &token, &child_id).await;
}

#[tokio::test]
async fn stop_pump_timer_fans_out_timer_stop_without_event_upsert() {
    let (base, _dir) = spawn_server().await;
    let ada_token = register(&base, "ada@example.com").await;
    let bob_token = register(&base, "bob@example.com").await;
    let olive_token = register(&base, "olive@example.com").await;
    let created = family(&base, &ada_token).await;
    family(&base, &olive_token).await;
    post(
        &base,
        &bob_token,
        "/families/join",
        json!({"invite_code": created["family"]["invite_code"]}),
    )
    .await;
    let child_id = created["child"]["id"].as_str().unwrap();
    // Started before anyone connects, so the sockets only see frames from the stop.
    let timer = start_timer(&base, &ada_token, child_id, "pump").await;
    let mut ada = authenticated(&base, &ada_token, "ada-phone").await;
    let mut bob = authenticated(&base, &bob_token, "bob-phone").await;
    let mut olive = authenticated(&base, &olive_token, "olive-phone").await;

    stop(&base, &ada_token, &timer, &[("X-Client-Id", "ada-phone")]).await;

    for ws in [&mut ada, &mut bob] {
        let stopped = next_json(ws).await;
        assert_eq!(stopped["type"], "timer.stop", "{stopped}");
        assert_eq!(stopped["payload"]["id"], timer["id"], "{stopped}");
        assert_eq!(stopped["payload"]["state"], "stopped", "{stopped}");
        assert_eq!(stopped["client_id"], "ada-phone", "{stopped}");
        let refetch = next_json(ws).await;
        assert_eq!(refetch["type"], "state", "{refetch}");
        assert_eq!(refetch["payload"]["action"], "refetch", "{refetch}");
        assert_eq!(refetch["payload"]["child_id"], child_id, "{refetch}");
    }
    // Any further frame fails, `event.upsert` included.
    tokio::join!(
        assert_silent(&mut ada, "ada"),
        assert_silent(&mut bob, "bob"),
        assert_silent(&mut olive, "other family"),
    );
    assert_no_events(&base, &ada_token, child_id).await;
}
