use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-timer-start-{}", uuid::Uuid::new_v4()));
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

async fn parent_with_child(base: &str, email: &str) -> (String, String) {
    let token = register(base, email).await;
    let (status, family) = post(
        base,
        &token,
        "/families",
        json!({"name": "Family", "child_name": "Sam"}),
    )
    .await;
    assert_eq!(status, 200, "create family: {family}");
    (token, family["child"]["id"].as_str().unwrap().to_owned())
}

async fn post(base: &str, token: &str, path: &str, body: Value) -> (u16, Value) {
    http_json("POST", &format!("{base}{path}"), Some(token), Some(body))
        .await
        .unwrap()
}

async fn timers(base: &str, token: &str, child_id: &str) -> Value {
    let (status, body) = http_json(
        "GET",
        &format!("{base}/timers?child_id={child_id}"),
        Some(token),
        None,
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "list timers: {body}");
    body
}

#[tokio::test]
async fn timer_start_rejects_blank_kind() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    for kind in ["", "   "] {
        let (status, body) = post(
            &base,
            &token,
            "/timers",
            json!({"child_id": child_id, "kind": kind}),
        )
        .await;
        assert_eq!(status, 400, "kind {kind:?}: {body}");
        assert_eq!(body["error"], "kind required (e.g. sleep, feed_breast)");
        assert_eq!(timers(&base, &token, &child_id).await, json!([]));
    }
}

#[tokio::test]
async fn timer_start_normalizes_kind_case_and_whitespace() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    let (status, timer) = post(
        &base,
        &token,
        "/timers",
        json!({"child_id": child_id, "kind": "  Sleep "}),
    )
    .await;
    assert_eq!(status, 200, "start: {timer}");
    assert_eq!(timer["kind"], "sleep");
    assert_eq!(timers(&base, &token, &child_id).await, json!([timer]));
}

#[tokio::test]
async fn feed_breast_timer_requires_side() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    for body in [
        json!({"child_id": child_id, "kind": "feed_breast"}),
        json!({"child_id": child_id, "kind": "feed_breast", "side": null}),
        json!({"child_id": child_id, "kind": "feed_breast", "side": "X"}),
        json!({"child_id": child_id, "kind": "feed_breast", "side": "   "}),
    ] {
        let (status, response) = post(&base, &token, "/timers", body).await;
        assert_eq!(status, 400, "{response}");
        assert_eq!(response["error"], "feed_breast timer requires side L or R");
        assert_eq!(timers(&base, &token, &child_id).await, json!([]));
    }
}

#[tokio::test]
async fn timer_start_normalizes_side() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    for (kind, side, expected) in [
        ("feed_breast", " r ", json!("R")),
        ("feed_breast", "both", json!("BOTH")),
        ("sleep", "L", json!("L")),
        ("sleep", "X", Value::Null),
    ] {
        let (status, timer) = post(
            &base,
            &token,
            "/timers",
            json!({"child_id": child_id, "kind": kind, "side": side}),
        )
        .await;
        assert_eq!(status, 200, "{kind} with side {side:?}: {timer}");
        assert_eq!(timer["side"], expected);
        let stored = timers(&base, &token, &child_id).await;
        let stored = stored
            .as_array()
            .unwrap()
            .iter()
            .find(|stored| stored["id"] == timer["id"])
            .unwrap();
        assert_eq!(stored, &timer);
    }
}

#[tokio::test]
async fn activity_timer_kinds_start_without_side() {
    let (base, _dir) = spawn_server().await;
    let (token, child_id) = parent_with_child(&base, "parent@example.com").await;
    for kind in ["walk", "car_ride", "crying"] {
        let (status, timer) = post(
            &base,
            &token,
            "/timers",
            json!({"child_id": child_id, "kind": kind}),
        )
        .await;
        assert_eq!(status, 200, "{kind}: {timer}");
        assert_eq!(timer["kind"], kind);
        assert_eq!(timer["state"], "running");
        assert!(timer["side"].is_null(), "{timer}");
    }
}
