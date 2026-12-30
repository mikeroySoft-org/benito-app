//! Integration: `PATCH /timers/{id}` rejects a `started_at` more than 24 hours before the
//! reference clock (client `at` when sent, else server time) and leaves the timer unchanged.
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const TOO_OLD: &str = "started_at cannot be more than 24 hours ago";

async fn spawn_server() -> String {
    let dir = std::env::temp_dir().join(format!("benito-adjust-age-{}", uuid::Uuid::new_v4()));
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

async fn post(base: &str, token: Option<&str>, path: &str, body: Value) -> Value {
    let (status, body) = http_json("POST", &format!("{base}{path}"), token, Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "POST {path}: {body}");
    body
}

/// Registers a parent and creates a family; returns `(token, child_id)`.
async fn parent_with_child(base: &str) -> (String, String) {
    let registered = post(
        base,
        None,
        "/auth/register",
        json!({ "name": "Parent", "email": "a@example.com", "password": "password123" }),
    )
    .await;
    let token = registered["token"].as_str().unwrap().to_string();
    let family = post(
        base,
        Some(&token),
        "/families",
        json!({ "name": "F", "child_name": "Sam" }),
    )
    .await;
    let child_id = family["child"]["id"].as_str().unwrap().to_string();
    (token, child_id)
}

fn ts(v: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(
        v.as_str()
            .unwrap_or_else(|| panic!("expected timestamp, got {v}")),
    )
    .unwrap()
    .with_timezone(&Utc)
}

fn hours_ago(hours: i64) -> DateTime<Utc> {
    Utc::now() - chrono::Duration::hours(hours)
}

/// A family with one active sleep timer on its own server.
struct Sleep {
    base: String,
    token: String,
    child_id: String,
    id: String,
    started_at: DateTime<Utc>,
}

impl Sleep {
    async fn start() -> Self {
        let base = spawn_server().await;
        let (token, child_id) = parent_with_child(&base).await;
        let timer = post(
            &base,
            Some(&token),
            "/timers",
            json!({ "child_id": child_id, "kind": "sleep" }),
        )
        .await;
        Self {
            id: timer["id"].as_str().unwrap().to_string(),
            started_at: ts(&timer["started_at"]),
            base,
            token,
            child_id,
        }
    }

    async fn pause(&self) {
        let path = format!("/timers/{}/pause", self.id);
        let timer = post(&self.base, Some(&self.token), &path, json!({})).await;
        assert_eq!(timer["state"], "paused", "{timer}");
    }

    async fn adjust(&self, body: Value) -> (u16, Value) {
        let url = format!("{}/timers/{}", self.base, self.id);
        http_json("PATCH", &url, Some(&self.token), Some(body))
            .await
            .unwrap()
    }

    async fn assert_adjust_too_old(&self, body: Value) {
        let (status, response) = self.adjust(body).await;
        assert_eq!(status, 400, "{response}");
        assert_eq!(response["error"], TOO_OLD, "{response}");
    }

    /// `GET /timers` lists only this timer, in `state` and started at `started_at`.
    async fn assert_listed(&self, state: &str, started_at: DateTime<Utc>) {
        let url = format!("{}/timers?child_id={}", self.base, self.child_id);
        let (status, listed) = http_json("GET", &url, Some(&self.token), None)
            .await
            .unwrap();
        assert_eq!(status, 200, "{listed}");
        assert_eq!(listed.as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(listed[0]["id"], self.id, "{listed}");
        assert_eq!(listed[0]["state"], state, "{listed}");
        assert_eq!(ts(&listed[0]["started_at"]), started_at, "{listed}");
    }
}

#[tokio::test]
async fn adjust_rejects_started_at_more_than_24_hours_ago() {
    let sleep = Sleep::start().await;
    sleep
        .assert_adjust_too_old(json!({ "started_at": hours_ago(25) }))
        .await;
}

#[tokio::test]
async fn rejected_adjust_leaves_started_at_unchanged() {
    let sleep = Sleep::start().await;
    sleep
        .assert_adjust_too_old(json!({ "started_at": hours_ago(25) }))
        .await;
    sleep.assert_listed("running", sleep.started_at).await;
}

#[tokio::test]
async fn adjust_age_limit_follows_client_at() {
    let sleep = Sleep::start().await;
    let at = Utc::now();
    let started_at = at - chrono::Duration::hours(25);
    sleep
        .assert_adjust_too_old(json!({ "started_at": started_at, "at": at }))
        .await;
    sleep.assert_listed("running", sleep.started_at).await;

    // The same start is only 23 hours before an `at` from 2 hours ago, so it is accepted
    // even though it is more than 24 hours before the server clock.
    let at = at - chrono::Duration::hours(2);
    let (status, timer) = sleep
        .adjust(json!({ "started_at": started_at, "at": at }))
        .await;
    assert_eq!(status, 200, "{timer}");
    sleep.assert_listed("running", started_at).await;
}

#[tokio::test]
async fn adjust_accepts_started_at_within_24_hours() {
    let sleep = Sleep::start().await;
    let started_at = hours_ago(2);
    let (status, timer) = sleep.adjust(json!({ "started_at": started_at })).await;
    assert_eq!(status, 200, "{timer}");
    assert_eq!(ts(&timer["started_at"]), started_at, "{timer}");
    sleep.assert_listed("running", started_at).await;
}

#[tokio::test]
async fn adjust_paused_timer_rejects_started_at_more_than_24_hours_ago() {
    let sleep = Sleep::start().await;
    sleep.pause().await;
    sleep
        .assert_adjust_too_old(json!({ "started_at": hours_ago(25) }))
        .await;
    sleep.assert_listed("paused", sleep.started_at).await;
}
