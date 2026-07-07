//! End-to-end check that `ccw` forwards extra arguments to the `claude` subprocess.
//!
//! Spawns the real `ccw` binary against a seeded DB and a fake `claude` shim that
//! records its argv, then asserts the forwarded args.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

use cc_switch_lib::{AppType, Database, Provider};
use serde_json::json;

#[path = "support.rs"]
mod support;
use support::{ensure_test_home, reset_test_fs, test_mutex};

/// Install a `claude` shim in `bin_dir` that appends every argv (one per line)
/// to `$CLAUDE_LOG`.
fn install_fake_claude(bin_dir: &Path) {
    std::fs::create_dir_all(bin_dir).expect("create bin dir");
    let script = "#!/usr/bin/env bash\nprintf '%s\\n' \"$@\" >> \"$CLAUDE_LOG\"\n";
    let claude = bin_dir.join("claude");
    std::fs::write(&claude, script).expect("write claude shim");
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(&claude)
        .expect("stat claude shim")
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&claude, perms).expect("chmod claude shim");
}

fn read_log(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

fn seed_db(db_path: &Path) {
    let db = Database::open(db_path).expect("open db");
    let provider = Provider::with_id(
        "alpha-1".to_string(),
        "Alpha".to_string(),
        json!({ "env": { "ANTHROPIC_API_KEY": "alpha-key" } }),
        None,
    );
    db.save_provider(AppType::Claude.as_str(), &provider)
        .expect("save provider");
}

/// Prepend `dir` to `$PATH` so the fake `claude` is found first.
fn path_with(dir: &Path) -> PathBuf {
    let existing = std::env::var_os("PATH").map(PathBuf::from).unwrap_or_default();
    let mut parts: Vec<PathBuf> = std::env::split_paths(&existing).collect();
    parts.insert(0, dir.to_path_buf());
    std::env::join_paths(parts).expect("join PATH").into()
}

struct Harness {
    bin_dir: PathBuf,
    log: PathBuf,
    db_path: PathBuf,
    home: PathBuf,
}

impl Harness {
    fn new(label: &str) -> Self {
        let work = std::env::temp_dir().join(format!("ccw-passthrough-{label}"));
        if work.exists() {
            let _ = std::fs::remove_dir_all(&work);
        }
        std::fs::create_dir_all(&work).expect("create work dir");
        let bin_dir = work.join("bin");
        install_fake_claude(&bin_dir);
        let log = work.join("claude.log");
        let db_path = work.join("cc-switch.db");
        seed_db(&db_path);
        let home = ensure_test_home().to_path_buf();
        Self {
            bin_dir,
            log,
            db_path,
            home,
        }
    }

    fn run(&self, args: &[&str]) {
        let ccw = env!("CARGO_BIN_EXE_ccw");
        let status = Command::new(ccw)
            .args(args)
            .env("HOME", &self.home)
            .env("CC_SWITCH_TEST_HOME", &self.home)
            .env("PATH", path_with(&self.bin_dir))
            .env("CLAUDE_LOG", &self.log)
            .status()
            .expect("run ccw");
        assert!(status.success(), "ccw exited with {status}; args={args:?}");
    }
}

#[test]
fn bare_provider_forwards_extra_args_to_claude() {
    let _guard = test_mutex().lock().expect("test mutex");
    reset_test_fs();
    let h = Harness::new("bare");

    h.run(&[
        "--db",
        h.db_path.to_str().unwrap(),
        "alpha",
        "--resume",
        "abc-123",
    ]);

    let args = read_log(&h.log);
    eprintln!("claude received: {args:?}");
    // Temporary-use always injects --settings first; user args follow verbatim.
    assert!(
        args.iter().any(|a| a.starts_with("--settings=")),
        "expected --settings injection, got {args:?}"
    );
    let i = args
        .iter()
        .position(|a| a == "--resume")
        .expect("--resume should be forwarded");
    assert_eq!(
        args.get(i + 1),
        Some(&"abc-123".to_string()),
        "resume id should follow --resume"
    );
}

#[test]
fn no_provider_forwards_args_without_settings() {
    let _guard = test_mutex().lock().expect("test mutex");
    reset_test_fs();
    let h = Harness::new("noprov");

    h.run(&[
        "--db",
        h.db_path.to_str().unwrap(),
        "--resume",
        "xyz",
    ]);

    let args = read_log(&h.log);
    eprintln!("claude received: {args:?}");
    // No provider name → no --settings; args forwarded verbatim in order.
    assert!(
        args.iter().all(|a| !a.starts_with("--settings=")),
        "should not inject --settings without a provider, got {args:?}"
    );
    assert_eq!(
        args,
        vec!["--resume".to_string(), "xyz".to_string()],
        "args should be forwarded verbatim"
    );
}
