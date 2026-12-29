//! Integration tests for `scripts/check-release-archive.sh`.
//!
//! Each test packs a stub `aw` shell script, or nothing, into a scratch
//! archive, invokes the script on it, and asserts on exit code and stderr.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::str::contains;
use tempfile::TempDir;

const STUB: &str = "#!/bin/sh\necho 'aw 1.2.3'\n";

fn script_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/check-release-archive.sh")
}

/// Pack a scratch archive holding `aw` with the given body and mode, or only a
/// licence file when there is none.
fn pack(dir: &TempDir, aw: Option<(&str, u32)>) -> PathBuf {
    let names: &[&str] = match aw {
        Some(_) => &["aw", "LICENSE-MIT"],
        None => &["LICENSE-MIT"],
    };
    pack_entries(dir, aw, names)
}

/// As `pack`, handing `tar` the given entries.
fn pack_entries(dir: &TempDir, aw: Option<(&str, u32)>, entries: &[&str]) -> PathBuf {
    let stage = dir.path().join("stage");
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("LICENSE-MIT"), "licence\n").unwrap();
    if let Some((body, mode)) = aw {
        let binary = stage.join("aw");
        fs::write(&binary, body).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(mode)).unwrap();
    }

    let archive = dir.path().join("aw.tar.gz");
    Command::new("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .args(entries)
        .assert()
        .success();
    archive
}

fn check(archive: &Path, version: Option<&str>) -> Command {
    let mut cmd = Command::new("bash");
    cmd.arg(script_path()).arg(archive).args(version);
    cmd
}

#[test]
fn accepts_good_archive_without_version() {
    let dir = TempDir::new().unwrap();
    let archive = pack(&dir, Some((STUB, 0o755)));

    check(&archive, None).assert().success();
}

#[test]
fn accepts_good_archive_with_matching_version() {
    let dir = TempDir::new().unwrap();
    let archive = pack(&dir, Some((STUB, 0o755)));

    check(&archive, Some("1.2.3")).assert().success();
}

#[test]
fn rejects_archive_packed_as_a_folder() {
    let dir = TempDir::new().unwrap();
    let archive = pack_entries(&dir, Some((STUB, 0o755)), &["."]);

    check(&archive, None)
        .assert()
        .code(1)
        .stderr(contains("an entry for its own top folder"));
}

#[test]
fn rejects_missing_binary() {
    let dir = TempDir::new().unwrap();
    let archive = pack(&dir, None);

    check(&archive, None)
        .assert()
        .code(1)
        .stderr(contains("aw is missing"));
}

#[test]
fn rejects_empty_binary() {
    let dir = TempDir::new().unwrap();
    let archive = pack(&dir, Some(("", 0o755)));

    check(&archive, None)
        .assert()
        .code(1)
        .stderr(contains("aw is empty"));
}

#[test]
fn rejects_binary_that_is_not_executable() {
    let dir = TempDir::new().unwrap();
    let archive = pack(&dir, Some((STUB, 0o644)));

    check(&archive, None)
        .assert()
        .code(1)
        .stderr(contains("aw is not executable"));
}

#[test]
fn rejects_wrong_version() {
    let dir = TempDir::new().unwrap();
    let archive = pack(&dir, Some((STUB, 0o755)));

    check(&archive, Some("1.2.4"))
        .assert()
        .code(1)
        .stderr(contains("expected 'aw 1.2.4', got 'aw 1.2.3'"));
}

#[test]
fn rejects_version_that_only_starts_with_the_expected_one() {
    let dir = TempDir::new().unwrap();
    let stub = "#!/bin/sh\necho 'aw 1.2.3-rc.1'\n";
    let archive = pack(&dir, Some((stub, 0o755)));

    check(&archive, Some("1.2.3"))
        .assert()
        .code(1)
        .stderr(contains("expected 'aw 1.2.3', got 'aw 1.2.3-rc.1'"));
}

#[test]
fn does_not_run_the_binary_without_version() {
    let dir = TempDir::new().unwrap();
    let marker = dir.path().join("ran");
    let stub = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
    let archive = pack(&dir, Some((&stub, 0o755)));

    check(&archive, None).assert().success();
    assert!(!marker.exists());
}

#[test]
fn rejects_binary_that_prints_the_version_but_fails() {
    let dir = TempDir::new().unwrap();
    let stub = "#!/bin/sh\necho 'aw 1.2.3'\nexit 1\n";
    let archive = pack(&dir, Some((stub, 0o755)));

    check(&archive, Some("1.2.3"))
        .assert()
        .code(1)
        .stderr(contains("aw --version failed"));
}

#[test]
fn rejects_missing_archive_argument() {
    Command::new("bash")
        .arg(script_path())
        .assert()
        .code(2)
        .stderr(contains("Usage:"));
}
