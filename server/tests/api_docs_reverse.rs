use std::{fs, path::Path};

const METHODS: [&str; 5] = ["GET", "POST", "PATCH", "DELETE", "PUT"];

fn parse_doc_rows(doc: &str) -> Vec<(&str, Vec<&str>)> {
    doc.lines()
        .filter_map(|line| {
            let mut cells = line.trim().strip_prefix('|')?.split('|');
            let path = cells.next()?.trim().strip_prefix('`')?.strip_suffix('`')?;
            if !path.starts_with('/') {
                return None;
            }
            let methods = cells.next()?.split('(').next()?;
            let methods = methods
                .split(|c: char| !c.is_ascii_alphabetic())
                .filter(|method| METHODS.contains(method))
                .collect();
            Some((path, methods))
        })
        .collect()
}

fn route_sources() -> Vec<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    ["src/lib.rs", "src/routes/mod.rs"]
        .iter()
        .map(|file| fs::read_to_string(root.join(file)).expect("read route source"))
        .collect()
}

fn extract_routes(source: &str) -> impl Iterator<Item = (&str, &str)> {
    source.split(".route(").skip(1).filter_map(|call| {
        let literal = call.trim_start().strip_prefix('"')?;
        let (path, rest) = literal.split_once('"')?;
        let mut depth = 1;
        let end = rest.char_indices().find_map(|(index, ch)| {
            match ch {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(index)
        })?;
        Some((path, &rest[..end]))
    })
}

fn api_doc() -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/server-api.md"))
        .expect("read docs/server-api.md")
}

#[test]
fn documented_api_paths_are_registered() {
    let sources = route_sources();
    let paths: Vec<_> = sources
        .iter()
        .flat_map(|source| extract_routes(source).map(|(path, _)| path))
        .collect();
    for (path, _) in parse_doc_rows(&api_doc()) {
        assert!(
            paths.contains(&path),
            "documented path {path} is not registered"
        );
    }
}

#[test]
fn documented_api_methods_are_registered() {
    let sources = route_sources();
    let routes: Vec<_> = sources
        .iter()
        .flat_map(|source| extract_routes(source))
        .collect();
    for (path, methods) in parse_doc_rows(&api_doc()) {
        for method in methods {
            let name = method.to_ascii_lowercase();
            let registered = routes.iter().any(|(route_path, chain)| {
                *route_path == path
                    && chain.split('(').any(|prefix| {
                        prefix
                            .trim_end()
                            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .next()
                            == Some(name.as_str())
                    })
            });
            assert!(
                registered,
                "documented method {method} for {path} is not registered"
            );
        }
    }
}

#[test]
fn documented_api_scan_is_not_empty() {
    assert!(
        parse_doc_rows(&api_doc()).len() >= 30,
        "expected at least 30 documented path rows"
    );
}

#[test]
fn api_doc_row_parser_reads_paths_and_methods() {
    let snippet = "\
| Path | Methods | Purpose |
|---|---|---|
| `/health` | GET | Health. |
| `/events` | GET, POST | Events. |
| `/sync` | GET (WebSocket upgrade) | Sync. |
Prose mentions `/not-a-route` outside a table.
";
    assert_eq!(
        parse_doc_rows(snippet),
        vec![
            ("/health", vec!["GET"]),
            ("/events", vec!["GET", "POST"]),
            ("/sync", vec!["GET"]),
        ]
    );
}
