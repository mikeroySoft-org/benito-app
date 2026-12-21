//! Daily summary category counts and feeding duration contracts.
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-daily-summary-{}", uuid::Uuid::new_v4()));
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

const DAY: &str = "2026-11-19";

async fn post_event(base: &str, token: &str, child: &str, time: &str, mut body: Value) {
    body["child_id"] = json!(child);
    body["started_at"] = json!(format!("{DAY}T{time}Z"));
    let (status, event) = http_json("POST", &format!("{base}/events"), Some(token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "{event}");
}

async fn daily_summary(base: &str, token: &str, child: &str) -> Value {
    let url = format!("{base}/summary/daily?child_id={child}&day={DAY}");
    let (status, summary) = http_json("GET", &url, Some(token), None).await.unwrap();
    assert_eq!(status, 200, "{summary}");
    summary
}

#[tokio::test]
async fn summary_diaper_buckets_cover_aliases_and_other() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "diapers@example.com").await;
    for subtype in ["wet", "dirty", "poop", "bm", "both", "mixed", "Dry"] {
        post_event(
            &base,
            &token,
            &child,
            "12:00:00",
            json!({"type": "diaper", "subtype": subtype}),
        )
        .await;
    }
    post_event(&base, &token, &child, "12:01:00", json!({"type": "diaper"})).await;

    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["diaper_wet"], 1);
    assert_eq!(summary["diaper_dirty"], 3);
    assert_eq!(summary["diaper_both"], 2);
    assert_eq!(summary["diaper_other"], 2);

    post_event(
        &base,
        &token,
        &child,
        "12:02:00",
        json!({"type": "diaper", "subtype": "MiXeD"}),
    )
    .await;
    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["diaper_both"], 3);
    assert_eq!(summary["diaper_other"], 2);
}

#[tokio::test]
async fn summary_nursing_side_counts() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "nursing@example.com").await;
    for side in ["L", "left", "R", "right", "BOTH"] {
        post_event(
            &base,
            &token,
            &child,
            "12:00:00",
            json!({"type": "feed_breast", "side": side}),
        )
        .await;
    }
    post_event(
        &base,
        &token,
        &child,
        "12:01:00",
        json!({"type": "feed_breast"}),
    )
    .await;

    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["feed_breast_count"], 6);
    assert_eq!(summary["feed_breast_left"], 2);
    assert_eq!(summary["feed_breast_right"], 2);
}

#[tokio::test]
async fn summary_counts_solids_pump_and_medicine() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "counts@example.com").await;
    let kinds = [
        "feed_solid",
        "feed_solid",
        "pump",
        "medicine",
        "medicine",
        "note",
    ];
    for kind in kinds {
        post_event(&base, &token, &child, "12:00:00", json!({"type": kind})).await;
    }

    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["feed_solid_count"], 2);
    assert_eq!(summary["pump_count"], 1);
    assert_eq!(summary["medicine_count"], 2);
    assert_eq!(summary["total_events"], kinds.len());
}

#[tokio::test]
async fn summary_feed_seconds_excludes_open_and_paused_time() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "duration@example.com").await;
    for (kind, start, end) in [
        ("feed_breast", "10:00:00", "10:10:00"),
        ("feed_bottle", "11:00:00", "11:05:00"),
    ] {
        post_event(
            &base,
            &token,
            &child,
            start,
            json!({"type": kind, "ended_at": format!("{DAY}T{end}Z")}),
        )
        .await;
    }
    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["feed_seconds"], 900.0);

    post_event(
        &base,
        &token,
        &child,
        "12:00:00",
        json!({"type": "feed_bottle"}),
    )
    .await;
    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["feed_seconds"], 900.0);

    post_event(
        &base,
        &token,
        &child,
        "13:00:00",
        json!({
            "type": "feed_breast",
            "ended_at": format!("{DAY}T13:05:00Z"),
            "payload_json": {"paused_seconds": 120},
        }),
    )
    .await;
    let summary = daily_summary(&base, &token, &child).await;
    assert_eq!(summary["feed_seconds"], 1080.0);
}
