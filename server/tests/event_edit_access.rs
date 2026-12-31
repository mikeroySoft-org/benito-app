use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir =
        std::env::temp_dir().join(format!("benito-event-edit-access-{}", uuid::Uuid::new_v4()));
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

async fn create_event(base: &str, token: &str, body: Value) -> Value {
    let (status, event) = http_json("POST", &format!("{base}/events"), Some(token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "create event: {event}");
    event
}

#[tokio::test]
async fn edit_and_delete_event_require_auth() {
    let (base, _dir) = spawn_server().await;
    let (owner, child_id) = parent_with_child(&base, "owner@example.com").await;
    let event = create_event(
        &base,
        &owner,
        json!({ "child_id": child_id, "type": "feed_bottle", "notes": "owner note" }),
    )
    .await;
    let url = format!("{base}/events/{}", event["id"].as_str().unwrap());
    for token in [None, Some("bogus-token")] {
        for method in ["PATCH", "DELETE"] {
            let body = (method == "PATCH").then(|| json!({ "notes": "x" }));
            let (status, body) = http_json(method, &url, token, body).await.unwrap();
            assert_eq!(status, 401, "{method} with {token:?}: {body}");
            assert_eq!(body["error"], "unauthorized", "{method}: {body}");
        }
    }
}

#[tokio::test]
async fn edit_and_delete_unknown_event_are_not_found() {
    let (base, _dir) = spawn_server().await;
    let (token, _child_id) = parent_with_child(&base, "owner@example.com").await;
    let url = format!("{base}/events/{}", uuid::Uuid::new_v4());
    for method in ["PATCH", "DELETE"] {
        let body = (method == "PATCH").then(|| json!({ "notes": "x" }));
        let (status, body) = http_json(method, &url, Some(&token), body).await.unwrap();
        assert_eq!(status, 404, "{method}: {body}");
        assert_eq!(body["error"], "event not found", "{method}: {body}");
    }
}

#[tokio::test]
async fn edit_and_delete_already_deleted_event_are_not_found() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "owner@example.com").await;
    let event = create_event(
        &base,
        &token,
        json!({ "child_id": child_id, "type": "feed_bottle" }),
    )
    .await;
    let id = event["id"].as_str().unwrap();
    let url = format!("{base}/events/{id}");
    let (status, body) = http_json("DELETE", &url, Some(&token), None).await.unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, json!({ "ok": true, "id": id }));

    for method in ["DELETE", "PATCH"] {
        let body = (method == "PATCH").then(|| json!({ "notes": "x" }));
        let (status, body) = http_json(method, &url, Some(&token), body).await.unwrap();
        assert_eq!(status, 404, "{method}: {body}");
        assert_eq!(body["error"], "event not found", "{method}: {body}");
    }
}

#[tokio::test]
async fn edit_and_delete_event_are_family_scoped() {
    let (base, _dir) = spawn_server().await;
    let (owner, child_id) = parent_with_child(&base, "owner@example.com").await;
    let (other, _other_child_id) = parent_with_child(&base, "other@example.com").await;
    let event = create_event(
        &base,
        &owner,
        json!({ "child_id": child_id, "type": "feed_bottle", "notes": "owner note" }),
    )
    .await;
    let id = event["id"].as_str().unwrap();
    let url = format!("{base}/events/{id}");
    for method in ["PATCH", "DELETE"] {
        let body = (method == "PATCH").then(|| json!({ "notes": "x" }));
        let (status, body) = http_json(method, &url, Some(&other), body).await.unwrap();
        assert_eq!(status, 401, "{method}: {body}");
        assert_eq!(body["error"], "unauthorized", "{method}: {body}");

        let (status, events) = http_json(
            "GET",
            &format!("{base}/events?child_id={child_id}"),
            Some(&owner),
            None,
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{events}");
        let listed = events
            .as_array()
            .unwrap()
            .iter()
            .find(|event| event["id"] == id)
            .expect("owner's event must remain listed after a rejected mutation");
        assert_eq!(listed["notes"], "owner note", "{listed}");
    }
}
