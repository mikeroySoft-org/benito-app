use std::{collections::BTreeSet, fs, path::Path};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).expect("read wiring file")
}

// Only the indented block belonging to this key, not a similarly named root key.
fn block<'a>(text: &'a str, key: &str) -> Vec<&'a str> {
    let mut lines = text.lines();
    let header = lines
        .find(|line| line.trim() == format!("{key}:"))
        .expect("compose block exists");
    let indent = header.len() - header.trim_start().len();
    lines
        .take_while(|line| line.trim().is_empty() || line.len() - line.trim_start().len() > indent)
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

fn unquote(value: &str) -> &str {
    value.trim().trim_matches(['"', '\''])
}

fn value<'a>(lines: &[&'a str], key: &str) -> &'a str {
    lines
        .iter()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(name, value)| (name == key).then(|| unquote(value)))
        .expect("compose key exists")
}

fn compose_port(mapping: &str) -> (Option<&str>, &str, u16) {
    let mapping = unquote(mapping.trim().trim_start_matches('-').trim());
    let (host, container) = mapping.rsplit_once(':').expect("published port");
    // Do not split the colon in a Compose ${NAME:-default} expression.
    let (ip, port) = if host.starts_with("${") {
        (None, host)
    } else if let Some((ip, port)) = host.split_once(':') {
        (Some(ip), port)
    } else {
        (None, host)
    };
    (ip, port, container.parse().expect("container port"))
}

fn docker_env(text: &str) -> Vec<(&str, &str)> {
    let mut pairs = Vec::new();
    let mut continuation = false;
    for line in text.lines().map(str::trim) {
        let body = if let Some(body) = line.strip_prefix("ENV ") {
            body
        } else if continuation {
            line
        } else {
            continue;
        };
        continuation = body.ends_with('\\');
        for pair in body.trim_end_matches('\\').split_whitespace() {
            pairs.push(pair.split_once('=').expect("Docker ENV name=value"));
        }
    }
    pairs
}

#[test]
fn compose_build_context_and_dockerfile_exist() {
    let compose = read("docker-compose.yml");
    let build = block(&compose, "build");
    assert_eq!(value(&build, "context"), "./server");
    assert_eq!(value(&build, "dockerfile"), "Dockerfile");
    assert!(root().join("server/Dockerfile").is_file());
}

#[test]
fn dockerfile_copy_sources_exist() {
    let docker = read("server/Dockerfile");
    let mut builder = false;
    let mut sources = Vec::new();
    for line in docker.lines() {
        if line.starts_with("FROM ") {
            builder = line.ends_with(" AS builder");
        } else if builder {
            if let Some(copy) = line.strip_prefix("COPY ") {
                let mut words: Vec<_> = copy.split_whitespace().collect();
                words.pop().expect("COPY destination");
                sources.extend(words);
            }
        }
    }
    for required in ["Cargo.toml", "Cargo.lock*", "migrations", "src"] {
        assert!(sources.contains(&required), "missing COPY {required}");
    }
    for source in sources {
        let source = if source == "Cargo.lock*" {
            "Cargo.lock"
        } else {
            source
        };
        assert!(root().join("server").join(source).exists(), "COPY {source}");
    }
}

#[test]
fn database_path_is_on_the_data_volume() {
    let docker = read("server/Dockerfile");
    let env = docker_env(&docker);
    let database = env
        .iter()
        .find(|(name, _)| *name == "DATABASE_PATH")
        .unwrap()
        .1;
    let volumes: Vec<String> = serde_json::from_str(
        docker
            .lines()
            .find_map(|line| line.strip_prefix("VOLUME "))
            .unwrap(),
    )
    .expect("Docker VOLUME array");
    let directory = volumes
        .iter()
        .find(|directory| {
            Path::new(database).starts_with(directory)
                && Path::new(database) != Path::new(directory)
        })
        .expect("database is inside a Docker volume");
    let compose = read("docker-compose.yml");
    assert_eq!(
        value(&block(&compose, "environment"), "DATABASE_PATH"),
        database
    );
    assert!(block(&compose, "volumes").iter().any(|mount| {
        mount
            .strip_prefix("- ")
            .and_then(|mount| mount.split_once(':'))
            .is_some_and(|(source, target)| !source.is_empty() && target == directory)
    }));
}

#[test]
fn published_port_is_loopback_and_matches_expose() {
    let docker = read("server/Dockerfile");
    let exposed: u16 = docker
        .lines()
        .find_map(|line| line.strip_prefix("EXPOSE "))
        .unwrap()
        .parse()
        .unwrap();
    let compose = read("docker-compose.yml");
    let ports = block(&compose, "ports");
    assert!(!ports.is_empty());
    for mapping in ports {
        let (ip, _, container) = compose_port(mapping);
        assert_eq!(
            ip,
            Some("127.0.0.1"),
            "published port must be loopback-only"
        );
        assert_eq!(container, exposed);
    }
}

fn collect_env_names(dir: &Path, names: &mut BTreeSet<String>) {
    for entry in fs::read_dir(dir).expect("read source directory") {
        let path = entry.expect("read source entry").path();
        if path.is_dir() {
            collect_env_names(&path, names);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = fs::read_to_string(&path).expect("read Rust source");
            for suffix in source.split("env::var").skip(1) {
                let suffix = suffix.strip_prefix("_os").unwrap_or(suffix).trim_start();
                let Some(argument) = suffix.strip_prefix('(') else {
                    continue;
                };
                let Some(literal) = argument.trim_start().strip_prefix('"') else {
                    continue;
                };
                if let Some((name, rest)) = literal.split_once('"') {
                    if rest.trim_start().starts_with(')') {
                        names.insert(name.to_owned());
                    }
                }
            }
        }
    }
}

#[test]
fn docker_env_names_are_read_by_the_server() {
    let mut names = BTreeSet::new();
    collect_env_names(&root().join("server/src"), &mut names);
    let docker = read("server/Dockerfile");
    let env = docker_env(&docker);
    let compose = read("docker-compose.yml");
    let environment = block(&compose, "environment");
    for required in ["BIND_ADDR", "DATABASE_PATH", "SESSION_SECRET"] {
        assert!(env.iter().any(|(name, _)| *name == required));
        assert!(!value(&environment, required).is_empty());
        assert!(names.contains(required), "server does not read {required}");
    }
    for name in env.iter().map(|(name, _)| *name).chain(
        environment
            .iter()
            .map(|line| line.split_once(':').expect("environment pair").0),
    ) {
        if name != "RUST_LOG" {
            assert!(names.contains(name), "server does not read {name}");
        }
    }
}

#[test]
fn docker_parsers_read_ports_and_env() {
    assert_eq!(
        compose_port(r#"- "127.0.0.1:${BENITO_PORT:-9090}:8080""#),
        (Some("127.0.0.1"), "${BENITO_PORT:-9090}", 8080)
    );
    assert_eq!(compose_port("9090:8080"), (None, "9090", 8080));
    assert_eq!(
        compose_port("${BENITO_PORT:-9090}:8080"),
        (None, "${BENITO_PORT:-9090}", 8080)
    );
    assert_eq!(docker_env("ENV BIND_ADDR=0.0.0.0:8080 \\\n DATABASE_PATH=/data/data.db \\\n SESSION_SECRET=secret\nEXPOSE 8080\nENV RUST_LOG=info"),
        vec![("BIND_ADDR", "0.0.0.0:8080"), ("DATABASE_PATH", "/data/data.db"),
             ("SESSION_SECRET", "secret"), ("RUST_LOG", "info")]);
}
