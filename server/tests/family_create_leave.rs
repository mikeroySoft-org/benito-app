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
        "benito-family-create-leave-{}",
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

async fn request(base: &str, token: &str, method: &str, path: &str, body: Option<Value>) -> Value {
    let (status, body) = http_json(method, &format!("{base}{path}"), Some(token), body)
        .await
        .unwrap();
    assert_eq!(status, 200, "{method} {path}: {body}");
    body
}

async fn create_family(base: &str, token: &str, name: &str) -> Value {
    request(
        base,
        token,
        "POST",
        "/families",
        Some(json!({"name": name, "child_name": "Baby"})),
    )
    .await
}

async fn join_family(base: &str, token: &str, family: &Value) {
    request(
        base,
        token,
        "POST",
        "/families/join",
        Some(json!({"invite_code": family["invite_code"]})),
    )
    .await;
}

#[tokio::test]
async fn create_family_requires_auth() {
    let (base, _dir) = spawn_server().await;
    for token in [None, Some("bogus")] {
        let (status, body) = http_json(
            "POST",
            &format!("{base}/families"),
            token,
            Some(json!({"name": "F", "child_name": "Baby"})),
        )
        .await
        .unwrap();
        assert_eq!(status, 401, "{body}");
        assert_eq!(body["error"], "unauthorized");
    }
}

#[tokio::test]
async fn create_family_trims_names_and_returns_invite_code() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    let created = request(
        &base,
        &token,
        "POST",
        "/families",
        Some(json!({
            "name": "  Rossi  ", "child_name": " Ben ",
            "child_birthdate": "2026-01-02", "child_sex": "male"
        })),
    )
    .await;
    assert_eq!(created["family"]["name"], "Rossi");
    assert_eq!(created["child"]["name"], "Ben");
    assert_eq!(created["child"]["birthdate"], "2026-01-02");
    assert_eq!(created["child"]["sex"], "male");
    assert_eq!(created["child"]["family_id"], created["family"]["id"]);
    assert_eq!(created["invite_code"], created["family"]["invite_code"]);
    assert!(!created["invite_code"].as_str().unwrap().is_empty());
    let me = request(&base, &token, "GET", "/me", None).await;
    assert_eq!(me["family"]["id"], created["family"]["id"]);
    assert_eq!(me["role"], "parent");
    let children = request(&base, &token, "GET", "/children", None).await;
    assert_eq!(children, json!([created["child"]]));
}

#[tokio::test]
async fn create_family_when_already_in_family_conflicts() {
    let (base, dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    let created = create_family(&base, &token, "First").await;
    let db = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let count = || {
        db.query_row("SELECT COUNT(*) FROM families", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let before = count();
    let (status, body) = http_json(
        "POST",
        &format!("{base}/families"),
        Some(&token),
        Some(json!({"name": "Second", "child_name": "Other baby"})),
    )
    .await
    .unwrap();
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"], "already in a family");
    assert_eq!(count(), before);
    let children = request(&base, &token, "GET", "/children", None).await;
    assert_eq!(children, json!([created["child"]]));
}

#[tokio::test]
async fn leave_family_requires_auth() {
    let (base, _dir) = spawn_server().await;
    for token in [None, Some("bogus")] {
        let (status, body) = http_json("POST", &format!("{base}/families/leave"), token, None)
            .await
            .unwrap();
        assert_eq!(status, 401, "{body}");
        assert_eq!(body["error"], "unauthorized");
    }
}

#[tokio::test]
async fn leave_family_without_family_is_not_found() {
    let (base, _dir) = spawn_server().await;
    let token = register(&base, "parent@example.com").await;
    let (status, body) = http_json(
        "POST",
        &format!("{base}/families/leave"),
        Some(&token),
        None,
    )
    .await
    .unwrap();
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"], "no family");
}

#[tokio::test]
async fn leave_family_keeps_data_for_remaining_members() {
    let (base, _dir) = spawn_server().await;
    let a = register(&base, "a@example.com").await;
    let b = register(&base, "b@example.com").await;
    let created = create_family(&base, &a, "Family A").await;
    let child_id = created["child"]["id"].as_str().unwrap();
    let event = request(
        &base,
        &a,
        "POST",
        "/events",
        Some(json!({"child_id": child_id, "type": "sleep", "started_at": "2026-01-02T12:00:00Z"})),
    )
    .await;
    join_family(&base, &b, &created).await;
    let left = request(&base, &b, "POST", "/families/leave", None).await;
    assert_eq!(left, json!({"left": true}));
    let me = request(&base, &b, "GET", "/me", None).await;
    assert_eq!(me["family"], Value::Null);
    let children = request(&base, &b, "GET", "/children", None).await;
    assert_eq!(children, json!([]));
    let me = request(&base, &a, "GET", "/me", None).await;
    assert_eq!(me["family"]["id"], created["family"]["id"]);
    let children = request(&base, &a, "GET", "/children", None).await;
    assert_eq!(children, json!([created["child"]]));
    let path = format!("/events?child_id={child_id}");
    let events = request(&base, &a, "GET", &path, None).await;
    assert_eq!(events, json!([event]));
    let (status, body) = http_json("GET", &format!("{base}{path}"), Some(&b), None)
        .await
        .unwrap();
    assert_eq!(status, 401, "{body}");
}

#[tokio::test]
async fn leave_family_then_create_new_family() {
    let (base, _dir) = spawn_server().await;
    let a = register(&base, "a@example.com").await;
    let b = register(&base, "b@example.com").await;
    let original = create_family(&base, &a, "Family A").await;
    join_family(&base, &b, &original).await;
    let left = request(&base, &b, "POST", "/families/leave", None).await;
    assert_eq!(left, json!({"left": true}));
    let new = create_family(&base, &b, "Family B").await;
    assert_ne!(new["family"]["id"], original["family"]["id"]);
}
