//! JSON field names, omission rules, and request defaults consumed by clients.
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
    let dir = std::env::temp_dir().join(format!("benito-wire-shapes-{}", uuid::Uuid::new_v4()));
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

fn assert_keys(value: &Value, expected: &[&str]) {
    let mut keys: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(keys, expected, "{value}");
}

async fn me(base: &str, token: &str) -> Value {
    let (status, body) = http_json("GET", &format!("{base}/me"), Some(token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "{body}");
    body
}

#[tokio::test]
async fn me_shape_without_family() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "Parent", "parent@test.local").await;
    let body = me(&base, &token).await;
    assert_keys(
        &body,
        &[
            "user",
            "family",
            "children",
            "role",
            "access_expires_at",
            "has_device_key",
        ],
    );
    assert_keys(&body["user"], &["id", "name", "email", "created_at"]);
    uuid::Uuid::parse_str(body["user"]["id"].as_str().unwrap()).unwrap();
    assert_eq!(body["user"]["name"], "Parent");
    assert_eq!(body["user"]["email"], "parent@test.local");
    DateTime::parse_from_rfc3339(body["user"]["created_at"].as_str().unwrap()).unwrap();
    assert_eq!(body["family"], Value::Null);
    assert_eq!(body["children"], json!([]));
    assert_eq!(body["role"], Value::Null);
    assert_eq!(body["access_expires_at"], Value::Null);
    assert_eq!(body["has_device_key"], false);
}

#[tokio::test]
async fn me_shape_with_family() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@test.local").await;
    let body = me(&base, &token).await;
    assert_keys(
        &body["family"],
        &["id", "name", "invite_code", "created_at"],
    );
    assert!(!body["family"]["invite_code"].as_str().unwrap().is_empty());
    let children = body["children"].as_array().unwrap();
    assert_eq!(children.len(), 1);
    let child = &children[0];
    assert_keys(
        child,
        &["id", "family_id", "name", "birthdate", "sex", "created_at"],
    );
    assert_eq!(child["id"], child_id);
    assert_eq!(child["family_id"], body["family"]["id"]);
    assert_eq!(child["name"], "Sam");
    assert_eq!(child["birthdate"], Value::Null);
    assert_eq!(child["sex"], Value::Null);
    DateTime::parse_from_rfc3339(child["created_at"].as_str().unwrap()).unwrap();
    assert_eq!(body["role"], "parent");
}

#[tokio::test]
async fn timer_json_side_omitted_when_unset() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@test.local").await;
    let caller = me(&base, &token).await;
    let (status, timer) = http_json(
        "POST",
        &format!("{base}/timers"),
        Some(&token),
        Some(json!({"child_id": child_id, "kind": "sleep"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{timer}");
    assert!(!timer.as_object().unwrap().contains_key("side"), "{timer}");
    assert_eq!(timer["state"], "running");
    assert_eq!(timer.get("paused_at"), Some(&Value::Null));
    assert_eq!(timer["paused_seconds"], 0);
    assert_eq!(timer["started_by"], caller["user"]["id"]);

    let (status, timer) = http_json(
        "POST",
        &format!("{base}/timers"),
        Some(&token),
        Some(json!({"child_id": child_id, "kind": "feed_breast", "side": "L"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{timer}");
    assert_eq!(timer["side"], "L");
}

#[tokio::test]
async fn event_request_defaults_and_unknown_fields() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@test.local").await;
    let caller = me(&base, &token).await;
    let client_id = uuid::Uuid::new_v4();
    for request in [
        json!({"child_id": child_id, "type": "diaper"}),
        json!({"child_id": child_id, "type": "diaper", "future_field": 1, "id": client_id}),
    ] {
        let (status, event) = http_json(
            "POST",
            &format!("{base}/events"),
            Some(&token),
            Some(request.clone()),
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{event}");
        let started = DateTime::parse_from_rfc3339(event["started_at"].as_str().unwrap()).unwrap();
        assert!(
            (Utc::now() - started.with_timezone(&Utc))
                .num_milliseconds()
                .abs()
                <= 60_000,
            "{event}"
        );
        assert_eq!(event.get("ended_at"), Some(&Value::Null));
        assert_eq!(event.get("deleted_at"), Some(&Value::Null));
        assert_eq!(event["created_by"], caller["user"]["id"]);
        if request.get("id").is_some() {
            assert_eq!(event["id"], client_id.to_string());
        }
    }
    let (status, body) = http_json(
        "POST",
        &format!("{base}/events"),
        Some(&token),
        Some(json!({"child_id": "not-a-uuid", "type": "diaper"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 422, "{body}");
}

#[tokio::test]
async fn export_bundle_top_level_keys() {
    let (base, _dir) = spawn_server().await;
    let (token, _child_id) = parent_with_child(&base, "parent@test.local").await;
    let (status, body) = http_json("GET", &format!("{base}/export"), Some(&token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "{body}");
    // export_json.rs already pins contents and the no-family bundle's exact shape.
    assert_keys(
        &body,
        &["exported_at", "family", "children", "events", "timers"],
    );
}
