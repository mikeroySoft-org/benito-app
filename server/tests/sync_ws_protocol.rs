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
    let dir = std::env::temp_dir().join(format!("benito-sync-{}", uuid::Uuid::new_v4()));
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

async fn register(base: &str, name: &str, email: &str) -> String {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({ "name": name, "email": email, "password": "password123" })),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    body["token"].as_str().unwrap().to_string()
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(base: &str, suffix: &str) -> Socket {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio_tungstenite::connect_async(format!(
            "{}/sync{suffix}",
            base.replacen("http", "ws", 1)
        )),
    )
    .await
    .expect("connect timeout")
    .expect("connect failed")
    .0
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

async fn rejects(base: &str, auth: Value, message: &str) {
    let mut ws = connect(base, "").await;
    ws.send(Message::Text(auth.to_string())).await.unwrap();
    let error = next_json(&mut ws).await;
    assert_error(&error, message);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(Message::Text(text))) => {
                    assert_error(&serde_json::from_str(&text).unwrap(), message);
                }
                other => panic!("expected closure or matching error, got {other:?}"),
            }
        }
    })
    .await
    .expect("close timeout");
}

fn assert_error(error: &Value, message: &str) {
    assert_eq!(error["type"], "error", "{error}");
    assert!(
        error["payload"]["message"]
            .as_str()
            .unwrap()
            .contains(message),
        "{error}"
    );
}

async fn family(base: &str, token: &str) -> Value {
    let (status, body) = http_json(
        "POST", &format!("{base}/families"), Some(token),
        Some(json!({"name":"Family", "child_name":"Sam", "child_birthdate":"2026-09-01", "child_sex":"M"})), &[],
    ).await.unwrap();
    assert_eq!(status, 200, "create family: {body}");
    body
}

async fn authenticated(base: &str, token: &str) -> (Socket, Value) {
    let mut ws = connect(base, "").await;
    ws.send(Message::Text(
        json!({"type":"auth", "payload":{"token":token, "client_id":"ada-phone"}}).to_string(),
    ))
    .await
    .unwrap();
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello", "{hello}");
    (ws, hello)
}

#[tokio::test]
async fn ws_rejects_bad_token() {
    let (base, _dir) = spawn_server().await;
    rejects(
        &base,
        json!({"type":"auth", "payload":{"token":"not-a-real-token"}}),
        "invalid or expired session",
    )
    .await;
}

#[tokio::test]
async fn ws_first_message_must_be_auth() {
    let (base, _dir) = spawn_server().await;
    rejects(
        &base,
        json!({"type":"ping"}),
        "first message must be type=auth",
    )
    .await;
}

#[tokio::test]
async fn ws_auth_requires_token_field() {
    let (base, _dir) = spawn_server().await;
    rejects(
        &base,
        json!({"type":"auth", "payload":{}}),
        "auth.payload.token required",
    )
    .await;
}

#[tokio::test]
async fn ws_requires_family() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "Ada", "ada@example.com").await;
    rejects(
        &base,
        json!({"type":"auth", "payload":{"token":token}}),
        "join or create a family",
    )
    .await;
}

#[tokio::test]
async fn ws_query_token_skips_auth_frame() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "Ada", "ada@example.com").await;
    let created = family(&base, &token).await;
    let mut ws = connect(&base, &format!("?token={token}")).await;
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert!(!hello["payload"]["client_id"].as_str().unwrap().is_empty());
    assert_eq!(hello["payload"]["family_id"], created["family"]["id"]);
    assert!(!hello["payload"]["user_id"].as_str().unwrap().is_empty());
    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn ws_echoes_client_id() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "Ada", "ada@example.com").await;
    family(&base, &token).await;
    let (mut ws, hello) = authenticated(&base, &token).await;
    assert_eq!(hello["client_id"], "ada-phone");
    assert_eq!(hello["payload"]["client_id"], "ada-phone");
    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn ws_ping_gets_pong() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "Ada", "ada@example.com").await;
    family(&base, &token).await;
    let (mut ws, hello) = authenticated(&base, &token).await;
    for ping in ["ping", r#"{"type":"ping"}"#] {
        ws.send(Message::Text(ping.into())).await.unwrap();
        let pong = next_json(&mut ws).await;
        assert_eq!(pong["type"], "pong");
        assert_eq!(pong["client_id"], hello["client_id"]);
    }
    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn ws_refetch_state_is_echoed() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "Ada", "ada@example.com").await;
    family(&base, &token).await;
    let (mut ws, _) = authenticated(&base, &token).await;
    ws.send(Message::Text(
        json!({"type":"refetch_state", "payload":{"child_id":"abc"}}).to_string(),
    ))
    .await
    .unwrap();
    let state = next_json(&mut ws).await;
    assert_eq!(state["type"], "state");
    assert_eq!(state["payload"]["action"], "refetch");
    assert_eq!(state["payload"]["child_id"], "abc");
    ws.close(None).await.unwrap();
}

#[tokio::test]
async fn ws_fanout_stays_in_family() {
    let (base, _dir) = spawn_server().await;
    let token_a = register(&base, "Ada", "ada@example.com").await;
    let token_b = register(&base, "Bob", "bob@example.com").await;
    let family_a = family(&base, &token_a).await;
    family(&base, &token_b).await;
    let (mut ws_a, _) = authenticated(&base, &token_a).await;
    let (mut ws_b, _) = authenticated(&base, &token_b).await;
    let (status, event) = http_json(
        "POST",
        &format!("{base}/events"),
        Some(&token_a),
        Some(json!({"child_id":family_a["child"]["id"], "type":"diaper", "subtype":"wet"})),
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "create event: {event}");
    let received = next_json(&mut ws_a).await;
    assert_eq!(received["type"], "event.upsert");
    assert_eq!(received["payload"]["id"], event["id"]);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), ws_b.next())
            .await
            .is_err(),
        "other family received a frame or disconnected"
    );
    ws_a.close(None).await.unwrap();
    ws_b.close(None).await.unwrap();
}
