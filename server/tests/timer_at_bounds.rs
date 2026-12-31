//! Client `at` clock-skew bounds on timer start, pause, resume and stop, and the optional
//! raw body of pause, resume and stop. `at` before the start or pause is in timer_rules.rs.
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const TOO_FAR_AHEAD: &str = "at cannot be more than 5 minutes in the future";
const TOO_OLD: &str = "at cannot be more than 24 hours ago";

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-timer-at-{}", uuid::Uuid::new_v4()));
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

async fn http_raw(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Bytes,
) -> Result<(u16, Value), BoxError> {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut builder = Request::builder().method(method).uri(url);
    builder = builder.header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let req = builder.body(Full::new(body))?;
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

async fn http_json(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<(u16, Value), BoxError> {
    let body = match body {
        Some(v) => Bytes::from(serde_json::to_vec(&v)?),
        None => Bytes::new(),
    };
    http_raw(method, url, token, body).await
}

async fn register(base: &str, email: &str) -> String {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({"name": "Parent", "email": email, "password": "password123"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    body["token"].as_str().unwrap().to_owned()
}

async fn parent_with_child(base: &str, email: &str) -> (String, String) {
    let token = register(base, email).await;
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

async fn post_raw(base: &str, token: &str, path: &str, body: &'static str) -> (u16, Value) {
    http_raw(
        "POST",
        &format!("{base}{path}"),
        Some(token),
        Bytes::from_static(body.as_bytes()),
    )
    .await
    .unwrap()
}

async fn get(base: &str, token: &str, path: &str) -> Value {
    let (status, body) = http_json("GET", &format!("{base}{path}"), Some(token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "GET {path}: {body}");
    body
}

async fn events(base: &str, token: &str, child_id: &str) -> Value {
    get(base, token, &format!("/events?child_id={child_id}")).await
}

/// Starts a `sleep` timer 10 minutes ago and returns its `/timers/{id}` path.
async fn start_sleep(base: &str, token: &str, child_id: &str) -> String {
    let at = Utc::now() - chrono::Duration::minutes(10);
    let (status, timer) = post(
        base,
        token,
        "/timers",
        json!({"child_id": child_id, "kind": "sleep", "at": at.to_rfc3339()}),
    )
    .await;
    assert_eq!(status, 200, "start: {timer}");
    format!("/timers/{}", timer["id"].as_str().unwrap())
}

/// Posts a valid empty JSON body and checks the resulting state.
async fn transition(base: &str, token: &str, path: &str, action: &str, state: &str) {
    let (status, body) = post(base, token, &format!("{path}/{action}"), json!({})).await;
    assert_eq!(status, 200, "{action} setup: {body}");
    assert_eq!(body["state"], state, "{action} setup: {body}");
}

fn skewed_ats() -> [(DateTime<Utc>, &'static str); 2] {
    let now = Utc::now();
    [
        (now + chrono::Duration::minutes(10), TOO_FAR_AHEAD),
        (now - chrono::Duration::hours(25), TOO_OLD),
    ]
}

fn assert_bad_request(status: u16, body: &Value, message: &str, context: &str) {
    assert_eq!(status, 400, "{context}: {body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains(message), "{context}: {body}");
}

async fn assert_start_rejected(at: DateTime<Utc>, message: &str) {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    start_sleep(&base, &token, &child_id).await;
    let before = get(&base, &token, "/timers").await;
    let (status, body) = post(
        &base,
        &token,
        "/timers",
        json!({"child_id": child_id, "kind": "sleep", "at": at.to_rfc3339()}),
    )
    .await;
    assert_bad_request(status, &body, message, "start");
    assert_eq!(get(&base, &token, "/timers").await, before);
}

/// Both skewed `at` values are 400 and leave the active timer in `state`, unchanged.
async fn assert_skew_rejected(base: &str, token: &str, path: &str, action: &str, state: &str) {
    let before = get(base, token, "/timers").await;
    assert_eq!(before[0]["state"], state, "before {action}: {before}");
    for (at, message) in skewed_ats() {
        let (status, body) = post(
            base,
            token,
            &format!("{path}/{action}"),
            json!({"at": at.to_rfc3339()}),
        )
        .await;
        assert_bad_request(status, &body, message, action);
        assert_eq!(get(base, token, "/timers").await, before, "{action} {at}");
    }
}

/// A non-JSON body is 400 and leaves the active timer in `state`, unchanged.
async fn assert_invalid_json_rejected(
    base: &str,
    token: &str,
    path: &str,
    action: &str,
    state: &str,
) {
    let before = get(base, token, "/timers").await;
    assert_eq!(before[0]["state"], state, "before {action}: {before}");
    let (status, body) = post_raw(base, token, &format!("{path}/{action}"), "not-json").await;
    assert_bad_request(status, &body, "invalid JSON body", action);
    assert_eq!(get(base, token, "/timers").await, before, "{action}");
}

/// `timer[field]` was stamped by the server between `before` and now.
fn assert_server_time(timer: &Value, field: &str, before: DateTime<Utc>) {
    let at: DateTime<Utc> = timer[field].as_str().unwrap().parse().unwrap();
    assert!(before <= at && at <= Utc::now(), "{field}: {timer}");
}

#[tokio::test]
async fn timer_start_rejects_at_more_than_5_minutes_ahead() {
    assert_start_rejected(Utc::now() + chrono::Duration::minutes(10), TOO_FAR_AHEAD).await;
}

#[tokio::test]
async fn timer_start_rejects_at_more_than_24_hours_ago() {
    assert_start_rejected(Utc::now() - chrono::Duration::hours(25), TOO_OLD).await;
}

#[tokio::test]
async fn timer_pause_resume_stop_reject_at_clock_skew() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let path = start_sleep(&base, &token, &child_id).await;

    assert_skew_rejected(&base, &token, &path, "pause", "running").await;
    transition(&base, &token, &path, "pause", "paused").await;
    assert_skew_rejected(&base, &token, &path, "resume", "paused").await;
    transition(&base, &token, &path, "resume", "running").await;
    assert_skew_rejected(&base, &token, &path, "stop", "running").await;
    assert_eq!(events(&base, &token, &child_id).await, json!([]));
}

#[tokio::test]
async fn timer_actions_reject_invalid_json_body() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let path = start_sleep(&base, &token, &child_id).await;

    assert_invalid_json_rejected(&base, &token, &path, "pause", "running").await;
    transition(&base, &token, &path, "pause", "paused").await;
    assert_invalid_json_rejected(&base, &token, &path, "resume", "paused").await;
    transition(&base, &token, &path, "resume", "running").await;
    assert_invalid_json_rejected(&base, &token, &path, "stop", "running").await;
    assert_eq!(events(&base, &token, &child_id).await, json!([]));
}

#[tokio::test]
async fn timer_actions_accept_empty_body_as_server_time() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let path = start_sleep(&base, &token, &child_id).await;

    let before = Utc::now();
    let (status, timer) = post_raw(&base, &token, &format!("{path}/pause"), "").await;
    assert_eq!(status, 200, "pause: {timer}");
    assert_eq!(timer["state"], "paused", "{timer}");
    assert_server_time(&timer, "paused_at", before);

    let (status, timer) = post_raw(&base, &token, &format!("{path}/resume"), " \r\n\t ").await;
    assert_eq!(status, 200, "resume: {timer}");
    assert_eq!(timer["state"], "running", "{timer}");

    let before = Utc::now();
    let (status, timer) = post_raw(&base, &token, &format!("{path}/stop"), "").await;
    assert_eq!(status, 200, "stop: {timer}");
    assert_eq!(timer["state"], "stopped", "{timer}");
    assert_server_time(&timer, "stopped_at", before);
    // The accepted stop logs the event that rejected stops must not.
    let logged = events(&base, &token, &child_id).await;
    assert_eq!(logged.as_array().unwrap().len(), 1, "{logged}");
    assert_eq!(logged[0]["type"], "sleep", "{logged}");
}
