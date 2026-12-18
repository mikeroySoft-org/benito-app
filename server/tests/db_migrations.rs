use std::collections::BTreeMap;
use std::path::PathBuf;

use benito_server::db;
use rusqlite::Connection;
use uuid::Uuid;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("benito-db-migrations-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn schema(conn: &Connection) -> BTreeMap<String, Vec<String>> {
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    tables
        .into_iter()
        .map(|table| {
            let columns = conn
                .prepare("SELECT name FROM pragma_table_info(?1) ORDER BY name")
                .unwrap()
                .query_map([&table], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<String>>>()
                .unwrap();
            (table, columns)
        })
        .collect()
}

fn assert_migrated_columns(conn: &Connection) {
    let schema = schema(conn);
    for (table, column) in [
        ("timers", "side"),
        ("timers", "paused_at"),
        ("timers", "paused_seconds"),
        ("family_members", "expires_at"),
        ("sessions", "device_id"),
    ] {
        assert!(
            schema[table].iter().any(|name| name == column),
            "{table}.{column}"
        );
    }
}

fn server_id(conn: &Connection) -> String {
    let id: String = conn
        .query_row(
            "SELECT value FROM server_meta WHERE key = 'server_id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    Uuid::parse_str(&id).expect("server_id must be a UUID");
    id
}

#[test]
fn fresh_open_creates_schema() {
    let dir = TestDir::new();
    let path = dir.0.join("missing/nested/test.db");
    assert!(!path.parent().unwrap().exists());
    let db = db::open(path.to_str().unwrap()).unwrap();
    assert!(path.is_file());
    let conn = db.lock().unwrap();
    let schema = schema(&conn);
    for table in [
        "users",
        "families",
        "family_members",
        "children",
        "events",
        "timers",
        "reminders",
        "sessions",
        "pairing_tokens",
        "live_activity_tokens",
        "devices",
        "family_invites",
        "server_meta",
    ] {
        assert!(schema.contains_key(table), "missing table {table}");
    }
    assert_migrated_columns(&conn);
}

#[test]
fn reopen_is_idempotent_and_keeps_server_id() {
    let dir = TestDir::new();
    let path = dir.0.join("test.db");
    let (before, id) = {
        let db = db::open(path.to_str().unwrap()).unwrap();
        let conn = db.lock().unwrap();
        (schema(&conn), server_id(&conn))
    };
    let db = db::open(path.to_str().unwrap()).unwrap();
    let conn = db.lock().unwrap();
    assert_eq!(schema(&conn), before);
    assert_eq!(server_id(&conn), id);
}

#[test]
fn upgrade_from_001_keeps_rows_and_adds_columns() {
    let dir = TestDir::new();
    let path = dir.0.join("test.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(include_str!("../migrations/001_init.sql"))
            .unwrap();
        conn.execute_batch(
            "INSERT INTO users VALUES ('user', 'Parent', 'parent@example.test', 'hash', '2026-01-01');
             INSERT INTO families VALUES ('family', 'Family', 'invite', '2026-01-01');
             INSERT INTO children VALUES ('child', 'family', 'Baby', NULL, NULL, '2026-01-01');
             INSERT INTO timers (id, child_id, kind, started_at, started_by, updated_at)
             VALUES ('timer', 'child', 'sleep', '2026-01-01', 'user', '2026-01-01');"
        ).unwrap();
    }
    let db = db::open(path.to_str().unwrap()).unwrap();
    let conn = db.lock().unwrap();
    let rows: (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    ) = conn
        .query_row(
            "SELECT u.id, u.name, u.email, u.password_hash, f.id, f.name, f.invite_code, c.name
         FROM users u JOIN timers t ON t.started_by = u.id
         JOIN children c ON c.id = t.child_id JOIN families f ON f.id = c.family_id
         WHERE t.id = 'timer' AND c.id = 'child'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(
        rows,
        (
            "user".into(),
            "Parent".into(),
            "parent@example.test".into(),
            "hash".into(),
            "family".into(),
            "Family".into(),
            "invite".into(),
            "Baby".into()
        )
    );
    let timer: (String, String, String, i64, Option<String>, Option<String>) = conn.query_row(
        "SELECT kind, started_at, state, paused_seconds, paused_at, side FROM timers WHERE id = 'timer'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)),
    ).unwrap();
    assert_eq!(
        timer,
        (
            "sleep".into(),
            "2026-01-01".into(),
            "running".into(),
            0,
            None,
            None
        )
    );
    assert_migrated_columns(&conn);
    server_id(&conn);
}

#[test]
fn open_sets_foreign_keys_and_wal() {
    let dir = TestDir::new();
    let path = dir.0.join("test.db");
    let db = db::open(path.to_str().unwrap()).unwrap();
    let conn = db.lock().unwrap();
    let foreign_keys: i64 = conn
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .unwrap();
    let journal_mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(foreign_keys, 1);
    assert_eq!(journal_mode, "wal");
}

#[test]
fn open_fails_when_parent_is_a_file() {
    let dir = TestDir::new();
    let parent = dir.0.join("not-a-directory");
    std::fs::write(&parent, b"regular file").unwrap();
    let path = parent.join("test.db");
    let error = db::open(path.to_str().unwrap()).unwrap_err();
    assert!(
        error.to_string().contains(parent.to_str().unwrap()),
        "{error:#}"
    );
}
