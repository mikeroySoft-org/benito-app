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
        "benito-child-profile-fields-{}",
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

async fn create_family(base: &str, token: &str) -> Value {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/families"),
        Some(token),
        Some(json!({"name": "Family", "child_name": "Sam"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "create family: {body}");
    body
}

async fn children(base: &str, token: &str) -> Value {
    let (status, body) = http_json("GET", &format!("{base}/children"), Some(token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "list children: {body}");
    assert!(body.is_array(), "{body}");
    body
}

async fn create_child(base: &str, token: &str, body: Value) -> Value {
    let (status, child) = http_json("POST", &format!("{base}/children"), Some(token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "create child: {child}");
    child
}

/// The entry `GET /children` returns for `child`, looked up by id.
async fn listed_child(base: &str, token: &str, child: &Value) -> Value {
    let listed = children(base, token).await;
    listed
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == child["id"])
        .unwrap_or_else(|| panic!("{child} not in {listed}"))
        .clone()
}

fn assert_profile(child: &Value, name: &str, birthdate: Value, sex: Value) {
    assert_eq!(child["name"], name, "{child}");
    // `get` so that a missing key does not pass as null.
    assert_eq!(child.get("birthdate"), Some(&birthdate), "{child}");
    assert_eq!(child.get("sex"), Some(&sex), "{child}");
}

#[tokio::test]
async fn child_create_stores_birthdate_and_sex() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    create_family(&base, &token).await;
    let child = create_child(
        &base,
        &token,
        json!({"name": "Pip", "birthdate": "2026-01-02", "sex": "female"}),
    )
    .await;
    assert_profile(&child, "Pip", json!("2026-01-02"), json!("female"));
    let listed = listed_child(&base, &token, &child).await;
    assert_profile(&listed, "Pip", json!("2026-01-02"), json!("female"));
}

#[tokio::test]
async fn child_create_omitted_profile_fields_are_null() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    create_family(&base, &token).await;
    let child = create_child(&base, &token, json!({"name": "Pip"})).await;
    assert_profile(&child, "Pip", Value::Null, Value::Null);
    let listed = listed_child(&base, &token, &child).await;
    assert_profile(&listed, "Pip", Value::Null, Value::Null);
}

#[tokio::test]
async fn child_create_trims_name_and_keeps_profile_fields() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    create_family(&base, &token).await;
    let child = create_child(
        &base,
        &token,
        json!({"name": "  Pip  ", "birthdate": "2026-01-02", "sex": "female"}),
    )
    .await;
    assert_profile(&child, "Pip", json!("2026-01-02"), json!("female"));
    let listed = listed_child(&base, &token, &child).await;
    assert_profile(&listed, "Pip", json!("2026-01-02"), json!("female"));
}

#[tokio::test]
async fn children_list_is_oldest_created_first() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    let family = create_family(&base, &token).await;
    // Sam, Zoe, Ada: creation order is neither ascending nor descending by name.
    let second = create_child(&base, &token, json!({"name": "Zoe"})).await;
    let third = create_child(&base, &token, json!({"name": "Ada"})).await;
    assert_eq!(
        children(&base, &token).await,
        json!([family["child"], second, third])
    );
}

#[tokio::test]
async fn children_list_requires_auth() {
    let (base, _dir) = spawn_server().await;
    for token in [None, Some("bogus")] {
        let (status, body) = http_json("GET", &format!("{base}/children"), token, None)
            .await
            .unwrap();
        assert_eq!(status, 401, "token {token:?}: {body}");
    }
}
