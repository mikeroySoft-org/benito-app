//! Integration coverage for retrying client-chosen event ids after deletion or for a sibling.
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-client-ids-{}", uuid::Uuid::new_v4()));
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

#[tokio::test]
async fn client_event_id_retry_after_delete_does_not_resurrect() {
    let (base, dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "deleted@example.com").await;
    let id = uuid::Uuid::new_v4().to_string();
    let events = format!("{base}/events");
    let since = (chrono::Utc::now() - chrono::Duration::seconds(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let body = json!({ "child_id": child, "type": "diaper", "subtype": "wet", "id": id });

    let (status, created) = http_json("POST", &events, Some(&token), Some(body.clone()))
        .await
        .unwrap();
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["id"], json!(id));

    let (status, deleted) = http_json("DELETE", &format!("{events}/{id}"), Some(&token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "{deleted}");

    let (status, retried) = http_json("POST", &events, Some(&token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "{retried}");
    assert_eq!(retried["id"], json!(id));
    assert!(retried["deleted_at"].is_string(), "{retried}");

    let listing = format!("/events?child_id={child}");
    let (status, live) = get(&base, &token, &listing).await;
    assert_eq!(status, 200, "{live}");
    assert_eq!(live, json!([]));

    let (status, changes) = get(&base, &token, &format!("{listing}&since={since}")).await;
    assert_eq!(status, 200, "{changes}");
    assert_eq!(changes, json!([retried]));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn client_event_id_retry_for_sibling_child_returns_stored_event() {
    let (base, dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "siblings@example.com").await;
    let (status, sibling) = http_json(
        "POST",
        &format!("{base}/children"),
        Some(&token),
        Some(json!({ "name": "Alex" })),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{sibling}");
    let sibling = sibling["id"].as_str().unwrap();
    assert_ne!(child, sibling);

    let id = uuid::Uuid::new_v4().to_string();
    let events = format!("{base}/events");
    let mut body = json!({ "child_id": child, "type": "diaper", "subtype": "wet", "id": id });
    let (status, created) = http_json("POST", &events, Some(&token), Some(body.clone()))
        .await
        .unwrap();
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["id"], json!(id));
    assert_eq!(created["child_id"], json!(child));

    body["child_id"] = json!(sibling);
    let (status, retried) = http_json("POST", &events, Some(&token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "{retried}");
    assert_eq!(retried, created);

    let (status, live) = get(&base, &token, &format!("/events?child_id={sibling}")).await;
    assert_eq!(status, 200, "{live}");
    assert_eq!(live, json!([]));
    let _ = std::fs::remove_dir_all(dir);
}
