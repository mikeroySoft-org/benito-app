async fn spawn_server() -> (String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("benito-cors-routing-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let state = benito_server::app_state(db_path.to_str().unwrap(), "test-secret").unwrap();
    let app = benito_server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), dir)
}

async fn http(method: reqwest::Method, path: &str, headers: &[(&str, &str)]) -> reqwest::Response {
    let (base, dir) = spawn_server().await;
    let mut request = reqwest::Client::new().request(method, format!("{base}{path}"));
    for &(name, value) in headers {
        request = request.header(name, value);
    }
    let response = request.send().await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    response
}

#[tokio::test]
async fn simple_request_gets_cors_allow_origin() {
    let response = http(
        reqwest::Method::GET,
        "/health",
        &[("Origin", "https://example.com")],
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
}

#[tokio::test]
async fn preflight_is_answered_without_auth() {
    let response = http(
        reqwest::Method::OPTIONS,
        "/events",
        &[
            ("Origin", "https://example.com"),
            ("Access-Control-Request-Method", "POST"),
            (
                "Access-Control-Request-Headers",
                "authorization,content-type",
            ),
        ],
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
    assert_eq!(response.headers()["access-control-allow-methods"], "*");
    assert_eq!(response.headers()["access-control-allow-headers"], "*");
}

#[tokio::test]
async fn protected_route_401_still_has_cors_header() {
    let response = http(
        reqwest::Method::GET,
        "/me",
        &[("Origin", "https://example.com")],
    )
    .await;
    assert_eq!(response.status(), 401);
    assert_eq!(response.headers()["access-control-allow-origin"], "*");
}

#[tokio::test]
async fn unknown_route_is_404() {
    let response = http(reqwest::Method::GET, "/no-such-route", &[]).await;
    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn wrong_method_is_405() {
    let response = http(reqwest::Method::DELETE, "/health", &[]).await;
    assert_eq!(response.status(), 405);
}
