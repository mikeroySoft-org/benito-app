//! Frames and query tokens that reach `/sync` before the socket is authenticated.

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
    let dir = std::env::temp_dir().join(format!("benito-sync-pre-auth-{}", uuid::Uuid::new_v4()));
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

async fn post_json(url: &str, token: Option<&str>, body: Value) -> Value {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut request = Request::post(url).header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request.body(Full::new(body.to_string().into())).unwrap();
    let response = client.request(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, 200, "{url}: {}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

async fn register(base: &str) -> String {
    let body = post_json(
        &format!("{base}/auth/register"),
        None,
        json!({"name":"Ada", "email":"ada@example.com", "password":"password123"}),
    )
    .await;
    body["token"].as_str().unwrap().to_string()
}

/// Registers a parent and creates their family; returns the token and family id.
async fn parent_in_family(base: &str) -> (String, Value) {
    let token = register(base).await;
    let created = post_json(
        &format!("{base}/families"),
        Some(&token),
        json!({"name":"Family", "child_name":"Sam", "child_birthdate":"2026-09-01", "child_sex":"M"}),
    )
    .await;
    (token, created["family"]["id"].clone())
}

async fn connect(base: &str, suffix: &str) -> Socket {
    let url = format!("{}/sync{suffix}", base.replacen("http", "ws", 1));
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(url),
    )
    .await
    .expect("connect timeout")
    .expect("connect failed")
    .0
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

/// The next two frames must be the error and the close, so a `hello` fails here.
async fn assert_rejected_and_closed(ws: &mut Socket, message: &str) {
    let error = parse_text(next_frame(ws).await);
    assert_eq!(error["type"], "error", "{error}");
    assert_eq!(error["payload"]["message"], message, "{error}");
    let close = next_frame(ws).await;
    assert!(
        matches!(close, Message::Close(_)),
        "expected close, got {close:?}"
    );
}

async fn send_auth(ws: &mut Socket, token: &str) {
    let auth = json!({"type":"auth", "payload":{"token":token}});
    ws.send(Message::Text(auth.to_string())).await.unwrap();
}

fn assert_hello(frame: Message, family_id: &Value) {
    let hello = parse_text(frame);
    assert_eq!(hello["type"], "hello", "{hello}");
    assert_eq!(&hello["payload"]["family_id"], family_id, "{hello}");
}

#[tokio::test]
async fn sync_pre_auth_non_json_is_rejected_and_closed() {
    let base = spawn_server().await;
    let mut ws = connect(&base, "").await;
    ws.send(Message::Text("not-json".into())).await.unwrap();
    assert_rejected_and_closed(&mut ws, "auth message must be JSON").await;
}

#[tokio::test]
async fn sync_bad_query_token_is_rejected_and_closed() {
    let base = spawn_server().await;
    let mut ws = connect(&base, "?token=not-a-real-token").await;
    assert_rejected_and_closed(&mut ws, "invalid or expired session").await;
}

#[tokio::test]
async fn sync_query_token_without_family_is_rejected() {
    let base = spawn_server().await;
    let token = register(&base).await;
    let mut ws = connect(&base, &format!("?token={token}")).await;
    assert_rejected_and_closed(
        &mut ws,
        "join or create a family before connecting to /sync",
    )
    .await;
}

#[tokio::test]
async fn sync_ping_before_auth_gets_pong_then_auth_succeeds() {
    let base = spawn_server().await;
    let (token, family_id) = parent_in_family(&base).await;
    let mut ws = connect(&base, "").await;
    let pong = Message::Pong(b"benito".to_vec());
    ws.send(Message::Ping(b"benito".to_vec())).await.unwrap();
    assert_eq!(next_frame(&mut ws).await, pong);

    send_auth(&mut ws, &token).await;
    // The WebSocket library and the sync handler may each answer the same Ping.
    let mut frame = next_frame(&mut ws).await;
    if frame == pong {
        frame = next_frame(&mut ws).await;
    }
    assert_hello(frame, &family_id);
}

#[tokio::test]
async fn sync_binary_before_auth_is_ignored_then_auth_succeeds() {
    let base = spawn_server().await;
    let (token, family_id) = parent_in_family(&base).await;
    let mut ws = connect(&base, "").await;
    ws.send(Message::Binary(b"benito".to_vec())).await.unwrap();
    send_auth(&mut ws, &token).await;
    assert_hello(next_frame(&mut ws).await, &family_id);
}
