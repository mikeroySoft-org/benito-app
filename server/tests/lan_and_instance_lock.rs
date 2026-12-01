use std::net::SocketAddr;
use std::path::Path;

use benito_server::instance_lock::lock_path;
use benito_server::lan::{lan_port, parse_bind_addrs};

#[cfg(unix)]
use benito_server::instance_lock::InstanceLock;

#[cfg(unix)]
struct TestDir(std::path::PathBuf);

#[cfg(unix)]
impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("benito-lan-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

#[cfg(unix)]
impl Drop for TestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn parse_bind_addrs_handles_ipv6_whitespace_and_errors() {
    let expected: Vec<SocketAddr> = ["127.0.0.1:8080", "[::1]:8080", "0.0.0.0:8081"]
        .map(|addr| addr.parse().unwrap())
        .into();
    assert_eq!(
        parse_bind_addrs(" \t127.0.0.1:8080, [::1]:8080 , 0.0.0.0:8081, \n").unwrap(),
        expected
    );
    assert!(parse_bind_addrs("").unwrap().is_empty());
    assert!(parse_bind_addrs(",,").unwrap().is_empty());
    assert!(parse_bind_addrs("127.0.0.1:8080,nope").is_err());
    assert!(parse_bind_addrs("127.0.0.1:65536").is_err());
}

#[test]
fn lan_port_picks_first_non_loopback() {
    for (raw, expected) in [
        (
            "127.0.0.1:9000,[::1]:9001,0.0.0.0:9002,[::]:9003",
            Some(9002),
        ),
        ("[::1]:9000,[::]:9001,192.168.1.10:9002", Some(9001)),
        ("127.0.0.1:9000,192.168.1.10:9001,0.0.0.0:9002", Some(9001)),
        ("127.0.0.1:9000,[::1]:9001", None),
        ("", None),
    ] {
        assert_eq!(lan_port(&parse_bind_addrs(raw).unwrap()), expected, "{raw}");
    }
}

#[test]
fn lock_path_appends_lock_suffix() {
    let dir = std::env::temp_dir().join(format!("benito-lock-path-{}", uuid::Uuid::new_v4()));
    let db = dir.join("a/b.db");
    let path = lock_path(&db);
    assert_eq!(path, dir.join("a/b.db.lock"));
    assert_eq!(path.parent(), db.parent());
    assert_eq!(path.file_name(), Some(Path::new("b.db.lock").as_os_str()));
}

#[cfg(unix)]
#[test]
fn second_lock_is_refused_with_clear_error() {
    let dir = TestDir::new();
    let db = dir.0.join("test.db");
    let _first = InstanceLock::acquire(&db).unwrap();
    let error = InstanceLock::acquire(&db).unwrap_err().to_string();
    assert!(error.contains(db.to_str().unwrap()), "{error}");
    assert!(error.contains("another benito-server"), "{error}");
}

#[cfg(unix)]
#[test]
fn lock_is_released_on_drop() {
    let dir = TestDir::new();
    let db = dir.0.join("test.db");
    let first = InstanceLock::acquire(&db).unwrap();
    drop(first);
    let _second = InstanceLock::acquire(&db).unwrap();
}

#[cfg(unix)]
#[test]
fn locks_are_per_database_and_create_parent_dirs() {
    let dir = TestDir::new();
    let parent = dir.0.join("missing/nested");
    assert!(!parent.exists());
    let first_db = parent.join("first.db");
    let second_db = parent.join("second.db");
    let _first = InstanceLock::acquire(&first_db).unwrap();
    assert!(parent.is_dir());
    let _second = InstanceLock::acquire(&second_db).unwrap();
    assert!(lock_path(&first_db).is_file());
    assert!(lock_path(&second_db).is_file());
}
