//! Active timer refresh: state selection, start-time ordering, and child query access.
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
    let dir = std::env::temp_dir().join(format!("benito-timer-list-{}", uuid::Uuid::new_v4()));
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

async fn parent_with_child(base: &str, email: &str) -> (String, String) {
    let token = register(base, "Parent", email).await;
    let family = post(
        base,
        &token,
        "/families",
        json!({ "name": "F", "child_name": "Sam" }),
    )
    .await;
    (token, family["child"]["id"].as_str().unwrap().to_string())
}

async fn post(base: &str, token: &str, path: &str, body: Value) -> Value {
    let (status, body) = http_json("POST", &format!("{base}{path}"), Some(token), Some(body))
        .await
        .unwrap();
    assert_eq!(status, 200, "POST {path}: {body}");
    body
}

async fn start_timer(base: &str, token: &str, child_id: &str, at: chrono::DateTime<Utc>) -> Value {
    post(
        base,
        token,
        "/timers",
        json!({ "child_id": child_id, "kind": "sleep", "at": at.to_rfc3339() }),
    )
    .await
}

async fn list(base: &str, token: &str, query: &str) -> Value {
    let (status, body) = http_json("GET", &format!("{base}/timers{query}"), Some(token), None)
        .await
        .unwrap();
    assert_eq!(status, 200, "GET /timers{query}: {body}");
    body
}

fn ids(timers: &Value) -> Vec<&str> {
    timers
        .as_array()
        .unwrap()
        .iter()
        .map(|timer| timer["id"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn timers_list_excludes_stopped() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "active@example.com").await;
    let at = Utc::now() - chrono::Duration::minutes(10);
    let running = start_timer(&base, &token, &child, at).await;
    let paused = start_timer(&base, &token, &child, at).await;
    let stopped = start_timer(&base, &token, &child, at).await;
    let paused = post(
        &base,
        &token,
        &format!("/timers/{}/pause", paused["id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    let stopped = post(
        &base,
        &token,
        &format!("/timers/{}/stop", stopped["id"].as_str().unwrap()),
        json!({}),
    )
    .await;
    assert_eq!(stopped["state"], "stopped");
    for query in [String::new(), format!("?child_id={child}")] {
        let timers = list(&base, &token, &query).await;
        let mut actual = ids(&timers);
        let mut expected = vec![
            running["id"].as_str().unwrap(),
            paused["id"].as_str().unwrap(),
        ];
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{query}: {timers}");
        assert!(!actual.contains(&stopped["id"].as_str().unwrap()));
        for timer in timers.as_array().unwrap() {
            let expected_state = if timer["id"] == running["id"] {
                "running"
            } else {
                "paused"
            };
            assert_eq!(timer["state"], expected_state);
        }
    }
}

#[tokio::test]
async fn timers_list_is_newest_started_at_first() {
    let (base, _dir) = spawn_server().await;
    let (token, child) = parent_with_child(&base, "order@example.com").await;
    let at = Utc::now() - chrono::Duration::hours(1);
    // Neither insertion order nor reverse insertion order matches start-time order.
    let middle = start_timer(&base, &token, &child, at + chrono::Duration::minutes(10)).await;
    let newest = start_timer(&base, &token, &child, at + chrono::Duration::minutes(20)).await;
    let oldest = start_timer(&base, &token, &child, at).await;
    for query in [String::new(), format!("?child_id={child}")] {
        let timers = list(&base, &token, &query).await;
        assert_eq!(
            ids(&timers),
            vec![
                newest["id"].as_str().unwrap(),
                middle["id"].as_str().unwrap(),
                oldest["id"].as_str().unwrap(),
            ],
            "{query}: {timers}"
        );
    }
}

#[tokio::test]
async fn timers_list_child_id_filters_siblings() {
    let (base, _dir) = spawn_server().await;
    let (token, first) = parent_with_child(&base, "siblings@example.com").await;
    let second = post(&base, &token, "/children", json!({ "name": "Alex" })).await;
    let (foreign_token, foreign_child) = parent_with_child(&base, "foreign@example.com").await;
    let at = Utc::now() - chrono::Duration::hours(1);
    let newest = start_timer(&base, &token, &first, at + chrono::Duration::minutes(20)).await;
    let older = start_timer(&base, &token, second["id"].as_str().unwrap(), at).await;
    start_timer(&base, &foreign_token, &foreign_child, Utc::now()).await;

    assert_eq!(
        list(&base, &token, &format!("?child_id={first}")).await,
        json!([newest.clone()])
    );
    assert_eq!(list(&base, &token, "").await, json!([newest, older]));
}

#[tokio::test]
async fn timers_list_rejects_foreign_or_unknown_child() {
    let (base, _dir) = spawn_server().await;
    let (token, _child) = parent_with_child(&base, "access@example.com").await;
    let (_foreign_token, foreign_child) = parent_with_child(&base, "other@example.com").await;
    for child in [foreign_child, uuid::Uuid::new_v4().to_string()] {
        let (status, body) = http_json(
            "GET",
            &format!("{base}/timers?child_id={child}"),
            Some(&token),
            None,
        )
        .await
        .unwrap();
        assert_eq!(status, 401, "child_id={child}: {body}");
    }
    // Axum's FailedToDeserializeQueryString rejection is BAD_REQUEST.
    let (status, body) = http_json(
        "GET",
        &format!("{base}/timers?child_id=not-a-uuid"),
        Some(&token),
        None,
    )
    .await
    .unwrap();
    assert_eq!(status, 400, "malformed child_id: {body}");
}
