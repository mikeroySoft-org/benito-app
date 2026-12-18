//! HTTP validation, ownership, and storage rules for Live Activity tokens.
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    // Ensure APNs stays disabled for this process.
    for k in ["APNS_KEY_PATH", "APNS_KEY_ID", "APNS_TEAM_ID", "APNS_TOPIC"] {
        std::env::remove_var(k);
    }
    let dir = std::env::temp_dir().join(format!("benito-la-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let state = benito_server::app_state(db_path.to_str().unwrap(), "test-secret").unwrap();
    assert!(!state.apns.is_enabled());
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
    extra_headers: &[(&str, &str)],
) -> Result<(u16, Value), BoxError> {
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
    let mut builder = Request::builder().method(method).uri(url);
    builder = builder.header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    for (k, v) in extra_headers {
        builder = builder.header(*k, *v);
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
        &[],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "register: {body}");
    body["token"].as_str().unwrap().to_string()
}

async fn parent(base: &str, email: &str) -> String {
    let token = register(base, "Parent", email).await;
    let (status, body) = http_json(
        "POST",
        &format!("{base}/families"),
        Some(&token),
        Some(json!({ "name": "Family", "child_name": "Baby" })),
        &[("x-client-id", "setup")],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
    token
}

fn rows(dir: &std::path::Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT client_id, token FROM live_activity_tokens ORDER BY client_id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

async fn post(base: &str, auth: &str, client: &str, token: &str) {
    let (status, body) = http_json(
        "POST",
        &format!("{base}/live-activity/tokens"),
        Some(auth),
        Some(json!({ "token": token, "apns_env": "sandbox" })),
        &[("x-client-id", client)],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
}

#[tokio::test]
async fn live_activity_requires_client_id() {
    let (base, _dir) = spawn_server().await;
    let auth = parent(&base, "headers@example.com").await;
    for method in ["POST", "DELETE"] {
        for headers in [
            vec![],
            vec![("x-client-id", "")],
            vec![("x-client-id", "   \t")],
        ] {
            let (status, body) = http_json(
                method,
                &format!("{base}/live-activity/tokens"),
                Some(&auth),
                Some(json!({ "token": "ab".repeat(32), "apns_env": "sandbox" })),
                &headers,
            )
            .await
            .unwrap();
            assert_eq!(status, 400, "{method} {headers:?}: {body}");
            assert_eq!(body["error"], "X-Client-Id required");
        }
    }
}

#[tokio::test]
async fn live_activity_requires_auth() {
    let (base, _dir) = spawn_server().await;
    for method in ["POST", "DELETE"] {
        for auth in [None, Some("bogus")] {
            let (status, body) = http_json(
                method,
                &format!("{base}/live-activity/tokens"),
                auth,
                Some(json!({ "token": "ab".repeat(32), "apns_env": "sandbox" })),
                &[("x-client-id", "a1")],
            )
            .await
            .unwrap();
            assert_eq!(status, 401, "{method} {auth:?}: {body}");
            assert_eq!(body["error"], "unauthorized");
        }
    }
}

#[tokio::test]
async fn live_activity_rejects_bad_token_and_env() {
    let (base, dir) = spawn_server().await;
    let auth = parent(&base, "validation@example.com").await;
    let valid = "ab".repeat(32);
    for (token, env, error) in [
        ("a".repeat(62), "sandbox", "token must be"),
        ("a".repeat(63), "sandbox", "token must be"),
        (format!("{}g", "a".repeat(63)), "sandbox", "token must be"),
        (
            valid.clone(),
            "unknown",
            "apns_env must be sandbox or production",
        ),
        (valid.clone(), "", "apns_env must be sandbox or production"),
    ] {
        let (status, body) = http_json(
            "POST",
            &format!("{base}/live-activity/tokens"),
            Some(&auth),
            Some(json!({ "token": token, "apns_env": env })),
            &[("x-client-id", "a1")],
        )
        .await
        .unwrap();
        assert_eq!(status, 400, "{token} {env:?}: {body}");
        assert!(body["error"].as_str().unwrap().starts_with(error), "{body}");
    }
    assert!(rows(&dir).is_empty());
    let (status, body) = http_json(
        "POST",
        &format!("{base}/live-activity/tokens"),
        Some(&auth),
        Some(json!({ "token": valid, "apns_env": "prod" })),
        &[("x-client-id", "a1")],
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["apns_env"], "production");
}

#[tokio::test]
async fn live_activity_requires_family() {
    let (base, dir) = spawn_server().await;
    let auth = register(&base, "Parent", "no-family@example.com").await;
    let (status, body) = http_json(
        "POST",
        &format!("{base}/live-activity/tokens"),
        Some(&auth),
        Some(json!({ "token": "ab".repeat(32), "apns_env": "sandbox" })),
        &[("x-client-id", "a1")],
    )
    .await
    .unwrap();
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"], "not in a family");
    assert!(rows(&dir).is_empty());
}

#[tokio::test]
async fn live_activity_token_is_stored_lowercase() {
    let (base, dir) = spawn_server().await;
    let auth = parent(&base, "lowercase@example.com").await;
    for activity_id in ["", "   "] {
        let (status, body) = http_json(
            "POST",
            &format!("{base}/live-activity/tokens"),
            Some(&auth),
            Some(json!({ "token": format!("  {}  ", "AB".repeat(32)),
                "apns_env": "sandbox", "activity_id": activity_id })),
            &[("x-client-id", "a1")],
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{body}");
        assert_eq!(rows(&dir), vec![("a1".into(), "ab".repeat(32))]);
        let conn = rusqlite::Connection::open(dir.join("test.db")).unwrap();
        let stored: Option<String> = conn
            .query_row("SELECT activity_id FROM live_activity_tokens", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(stored, None);
    }
}

#[tokio::test]
async fn live_activity_token_moves_between_devices() {
    let (base, dir) = spawn_server().await;
    let auth = parent(&base, "moves@example.com").await;
    let old = "ab".repeat(32);
    let new = "cd".repeat(32);
    post(&base, &auth, "a1", &old).await;
    assert_eq!(rows(&dir), vec![("a1".into(), old)]);
    post(&base, &auth, "a1", &new).await;
    assert_eq!(rows(&dir), vec![("a1".into(), new.clone())]);
    post(&base, &auth, "a2", &new).await;
    assert_eq!(rows(&dir), vec![("a2".into(), new)]);
}

#[tokio::test]
async fn live_activity_delete_is_user_scoped() {
    let (base, dir) = spawn_server().await;
    let a = parent(&base, "a@example.com").await;
    let b = parent(&base, "b@example.com").await;
    let token = "ab".repeat(32);
    post(&base, &a, "a1", &token).await;
    for (auth, query, deleted) in [
        (&b, token.clone(), 0),
        (&a, token.to_uppercase(), 1),
        (&a, token.to_uppercase(), 0),
    ] {
        let (status, body) = http_json(
            "DELETE",
            &format!("{base}/live-activity/tokens?token={query}"),
            Some(auth),
            None,
            &[("x-client-id", "a1")],
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, json!({ "ok": true, "deleted": deleted }));
        if auth == &b {
            assert_eq!(rows(&dir), vec![("a1".into(), token.clone())]);
        } else {
            assert!(rows(&dir).is_empty());
        }
    }
}

#[tokio::test]
async fn live_activity_delete_by_client() {
    let (base, dir) = spawn_server().await;
    let auth = parent(&base, "clients@example.com").await;
    let a1 = "ab".repeat(32);
    let a2 = "cd".repeat(32);
    for query in ["", "?token="] {
        post(&base, &auth, "a1", &a1).await;
        post(&base, &auth, "a2", &a2).await;
        let (status, body) = http_json(
            "DELETE",
            &format!("{base}/live-activity/tokens{query}"),
            Some(&auth),
            None,
            &[("x-client-id", "a1")],
        )
        .await
        .unwrap();
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, json!({ "ok": true, "deleted": 1 }));
        assert_eq!(rows(&dir), vec![("a2".into(), a2.clone())]);
    }
}
