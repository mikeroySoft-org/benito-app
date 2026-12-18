//! Public health and server identity contracts.
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::Request;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Value};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-health-info-{}", uuid::Uuid::new_v4()));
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

#[tokio::test]
async fn health_is_public_and_reports_ok() {
    let (base, _dir) = spawn_server().await;
    let (status, body) = http_json("GET", &format!("{base}/health"), None, None)
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "benito-server");

    let (status, with_bearer) =
        http_json("GET", &format!("{base}/health"), Some("unused-token"), None)
            .await
            .unwrap();
    assert_eq!(status, 200);
    assert_eq!(with_bearer, body);
}

#[tokio::test]
async fn health_version_matches_crate() {
    let (base, _dir) = spawn_server().await;
    let (status, body) = http_json("GET", &format!("{base}/health"), None, None)
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn server_info_version_and_features() {
    let (base, _dir) = spawn_server().await;
    let (status, info) = http_json("GET", &format!("{base}/server/info"), None, None)
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(info["service"], "benito-server");
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        info["features"],
        json!([
            "device_auth",
            "invites",
            "caregiver_role",
            "client_event_ids"
        ])
    );
    let (status, health) = http_json("GET", &format!("{base}/health"), None, None)
        .await
        .unwrap();
    assert_eq!(status, 200);
    assert_eq!(info["version"], health["version"]);
}

#[tokio::test]
async fn server_info_advertised_urls_are_parsed() {
    struct RestorePublicUrls(Option<std::ffi::OsString>);

    impl Drop for RestorePublicUrls {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("BENITO_PUBLIC_URLS", value),
                None => std::env::remove_var("BENITO_PUBLIC_URLS"),
            }
        }
    }

    // Only this test mutates the variable; parallel tests do not assert on URLs.
    let _restore = RestorePublicUrls(std::env::var_os("BENITO_PUBLIC_URLS"));
    std::env::remove_var("BENITO_PUBLIC_URLS");
    let (base, _dir) = spawn_server().await;
    let url = format!("{base}/server/info");
    let (status, info) = http_json("GET", &url, None, None).await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(info["advertised_urls"], json!([]));

    std::env::set_var(
        "BENITO_PUBLIC_URLS",
        "http://192.168.1.1:8080/, https://benito.example.com, ftp://x, not-a-url,  https://ok ",
    );
    let (status, info) = http_json("GET", &url, None, None).await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        info["advertised_urls"],
        json!([
            "http://192.168.1.1:8080",
            "https://benito.example.com",
            "https://ok"
        ])
    );

    std::env::set_var("BENITO_PUBLIC_URLS", "");
    let (status, info) = http_json("GET", &url, None, None).await.unwrap();
    assert_eq!(status, 200);
    assert_eq!(info["advertised_urls"], json!([]));
}
