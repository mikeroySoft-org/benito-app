//! Integration: retrying a client-chosen event id returns the stored event even when the
//! retry's times would fail the create-time checks. Those checks still apply to new ids.
use std::time::Duration;

use bytes::Bytes;
use chrono::Utc;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "benito-client-id-retry-times-{}",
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

async fn post_event(base: &str, token: &str, body: &Value) -> (u16, Value) {
    http_json(
        "POST",
        &format!("{base}/events"),
        Some(token),
        Some(body.clone()),
    )
    .await
    .unwrap()
}

/// Stores a wet diaper from two hours ago under a client-chosen id; returns the request
/// body and the stored event.
async fn stored_diaper(base: &str, token: &str, child: &str) -> (Value, Value) {
    let id = uuid::Uuid::new_v4().to_string();
    let started = Utc::now() - chrono::Duration::hours(2);
    let ended = started + chrono::Duration::minutes(5);
    let body = json!({
        "child_id": child,
        "type": "diaper",
        "subtype": "wet",
        "started_at": started,
        "ended_at": ended,
        "id": id,
    });
    let (status, stored) = post_event(base, token, &body).await;
    assert_eq!(status, 200, "{stored}");
    for field in ["id", "subtype", "started_at", "ended_at"] {
        assert_eq!(stored[field], body[field], "{field}: {stored}");
    }
    (body, stored)
}

/// The child's whole timeline is exactly `expected`.
async fn assert_listing(base: &str, token: &str, child: &str, expected: Value) {
    let (status, list) = get(base, token, &format!("/events?child_id={child}")).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list, expected);
}

#[tokio::test]
async fn client_event_id_retry_with_future_start_returns_stored_event() {
    let (base, dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "a@example.com").await;
    let (mut retry, stored) = stored_diaper(&base, &token, &child).await;

    retry["subtype"] = json!("dirty");
    retry["started_at"] = json!(Utc::now() + chrono::Duration::minutes(6));
    // Only the future start is invalid.
    retry["ended_at"] = Value::Null;
    let (status, body) = post_event(&base, &token, &retry).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, stored, "retry returns the stored event unchanged");

    assert_listing(&base, &token, &child, json!([stored])).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn client_event_id_retry_with_ended_before_started_returns_stored_event() {
    let (base, dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "a@example.com").await;
    let (mut retry, stored) = stored_diaper(&base, &token, &child).await;

    let started = Utc::now() - chrono::Duration::hours(1);
    retry["started_at"] = json!(started);
    retry["ended_at"] = json!(started - chrono::Duration::seconds(1));
    let (status, body) = post_event(&base, &token, &retry).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, stored, "retry returns the stored event unchanged");

    assert_listing(&base, &token, &child, json!([stored])).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn invalid_create_times_on_a_new_id_are_still_rejected() {
    let (base, dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "a@example.com").await;

    let (status, body) = post_event(
        &base,
        &token,
        &json!({
            "child_id": child,
            "type": "diaper",
            "subtype": "wet",
            "started_at": Utc::now() + chrono::Duration::minutes(6),
            "id": uuid::Uuid::new_v4(),
        }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string()
            .contains("started_at cannot be in the future"),
        "{body}"
    );

    let started = Utc::now() - chrono::Duration::hours(1);
    let (status, body) = post_event(
        &base,
        &token,
        &json!({
            "child_id": child,
            "type": "diaper",
            "subtype": "wet",
            "started_at": started,
            "ended_at": started - chrono::Duration::seconds(1),
            "id": uuid::Uuid::new_v4(),
        }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert!(
        body.to_string()
            .contains("ended_at cannot be before started_at"),
        "{body}"
    );

    assert_listing(&base, &token, &child, json!([])).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn client_event_id_retry_with_unknown_type_is_rejected() {
    let (base, dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "a@example.com").await;
    let (mut retry, stored) = stored_diaper(&base, &token, &child).await;

    retry["type"] = json!("unknown");
    let (status, body) = post_event(&base, &token, &retry).await;
    assert_eq!(status, 400, "{body}");
    assert!(body.to_string().contains("invalid event type"), "{body}");

    assert_listing(&base, &token, &child, json!([stored])).await;
    let _ = std::fs::remove_dir_all(dir);
}
