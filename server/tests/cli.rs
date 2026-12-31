use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("benito-cli-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn database(&self) -> PathBuf {
        self.0.join("live.db")
    }

    fn run(&self, args: &[&OsStr], backup_dir: Option<&OsStr>) -> Output {
        let cwd = self.0.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&cwd).unwrap();
        let dotenv = cwd.join("empty.env");
        std::fs::write(&dotenv, "").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_benito-server"));
        command
            .args(args)
            .current_dir(cwd)
            .env("BENITO_BONJOUR", "0")
            .env("BENITO_DB", self.database())
            .env("DATABASE_PATH", self.database())
            .env_remove("DATABASE_URL")
            .env("BENITO_ENV_FILE", dotenv)
            .env("SESSION_SECRET", "cli-test-secret")
            .env("BIND_ADDR", "127.0.0.1:0")
            .env_remove("BENITO_BACKUP_DIR");
        if let Some(dir) = backup_dir {
            command.env("BENITO_BACKUP_DIR", dir);
        }
        command.output().unwrap()
    }

    fn seed_user(&self) {
        let state =
            benito_server::app_state(self.database().to_str().unwrap(), "cli-test-secret").unwrap();
        state.db.lock().unwrap().execute(
            "INSERT INTO users (id, name, email, password_hash, created_at) VALUES ('cli-user','Ana','ana@example.com','x','2026-01-01T00:00:00+00:00')",
            [],
        ).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn assert_usage(bytes: &[u8]) {
    let text = std::str::from_utf8(bytes).unwrap();
    for expected in ["usage: benito-server [command]", "backup", "restore <file>"] {
        assert!(text.contains(expected), "missing {expected:?}: {text}");
    }
}

fn assert_json_line(output: &Output) {
    assert!(output.status.success(), "{output:?}");
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert!(text.ends_with('\n'), "{text:?}");
    assert_eq!(text.lines().count(), 1, "{text:?}");
    assert!(serde_json::from_str::<serde_json::Value>(text)
        .unwrap()
        .is_object());
}

#[test]
fn version_flags_print_package_version() {
    for flag in ["--version", "-V"] {
        let scratch = Scratch::new();
        let output = scratch.run(&[flag.as_ref()], None);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            output.stdout,
            format!("benito-server {}\n", env!("CARGO_PKG_VERSION")).as_bytes()
        );
    }
}

#[test]
fn help_flags_print_usage() {
    for flag in ["--help", "-h"] {
        let scratch = Scratch::new();
        let output = scratch.run(&[flag.as_ref()], None);
        assert!(output.status.success(), "{output:?}");
        assert_usage(&output.stdout);
    }
}

#[test]
fn bad_arguments_exit_2_with_usage() {
    for args in [
        vec!["frobnicate"],
        vec!["restore"],
        vec!["backup", "extra"],
        vec!["restore", "a", "b"],
    ] {
        let scratch = Scratch::new();
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let output = scratch.run(&args, None);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_usage(&output.stderr);
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(!scratch.database().exists());
    }
}

#[test]
fn backup_requires_backup_dir() {
    let scratch = Scratch::new();
    let output = scratch.run(&["backup".as_ref()], None);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("BENITO_BACKUP_DIR is not set"));
}

#[test]
fn backup_then_restore_round_trip() {
    let scratch = Scratch::new();
    scratch.seed_user();
    let backups = scratch.0.join("backups");
    let output = scratch.run(&["backup".as_ref()], Some(backups.as_os_str()));
    assert_json_line(&output);
    let snapshots: Vec<_> = std::fs::read_dir(&backups)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "db"))
        .collect();
    assert_eq!(snapshots.len(), 1);
    assert!(snapshots[0].is_file());

    std::fs::remove_file(scratch.database()).unwrap();
    let output = scratch.run(
        &["restore".as_ref(), snapshots[0].as_os_str()],
        Some(backups.as_os_str()),
    );
    assert_json_line(&output);
    let conn = rusqlite::Connection::open(scratch.database()).unwrap();
    let user: (String, String) = conn
        .query_row("SELECT id, name FROM users", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(user, ("cli-user".into(), "Ana".into()));
}

#[test]
fn restore_missing_file_leaves_database_untouched() {
    let scratch = Scratch::new();
    scratch.seed_user();
    let before = std::fs::read(scratch.database()).unwrap();
    let missing = scratch.0.join("missing.db");
    let output = scratch.run(&["restore".as_ref(), missing.as_os_str()], None);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(std::fs::read(scratch.database()).unwrap(), before);
}
