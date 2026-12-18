use std::{fs, path::Path};

fn extract_routes(source: &str) -> impl Iterator<Item = &str> {
    source.split(".route(").skip(1).filter_map(|call| {
        let literal = call.trim_start().strip_prefix('"')?;
        let (path, _) = literal.split_once('"')?;
        Some(path)
    })
}

fn route_sources() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    ["src/lib.rs", "src/routes/mod.rs"]
        .iter()
        .map(|file| fs::read_to_string(root.join(file)).expect("read route source"))
        .collect()
}

#[test]
fn every_registered_route_is_documented() {
    let sources = route_sources();
    let paths: Vec<_> = sources
        .iter()
        .flat_map(|source| extract_routes(source))
        .collect();
    assert!(paths.len() >= 30, "expected at least 30 registered paths");
    let doc =
        fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/server-api.md"))
            .expect("read docs/server-api.md");
    for path in paths {
        assert!(
            doc.contains(&format!("`{path}`")),
            "missing route {path}: document it in docs/server-api.md"
        );
    }
}

#[test]
fn route_extractor_finds_the_routes() {
    let sources = route_sources();
    let paths: Vec<_> = sources
        .iter()
        .flat_map(|source| extract_routes(source))
        .collect();
    assert!(paths.len() >= 30, "expected at least 30 registered paths");
    for path in [
        "/sync",
        "/export.csv",
        "/live-activity/tokens",
        "/timers/{id}/pause",
    ] {
        assert!(paths.contains(&path), "extractor missed {path}");
    }
    assert_eq!(
        extract_routes(".route(\"/one\", get(handler)).route(\n  \"/two/{id}\", post(handler))")
            .collect::<Vec<_>>(),
        ["/one", "/two/{id}"]
    );
}
