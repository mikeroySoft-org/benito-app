//! Daily summary defaults: rolling 24-hour window, half-specified windows and bottle unit fallbacks.
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "benito-daily-summary-defaults-{}",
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

async fn register(base: &str, name: &str, email: &str) -> String {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/auth/register"),
        None,
        Some(json!({ "name": name, "email": email, "password": "password123" })),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    body["token"].as_str().unwrap().to_string()
}

/// Registers a parent and creates a family; returns `(token, child_id)`.
async fn parent_with_child(base: &str, email: &str) -> (String, String) {
    let token = register(base, "Parent", email).await;
    let (status, fam_body) = http_json(
        "POST",
        &format!("{base}/families"),
        Some(&token),
        Some(json!({ "name": "F", "child_name": "Sam" })),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{fam_body}");
    let child_id = fam_body["child"]["id"].as_str().unwrap().to_string();
    (token, child_id)
}

async fn get(base: &str, token: &str, path_and_query: &str) -> (u16, Value) {
    http_json("GET", &format!("{base}{path_and_query}"), Some(token), None)
        .await
        .unwrap()
}

fn enc(ts: &str) -> String {
    ts.replace('+', "%2B").replace(':', "%3A")
}

async fn post_event(base: &str, token: &str, body: Value) {
    let (status, event) = http_json("POST", &format!("{base}/events"), Some(token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "{event}");
}

fn hours_ago(hours: i64) -> String {
    (Utc::now() - chrono::Duration::hours(hours)).to_rfc3339()
}

/// Logs diapers inside (1h, 23h ago) and outside (26h ago) the rolling window.
async fn post_recent_diapers(base: &str, token: &str, child: &str) {
    for hours in [1, 23, 26] {
        post_event(
            base,
            token,
            json!({"child_id": child, "type": "diaper",
            "subtype": "wet", "started_at": hours_ago(hours)}),
        )
        .await;
    }
}

fn time(body: &Value, key: &str) -> DateTime<Utc> {
    body[key].as_str().unwrap().parse().unwrap()
}

/// Asserts the summary covers the 24 hours ending now and only the two diapers inside them.
fn assert_rolling_24_hours(body: &Value) {
    let (from, to) = (time(body, "from"), time(body, "to"));
    assert_eq!(body["day"], Value::Null, "{body}");
    assert_eq!(to - from, chrono::Duration::hours(24), "{body}");
    let drift = (Utc::now() - to).num_seconds().abs();
    assert!(drift <= 5, "to is {drift}s from now: {body}");
    assert_eq!(body["total_events"], 2, "{body}");
}

#[tokio::test]
async fn summary_without_window_is_rolling_24_hours() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "rolling@example.com").await;
    post_recent_diapers(&base, &token, &child).await;
    let (status, body) = get(&base, &token, &format!("/summary/daily?child_id={child}")).await;
    assert_eq!(status, 200, "{body}");
    assert_rolling_24_hours(&body);
}

#[tokio::test]
async fn summary_half_specified_window_falls_back() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "half@example.com").await;
    post_recent_diapers(&base, &token, &child).await;
    let from = enc(&hours_ago(48));
    let to = enc(&hours_ago(0));
    for half in [format!("from={from}"), format!("to={to}")] {
        let path = format!("/summary/daily?child_id={child}&{half}");
        let (status, body) = get(&base, &token, &path).await;
        assert_eq!(status, 200, "{half}: {body}");
        assert_rolling_24_hours(&body);
    }

    post_event(
        &base,
        &token,
        json!({"child_id": child, "type": "diaper",
        "subtype": "wet", "started_at": "2025-11-19T12:00:00Z"}),
    )
    .await;
    let path = format!("/summary/daily?child_id={child}&from={from}&day=2025-11-19");
    let (status, body) = get(&base, &token, &path).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["day"], "2025-11-19");
    assert_eq!(body["from"], "2025-11-19T00:00:00Z");
    assert_eq!(body["to"], "2025-11-20T00:00:00Z");
    assert_eq!(body["total_events"], 1);
}

#[tokio::test]
async fn summary_bottle_unit_fallbacks() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "units@example.com").await;
    for amount in [
        json!({"amount_value": 2}),
        json!({"amount_value": 1, "amount_unit": "ML"}),
        json!({"amount_value": 3, "amount_unit": "floz"}),
        json!({}),
    ] {
        let mut event = json!({"child_id": child, "type": "feed_bottle",
            "started_at": "2026-11-19T12:00:00Z"});
        event
            .as_object_mut()
            .unwrap()
            .extend(amount.as_object().unwrap().clone());
        post_event(&base, &token, event).await;
    }
    let path = format!("/summary/daily?child_id={child}&day=2026-11-19");
    let (status, body) = get(&base, &token, &path).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["feed_bottle_count"], 4);
    assert_eq!(body["bottle_oz_total"], 5.0);
    assert_eq!(body["bottle_ml_total"], 1.0);
    // 5 + 1 / 29.5735, rounded to two decimals.
    assert_eq!(body["bottle_oz_equiv"], 5.03);
}
