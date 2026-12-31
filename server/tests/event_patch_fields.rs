//! Integration: which fields `PATCH /events/{id}` changes. Omitted and `null` fields keep
//! their stored value, `type`/`child_id`/`id` are ignored, `payload_json` is replaced whole,
//! and every edit moves `updated_at` so it reaches other phones' `since=` change feed.
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> String {
    let dir = std::env::temp_dir().join(format!("benito-patch-{}", uuid::Uuid::new_v4()));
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

/// Lists a child's events; `extra` is appended to the query string.
async fn list_events(base: &str, token: &str, child_id: &str, extra: &str) -> Vec<Value> {
    let url = format!("{base}/events?child_id={child_id}{extra}");
    let (status, body) = http_json("GET", &url, Some(token), None).await.unwrap();
    assert_eq!(status, 200, "list events: {body}");
    body.as_array().unwrap().clone()
}

/// Creates a bottle feed with every editable field set.
async fn create_full_bottle(base: &str, token: &str, child_id: &str) -> Value {
    let now = Utc::now();
    let fields = json!({
        "child_id": child_id,
        "type": "feed_bottle",
        "subtype": "formula",
        "started_at": now - chrono::Duration::minutes(40),
        "ended_at": now - chrono::Duration::minutes(20),
        "amount_value": 3.5,
        "amount_unit": "oz",
        "side": "L",
        "notes": "original",
        "payload_json": { "brand": "Acme", "paused_seconds": 5 },
    });
    let (status, event) = http_json(
        "POST",
        &format!("{base}/events"),
        Some(token),
        Some(fields.clone()),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "create event: {event}");
    for (key, value) in fields.as_object().unwrap() {
        assert_eq!(&event[key], value, "created {key}: {event}");
    }
    event
}

/// `PATCH`es `created` and returns the edited event.
async fn patch_event(base: &str, token: &str, created: &Value, body: Value) -> Value {
    let url = format!("{base}/events/{}", created["id"].as_str().unwrap());
    let (status, edited) = http_json("PATCH", &url, Some(token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "patch event: {edited}");
    edited
}

/// Asserts `edited` is `created` with only `changes` applied (`updated_at` may differ),
/// and that the child's listing holds that same row.
async fn assert_only_changed(
    base: &str,
    token: &str,
    created: &Value,
    edited: &Value,
    changes: Value,
) {
    let mut expected = created.clone();
    expected["updated_at"] = edited["updated_at"].clone();
    for (key, value) in changes.as_object().unwrap() {
        expected[key] = value.clone();
    }
    assert_eq!(edited, &expected);
    let child_id = created["child_id"].as_str().unwrap();
    assert_eq!(list_events(base, token, child_id, "").await, [expected]);
}

fn ts(v: &Value) -> DateTime<Utc> {
    v.as_str()
        .unwrap_or_else(|| panic!("expected timestamp, got {v}"))
        .parse()
        .unwrap()
}

#[tokio::test]
async fn patch_omitted_fields_keep_stored_values() {
    let base = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "a@example.com").await;
    let created = create_full_bottle(&base, &token, &child_id).await;

    let edited = patch_event(&base, &token, &created, json!({ "notes": "changed" })).await;

    assert_only_changed(
        &base,
        &token,
        &created,
        &edited,
        json!({ "notes": "changed" }),
    )
    .await;
}

#[tokio::test]
async fn patch_null_fields_do_not_clear() {
    let base = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "a@example.com").await;
    let created = create_full_bottle(&base, &token, &child_id).await;

    let edited = patch_event(
        &base,
        &token,
        &created,
        json!({ "notes": null, "amount_value": null, "side": null }),
    )
    .await;

    assert_only_changed(&base, &token, &created, &edited, json!({})).await;
}

#[tokio::test]
async fn patch_empty_body_changes_nothing() {
    let base = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "a@example.com").await;
    let created = create_full_bottle(&base, &token, &child_id).await;

    let edited = patch_event(&base, &token, &created, json!({})).await;

    assert_only_changed(&base, &token, &created, &edited, json!({})).await;
}

#[tokio::test]
async fn patch_ignores_type_child_and_id() {
    let base = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "a@example.com").await;
    let (status, sibling) = http_json(
        "POST",
        &format!("{base}/children"),
        Some(&token),
        Some(json!({ "name": "Alex" })),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "create sibling: {sibling}");
    let sibling_id = sibling["id"].as_str().unwrap();
    let created = create_full_bottle(&base, &token, &child_id).await;

    let edited = patch_event(
        &base,
        &token,
        &created,
        json!({
            "type": "diaper",
            "child_id": sibling_id,
            "id": uuid::Uuid::new_v4(),
            "notes": "x",
        }),
    )
    .await;

    assert_only_changed(&base, &token, &created, &edited, json!({ "notes": "x" })).await;
    let sibling_events = list_events(&base, &token, sibling_id, "").await;
    assert!(sibling_events.is_empty(), "{sibling_events:?}");
}

#[tokio::test]
async fn patch_replaces_payload_json() {
    let base = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "a@example.com").await;
    let created = create_full_bottle(&base, &token, &child_id).await;

    // The stored payload also has `brand`; a merge would keep it.
    let change = json!({ "payload_json": { "paused_seconds": 30 } });
    let edited = patch_event(&base, &token, &created, change.clone()).await;

    assert_only_changed(&base, &token, &created, &edited, change).await;
}

#[tokio::test]
async fn patch_bumps_updated_at_into_change_feed() {
    let base = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "a@example.com").await;
    let created = create_full_bottle(&base, &token, &child_id).await;
    let since = format!("&since={}", created["updated_at"].as_str().unwrap());
    let before = list_events(&base, &token, &child_id, &since).await;
    assert!(before.is_empty(), "nothing changed yet: {before:?}");

    tokio::time::sleep(Duration::from_millis(50)).await;
    let edited = patch_event(&base, &token, &created, json!({ "notes": "changed" })).await;

    assert!(
        ts(&edited["updated_at"]) > ts(&created["updated_at"]),
        "created {created}, edited {edited}"
    );
    assert_eq!(
        list_events(&base, &token, &child_id, &since).await,
        [edited]
    );
}
