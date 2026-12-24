//! How an authenticated `/sync` socket treats client frames it cannot act on.

use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn spawn_server() -> String {
    let dir = std::env::temp_dir().join(format!("benito-sync-messages-{}", uuid::Uuid::new_v4()));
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

async fn post(url: &str, token: Option<&str>, body: Value) -> Value {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut builder = Request::builder()
        .method("POST")
        .uri(url)
        .header("content-type", "application/json");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let request = builder
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap();
    let response = client.request(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        status,
        200,
        "POST {url}: {}",
        String::from_utf8_lossy(&bytes)
    );
    serde_json::from_slice(&bytes).unwrap()
}

async fn register(base: &str) -> String {
    let body = post(
        &format!("{base}/auth/register"),
        None,
        json!({"name":"Ada", "email":"ada@example.com", "password":"password123"}),
    )
    .await;
    body["token"].as_str().unwrap().to_string()
}

async fn family(base: &str, token: &str) {
    post(
        &format!("{base}/families"),
        Some(token),
        json!({"name":"Family", "child_name":"Sam", "child_birthdate":"2026-09-01", "child_sex":"M"}),
    )
    .await;
}

async fn connect(base: &str) -> Socket {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(format!("{}/sync", base.replacen("http", "ws", 1))),
    )
    .await
    .expect("connect timeout")
    .expect("connect failed")
    .0
}

/// A socket for a parent in a family, with `hello` already read.
async fn authenticated() -> Socket {
    let base = spawn_server().await;
    let token = register(&base).await;
    family(&base, &token).await;
    let mut ws = connect(&base).await;
    send_text(
        &mut ws,
        &json!({"type":"auth", "payload":{"token":token}}).to_string(),
    )
    .await;
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello", "{hello}");
    ws
}

async fn send_text(ws: &mut Socket, text: &str) {
    ws.send(Message::Text(text.into())).await.unwrap();
}

async fn next_frame(ws: &mut Socket) -> Message {
    tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("frame timeout")
        .expect("socket closed")
        .expect("socket error")
}

fn parse_text(frame: Message) -> Value {
    let Message::Text(text) = frame else {
        panic!("expected text, got {frame:?}");
    };
    serde_json::from_str(&text).expect("JSON frame")
}

async fn next_json(ws: &mut Socket) -> Value {
    parse_text(next_frame(ws).await)
}

async fn assert_error_reply(ws: &mut Socket, text: &str, message: &str) {
    send_text(ws, text).await;
    let error = next_json(ws).await;
    assert_eq!(error["type"], "error", "reply to {text}: {error}");
    assert_eq!(
        error["payload"]["message"], message,
        "reply to {text}: {error}"
    );
}

/// The next frame is the `pong`, so the socket is open and nothing else was queued before it.
async fn assert_ping_gets_pong(ws: &mut Socket) {
    send_text(ws, "ping").await;
    let pong = next_json(ws).await;
    assert_eq!(pong["type"], "pong", "{pong}");
}

#[tokio::test]
async fn sync_non_json_client_message_gets_error_and_stays_open() {
    let mut ws = authenticated().await;
    assert_error_reply(&mut ws, "not json", "client messages must be JSON").await;
    assert_ping_gets_pong(&mut ws).await;
}

#[tokio::test]
async fn sync_client_message_without_type_gets_missing_type_error() {
    let mut ws = authenticated().await;
    for text in ["{}", r#"{"type": 5}"#] {
        assert_error_reply(&mut ws, text, "missing type").await;
        assert_ping_gets_pong(&mut ws).await;
    }
}

#[tokio::test]
async fn sync_unknown_client_message_type_is_ignored() {
    let mut ws = authenticated().await;
    send_text(&mut ws, r#"{"type":"something_else"}"#).await;
    assert_ping_gets_pong(&mut ws).await;
}

#[tokio::test]
async fn sync_repeat_auth_frame_is_ignored() {
    let mut ws = authenticated().await;
    send_text(&mut ws, r#"{"type":"auth","payload":{"token":"whatever"}}"#).await;
    assert_ping_gets_pong(&mut ws).await;
}

#[tokio::test]
async fn sync_websocket_ping_frame_gets_pong() {
    let mut ws = authenticated().await;
    let expected = Message::Pong(b"benito".to_vec());
    ws.send(Message::Ping(b"benito".to_vec())).await.unwrap();
    assert_eq!(next_frame(&mut ws).await, expected);

    // The WebSocket library and the sync handler may each answer the same Ping.
    send_text(&mut ws, "ping").await;
    let mut frame = next_frame(&mut ws).await;
    if frame == expected {
        frame = next_frame(&mut ws).await;
    }
    let pong = parse_text(frame);
    assert_eq!(pong["type"], "pong", "{pong}");
}
