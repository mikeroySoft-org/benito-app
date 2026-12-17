use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "benito-timer-stop-idempotent-{}",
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

async fn parent_with_child(base: &str, email: &str) -> (String, String) {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({"name": "Parent", "email": email, "password": "password123"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    let token = body["token"].as_str().unwrap().to_owned();
    let (status, family) = post(
        base,
        &token,
        "/families",
        json!({"name": "Family", "child_name": "Sam"}),
    )
    .await;
    assert_eq!(status, 200, "create family: {family}");
    (token, family["child"]["id"].as_str().unwrap().to_owned())
}

async fn post(base: &str, token: &str, path: &str, body: Value) -> (u16, Value) {
    http_json("POST", &format!("{base}{path}"), Some(token), Some(body))
        .await
        .unwrap()
}

async fn start_timer(base: &str, token: &str, child_id: &str, kind: &str) -> Value {
    let (status, timer) = post(
        base,
        token,
        "/timers",
        json!({"child_id": child_id, "kind": kind, "side": "L"}),
    )
    .await;
    assert_eq!(status, 200, "start: {timer}");
    timer
}

async fn stop(base: &str, token: &str, timer: &Value) -> Value {
    let path = format!("/timers/{}/stop", timer["id"].as_str().unwrap());
    let (status, stopped) = post(base, token, &path, json!({})).await;
    assert_eq!(status, 200, "stop: {stopped}");
    assert_eq!(stopped["state"], "stopped");
    assert!(stopped["stopped_at"].is_string(), "{stopped}");
    stopped
}

fn assert_unchanged(first: &Value, second: &Value) {
    for field in ["stopped_at", "started_at", "paused_seconds"] {
        assert_eq!(second[field], first[field], "{field}: {second}");
    }
}

async fn assert_one_event(base: &str, token: &str, child_id: &str, timer: &Value) {
    let (status, events) = http_json(
        "GET",
        &format!("{base}/events?child_id={child_id}"),
        Some(token),
        None,
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "events: {events}");
    let events = events.as_array().unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["type"], timer["kind"]);
    assert_eq!(events[0]["started_at"], timer["started_at"]);
}

#[tokio::test]
async fn second_stop_returns_the_stopped_timer() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let timer = start_timer(&base, &token, &child_id, "sleep").await;
    let first = stop(&base, &token, &timer).await;
    let second = stop(&base, &token, &timer).await;
    assert_unchanged(&first, &second);
}

#[tokio::test]
async fn second_stop_does_not_duplicate_event() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let timer = start_timer(&base, &token, &child_id, "sleep").await;
    stop(&base, &token, &timer).await;
    stop(&base, &token, &timer).await;
    assert_one_event(&base, &token, &child_id, &timer).await;
}

#[tokio::test]
async fn second_stop_after_paused_stop_is_unchanged() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let timer = start_timer(&base, &token, &child_id, "sleep").await;
    let path = format!("/timers/{}/pause", timer["id"].as_str().unwrap());
    let (status, paused) = post(&base, &token, &path, json!({})).await;
    assert_eq!(status, 200, "pause: {paused}");
    assert_eq!(paused["state"], "paused");
    let first = stop(&base, &token, &timer).await;
    let second = stop(&base, &token, &timer).await;
    assert_unchanged(&first, &second);
    assert_one_event(&base, &token, &child_id, &timer).await;
}

#[tokio::test]
async fn second_stop_of_nursing_timer_does_not_duplicate_event() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let timer = start_timer(&base, &token, &child_id, "feed_breast").await;
    assert_eq!(timer["side"], "L");
    let first = stop(&base, &token, &timer).await;
    let second = stop(&base, &token, &timer).await;
    assert_unchanged(&first, &second);
    assert_one_event(&base, &token, &child_id, &timer).await;
}

#[tokio::test]
async fn second_stop_is_family_scoped() {
    let (base, _dir) = spawn_server().await;
    let (owner, child_id) = parent_with_child(&base, "owner@example.com").await;
    let (other, _other_child) = parent_with_child(&base, "other@example.com").await;
    let timer = start_timer(&base, &owner, &child_id, "sleep").await;
    let first = stop(&base, &owner, &timer).await;
    let path = format!("/timers/{}/stop", timer["id"].as_str().unwrap());
    let (status, body) = post(&base, &other, &path, json!({})).await;
    assert_eq!(status, 401, "foreign stop: {body}");
    let second = stop(&base, &owner, &timer).await;
    assert_unchanged(&first, &second);
    assert_one_event(&base, &owner, &child_id, &timer).await;
}
