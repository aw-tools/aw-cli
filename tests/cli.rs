//! CLI integration tests that need neither `garden` nor the network.
//!
//! These cover the argument surface, template-source validation, adopt
//! rejection paths, and `status` output against a fixture workspace. Flows that
//! shell out to `garden` and clone real repositories stay in `tests/e2e.sh`.

use assert_cmd::Command;
use predicates::prelude::*;
use std::fmt::Write as _;
use std::path::Path;

/// A fresh `aw` invocation, with the check for newer releases off.
fn aw() -> Command {
    let mut command = Command::cargo_bin("aw").expect("aw binary builds");
    command.env("AW_NO_UPDATE_CHECK", "1");
    command
}

/// Write a minimal workspace manifest naming `name`, appending `members`
/// verbatim (empty for a member-less workspace).
fn write_manifest(root: &Path, name: &str, members: &str) {
    let manifest = format!("[workspace]\nname = \"{name}\"\n{members}");
    std::fs::write(root.join("workspace.toml"), manifest).expect("write manifest");
}

// --- argument and usage errors ----------------------------------------------

#[test]
fn no_subcommand_is_a_usage_error() {
    aw().assert().failure().code(2);
}

#[test]
fn an_unknown_subcommand_is_a_usage_error() {
    aw().arg("frobnicate").assert().failure().code(2);
}

#[test]
fn status_help_documents_json_as_unstable() {
    aw().args(["status", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("unstable during incubation"));
}

// --- init: template-source validation ---------------------------------------

#[test]
fn init_rejects_an_empty_template_source() {
    let dir = tempfile::tempdir().expect("temp dir");
    aw().args(["init", "--template", ""])
        .arg(dir.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("template source is empty"));
}

#[test]
fn init_rejects_credentials_in_an_http_template_url() {
    let dir = tempfile::tempdir().expect("temp dir");
    aw().args([
        "init",
        "--template",
        "https://user:secret@example.invalid/repo.git",
    ])
    .arg(dir.path())
    .assert()
    .failure()
    .stderr(predicate::str::contains("must not contain credentials"));
}

#[test]
fn init_refuses_a_password_in_any_template_url() {
    let temp = tempfile::tempdir().expect("temp dir");
    let target = temp.path().join("one.ws");
    for scheme in [
        "ssh://",
        "ftp://",
        "file://",
        "git://",
        "SSH://",
        "ftp::ftp://",
        "foo://",
        " http://",
    ] {
        let url = format!("{scheme}nobody-user:not-a-password@127.0.0.1:9/x");
        aw().args(["init", "--trust-template", "--template", &url])
            .arg(&target)
            .assert()
            .failure()
            .stderr(
                predicate::str::contains("must not contain a password")
                    .and(predicate::str::contains("nobody-user").not())
                    .and(predicate::str::contains("not-a-password").not()),
            );
        assert!(!target.exists(), "{url}");
    }
}

#[test]
fn init_never_prints_a_password_the_workspace_records() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = local_template(temp.path());
    let root = temp.path().join("one.ws");
    std::fs::create_dir(&root).expect("workspace dir");
    write_manifest(
        &root,
        "one",
        "\n[template]\nurl = \"ssh://nobody-user:not-a-password@host.invalid/t\"\nref = \"v1.0.0\"\nsha = \"0\"\n",
    );
    aw().args(["init", "--trust-template", "--template"])
        .args([&template, &root])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("already records template (address withheld)@v1.0.0")
                .and(predicate::str::contains("not-a-password").not()),
        );
}

// --- init: consent for a non-default template -------------------------------

/// A contract-valid template repository with an executable hook and a garden
/// configuration, so the consent listing has something to show.
fn local_template(root: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let seed = root.join("template");
    std::fs::create_dir_all(seed.join(".githooks")).expect("hooks dir");
    std::fs::write(seed.join(".gitignore"), "*\n").expect("gitignore");
    write_manifest(&seed, "CHANGEME", "");
    let hook = seed.join(".githooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\n").expect("hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod hook");
    std::fs::write(seed.join("garden.yaml"), "garden: {}\n").expect("garden config");
    for args in [
        &["init", "-q", "--initial-branch=main"][..],
        &["add", "-A", "--force"],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "seed",
        ],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&seed)
            .args(args)
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?} succeeds");
    }
    seed
}

#[test]
fn init_refuses_a_non_default_template_without_a_terminal() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = local_template(temp.path());
    let target = temp.path().join("demo.workspace");
    aw().arg("init")
        .arg("--template")
        .arg(&template)
        .arg(&target)
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains(".githooks/pre-commit"))
        .stderr(predicate::str::contains("garden.yaml"))
        .stderr(predicate::str::contains("pass --trust-template"));
    assert!(!target.exists(), "a refused template leaves no directory");
}

#[test]
fn init_trusts_a_non_default_template_with_the_flag() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = local_template(temp.path());
    let target = temp.path().join("demo.workspace");
    aw().args(["init", "--trust-template", "--template"])
        .arg(&template)
        .arg(&target)
        .assert()
        .success()
        .stderr(predicate::str::contains("Use this template?").not());
    assert!(target.join(".githooks/pre-commit").is_file());
    let manifest = std::fs::read_to_string(target.join("workspace.toml")).expect("manifest");
    assert!(manifest.contains("\ncontract = 1\n"), "{manifest}");
}

// --- init: the template's proposals -----------------------------------------

/// A local template whose `workspace.toml` starts with `prelude`, committed.
fn template_with_prelude(root: &Path, prelude: &str) -> std::path::PathBuf {
    template_with_manifest(
        root,
        &format!("{prelude}[workspace]\nname = \"CHANGEME\"\n"),
    )
}

/// A local template whose `workspace.toml` is `manifest`, committed.
fn template_with_manifest(root: &Path, manifest: &str) -> std::path::PathBuf {
    let seed = local_template(root);
    std::fs::write(seed.join("workspace.toml"), manifest).expect("write manifest");
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(&seed)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-qam",
            "prelude",
        ])
        .status()
        .expect("run git")
        .success();
    assert!(ok, "git commit succeeds");
    seed
}

fn init_from(template: &Path, target: &Path) -> assert_cmd::assert::Assert {
    aw().args(["init", "--trust-template", "--name", "demo", "--template"])
        .arg(template)
        .arg(target)
        .assert()
}

/// What `aw init` writes after the `contract` line of its `[template]` block.
fn after_contract(target: &Path) -> String {
    let manifest = std::fs::read_to_string(target.join("workspace.toml")).expect("manifest");
    let (_, after) = manifest
        .split_once("\ncontract = 1\n")
        .unwrap_or_else(|| panic!("no contract line in {manifest}"));
    after.to_owned()
}

#[test]
fn init_moves_the_templates_proposals_verbatim_after_contract() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_prelude(
        temp.path(),
        "# Opt into the draft.\nproposals = [\n  \"supersession-marks\", # the draft\n]\n\n",
    );
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target).success();
    assert_eq!(
        after_contract(&target),
        "proposals = [\n  \"supersession-marks\", # the draft\n]\n\n\
         # Opt into the draft.\n\n[workspace]\nname = \"demo\"\n"
    );
}

#[test]
fn init_from_a_template_without_proposals_writes_none() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_prelude(temp.path(), "");
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target).success();
    assert_eq!(after_contract(&target), "\n[workspace]\nname = \"demo\"\n");
}

#[test]
fn init_refuses_template_proposals_lint_refuses_and_writes_nothing() {
    for (value, message) in [
        (
            "[\"no-such\"]",
            "`no-such` in `proposals`, a proposal this aw does not know",
        ),
        (
            "\"supersession-marks\"",
            "`proposals = \"supersession-marks\"`; `proposals` takes a list",
        ),
        ("[1]", "`proposals = [1]`; `proposals` takes a list"),
    ] {
        let temp = tempfile::tempdir().expect("temp dir");
        let template = template_with_prelude(temp.path(), &format!("proposals = {value}\n\n"));
        let target = temp.path().join("demo.workspace");
        init_from(&template, &target)
            .code(1)
            .stdout("")
            .stderr(predicate::str::starts_with(
                "aw: template contract violation: workspace.toml ",
            ))
            .stderr(predicate::str::contains(message));
        assert!(!target.exists(), "a refused {value} leaves no directory");
    }
}

#[test]
fn init_refuses_a_dotted_proposals_key_above_the_first_table() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_prelude(temp.path(), "proposals.x = 1\n\n");
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target)
        .code(1)
        .stdout("")
        .stderr(predicate::str::starts_with(
            "aw: template contract violation: workspace.toml ",
        ))
        .stderr(predicate::str::contains("`proposals` takes a list"));
    assert!(!target.exists(), "a refused dotted key leaves no directory");
}

#[test]
fn init_writes_a_proposals_table_header_where_the_template_put_it() {
    for header in ["[proposals]", "[[proposals]]", "[proposals.sub]"] {
        let temp = tempfile::tempdir().expect("temp dir");
        let body = format!("\n{header}\nnote = \"drafts under watch\"\n");
        let template = template_with_manifest(
            temp.path(),
            &format!("[workspace]\nname = \"CHANGEME\"\n{body}"),
        );
        let target = temp.path().join("demo.workspace");
        init_from(&template, &target).success();
        assert_eq!(
            after_contract(&target),
            format!("\n[workspace]\nname = \"demo\"\n{body}"),
            "{header}"
        );
    }
}

#[test]
fn init_again_over_recorded_provenance_leaves_the_manifest_unchanged() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_prelude(
        temp.path(),
        "# Opt into the draft.\nproposals = [\"supersession-marks\"]\n\n",
    );
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target).success();
    let first = std::fs::read_to_string(target.join("workspace.toml")).expect("manifest");
    init_from(&template, &target).success();
    let second = std::fs::read_to_string(target.join("workspace.toml")).expect("manifest");
    assert_eq!(second, first);
    assert_eq!(second.matches("proposals").count(), 1, "{second}");
}

// --- init: the applied changelog entry --------------------------------------

fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?} succeeds");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write_changelog(template: &Path, numbers: &[u32]) {
    let mut text = "# Changelog\n\n## Entries\n\n".to_owned();
    for number in numbers {
        writeln!(text, "### {number} \u{2014} Change\n").expect("write to a string");
    }
    std::fs::write(template.join("CHANGELOG.md"), text).expect("write changelog");
}

fn commit_all(template: &Path) {
    git_in(template, &["add", "-A", "--force"]);
    git_in(template, &["commit", "-qm", "change"]);
}

/// A local template that keeps its `CHANGELOG.md` out of workspaces.
fn template_with_changelog(root: &Path, numbers: &[u32]) -> std::path::PathBuf {
    let seed = local_template(root);
    std::fs::write(seed.join(".seedignore"), "CHANGELOG.md\n").expect("seedignore");
    write_changelog(&seed, numbers);
    commit_all(&seed);
    seed
}

fn at(template: &Path, reference: &str) -> std::path::PathBuf {
    format!("{}@{reference}", template.display()).into()
}

fn applied_lines(target: &Path) -> Vec<String> {
    std::fs::read_to_string(target.join("workspace.toml"))
        .expect("manifest")
        .lines()
        .filter(|line| line.starts_with("applied"))
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
fn init_records_the_newest_entry_at_the_commit_it_seeds_from() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_changelog(temp.path(), &[2, 11, 9]);
    git_in(&template, &["tag", "-a", "-m", "v1", "v1.0.0"]);
    git_in(&template, &["switch", "-qc", "next"]);
    write_changelog(&template, &[14, 11]);
    commit_all(&template);
    let commit = git_in(&template, &["rev-parse", "HEAD"]);
    git_in(&template, &["switch", "-q", "main"]);
    write_changelog(&template, &[20]);
    commit_all(&template);
    write_changelog(&template, &[30]);

    for (case, source, expected) in [
        ("tag", at(&template, "v1.0.0"), 11),
        ("branch", at(&template, "next"), 14),
        ("commit", at(&template, &commit), 14),
        ("local path", template.clone(), 20),
    ] {
        let target = temp.path().join(case);
        init_from(&source, &target).success();
        assert_eq!(
            applied_lines(&target),
            [format!("applied = {expected}")],
            "{case}"
        );
        assert!(!target.join("CHANGELOG.md").exists(), "{case}");
    }
}

#[test]
fn init_records_zero_for_a_changelog_without_entries() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_changelog(temp.path(), &[]);
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target).success();
    assert_eq!(applied_lines(&target), ["applied = 0"]);
}

#[test]
fn init_from_a_template_without_a_changelog_writes_no_applied() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = local_template(temp.path());
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target).success();
    assert_eq!(applied_lines(&target), Vec::<String>::new());
}

#[test]
fn init_over_a_kept_file_writes_no_applied() {
    for (file, content) in [
        ("garden.yaml", "garden: {}\n# mine\n"),
        (".githooks", "not a directory\n"),
        ("workspace.toml", "[workspace]\nname = \"mine\"\n"),
    ] {
        let temp = tempfile::tempdir().expect("temp dir");
        let template = template_with_changelog(temp.path(), &[3]);
        let target = temp.path().join("demo.workspace");
        std::fs::create_dir(&target).expect("target");
        std::fs::write(target.join(file), content).expect("existing file");
        init_from(&template, &target).success();
        assert_eq!(applied_lines(&target), Vec::<String>::new(), "{file}");
    }
}

#[test]
fn init_again_changes_nothing_whatever_applied_records() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = template_with_changelog(temp.path(), &[3]);
    let target = temp.path().join("demo.workspace");
    init_from(&template, &target).success();
    let manifest = target.join("workspace.toml");
    let first = std::fs::read_to_string(&manifest).expect("manifest");
    for recorded in ["applied = 3\n", "applied = 1\n", "applied = 8\n", ""] {
        let edited = first.replace("applied = 3\n", recorded);
        std::fs::write(&manifest, &edited).expect("edit manifest");
        init_from(&template, &target).success();
        assert_eq!(
            std::fs::read_to_string(&manifest).expect("manifest"),
            edited
        );
    }
}

// --- init: the template address ---------------------------------------------

/// Commit all of `dir` and tag it, unsigned.
fn release(dir: &Path, changes: &[u32], tag: &str) {
    write_changelog(dir, changes);
    git_in(dir, &["add", "-A", "--force"]);
    git_in(dir, &["-c", "commit.gpgsign=false", "commit", "-qm", tag]);
    git_in(dir, &["-c", "tag.gpgsign=false", "tag", tag]);
}

/// A template at `root/name`, released as `v0.7.0`.
fn released_template(root: &Path, name: &str) -> std::path::PathBuf {
    let seed = root.join(name);
    std::fs::create_dir(&seed).expect("template dir");
    std::fs::write(seed.join(".gitignore"), "*\n").expect("gitignore");
    write_manifest(&seed, "CHANGEME", "");
    git_in(&seed, &["init", "-q", "--initial-branch=main"]);
    release(&seed, &[1], "v0.7.0");
    seed
}

fn recorded_url(target: &Path) -> String {
    let text = std::fs::read_to_string(target.join("workspace.toml")).expect("manifest");
    let manifest: toml_edit::DocumentMut = text.parse().expect("manifest parses");
    let url = manifest["template"]["url"]
        .as_str()
        .expect("a recorded url");
    url.to_owned()
}

#[test]
fn init_records_a_relative_template_path_as_an_absolute_one() {
    for (on_disk, typed, from, recorded) in [
        ("tpl", "./tpl@v0.7.0", "", "tpl"),
        ("tpl", "./tpl", "", "tpl"),
        ("tpl", "tpl", "", "tpl"),
        ("tpl", "../tpl", "sub", "tpl"),
        ("tpl.git", "./tpl", "", "tpl"),
        ("tpl.git", "tpl@v0.7.0", "", "tpl"),
        ("v:1", "v:1", "", "v:1"),
    ] {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = std::fs::canonicalize(temp.path()).expect("canonical");
        let seed = released_template(&root, on_disk);
        let from = root.join(from);
        std::fs::create_dir_all(&from).expect("working folder");
        let target = root.join("one.ws");
        let init = || {
            let mut command = aw();
            command
                .current_dir(&from)
                .arg("init")
                .arg(&target)
                .args(["--template", typed]);
            command
        };

        init().arg("--trust-template").assert().success();
        assert_eq!(
            recorded_url(&target),
            root.join(recorded).to_str().expect("UTF-8"),
            "{typed}"
        );
        let first = std::fs::read(target.join("workspace.toml")).expect("manifest");
        init().assert().success();
        let second = std::fs::read(target.join("workspace.toml")).expect("manifest");
        assert_eq!(second, first, "{typed}");

        release(&seed, &[2, 1], "v0.8.0");
        aw().env_remove("AW_NO_UPDATE_CHECK")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .current_dir(&target)
            .arg("sync")
            .assert()
            .success()
            .stdout(predicate::str::contains("template v0.8.0 is available"));
    }
}

#[test]
fn init_again_keeps_a_recorded_relative_template_path() {
    for on_disk in ["tpl", "tpl.git"] {
        let temp = tempfile::tempdir().expect("temp dir");
        released_template(temp.path(), on_disk);
        let target = temp.path().join("one.ws");
        let init = || {
            let mut command = aw();
            command
                .current_dir(temp.path())
                .args(["init", "one.ws", "--template", "./tpl"]);
            command
        };
        init().arg("--trust-template").assert().success();
        let manifest = target.join("workspace.toml");
        let written = std::fs::read_to_string(&manifest).expect("manifest");
        let absolute = toml_edit::value(recorded_url(&target)).to_string();
        let relative = written.replace(&format!("url = {}", absolute.trim()), "url = \"./tpl\"");
        assert_ne!(relative, written);
        std::fs::write(&manifest, &relative).expect("record as typed");

        init()
            .assert()
            .success()
            .stderr(predicate::str::contains("Use this template?").not());
        assert_eq!(
            std::fs::read_to_string(&manifest).expect("manifest"),
            relative
        );
    }
}

#[test]
fn init_refuses_credentials_behind_a_git_helper_prefix() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
    server.set_nonblocking(true).expect("nonblocking");
    let address = server.local_addr().expect("address");
    let temp = tempfile::tempdir().expect("temp dir");
    let target = temp.path().join("one.ws");
    for url in [
        format!("http::http://user:pw@{address}/x"),
        format!("https::https://user:pw@{address}/x"),
        format!("HTTP::HTTP://user:pw@{address}/x"),
        format!("http::user:pw@{address}/x"),
        format!("http::http::http://user:pw@{address}/x"),
    ] {
        aw().args(["init", "--trust-template", "--template", &url])
            .arg(&target)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "HTTP(S) template URLs must not contain credentials, query strings, or fragments",
            ));
        assert!(!target.exists(), "{url}");
        let connection = server.accept().map(drop).map_err(|error| error.kind());
        assert_eq!(connection, Err(std::io::ErrorKind::WouldBlock), "{url}");
    }
}

// --- adopt: rejection paths -------------------------------------------------

#[test]
fn adopt_rejects_a_non_repository() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", "");
    std::fs::create_dir(root.path().join("plain")).expect("plain dir");

    aw().current_dir(root.path())
        .args(["adopt", "plain"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not a git repository"));
}

#[test]
fn adopt_rejects_a_checkout_outside_the_workspace() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", "");
    let outside = tempfile::tempdir().expect("outside dir");

    aw().current_dir(root.path())
        .arg("adopt")
        .arg(outside.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("outside the workspace"));
}

// --- manifest: skills contract validation -----------------------------------

#[test]
fn a_command_rejects_an_empty_skills_dirs_list() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(
        root.path(),
        "fixture",
        "\n[[repo]]\npath = \"member\"\nurl = \"u\"\nskills = { dirs = [] }\n",
    );

    aw().arg("status")
        .arg(root.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("empty `dirs`"));
}

#[test]
fn a_command_accepts_a_configured_skills_table() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(
        root.path(),
        "fixture",
        "\n[[repo]]\npath = \"member\"\nurl = \"u\"\nskills = { dirs = [\"src\"], only = [\"release\"] }\n",
    );

    aw().arg("status")
        .arg("--json")
        .arg(root.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("\"repository\": \"member\""));
}

// --- status: JSON shape, exit-code semantics, stream split ------------------

const MEMBER: &str = "\n[[repo]]\npath = \"alpha\"\nurl = \"https://example.invalid/alpha.git\"\n";

#[test]
fn status_json_reports_the_fixture_shape_on_stdout() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", MEMBER);

    aw().arg("status")
        .arg("--json")
        .arg(root.path())
        .assert()
        .success()
        .stdout(
            predicate::str::contains("\"workspace\": \"fixture\"")
                .and(predicate::str::contains("\"name\": \"presence\""))
                .and(predicate::str::contains("\"repository\": \"alpha\""))
                .and(predicate::str::contains("\"state\": \"absent\"")),
        )
        .stderr(predicate::str::is_empty());
}

#[test]
fn status_json_replaces_the_human_table() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", MEMBER);

    aw().arg("status")
        .arg("--json")
        .arg(root.path())
        .assert()
        .success()
        .stdout(predicate::str::starts_with("{"));
}

#[test]
fn status_human_report_goes_to_stdout() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", MEMBER);

    aw().arg("status")
        .arg(root.path())
        .assert()
        .success()
        .stdout(
            predicate::str::contains("alpha")
                .and(predicate::str::contains("declared, not present")),
        )
        .stderr(predicate::str::is_empty());
}

#[test]
fn status_exit_code_fails_on_an_absent_member() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", MEMBER);

    aw().arg("status")
        .arg("--exit-code")
        .arg(root.path())
        .assert()
        .failure()
        .code(1);
}

// --- status: workspace hook health ------------------------------------------

/// Git-initialise `root` so the workspace repository reads as present. `status`
/// needs neither commits nor a remote, so an unborn HEAD is enough.
fn git_init(root: &Path) {
    let ok = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(root)
        .status()
        .expect("run git init")
        .success();
    assert!(ok, "git init succeeds");
}

fn set_hooks_path(root: &Path, value: &str) {
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "--local", "core.hooksPath", value])
        .status()
        .expect("run git config")
        .success();
    assert!(ok, "git config core.hooksPath succeeds");
}

fn write_executable_hook(hooks_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let hook = hooks_dir.join("pre-commit");
    std::fs::write(&hook, "#!/bin/sh\n").expect("write hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod hook");
}

/// A git-initialised, member-less workspace with a `.githooks/` directory but no
/// `[identity]`, so the only findings possible are hook-related.
fn hook_fixture(root: &Path) -> std::path::PathBuf {
    git_init(root);
    write_manifest(root, "fixture", "");
    let hooks_dir = root.join(".githooks");
    std::fs::create_dir(&hooks_dir).expect("githooks dir");
    hooks_dir
}

#[test]
fn status_reports_an_unset_workspace_hook_as_drift() {
    let root = tempfile::tempdir().expect("temp dir");
    hook_fixture(root.path());
    // core.hooksPath left unset.

    aw().args(["status", "--json"])
        .arg(root.path())
        .assert()
        .success()
        .stdout(
            predicate::str::contains("\"name\": \"configuration_drift\"")
                .and(predicate::str::contains("core.hooksPath")),
        );

    aw().args(["status", "--exit-code"])
        .arg(root.path())
        .assert()
        .failure()
        .code(1);
}

#[test]
fn status_is_clean_for_a_live_workspace_hook() {
    let root = tempfile::tempdir().expect("temp dir");
    let hooks_dir = hook_fixture(root.path());
    write_executable_hook(&hooks_dir);
    set_hooks_path(root.path(), ".githooks");

    aw().args(["status", "--exit-code"])
        .arg(root.path())
        .assert()
        .success();
}

#[test]
fn status_reports_a_dead_workspace_hook_without_double_counting() {
    let root = tempfile::tempdir().expect("temp dir");
    hook_fixture(root.path());
    set_hooks_path(root.path(), ".githooks");
    // `.githooks/pre-commit` is absent, so the configured redirect is correct
    // but the hook is dead.

    aw().args(["status", "--json"])
        .arg(root.path())
        .assert()
        .success()
        .stdout(
            predicate::str::contains("\"name\": \"hook_health\"")
                .and(predicate::str::contains(
                    "\"hook\": \".githooks/pre-commit\"",
                ))
                // Config redirect is correct, so it must not also surface as a
                // drifted configuration key.
                .and(predicate::str::contains("core.hooksPath").not()),
        );

    aw().args(["status", "--exit-code"])
        .arg(root.path())
        .assert()
        .failure()
        .code(1);
}

// --- status: agent memory ---------------------------------------------------

#[test]
fn status_json_reports_agent_memory_left_on() {
    let root = tempfile::tempdir().expect("temp dir");
    let hooks_dir = hook_fixture(root.path());
    write_executable_hook(&hooks_dir);
    set_hooks_path(root.path(), ".githooks");
    std::fs::create_dir(root.path().join(".claude")).expect(".claude dir");
    std::fs::write(root.path().join(".claude/settings.json"), "{}").expect("write settings");

    aw().args(["status", "--json"])
        .arg(root.path())
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "\"name\": \"agent_memory\",
      \"finding\": true,
      \"data\": [
        {
          \"file\": \".claude/settings.json\",
          \"repository\": \"workspace\",
          \"state\": \"enabled\"
        }
      ]",
        ));

    aw().args(["status", "--exit-code"])
        .arg(root.path())
        .assert()
        .failure()
        .code(1);
}

// --- status: skill links ----------------------------------------------------

fn seed_skill(root: &Path, relative: &str) {
    let dir = root.join(relative);
    std::fs::create_dir_all(&dir).expect("skill dir");
    std::fs::write(dir.join("SKILL.md"), "---\nname: x\n---\n").expect("SKILL.md");
}

/// A workspace with no findings, whose two workspace-local skills are linked
/// by `bootstrap`.
fn linked_fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("temp dir");
    let hooks_dir = hook_fixture(root.path());
    write_executable_hook(&hooks_dir);
    set_hooks_path(root.path(), ".githooks");
    seed_skill(root.path(), ".skills/deploy");
    seed_skill(root.path(), ".skills/release");
    bootstrap_changes(root.path());
    status_exit_code(root.path()).success();
    root
}

/// Run `bootstrap` and return how many skill links it says it changed.
fn bootstrap_changes(root: &Path) -> usize {
    let output = aw().arg("bootstrap").arg(root).output().expect("bootstrap");
    assert!(output.status.success(), "bootstrap succeeds");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("skills "))
        .filter_map(|line| line.strip_suffix(" link(s) changed"))
        .filter_map(|line| line.split_whitespace().next_back())
        .map(|count| count.parse::<usize>().expect("count"))
        .sum()
}

fn status_exit_code(root: &Path) -> assert_cmd::assert::Assert {
    aw().args(["status", "--exit-code"]).arg(root).assert()
}

/// The `skill_links` section of `status --json`.
fn skill_links(root: &Path) -> serde_json::Value {
    let output = aw()
        .args(["status", "--json"])
        .arg(root)
        .output()
        .expect("status");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("json");
    report["sections"]
        .as_array()
        .expect("sections")
        .iter()
        .find(|section| section["name"] == "skill_links")
        .expect("skill links")
        .clone()
}

/// `status` fails and names exactly `lines`, and `bootstrap` then changes as
/// many links and leaves nothing to report.
fn assert_reported_then_converged(root: &Path, lines: &[&str]) {
    let output = status_exit_code(root).code(1).get_output().stdout.clone();
    let output = String::from_utf8_lossy(&output);
    let named: Vec<String> = output
        .lines()
        .filter(|line| line.contains("run `aw bootstrap`") || line.contains("dangling link"))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(named, lines);
    assert_eq!(bootstrap_changes(root), lines.len());
    status_exit_code(root).success();
}

#[test]
fn status_reports_a_missing_skill_link_until_bootstrap() {
    let root = linked_fixture();
    let link = root.path().join(".claude/skills/deploy");
    std::fs::remove_file(&link).expect("remove link");

    assert_eq!(
        skill_links(root.path())["data"]["pending"],
        serde_json::json!([{
            "skill": "deploy",
            "path": ".claude/skills/deploy",
            "change": "create"
        }])
    );
    assert!(!link.is_symlink(), "status writes nothing");
    assert_reported_then_converged(
        root.path(),
        &["deploy missing link at .claude/skills/deploy; run `aw bootstrap`"],
    );
}

#[test]
fn status_reports_outdated_and_leftover_skill_links() {
    use std::os::unix::fs::symlink;
    let root = linked_fixture();
    let outdated = root.path().join(".claude/skills/deploy");
    std::fs::remove_file(&outdated).expect("remove link");
    symlink("../../.skills/release", &outdated).expect("link");
    symlink(
        "../../.skills/release",
        root.path().join(".agents/skills/retired"),
    )
    .expect("link");

    assert_reported_then_converged(
        root.path(),
        &[
            "deploy outdated link at .claude/skills/deploy; run `aw bootstrap`",
            "retired leftover link at .agents/skills/retired; run `aw bootstrap`",
        ],
    );
}

#[test]
fn status_names_a_dangling_skill_link_once() {
    let root = linked_fixture();
    std::fs::remove_dir_all(root.path().join(".skills/deploy")).expect("remove skill");

    assert_reported_then_converged(
        root.path(),
        &[
            "deploy dangling link at .agents/skills/deploy",
            "deploy dangling link at .claude/skills/deploy",
        ],
    );
}

#[test]
fn status_leaves_the_users_own_entries_and_shadowed_skills_alone() {
    let root = linked_fixture();
    let folder = root.path().join(".claude/skills/deploy");
    std::fs::remove_file(&folder).expect("remove link");
    std::fs::create_dir(&folder).expect("own folder");
    let outside = tempfile::tempdir().expect("temp dir");
    std::os::unix::fs::symlink(outside.path(), root.path().join(".claude/skills/mine"))
        .expect("link");
    seed_skill(root.path(), "member/.claude/skills/release");
    write_manifest(
        root.path(),
        "fixture",
        "\n[[repo]]\npath = \"member\"\nurl = \"u\"\nskills = true\n",
    );
    let member = root.path().join("member");
    git_init(&member);
    git_in(&member, &["remote", "add", "origin", "u"]);

    aw().arg("status")
        .arg(root.path())
        .assert()
        .success()
        .stdout(
            predicate::str::contains("shadowed: member repo by workspace")
                .and(predicate::str::contains("link at").not()),
        );
    assert_eq!(skill_links(root.path())["finding"], false);
}

#[test]
fn status_help_names_what_fails_the_exit_code() {
    let output = aw().args(["status", "--help"]).output().expect("help");
    let help = String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(help.contains(
        "Exit non-zero on a missing member, configuration drift, a dead pre-commit hook, \
         agent memory left on, or a skill link that is dangling or that `aw bootstrap` \
         would change"
    ));
}

// --- lint -------------------------------------------------------------------

const LINT_REGISTRY: &str = "\
[class.standing]
statuses = [\"live\", \"retired\"]

[kind.doctrine]
class = \"standing\"
";

/// A git workspace whose manifest carries `template`, holding one tracked
/// artefact, `context/NOTES.md`, with the given text.
fn lint_fixture(template: &str, note: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", template);
    let context = root.path().join("context");
    std::fs::create_dir(&context).expect("create context");
    std::fs::write(context.join("artefacts.toml"), LINT_REGISTRY).expect("write registry");
    std::fs::write(context.join("NOTES.md"), note).expect("write artefact");
    git_init(root.path());
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(root.path())
        .args(["add", "context"])
        .status()
        .expect("run git add")
        .success();
    assert!(ok, "git add succeeds");
    root
}

#[test]
fn lint_checks_the_staged_file_not_the_working_tree() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\nclass: standing\n---\n",
    );
    std::fs::write(
        root.path().join("context/NOTES.md"),
        "---\nkind: doctrine\nstatus: live\n---\n",
    )
    .expect("fix the working tree only");
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .code(1)
        .stdout(predicate::str::contains("[class-declared]"))
        .stderr("1 failure, 0 warnings\n");
    aw().args(["lint", "--all"])
        .arg(root.path())
        .assert()
        .success();
}

#[test]
fn lint_passes_a_clean_commit_on_top_of_head() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(args)
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?} succeeds");
    };
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-qm",
        "seed",
    ]);
    std::fs::write(
        root.path().join("context/NOTES.md"),
        "---\nkind: doctrine\nstatus: live\n---\nA note.\n",
    )
    .expect("edit the artefact");
    git(&["add", "context"]);
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr("0 failures, 0 warnings\n");
}

#[test]
fn lint_all_passes_a_clean_workspace() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    aw().args(["lint", "--all"])
        .arg(root.path())
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr("0 failures, 0 warnings\n");
}

#[test]
fn lint_all_prints_a_finding_and_exits_1() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\nclass: standing\n---\n",
    );
    aw().args(["lint", "--all"])
        .arg(root.path())
        .assert()
        .code(1)
        .stdout(
            "context/NOTES.md: frontmatter declares 'class', which only the registry gives, \
             by kind [class-declared]\n",
        )
        .stderr("1 failure, 0 warnings\n");
}

#[test]
fn lint_warns_of_untracked_markdown_and_still_passes() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    std::fs::write(root.path().join("context/DRAFT.md"), "").expect("write untracked file");
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr(
                "warning: context/DRAFT.md: untracked, so invisible to every other check \
                 until `git add` [artefact-untracked]\n0 failures, 1 warning\n",
            );
    }
}

#[test]
fn lint_fails_on_an_unregistered_engagement_directory() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    let topic = root.path().join("context/engagements/ghost");
    std::fs::create_dir_all(&topic).expect("create topic");
    std::fs::write(topic.join("notes.txt"), "").expect("write topic file");
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(root.path())
        .args(["add", "context"])
        .status()
        .expect("run git add")
        .success();
    assert!(ok, "git add succeeds");
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .code(1)
            .stdout(
                "context/engagements/ghost/: engagement not in registry \
                 [engagement-unregistered]\n",
            )
            .stderr("1 failure, 0 warnings\n");
    }
}

#[test]
fn lint_checks_the_house_style_only_behind_a_state_table() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    let registry = root.path().join("context/artefacts.toml");
    let stage = |text: &str| {
        std::fs::write(&registry, text).expect("write registry");
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(["add", "context"])
            .status()
            .expect("run git add")
            .success();
        assert!(ok, "git add succeeds");
    };
    let unremitted = format!("{LINT_REGISTRY}\n[engagements.old]\nstatus = \"closed\"\n");
    stage(&unremitted);
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .success()
            .stderr("0 failures, 0 warnings\n");
    }
    stage(&format!("{unremitted}\n[state]\n"));
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .code(1)
            .stdout(
                "context/artefacts.toml: engagement 'old' has no remits key (required; [] \
                 means none) [remits-missing]\n",
            )
            .stderr("1 failure, 0 warnings\n");
    }
}

#[test]
fn lint_notices_a_remit_new_since_head_only_on_a_staged_commit() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(args)
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?} succeeds");
    };
    let commit = || {
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-qm",
            "seed",
        ]);
    };
    let registry = root.path().join("context/artefacts.toml");
    let stage = |text: &str| {
        std::fs::write(&registry, text).expect("write registry");
        git(&["add", "context"]);
    };
    let remitted = |remits: &str| {
        format!(
            "{LINT_REGISTRY}\n[engagements.old]\nstatus = \"closed\"\nremits = {remits}\n\n[state]\n"
        )
    };
    let notice = |existing: &str| {
        format!(
            "warning: context/artefacts.toml: remit 'build' appears for the first time in the \
             register (existing: {existing}) [remit-new]\n0 failures, 1 warning\n"
        )
    };

    // A first commit has no `HEAD` to compare with, so nothing is new.
    stage(&remitted("[\"build\"]"));
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr("0 failures, 0 warnings\n");

    // A `HEAD` without a registry has no remits, as the script reads it.
    git(&["rm", "-rq", "--cached", "context"]);
    commit();
    stage(&remitted("[\"build\"]"));
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr(notice("none"));

    // A remit `HEAD` lacks is new to the staged commit, and to it alone.
    stage(&remitted("[\"operations\"]"));
    commit();
    stage(&remitted("[\"operations\", \"build\"]"));
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr(notice("operations"));
    aw().args(["lint", "--all"])
        .arg(root.path())
        .assert()
        .success()
        .stderr("0 failures, 0 warnings\n");

    // A `HEAD` registry that does not parse gives no prior set to announce
    // against, so repairing it announces nothing.
    stage(&remitted("\"build\""));
    commit();
    stage(&remitted("[\"build\"]"));
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr("0 failures, 0 warnings\n");
}

#[test]
fn lint_remits_lists_the_engagements_by_remit() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    std::fs::write(
        root.path().join("context/artefacts.toml"),
        format!(
            "{LINT_REGISTRY}\n[engagements.old]\nstatus = \"closed\"\nremits = [\"build\"]\n\n\
             [engagements.new]\nstatus = \"open\"\nremits = [\"build\", \"operations\"]\n"
        ),
    )
    .expect("write registry");
    std::fs::create_dir_all(root.path().join("context/engagements/new")).expect("create topic");
    aw().arg("lint")
        .arg(root.path())
        .arg("--remits")
        .assert()
        .success()
        .stdout(
            "build\tnew\topen\tactive\tcontext/engagements/new\n\
             build\told\tclosed\tactive\t-\n\
             operations\tnew\topen\tactive\tcontext/engagements/new\n",
        )
        .stderr(predicate::str::is_empty());
    aw().arg("lint")
        .arg(root.path())
        .args(["--remits", "operations"])
        .assert()
        .success()
        .stdout("operations\tnew\topen\tactive\tcontext/engagements/new\n");
    aw().arg("lint")
        .arg(root.path())
        .args(["--remits", "--all"])
        .assert()
        .code(2);
}

#[test]
fn lint_all_refuses_a_workspace_declaring_no_revision() {
    let root = lint_fixture("", "---\nkind: doctrine\nstatus: live\n---\n");
    aw().args(["lint", "--all"])
        .arg(root.path())
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("no `contract`"));
}

#[test]
fn lint_refuses_an_unknown_proposal_in_every_mode() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\nproposals = [\"no-such\"]\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    for flags in [&[][..], &["--all"], &["--remits"]] {
        aw().arg("lint")
            .arg(root.path())
            .args(flags)
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("`no-such` in `proposals`"));
    }
}

#[test]
fn lint_refuses_proposals_that_are_not_a_list_of_names() {
    for value in ["\"supersession-marks\"", "[1]"] {
        let root = lint_fixture(
            &format!("\n[template]\ncontract = 1\nproposals = {value}\n"),
            "---\nkind: doctrine\nstatus: live\n---\n",
        );
        for flags in [&[][..], &["--all"], &["--remits"]] {
            aw().arg("lint")
                .arg(root.path())
                .args(flags)
                .assert()
                .code(2)
                .stdout(predicate::str::is_empty())
                .stderr(predicate::str::contains(format!("`proposals = {value}`")));
        }
    }
}

#[test]
fn lint_with_no_proposals_reports_as_without_the_key() {
    let note = "---\nkind: doctrine\nstatus: live\nclass: standing\n---\n";
    let output = |template: &str| {
        let root = lint_fixture(template, note);
        [&[][..], &["--all"], &["--remits"]].map(|flags| {
            let output = aw()
                .arg("lint")
                .arg(root.path())
                .args(flags)
                .output()
                .expect("run aw");
            (output.status.code(), output.stdout, output.stderr)
        })
    };
    assert_eq!(
        output("\n[template]\ncontract = 1\nproposals = []\n"),
        output("\n[template]\ncontract = 1\n")
    );
}

#[test]
fn lint_refuses_a_manifest_that_does_not_parse() {
    let root = lint_fixture("\n[template\n", "---\nkind: doctrine\nstatus: live\n---\n");
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty());
    }
}

#[test]
fn lint_refuses_a_root_outside_git() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "fixture", "\n[template]\ncontract = 1\n");
    let context = root.path().join("context");
    std::fs::create_dir(&context).expect("create context");
    std::fs::write(context.join("artefacts.toml"), LINT_REGISTRY).expect("write registry");
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty());
    }
}

#[test]
fn lint_warns_of_an_open_ephemeral_only_in_a_commit_that_stages_it() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(args)
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?} succeeds");
    };
    std::fs::write(
        root.path().join("context/artefacts.toml"),
        format!(
            "{LINT_REGISTRY}\n[class.episodic]\nstatuses = [\"open\", \"closed\"]\n\n\
             [class.ephemeral]\nstatuses = [\"open\", \"graduated\", \"expired\"]\n\n\
             [kind.ledger]\nclass = \"episodic\"\n\n[kind.report]\nclass = \"ephemeral\"\n\n\
             [engagements.alpha]\nstatus = \"open\"\nremits = []\n"
        ),
    )
    .expect("write registry");
    let alpha = root.path().join("context/engagements/alpha");
    std::fs::create_dir_all(&alpha).expect("create engagement");
    std::fs::write(
        alpha.join("ledger-alpha.md"),
        "---\nkind: ledger\nstatus: open\n---\n",
    )
    .expect("write ledger");
    let report = alpha.join("report-01-alpha.md");
    std::fs::write(&report, "---\nkind: report\nstatus: open\n---\n").expect("write report");
    git(&["add", "context"]);
    let warning = "warning: context/engagements/alpha/report-01-alpha.md: ephemeral artefact \
                   still open; graduate or expire it when its unit lands [ephemeral-open]\n\
                   0 failures, 1 warning\n";

    // A first commit stages every file, the open report among them.
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr(warning);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-qm",
        "seed",
    ]);

    // A commit that leaves the open report alone hears nothing of it.
    std::fs::write(
        root.path().join("context/NOTES.md"),
        "---\nkind: doctrine\nstatus: live\n---\nA note.\n",
    )
    .expect("edit the note");
    git(&["add", "context"]);
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr("0 failures, 0 warnings\n");

    // A mode change alone stages it, as `git diff` lists it.
    git(&[
        "update-index",
        "--chmod=+x",
        "context/engagements/alpha/report-01-alpha.md",
    ]);
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr(warning);

    // So does a change to its text, and `--all` lists it either way.
    std::fs::write(&report, "---\nkind: report\nstatus: open\n---\nMore.\n").expect("edit report");
    git(&["add", "context"]);
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stderr(warning);
    aw().args(["lint", "--all"])
        .arg(root.path())
        .assert()
        .success()
        .stderr(warning);
}

#[test]
fn lint_reports_a_declared_format_change_on_stderr_and_passes() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\nproposals = [\"supersession-marks\"]\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(root.path())
            .args(args)
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?} succeeds");
    };
    std::fs::write(
        root.path().join("context/artefacts.toml"),
        format!(
            "{LINT_REGISTRY}\n[class.binding]\nstatuses = [\"active\", \"superseded\"]\n\n\
             [kind.decision]\nclass = \"binding\"\n"
        ),
    )
    .expect("write registry");
    let decisions = root.path().join("context/DECISIONS.md");
    let register = |header: &str, label: &str| {
        format!(
            "---\nkind: decision\nstatus: active\n{header}---\n\n\
             1. Use TOML. **{label}:** JSON.\n2. Use git. **{label}:** Mercurial.\n\
             3. Use YAML. **{label}:** TOML.\n"
        )
    };
    std::fs::write(&decisions, register("", "Rejected")).expect("write register");
    git(&["add", "context"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-qm",
        "seed",
    ]);

    std::fs::write(
        &decisions,
        register("reformatted: 2026-10-29\n", "Set aside"),
    )
    .expect("relabel the register");
    git(&["add", "context"]);
    aw().arg("lint")
        .arg(root.path())
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(
            "format change declared in context/DECISIONS.md: 1 group of changed words\n  \
             \"**Rejected:**\" -> \"**Set aside:**\", 3 changes in context/DECISIONS.md entries \
             1, 2, 3\n0 failures, 0 warnings\n",
        );
}

#[cfg(unix)]
#[test]
fn lint_skips_a_symlinked_artefact_in_both_modes() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\n---\n",
    );
    // The link's target carries no frontmatter, so reading through the link
    // would fail it.
    std::fs::write(root.path().join("plain.txt"), "No frontmatter.\n").expect("write target");
    std::os::unix::fs::symlink("../plain.txt", root.path().join("context/LINK.md"))
        .expect("create link");
    let ok = std::process::Command::new("git")
        .arg("-C")
        .arg(root.path())
        .args(["add", "context"])
        .status()
        .expect("run git add")
        .success();
    assert!(ok, "git add succeeds");
    for args in [&["lint"][..], &["lint", "--all"]] {
        aw().args(args)
            .arg(root.path())
            .assert()
            .success()
            .stdout(predicate::str::is_empty())
            .stderr("0 failures, 0 warnings\n");
    }
}

// --- sync: newer releases ---------------------------------------------------

const PUBLIC_TEMPLATE: &str = "https://github.com/aw-tools/workspace.template.git";
const NEWER_AW: &str = concat!(
    "update    aw 99.0.0 is available, this is ",
    env!("CARGO_PKG_VERSION")
);

/// Local stand-ins for the public template and `aw-cli`, reached through git's
/// own `insteadOf`, beside one workspace.
struct Releases {
    root: tempfile::TempDir,
    /// A commit of the template without a `CHANGELOG.md`.
    unlogged: String,
    /// A commit of the template holding entry 1.
    first: String,
}

impl Releases {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let path = root.path();
        for name in ["template.git", "aw-cli.git", "ws"] {
            std::fs::create_dir(path.join(name)).expect("fixture dir");
        }
        std::fs::write(
            path.join("gitconfig"),
            format!(
                "[url \"{0}/template\"]\n\tinsteadOf = https://github.com/aw-tools/workspace.template\n\
                 [url \"{0}/aw-cli\"]\n\tinsteadOf = https://github.com/aw-tools/aw-cli\n\
                 [protocol \"ext\"]\n\tallow = always\n",
                path.display()
            ),
        )
        .expect("gitconfig");

        let cli = path.join("aw-cli.git");
        git_in(&cli, &["init", "-q"]);
        git_in(&cli, &["commit", "-qm", "release", "--allow-empty"]);
        for tag in ["v0.7.1", "v99.0.0", "v100.0.0-rc.1", "v101.0.0-alpha"] {
            git_in(&cli, &["tag", tag]);
        }

        let template = path.join("template.git");
        git_in(&template, &["init", "-q"]);
        git_in(&template, &["commit", "-qm", "empty", "--allow-empty"]);
        let unlogged = git_in(&template, &["rev-parse", "HEAD"]);
        write_changelog(&template, &[1]);
        commit_all(&template);
        let first = git_in(&template, &["rev-parse", "HEAD"]);
        write_changelog(&template, &[4, 3, 2, 1]);
        commit_all(&template);
        git_in(&template, &["tag", "v1.0.0"]);
        write_changelog(&template, &[5, 4, 3, 2, 1]);
        commit_all(&template);
        git_in(&template, &["tag", "v1.1.0-rc.1"]);
        git_in(&template, &["tag", "v1.2.0-beta"]);

        Self {
            root,
            unlogged,
            first,
        }
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.root.path().join(name)
    }

    /// Record `url` at `sha`, with `extra` lines after the `[template]` keys.
    fn record(&self, url: &str, sha: &str, extra: &str) {
        let url = toml_edit::value(url);
        let template = format!("[template]\nurl = {url}\nref = \"v0\"\nsha = \"{sha}\"\n{extra}");
        write_manifest(&self.path("ws"), "w", &template);
    }

    fn command(&self) -> Command {
        let mut command = aw();
        command
            .env_remove("AW_NO_UPDATE_CHECK")
            .env_remove("GIT_ALLOW_PROTOCOL")
            .env("GIT_CONFIG_GLOBAL", self.path("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_SSH_COMMAND", self.path("ssh"))
            .env("GIT_SSH_VARIANT", "ssh")
            .env("GIT_TRACE2_EVENT", self.path("trace"));
        command
    }

    fn ssh(&self, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = self.path("ssh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("ssh stub");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// Run `command` as `aw sync` and return all it did.
    fn output(&self, mut command: Command) -> std::process::Output {
        let _ = std::fs::remove_file(self.path("trace"));
        let output = command.arg("sync").arg(self.path("ws")).output();
        output.expect("run aw sync")
    }

    /// Run `command` as `aw sync`, which must succeed, and return its update
    /// lines.
    fn run(&self, command: Command) -> Vec<String> {
        let output = self.output(command);
        assert!(output.status.success(), "{output:?}");
        update_lines(&output)
    }

    /// Sync and return the update lines, asserting that nothing hostile is in
    /// either stream.
    fn sync_clean(&self) -> Vec<String> {
        let output = self.output(self.command());
        assert!(output.status.success(), "{output:?}");
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream);
            for hostile in ["IGNORE", "900001", "\u{1b}", "\u{7}"] {
                assert!(!text.contains(hostile), "{hostile:?} in {text:?}");
            }
        }
        update_lines(&output)
    }

    fn sync(&self) -> Vec<String> {
        self.run(self.command())
    }

    /// How many remotes the last run asked, apart from a member named `gone`.
    fn requests(&self) -> usize {
        std::fs::read_to_string(self.path("trace"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("\"event\":\"start\""))
            .filter(|line| line.contains("\"clone\"") || line.contains("\"ls-remote\""))
            .filter(|line| !line.contains("\"../gone\""))
            .count()
    }

    fn saved(&self) -> String {
        std::fs::read_to_string(self.path("ws/.aw/updates.json")).expect("save file")
    }

    /// Move every saved time `hours` into the past.
    fn age(&self, hours: u64) {
        self.age_seconds(hours * 3600);
    }

    fn age_seconds(&self, seconds: u64) {
        fn shift(value: &mut serde_json::Value, seconds: u64) {
            let Some(object) = value.as_object_mut() else {
                return;
            };
            for (key, value) in object {
                match value.as_u64() {
                    Some(time) if key == "succeeded" || key == "attempted" => {
                        *value = (time - seconds).into();
                    }
                    _ => shift(value, seconds),
                }
            }
        }
        let mut saved = serde_json::from_str(&self.saved()).expect("save file is JSON");
        shift(&mut saved, seconds);
        std::fs::write(self.path("ws/.aw/updates.json"), saved.to_string()).expect("age");
    }

    fn forget(&self) {
        std::fs::remove_dir_all(self.path("ws/.aw")).expect("remove .aw");
    }

    /// The saved time at `pointer`, a JSON pointer into the save file.
    fn saved_time(&self, pointer: &str) -> u64 {
        let saved: serde_json::Value =
            serde_json::from_str(&self.saved()).expect("save file is JSON");
        let time = saved.pointer(pointer).and_then(serde_json::Value::as_u64);
        time.expect("a saved time")
    }

    fn set_saved_time(&self, pointer: &str, time: u64) {
        let mut saved: serde_json::Value =
            serde_json::from_str(&self.saved()).expect("save file is JSON");
        *saved.pointer_mut(pointer).expect("a saved time") = time.into();
        std::fs::write(self.path("ws/.aw/updates.json"), saved.to_string()).expect("edit");
    }
}

fn update_lines(output: &std::process::Output) -> Vec<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("update"))
        .map(str::to_owned)
        .collect()
}

fn newer_template(count: &str, url: &str) -> String {
    format!(
        "update    template v1.0.0 is available, {count} to apply. \
         Agents: ask first, then follow CONTRACT.md in {url}"
    )
}

#[test]
fn sync_counts_the_stable_template_changes_above_the_starting_point() {
    let releases = Releases::new();
    let gone = "1".repeat(40);
    let unknown = "update    template v1.0.0 is available, position unknown: \
                   set applied in workspace.toml";
    for (sha, extra, template_line) in [
        (&gone, "applied = 2\n", Some("2 changes")),
        (&releases.first, "applied = 3\n", Some("1 change")),
        (&releases.first, "applied = 4\n", None),
        (&releases.first, "", Some("3 changes")),
        (&releases.unlogged, "", Some("4 changes")),
        (&gone, "", Some("unknown")),
    ] {
        releases.record(PUBLIC_TEMPLATE, sha, extra);
        let mut expected = vec![NEWER_AW.to_owned()];
        expected.extend(template_line.map(|count| {
            if count == "unknown" {
                unknown.to_owned()
            } else {
                newer_template(count, PUBLIC_TEMPLATE)
            }
        }));
        assert_eq!(releases.sync(), expected, "{sha} {extra:?}");
        releases.forget();
    }

    let previous = "git@github.com:aw-tools/workspace.template.git";
    releases.record(previous, &releases.first, "");
    assert_eq!(releases.sync()[1], newer_template("3 changes", previous));

    releases.record("../template.git", &releases.first, "");
    assert_eq!(
        releases.sync()[1],
        newer_template("3 changes", "../template.git")
    );

    // A commit the template still stores, on no branch or tag.
    let template = releases.path("template.git");
    git_in(&template, &["checkout", "-q", "-b", "side"]);
    git_in(&template, &["commit", "-qm", "dropped", "--allow-empty"]);
    let dropped = git_in(&template, &["rev-parse", "HEAD"]);
    git_in(&template, &["checkout", "-q", "-"]);
    git_in(&template, &["branch", "-qD", "side"]);
    releases.record("../template.git", &dropped, "");
    assert_eq!(releases.sync()[1], unknown);

    write_manifest(&releases.path("ws"), "w", "");
    assert_eq!(releases.sync(), [NEWER_AW]);
}

#[test]
fn sync_asks_once_a_day_and_once_an_hour_after_a_failure() {
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    let notice = [
        NEWER_AW.to_owned(),
        newer_template("3 changes", PUBLIC_TEMPLATE),
    ];
    assert_eq!(releases.sync(), notice);
    assert_eq!(releases.requests(), 2);
    releases.age(23);
    assert_eq!(releases.sync(), notice);
    assert_eq!(releases.requests(), 0, "within a day of a success");

    std::fs::rename(releases.path("template.git"), releases.path("away")).expect("hide");
    releases.age(2);
    let lines = releases.sync();
    assert_eq!(lines[0], "update    check failed: template unreachable");
    assert_eq!(lines[1..], notice, "the last good result stays");
    assert_eq!(releases.sync(), notice, "a failure is said once");
    assert_eq!(releases.requests(), 0, "within an hour of a failure");
    releases.age(2);
    releases.sync();
    assert_eq!(releases.requests(), 1, "only the failed source");
}

#[test]
fn the_notice_follows_the_manifest_and_either_switch_stops_it() {
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    releases.sync();

    releases.record(PUBLIC_TEMPLATE, &releases.first, "applied = 4\n");
    assert_eq!(releases.sync(), [NEWER_AW]);
    assert_eq!(releases.requests(), 0, "applied is read live");

    releases.record(PUBLIC_TEMPLATE, &releases.unlogged, "");
    assert_eq!(
        releases.sync()[1],
        newer_template("4 changes", PUBLIC_TEMPLATE)
    );
    assert_eq!(releases.requests(), 1, "a changed sha");

    releases.record("../missing", &releases.unlogged, "");
    assert_eq!(
        releases.sync(),
        ["update    check failed: template unreachable", NEWER_AW]
    );
    assert_eq!(releases.requests(), 1, "a changed address");

    // The running version catching up with the newest one.
    let saved = releases
        .saved()
        .replace("[99,0,0]", &current_version_array());
    std::fs::write(releases.path("ws/.aw/updates.json"), saved).expect("edit save file");
    assert_eq!(releases.sync(), [] as [String; 0]);

    // Each switch, over a saved newer release and with a check due.
    releases.forget();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    assert_eq!(releases.sync().len(), 2);
    releases.age(25);
    releases.record(
        PUBLIC_TEMPLATE,
        &releases.first,
        "[updates]\ncheck = false\n",
    );
    assert!(releases.sync().is_empty(), "check = false");
    assert_eq!(releases.requests(), 0, "check = false");
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    let mut off = releases.command();
    off.env("AW_NO_UPDATE_CHECK", "1");
    assert!(releases.run(off).is_empty(), "AW_NO_UPDATE_CHECK");
    assert_eq!(releases.requests(), 0, "AW_NO_UPDATE_CHECK");
}

fn current_version_array() -> String {
    format!("[{}]", env!("CARGO_PKG_VERSION").replace('.', ","))
}

#[test]
fn a_damaged_or_unwritable_save_file_does_not_fail_sync() {
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    releases.sync();
    for damage in ["", "not json {", "{\"template\":5}"] {
        std::fs::write(releases.path("ws/.aw/updates.json"), damage).expect("damage");
        assert_eq!(releases.sync().len(), 2, "{damage:?}");
        assert_eq!(releases.requests(), 2, "{damage:?} is never checked");
    }
    releases.forget();
    std::fs::write(releases.path("ws/.aw"), "").expect("a file in the way");
    assert_eq!(releases.sync(), [] as [String; 0]);
}

#[test]
fn an_unwritable_aw_directory_stops_the_request_and_keeps_the_notice() {
    use std::os::unix::fs::PermissionsExt;
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    let notice = releases.sync();
    releases.age(25);
    let directory = releases.path("ws/.aw");
    let mode = |mode| {
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    mode(0o500);
    let lines = releases.sync();
    let requests = releases.requests();
    mode(0o700);
    assert_eq!(lines, notice);
    assert_eq!(requests, 0);
}

#[test]
fn a_failure_is_said_when_a_later_step_of_sync_fails() {
    let releases = Releases::new();
    releases.record("../missing", &releases.first, "");
    // Skills cannot be linked beneath a file.
    std::fs::write(releases.path("ws/.claude"), "").expect("a file in the way");
    let output = releases.output(releases.command());
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        update_lines(&output),
        ["update    check failed: template unreachable", NEWER_AW]
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(".claude"), "{stderr}");
}

#[test]
fn a_transport_the_user_forbids_is_not_used() {
    let releases = Releases::new();
    let asked = releases.path("asked");
    releases.ssh(&format!("touch '{}'; exit 255", asked.display()));
    let unsupported = "update    check failed: template unsupported address";
    let url = "ssh://git@host.invalid/t.git";

    let config = std::fs::read_to_string(releases.path("gitconfig")).expect("gitconfig");
    for never in [
        "[protocol \"ssh\"]\n\tallow = never\n",
        "[protocol]\n\tallow = never\n[protocol \"file\"]\n\tallow = always\n",
    ] {
        std::fs::write(releases.path("gitconfig"), format!("{config}{never}")).expect("gitconfig");
        releases.record(url, &releases.first, "");
        assert_eq!(releases.sync(), [unsupported, NEWER_AW], "{never:?}");
        releases.forget();
    }

    let never = "[protocol \"ssh\"]\n\tallow = never\n";
    std::fs::write(releases.path("gitconfig"), format!("{config}{never}")).expect("gitconfig");
    std::fs::write(releases.path("empty"), "").expect("empty config");
    let mut elsewhere = releases.command();
    elsewhere.env("GIT_CONFIG", releases.path("empty"));
    assert_eq!(releases.run(elsewhere), [unsupported, NEWER_AW]);
    assert!(!asked.exists(), "ssh was run");
    releases.forget();

    std::fs::write(releases.path("gitconfig"), config).expect("gitconfig");
    let mut narrowed = releases.command();
    narrowed.env("GIT_ALLOW_PROTOCOL", "file:ext");
    assert_eq!(releases.run(narrowed), [unsupported, NEWER_AW]);
    assert!(!asked.exists(), "ssh was run");
}

#[test]
fn a_recorded_address_with_credentials_is_refused_and_not_copied() {
    let releases = Releases::new();
    for url in [
        "https://user:s3cret@host.invalid/t.git",
        "https://host.invalid/t.git?token=s3cret",
        "http::http://user:s3cret@host.invalid/t.git",
        "  http://user:s3cret@host.invalid/t.git",
        "http://user:s3cret/rest@host.invalid/t.git",
        "http:///user:s3cret@host.invalid/t.git",
        "ssh://user:s3cret@host.invalid/t.git",
        "file://user:s3cret@host.invalid/t.git",
        "git://user:s3cret@host.invalid/t.git",
    ] {
        releases.record(url, &releases.first, "");
        let output = releases.output(releases.command());
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            update_lines(&output),
            [
                "update    check failed: template unsupported address",
                NEWER_AW
            ],
            "{url}"
        );
        assert_eq!(releases.requests(), 1, "aw alone: {url}");
        let shown = format!("{output:?}{}", releases.saved());
        assert!(!shown.contains("s3cret"), "{shown}");
        assert_eq!(releases.sync(), [NEWER_AW], "said once: {url}");
        releases.forget();
    }

    let config = std::fs::read_to_string(releases.path("gitconfig")).expect("gitconfig");
    let url = "https://host.invalid:8443/a@b/template.git";
    let redirect = format!(
        "[url \"{}/template\"]\n\tinsteadOf = https://host.invalid:8443/a@b/template\n",
        releases.root.path().display()
    );
    std::fs::write(releases.path("gitconfig"), config + &redirect).expect("gitconfig");
    releases.record(url, &releases.first, "");
    assert_eq!(releases.sync()[1], newer_template("3 changes", url));
    releases.forget();

    releases.ssh("exit 255");
    releases.record("[::1]:t.git", &releases.first, "");
    assert_eq!(
        releases.sync()[0],
        "update    check failed: template unreachable"
    );
}

#[test]
fn the_check_ignores_the_repository_variables_of_the_caller() {
    let releases = Releases::new();
    let other = releases.path("other");
    std::fs::create_dir(&other).expect("fixture dir");
    git_in(&other, &["init", "-q"]);
    write_changelog(&other, &[9, 8, 7, 6, 5, 4, 3, 2, 1]);
    commit_all(&other);
    git_in(&other, &["tag", "v50.0.0"]);
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    let git_dir = other.join(".git");
    for (variable, value) in [
        ("GIT_DIR", git_dir.as_os_str()),
        ("GIT_NAMESPACE", "elsewhere".as_ref()),
    ] {
        let mut command = releases.command();
        command.env(variable, value);
        assert_eq!(
            releases.run(command),
            [
                NEWER_AW.to_owned(),
                newer_template("3 changes", PUBLIC_TEMPLATE)
            ],
            "{variable}"
        );
        releases.forget();
    }
}

#[test]
fn a_failing_sync_into_a_closed_pipe_keeps_its_exit_code_over_the_update_lines() {
    use std::io::{BufRead as _, Read as _};
    use std::process::Stdio;
    let releases = Releases::new();
    let closed = releases.path("closed");
    releases.ssh(&format!(
        "while [ ! -e '{}' ]; do sleep 0.05; done; exit 255",
        closed.display()
    ));
    releases.record("ssh://git@host.invalid/t.git", &releases.first, "");
    // A file where the links go fails the step after the check.
    std::fs::create_dir_all(releases.path("ws/.claude")).expect("fixture dir");
    std::fs::write(releases.path("ws/.claude/skills"), "").expect("fixture file");

    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"))
        .arg("sync")
        .arg(releases.path("ws"))
        .env_remove("AW_NO_UPDATE_CHECK")
        .env_remove("GIT_ALLOW_PROTOCOL")
        .env("GIT_CONFIG_GLOBAL", releases.path("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_SSH_COMMAND", releases.path("ssh"))
        .env("GIT_SSH_VARIANT", "ssh")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run aw sync");
    // The heading and the layer's fetch line: the update lines come next.
    let mut reader = std::io::BufReader::new(child.stdout.take().expect("stdout is piped"));
    for _ in 0..2 {
        reader.read_line(&mut String::new()).expect("line");
    }
    drop(reader);
    std::fs::write(closed, "").expect("let the check end");

    let mut errors = String::new();
    let mut stderr = child.stderr.take().expect("stderr is piped");
    stderr.read_to_string(&mut errors).expect("read");
    let status = child.wait().expect("wait for aw sync");
    assert_eq!(status.code(), Some(1), "{errors}");
    assert!(errors.starts_with("aw: creating "), "{errors}");
}

#[test]
fn a_hostile_template_reaches_neither_the_output_nor_the_save_file() {
    let releases = Releases::new();
    let pwned = releases.path("pwned");
    let template = releases.path("template.git");
    let mut changelog = "## Entries\n\n### 99999999999999999999999\n\
                         ### 2000 \u{2014} \u{1b}[31mIGNORE\u{7}\n"
        .to_owned();
    for number in (1..=1500).rev() {
        writeln!(changelog, "### {number}").expect("write to a string");
    }
    changelog.push_str(&"x\n".repeat(600_000));
    changelog.push_str("### 900001\n");
    std::fs::write(template.join("CHANGELOG.md"), changelog).expect("changelog");
    commit_all(&template);
    git_in(&template, &["tag", "v2.0.0"]);
    releases.record(PUBLIC_TEMPLATE, &releases.first, "applied = 0\n");
    let lines = releases.sync_clean();
    assert!(
        lines[1].contains("v2.0.0 is available, 1000 changes"),
        "{lines:?}"
    );
    assert!(!releases.saved().contains("IGNORE"));
    assert!(!releases.saved().contains("900001"));

    releases.ssh("printf '\\033[31mIGNORE\\n' >&2; exit 255");
    let ext = format!("ext::touch {}", pwned.display());
    for (url, why) in [
        (ext.as_str(), "unsupported address"),
        ("git://host.invalid/t.git", "unsupported address"),
        ("ssh://git@host.invalid/t.git", "unreachable"),
        (
            "https://host.invalid/\u{1b}[31mIGNORE",
            "unsupported address",
        ),
    ] {
        releases.record(url, &releases.first, "");
        let lines = releases.sync_clean();
        assert_eq!(
            lines[0],
            format!("update    check failed: template {why}"),
            "{url:?}"
        );
        assert_eq!(lines[1..], [NEWER_AW], "{url:?}");
        assert!(!releases.saved().contains("IGNORE"), "{url:?}");
    }
    assert!(!pwned.exists(), "the address ran a command");

    releases.ssh("echo 'git@host.invalid: Permission denied (publickey).' >&2; exit 255");
    releases.record("ssh://git@host.invalid/other.git", &releases.first, "");
    assert_eq!(
        releases.sync_clean()[0],
        "update    check failed: template access denied"
    );
}

#[test]
fn one_time_limit_ends_the_check_of_two_silent_remotes() {
    let releases = Releases::new();
    releases.ssh("exec sleep 40");
    let silent = "ssh://git@host.invalid/aw-cli";
    let config = std::fs::read_to_string(releases.path("gitconfig")).expect("gitconfig");
    let local = format!("[url \"{}/aw-cli\"]", releases.root.path().display());
    let config = config.replace(&local, &format!("[url \"{silent}\"]"));
    std::fs::write(releases.path("gitconfig"), config).expect("gitconfig");
    releases.record("ssh://git@host.invalid/t.git", &releases.first, "");

    let started = std::time::Instant::now();
    assert_eq!(
        releases.sync(),
        ["update    check failed: template timed out, aw timed out"]
    );
    let taken = started.elapsed().as_secs();
    assert!((9..16).contains(&taken), "took {taken}s");
    assert_eq!(releases.sync(), [] as [String; 0]);
    assert_eq!(releases.requests(), 0, "within an hour of a failure");
}

// --- status and doctor: newer releases ---------------------------------------

const NEVER_CHECKED: &str = "update    never checked, run aw sync";

impl Releases {
    /// Run `command` with `args` on the workspace.
    fn verb(&self, mut command: Command, args: &[&str]) -> std::process::Output {
        let _ = std::fs::remove_file(self.path("trace"));
        let output = command.args(args).arg(self.path("ws")).output();
        output.expect("run aw")
    }

    /// The update lines of `status` and of `doctor`, which must agree, ask no
    /// remote and leave the save file alone.
    fn repeated_by(&self, command: impl Fn() -> Command) -> Vec<String> {
        let saved = || std::fs::read(self.path("ws/.aw/updates.json")).ok();
        let before = saved();
        let [status, doctor] = ["status", "doctor"].map(|verb| {
            let output = self.verb(command(), &[verb]);
            assert_eq!(self.requests(), 0, "{verb}");
            update_lines(&output)
        });
        assert_eq!(status, doctor);
        assert_eq!(saved(), before);
        status
    }

    fn repeated(&self) -> Vec<String> {
        self.repeated_by(|| self.command())
    }

    /// The section of `status --json` on newer releases, and the other sections.
    fn json(&self, command: Command) -> (serde_json::Value, Vec<serde_json::Value>) {
        let output = self.verb(command, &["status", "--json"]);
        assert!(output.status.success(), "{output:?}");
        let mut report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("status JSON");
        let mut sections = report["sections"].as_array_mut().expect("sections").clone();
        let section = sections.pop().expect("a section");
        assert_eq!(section["name"], "newer_releases");
        assert_eq!(section["finding"], false);
        (section["data"].clone(), sections)
    }

    /// The exit codes of `status`, `status --exit-code` and `doctor`.
    fn codes(&self, command: impl Fn() -> Command) -> [Option<i32>; 3] {
        [&["status"][..], &["status", "--exit-code"], &["doctor"]]
            .map(|args| self.verb(command(), args).status.code())
    }

    fn hide(&self, name: &str) {
        std::fs::rename(self.path(name), self.path(&format!("{name}.away"))).expect("hide");
    }

    fn show(&self, name: &str) {
        std::fs::rename(self.path(&format!("{name}.away")), self.path(name)).expect("show");
    }
}

#[test]
fn status_and_doctor_repeat_the_notice_and_the_age_of_the_check() {
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    assert_eq!(releases.repeated(), [NEVER_CHECKED]);
    assert!(!releases.path("ws/.aw").exists());

    releases.sync();
    let notice = |state: &str| {
        [
            NEWER_AW.to_owned(),
            newer_template("3 changes", PUBLIC_TEMPLATE),
            state.to_owned(),
        ]
    };
    let status = releases.verb(releases.command(), &["status"]);
    let section = format!(
        "newer releases\n{}\n",
        notice("update    checked just now").join("\n")
    );
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(text.ends_with(&section), "{text}");

    let fresh = releases.saved();
    for (seconds, age) in [
        (5 * 60 + 20, "5 minutes"),
        (3600 + 60, "1 hour"),
        (26 * 3600, "1 day"),
        (74 * 3600, "3 days"),
    ] {
        std::fs::write(releases.path("ws/.aw/updates.json"), &fresh).expect("restore");
        releases.age_seconds(seconds);
        let state = format!("update    checked {age} ago");
        assert_eq!(releases.repeated(), notice(&state));
    }

    let state = "update    checked 3 days ago";
    releases.record(PUBLIC_TEMPLATE, &releases.first, "applied = 3\n");
    assert_eq!(
        releases.repeated()[1],
        newer_template("1 change", PUBLIC_TEMPLATE)
    );
    releases.record(PUBLIC_TEMPLATE, &releases.first, "applied = 4\n");
    assert_eq!(releases.repeated(), [NEWER_AW, state]);

    // The running version catching up with the newest one.
    let saved = releases
        .saved()
        .replace("[99,0,0]", &current_version_array());
    std::fs::write(releases.path("ws/.aw/updates.json"), saved).expect("edit save file");
    assert_eq!(releases.repeated(), [state]);
}

#[test]
fn status_and_doctor_name_each_failed_source_and_keep_the_last_notice() {
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    releases.sync();
    let template = newer_template("3 changes", PUBLIC_TEMPLATE);

    releases.hide("template.git");
    releases.age(25);
    releases.sync();
    releases.age(2);
    assert_eq!(
        releases.repeated(),
        [
            NEWER_AW,
            &template,
            "update    checked 1 day ago; last try 2 hours ago failed: template unreachable",
        ]
    );

    releases.hide("aw-cli.git");
    releases.age(25);
    releases.sync();
    assert_eq!(
        releases.repeated(),
        [
            NEWER_AW,
            &template,
            "update    checked 2 days ago; last try just now failed: \
             template unreachable, aw unreachable",
        ]
    );

    // The age is that of the latest failed try, whichever source made it.
    let now = releases.saved_time("/aw/attempted");
    for (template_age, aw_age) in [(3 * 3600, 5 * 60), (5 * 60, 3 * 3600)] {
        releases.set_saved_time("/template/check/attempted", now - template_age);
        releases.set_saved_time("/aw/attempted", now - aw_age);
        assert_eq!(
            releases.repeated()[2],
            "update    checked 2 days ago; last try 5 minutes ago failed: \
             template unreachable, aw unreachable"
        );
        assert_eq!(
            releases.json(releases.command()).0["last_failure"]["timestamp"],
            now - 5 * 60
        );
    }

    releases.forget();
    releases.sync();
    releases.age_seconds(5 * 60);
    assert_eq!(
        releases.repeated(),
        ["update    never checked; last try 5 minutes ago failed: \
          template unreachable, aw unreachable"]
    );

    releases.show("template.git");
    releases.forget();
    releases.sync();
    let aw_failed = "update    never checked; last try just now failed: aw unreachable";
    assert_eq!(releases.repeated(), [template.as_str(), aw_failed]);

    // A result for another address counts for nothing.
    releases.record("../template.git", &releases.first, "");
    assert_eq!(releases.repeated(), [aw_failed]);

    // Without a recorded template, `aw` alone decides.
    releases.show("aw-cli.git");
    releases.age(2);
    write_manifest(&releases.path("ws"), "w", "");
    releases.sync();
    assert_eq!(
        releases.repeated(),
        [NEWER_AW, "update    checked just now"]
    );
}

#[test]
fn newer_releases_change_no_finding_and_no_exit_code_and_either_switch_hides_them() {
    let releases = Releases::new();
    let member = "[[repo]]\npath = \"gone\"\nurl = \"../gone\"\n";
    releases.record(PUBLIC_TEMPLATE, &releases.first, member);
    let command = || releases.command();
    let codes = releases.codes(command);
    assert_eq!(codes, [Some(0), Some(1), Some(1)]);
    let (never, others) = releases.json(command());
    assert_eq!(
        never,
        serde_json::json!({"state": "never_checked", "notices": []})
    );

    releases.sync();
    assert_eq!(releases.codes(command), codes, "a notice pending");
    let (pending, sections) = releases.json(command());
    assert_eq!(sections.len(), others.len());
    assert!(
        sections
            .iter()
            .zip(&others)
            .all(|(new, old)| new["finding"] == old["finding"])
    );
    assert_eq!(pending["state"], "checked");

    releases.hide("template.git");
    releases.age(25);
    releases.sync();
    assert_eq!(releases.codes(command), codes, "a failed check");
    let (failed, _) = releases.json(command());
    assert_eq!(
        failed["last_failure"]["reasons"],
        serde_json::json!([{"source": "template", "reason": "unreachable"}])
    );
    assert_eq!(failed["notices"], pending["notices"]);

    let by_variable = || {
        let mut command = releases.command();
        command.env("AW_NO_UPDATE_CHECK", "1");
        command
    };
    let off = "update    checks are off (AW_NO_UPDATE_CHECK)";
    assert_eq!(releases.repeated_by(by_variable), [off]);
    assert_eq!(releases.codes(by_variable), codes);
    assert_eq!(
        releases.json(by_variable()).0,
        serde_json::json!({"state": "off", "switch": "environment", "notices": []})
    );

    let extra = format!("{member}[updates]\ncheck = false\n");
    releases.record(PUBLIC_TEMPLATE, &releases.first, &extra);
    assert_eq!(
        releases.repeated(),
        ["update    checks are off (workspace.toml)"]
    );
    assert_eq!(releases.repeated_by(by_variable), [off], "both switches");
    assert_eq!(releases.codes(command), codes);
    assert_eq!(releases.json(command()).0["switch"], "manifest");
}

#[test]
fn the_json_section_on_newer_releases_holds_these_fields_and_no_others() {
    use serde_json::json;
    let releases = Releases::new();
    let data = |command: Command| releases.json(command).0;
    let set_times = |times: &[(&str, u64)]| {
        for (pointer, time) in times {
            releases.set_saved_time(pointer, *time);
        }
    };
    let succeeded = [("/template/check/succeeded", 1000), ("/aw/succeeded", 2000)];
    let as_of = json!({"kind": "checked", "timestamp": 1000});
    let aw = json!({"source": "aw", "release": "99.0.0"});
    let template = json!({"source": "template", "release": "1.0.0", "changes": 3});

    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    assert_eq!(
        data(releases.command()),
        json!({"state": "never_checked", "notices": []})
    );

    releases.sync();
    set_times(&succeeded);
    assert_eq!(
        data(releases.command()),
        json!({"state": "checked", "as_of": as_of, "notices": [aw, template]})
    );

    // A recorded commit the template does not have.
    releases.record(PUBLIC_TEMPLATE, &"0".repeat(40), "");
    releases.sync();
    set_times(&succeeded);
    assert_eq!(
        data(releases.command()),
        json!({"state": "checked", "as_of": as_of, "notices": [
            aw,
            {"source": "template", "release": "1.0.0"},
        ]})
    );

    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    releases.forget();
    releases.sync();
    git_in(&releases.path("template.git"), &["tag", "-d", "v1.0.0"]);
    releases.age(25);
    releases.sync();
    set_times(&succeeded);
    set_times(&[("/template/check/attempted", 3000)]);
    let last_failure = json!({
        "timestamp": 3000,
        "reasons": [{"source": "template", "reason": "no_release"}],
    });
    assert_eq!(
        data(releases.command()),
        json!({
            "state": "checked",
            "as_of": as_of,
            "last_failure": last_failure,
            "notices": [aw, template],
        })
    );

    releases.forget();
    releases.sync();
    set_times(&[("/template/check/attempted", 3000)]);
    assert_eq!(
        data(releases.command()),
        json!({"state": "never_checked", "last_failure": last_failure, "notices": [aw]})
    );

    let mut by_variable = releases.command();
    by_variable.env("AW_NO_UPDATE_CHECK", "1");
    assert_eq!(
        data(by_variable),
        json!({"state": "off", "switch": "environment", "notices": []})
    );
    releases.record(
        PUBLIC_TEMPLATE,
        &releases.first,
        "[updates]\ncheck = false\n",
    );
    assert_eq!(
        data(releases.command()),
        json!({"state": "off", "switch": "manifest", "notices": []})
    );
}

#[test]
fn a_damaged_or_edited_save_file_puts_no_text_of_its_own_in_status_or_doctor() {
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    releases.sync();
    let good = releases.saved();
    let path = releases.path("ws/.aw/updates.json");

    for damage in [
        String::new(),
        "not json {".to_owned(),
        "{\"template\":7,\"aw\":\"x\"}".to_owned(),
        good.replace("[99,0,0]", "\"IGNORE\\u001b[31m\""),
        good.replace("[4,3,2,1]", "[\"IGNORE\"]")
            .replace("[1,2,3,4]", "[\"IGNORE\"]"),
        good.replace("\"failure\":null", "\"failure\":\"IGNORE\""),
    ] {
        assert_ne!(damage, good);
        std::fs::write(&path, &damage).expect("damage");
        assert_eq!(releases.repeated(), [NEVER_CHECKED], "{damage}");
        let (data, _) = releases.json(releases.command());
        assert_eq!(data["notices"], serde_json::json!([]), "{damage}");
        assert!(!data.to_string().contains("IGNORE"), "{data}");
    }

    let mut saved: serde_json::Value = serde_json::from_str(&good).expect("save file is JSON");
    saved["aw"]["succeeded"] = u64::MAX.into();
    saved["template"]["check"]["succeeded"] = u64::MAX.into();
    std::fs::write(&path, saved.to_string()).expect("edit");
    assert_eq!(releases.repeated()[2], "update    checked just now");

    std::fs::remove_file(&path).expect("remove");
    assert_eq!(releases.repeated(), [NEVER_CHECKED]);
    assert!(!path.exists());
}

#[test]
fn status_and_doctor_show_no_refused_address() {
    let releases = Releases::new();
    for url in [
        "https://user:s3cret@host.invalid/t.git",
        "https://host.invalid/\u{1b}s3cret",
    ] {
        releases.record(url, &releases.first, "");
        releases.sync();
        assert_eq!(
            releases.repeated(),
            [
                NEWER_AW,
                "update    never checked; last try just now failed: template unsupported address",
            ]
        );
        let (data, _) = releases.json(releases.command());
        assert!(!data.to_string().contains("s3cret"), "{data}");
        releases.forget();
    }
}

#[test]
fn status_and_doctor_into_a_closed_pipe_are_not_ended_by_a_signal() {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::Stdio;
    let releases = Releases::new();
    releases.record(PUBLIC_TEMPLATE, &releases.first, "");
    releases.sync();
    for verb in ["status", "doctor"] {
        let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"))
            .arg(verb)
            .arg(releases.path("ws"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("run aw");
        drop(child.stdout.take());
        let status = child.wait().expect("wait for aw");
        assert_eq!(status.signal(), None, "{verb}: {status:?}");
    }
}

// --- doctor: remote probes --------------------------------------------------

/// A workspace whose member remotes are answered by an ssh stub. Each probe
/// appends the number of probes then running to `peaks`, runs `body` with
/// `$root` and the member's `$name` set, and then answers unless `body` exited.
struct Probes {
    root: tempfile::TempDir,
}

impl Probes {
    fn new(members: &[&str], sync: &str, body: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("temp dir");
        let path = root.path();
        local_template(path);
        let mut manifest = sync.to_owned();
        for name in members {
            write!(
                manifest,
                "\n[[repo]]\npath = \"{name}\"\nurl = \"ssh://git@host.invalid/{name}\"\n"
            )
            .expect("write to a string");
        }
        std::fs::create_dir_all(path.join("ws")).expect("workspace dir");
        write_manifest(&path.join("ws"), "w", &manifest);
        std::fs::create_dir(path.join("running")).expect("running dir");
        let stub = format!(
            "#!/bin/sh\n\
             for last; do :; done\n\
             name=${{last##*/}}\n\
             name=${{name%\\'}}\n\
             root='{}'\n\
             mkdir \"$root/running/$name\"\n\
             ls \"$root/running\" | wc -l >>\"$root/peaks\"\n\
             {body}\n\
             rmdir \"$root/running/$name\"\n\
             exec git upload-pack \"$root/template\"\n",
            path.display()
        );
        let ssh = path.join("ssh");
        std::fs::write(&ssh, stub).expect("ssh stub");
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        Self { root }
    }

    fn command(&self) -> std::process::Command {
        self.verb("doctor")
    }

    fn verb(&self, verb: &str) -> std::process::Command {
        let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"));
        command
            .arg(verb)
            .arg(self.root.path().join("ws"))
            .env("AW_NO_UPDATE_CHECK", "1")
            .env_remove("GIT_ALLOW_PROTOCOL")
            .env_remove("GIT_CONFIG_COUNT")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_SSH_COMMAND", self.root.path().join("ssh"))
            .env("GIT_SSH_VARIANT", "ssh");
        command
    }

    /// The most probes that ran at once.
    fn peak(&self) -> usize {
        let peaks = std::fs::read_to_string(self.root.path().join("peaks")).expect("peaks");
        peaks
            .lines()
            .map(|line| line.trim().parse().expect("a count"))
            .max()
            .expect("a probe ran")
    }
}

/// The status and member of each remote line.
fn remote_lines(output: &str) -> Vec<(&str, &str)> {
    output
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let status = words.next()?;
            (words.next()? == "remote").then_some((status, words.next()?))
        })
        .collect()
}

#[test]
fn doctor_reports_remotes_in_manifest_order_whatever_order_they_answer_in() {
    let probes = Probes::new(
        &["alpha", "beta", "gamma"],
        "",
        "case $name in\n\
         alpha) n=0\n\
           while [ ! -e \"$root/beta.done\" ] || [ ! -e \"$root/gamma.done\" ]; do\n\
             n=$((n + 1)); [ $n -lt 100 ] || break; sleep 0.05\n\
           done\n\
           sleep 0.2; exit 255 ;;\n\
         beta) touch \"$root/beta.done\" ;;\n\
         gamma) touch \"$root/gamma.done\"; exit 255 ;;\n\
         esac",
    );
    let output = probes.command().output().expect("run aw doctor");

    assert_eq!(
        remote_lines(&String::from_utf8_lossy(&output.stdout)),
        [("FAIL", "alpha"), ("PASS", "beta"), ("FAIL", "gamma")]
    );
}

#[test]
fn doctor_prints_a_result_before_a_later_remote_answers() {
    use std::io::{BufRead as _, BufReader, Read as _};
    let probes = Probes::new(
        &["alpha", "beta"],
        "",
        "if [ $name = beta ]; then\n\
           while [ ! -e \"$root/release\" ]; do sleep 0.05; done\n\
         fi",
    );
    let mut child = probes
        .command()
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("run aw doctor");
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut output = String::new();
    while !output.contains("alpha") {
        assert_ne!(stdout.read_line(&mut output).expect("read"), 0, "{output}");
    }
    std::fs::write(probes.root.path().join("release"), "").expect("release");
    stdout.read_to_string(&mut output).expect("read");
    child.wait().expect("wait for aw");

    assert_eq!(remote_lines(&output), [("PASS", "alpha"), ("PASS", "beta")]);
}

#[test]
fn doctor_probes_at_most_four_remotes_at_once_by_default() {
    let members = ["a", "b", "c", "d", "e", "f"];
    let probes = Probes::new(&members, "", "sleep 0.5");
    let output = probes.command().output().expect("run aw doctor");

    let passed = members.map(|name| ("PASS", name));
    assert_eq!(
        remote_lines(&String::from_utf8_lossy(&output.stdout)),
        passed
    );
    assert!((2..=4).contains(&probes.peak()), "peak {}", probes.peak());
}

#[test]
fn doctor_probes_one_remote_at_a_time_when_sync_concurrency_is_one() {
    let probes = Probes::new(&["a", "b", "c"], "\n[sync]\nconcurrency = 1\n", "sleep 0.3");
    probes.command().output().expect("run aw doctor");

    assert_eq!(probes.peak(), 1);
}

#[test]
fn doctor_does_not_wait_for_a_helper_that_keeps_ssh_errors_open() {
    let probes = Probes::new(
        &["alpha"],
        "",
        "sleep 20 >/dev/null </dev/null &\n\
         echo $! >\"$root/helper\"\n\
         echo denied >&2; exit 255",
    );
    let started = std::time::Instant::now();
    let output = probes.command().output().expect("run aw doctor");
    let waited = started.elapsed();
    let helper = std::fs::read_to_string(probes.root.path().join("helper")).expect("helper pid");
    std::process::Command::new("kill")
        .arg(helper.trim())
        .status()
        .expect("kill");

    assert!(waited < std::time::Duration::from_secs(5), "{waited:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(remote_lines(&stdout), [("FAIL", "alpha")]);
    assert!(stdout.contains("unreachable"), "{stdout}");
    assert!(stdout.contains("denied"), "{stdout}");
}

/// Ends `aw`, then kills whatever matches `pattern` until nothing does.
struct Interrupted {
    aw: std::process::Child,
    pattern: String,
}

impl Drop for Interrupted {
    fn drop(&mut self) {
        let _ = self.aw.kill();
        let _ = self.aw.wait();
        for _ in 0..100 {
            let killed = std::process::Command::new("pkill")
                .args(["-9", "-f", &self.pattern])
                .status();
            if !killed.is_ok_and(|status| status.success()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[test]
fn doctor_interrupted_while_probes_are_forking_leaves_no_process() {
    // The stubs are still forking when the signal lands, so on macOS a single
    // kill of each group can miss a process. On Linux a single kill passes too.
    let tag = (400_000_000 + std::process::id()).to_string();
    let probes = Probes::new(
        &["a", "b", "c", "d"],
        "",
        &format!(
            "touch \"$root/forking.$name\"\n\
             n=0; while [ $n -lt 100 ]; do sleep {tag} & n=$((n+1)); done\n\
             wait"
        ),
    );
    let aw = probes
        .command()
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("run aw doctor");
    // The stubs carry their own path on the command line, the sleeps the tag.
    // Only the last folder's name is free of characters `pkill` interprets.
    let folder = probes.root.path().file_name().expect("temp dir name");
    let mut run = Interrupted {
        aw,
        pattern: format!("{}/ssh|sleep {tag}", folder.to_string_lossy()),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    for name in ["a", "b", "c", "d"] {
        while !probes.root.path().join(format!("forking.{name}")).exists() {
            let ended = run.aw.try_wait().expect("try_wait");
            assert_eq!(ended, None, "aw ended before the stubs were forking");
            assert!(std::time::Instant::now() < deadline, "no stub for {name}");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    std::process::Command::new("kill")
        .args(["-INT", &run.aw.id().to_string()])
        .status()
        .expect("kill");
    assert_eq!(run.aw.wait().expect("wait").code(), Some(130));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let found = std::process::Command::new("pgrep")
        .args(["-f", &format!("sleep {tag}")])
        .output()
        .expect("pgrep");
    assert_eq!(String::from_utf8_lossy(&found.stdout), "");
}

/// Wait until each of `a` to `d` has made its `up.` file in `dir`.
fn await_members(aw: &mut std::process::Child, dir: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    for name in ["a", "b", "c", "d"] {
        while !dir.join(format!("up.{name}")).exists() {
            let ended = aw.try_wait().expect("try_wait");
            assert_eq!(ended, None, "aw ended before every member started");
            assert!(std::time::Instant::now() < deadline, "no start for {name}");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

fn send(signal: &str, aw: &std::process::Child) {
    let sent = std::process::Command::new("kill")
        .args([format!("-{signal}"), aw.id().to_string()])
        .status()
        .expect("kill");
    assert!(sent.success(), "kill -{signal}");
}

#[test]
fn each_ending_signal_ends_doctor_with_its_code_and_leaves_no_process() {
    use signal_hook::consts::{SIGHUP, SIGQUIT};
    // `aw` leaves alone a signal that whatever started the suite ignores. A
    // signal caught here is reset for the programs this process starts.
    for signal in [SIGHUP, SIGQUIT] {
        signal_hook::flag::register(signal, std::sync::Arc::default()).expect("register");
    }
    let tag = 20_000_000 + std::process::id();
    for (signal, code) in [("INT", 130), ("TERM", 143), ("HUP", 129), ("QUIT", 131)] {
        let probes = Probes::new(
            &["a", "b", "c", "d"],
            "",
            &format!("touch \"$root/up.$name\"; sleep {tag}"),
        );
        let aw = probes
            .command()
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("run aw doctor");
        let folder = probes.root.path().file_name().expect("temp dir name");
        let mut run = Interrupted {
            aw,
            pattern: format!("{}/ssh|sleep {tag}", folder.to_string_lossy()),
        };
        await_members(&mut run.aw, probes.root.path());

        send(signal, &run.aw);

        let status = run.aw.wait().expect("wait");
        assert_eq!(status.code(), Some(code), "{signal}: {status:?}");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let found = std::process::Command::new("pgrep")
            .args(["-f", &run.pattern])
            .output()
            .expect("pgrep");
        assert_eq!(String::from_utf8_lossy(&found.stdout), "", "{signal}");
    }
}

#[test]
fn a_sighup_ignored_from_the_start_leaves_doctor_running() {
    let probes = Probes::new(
        &["a", "b", "c", "d"],
        "",
        "touch \"$root/up.$name\"\n\
         n=0\n\
         while [ ! -e \"$root/release\" ] && [ $n -lt 100 ]; do n=$((n + 1)); sleep 0.05; done",
    );
    let aw = probes.command();
    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", "trap '' HUP; exec \"$0\" \"$@\""])
        .arg(aw.get_program())
        .args(aw.get_args())
        .stdout(std::process::Stdio::piped());
    for (name, value) in aw.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    let mut child = command.spawn().expect("run aw doctor");
    await_members(&mut child, probes.root.path());

    send("HUP", &child);
    std::thread::sleep(std::time::Duration::from_millis(200));
    std::fs::write(probes.root.path().join("release"), "").expect("release");

    let output = child.wait_with_output().expect("wait for aw");
    assert_eq!(
        remote_lines(&String::from_utf8_lossy(&output.stdout)),
        ["a", "b", "c", "d"].map(|name| ("PASS", name))
    );
}

// --- fast-forward: interrupts -----------------------------------------------

const SLOW: [&str; 4] = ["a", "b", "c", "d"];

/// Members one commit behind, whose update makes `up.<name>` in `root` and
/// then, unless `root` holds `release`, runs `hold` before it writes its file.
fn slow_members(root: &Path, hold: &str) -> std::path::PathBuf {
    let workspace = root.join("ws");
    std::fs::create_dir(&workspace).expect("workspace dir");
    let mut manifest = String::new();
    for name in SLOW {
        let remote = root.join(format!("{name}.git"));
        let remote = remote.to_str().expect("utf-8 path");
        write!(
            manifest,
            "\n[[repo]]\npath = \"{name}\"\nurl = \"{remote}\"\n"
        )
        .expect("write to a string");
        let member = workspace.join(name);
        git_in(
            root,
            &["init", "--quiet", "--bare", "--initial-branch=main", remote],
        );
        git_in(&workspace, &["clone", "--quiet", remote, name]);
        std::fs::write(member.join(".gitattributes"), "slow filter=slow\n").expect("attributes");
        git_in(&member, &["add", "."]);
        git_in(&member, &["commit", "--quiet", "-m", "1"]);
        git_in(&member, &["push", "--quiet", "-u", "origin", "HEAD"]);
        git_in(&member, &["remote", "set-head", "origin", "-a"]);
        std::fs::write(member.join("slow"), "x\n").expect("slow file");
        git_in(&member, &["add", "."]);
        git_in(&member, &["commit", "--quiet", "-m", "2"]);
        git_in(&member, &["push", "--quiet"]);
        git_in(&member, &["reset", "--quiet", "--hard", "HEAD~1"]);
        let smudge = format!(
            "sh -c 'touch \"{}/up.{name}\"; [ -e \"{0}/release\" ] || {hold}; cat'",
            root.display()
        );
        git_in(&member, &["config", "filter.slow.smudge", &smudge]);
    }
    write_manifest(&workspace, "w", &manifest);
    workspace
}

fn fast_forward(workspace: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"));
    command
        .arg("fast-forward")
        .arg(workspace)
        .env("AW_NO_UPDATE_CHECK", "1");
    command
}

/// Interrupt `aw fast-forward` once all four updates are running, and check
/// that it is still waiting for them a while later.
fn interrupted_updates(root: &Path, workspace: &Path, pattern: String) -> Interrupted {
    let aw = fast_forward(workspace)
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("run aw fast-forward");
    let mut run = Interrupted { aw, pattern };
    await_members(&mut run.aw, root);
    send("INT", &run.aw);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let ended = run.aw.try_wait().expect("try_wait");
    assert_eq!(ended, None, "aw did not wait for the updates");
    run
}

fn assert_no_index_lock(workspace: &Path) {
    for name in SLOW {
        let lock = workspace.join(name).join(".git/index.lock");
        assert!(!lock.exists(), "{name} keeps its index lock");
    }
}

#[test]
fn an_update_running_at_an_interrupt_finishes_despite_a_sighup() {
    let root = tempfile::tempdir().expect("temp dir");
    let path = root.path();
    let hold = format!(
        "while [ ! -e \"{}/release\" ]; do sleep 0.02; done",
        path.display()
    );
    let workspace = slow_members(path, &hold);
    let folder = path.file_name().expect("temp dir name");
    let mut run = interrupted_updates(path, &workspace, folder.to_string_lossy().into_owned());
    send("HUP", &run.aw);
    std::thread::sleep(std::time::Duration::from_millis(300));

    std::fs::write(path.join("release"), "").expect("release");

    assert_eq!(run.aw.wait().expect("wait").code(), Some(130));
    assert_no_index_lock(&workspace);
    for name in SLOW {
        let member = workspace.join(name);
        assert_eq!(
            git_in(&member, &["rev-parse", "HEAD"]),
            git_in(&member, &["rev-parse", "origin/main"]),
            "{name}"
        );
        assert_eq!(git_in(&member, &["status", "--porcelain"]), "", "{name}");
    }
}

#[test]
fn a_second_signal_ends_an_update_without_a_lock_and_the_next_run_advances() {
    let tag = 40_000_000 + std::process::id();
    let root = tempfile::tempdir().expect("temp dir");
    let path = root.path();
    let workspace = slow_members(path, &format!("sleep {tag}"));
    let folder = path.file_name().expect("temp dir name");
    let pattern = format!("{}|sleep {tag}", folder.to_string_lossy());
    let mut run = interrupted_updates(path, &workspace, pattern);

    let second = std::time::Instant::now();
    send("TERM", &run.aw);

    assert_eq!(run.aw.wait().expect("wait").code(), Some(130));
    let waited = second.elapsed();
    assert!(waited < std::time::Duration::from_secs(3), "{waited:?}");
    assert_no_index_lock(&workspace);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let found = std::process::Command::new("pgrep")
        .args(["-f", &run.pattern])
        .output()
        .expect("pgrep");
    assert_eq!(String::from_utf8_lossy(&found.stdout), "");

    std::fs::write(path.join("release"), "").expect("release");
    let again = fast_forward(&workspace)
        .output()
        .expect("run aw fast-forward again");
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert!(stdout.contains("4 advanced"), "{stdout}");
}

// --- a reader that closes early ---------------------------------------------

const STOPPING_VERBS: [&str; 3] = ["doctor", "sync", "fast-forward"];

#[test]
fn a_reader_that_closes_while_remotes_are_asked_ends_the_run_with_141() {
    use std::io::Read as _;
    let tag = 60_000_000 + std::process::id();
    for verb in STOPPING_VERBS {
        // `a` answers once released, the others never.
        let probes = Probes::new(
            &SLOW,
            "",
            &format!(
                "touch \"$root/up.$name\"\n\
                 if [ $name = a ]; then\n\
                   while [ ! -e \"$root/release\" ]; do sleep 0.02; done\n\
                 else\n\
                   sleep {tag}\n\
                 fi\n\
                 exit 255"
            ),
        );
        let workspace = probes.root.path().join("ws");
        for name in SLOW {
            git_in(&workspace, &["init", "--quiet", name]);
            let url = format!("ssh://git@host.invalid/{name}");
            git_in(&workspace.join(name), &["remote", "add", "origin", &url]);
        }
        let aw = probes
            .verb(verb)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("run aw");
        let folder = probes.root.path().file_name().expect("temp dir name");
        let mut run = Interrupted {
            aw,
            pattern: format!("{}/ssh|sleep {tag}", folder.to_string_lossy()),
        };
        await_members(&mut run.aw, probes.root.path());

        drop(run.aw.stdout.take());
        let released = std::time::Instant::now();
        std::fs::write(probes.root.path().join("release"), "").expect("release");

        let status = run.aw.wait().expect("wait");
        let waited = released.elapsed();
        assert_eq!(status.code(), Some(141), "{verb}: {status:?}");
        // Less than any of the silent remotes' time limits.
        assert!(
            waited < std::time::Duration::from_secs(5),
            "{verb}: {waited:?}"
        );
        let mut errors = String::new();
        let mut stderr = run.aw.stderr.take().expect("piped stderr");
        stderr.read_to_string(&mut errors).expect("read");
        assert_eq!(errors, "", "{verb}");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let found = std::process::Command::new("pgrep")
            .args(["-f", &run.pattern])
            .output()
            .expect("pgrep");
        assert_eq!(String::from_utf8_lossy(&found.stdout), "", "{verb}");
    }
}

/// Close the reader of `aw fast-forward` while `b` and `c` are updating and `d`
/// is still fetching, and wait until `aw` has ended that fetch.
fn closed_reader_during_updates(root: &Path, workspace: &Path, pattern: String) -> Interrupted {
    let at = root.display();
    // `a` is up to date and reports once the reader has closed.
    let a = workspace.join("a");
    let reset = ["reset", "--quiet", "--hard", "origin/main"];
    git_in(
        &a,
        &[&["-c", "filter.slow.smudge=cat"], &reset[..]].concat(),
    );
    let upload = format!(
        "touch \"{at}/up.a\"; while [ ! -e \"{at}/closed\" ]; do sleep 0.02; done; git-upload-pack"
    );
    git_in(&a, &["config", "remote.origin.uploadpack", &upload]);
    // `d` is still fetching then, and says when `aw` ends it.
    let upload = format!(
        "trap 'touch \"{at}/noticed\"; exit 1' TERM; touch \"{at}/up.d\"; \
         while :; do sleep 0.02; done; git-upload-pack"
    );
    let d = workspace.join("d");
    git_in(&d, &["config", "remote.origin.uploadpack", &upload]);
    let aw = fast_forward(workspace)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run aw fast-forward");
    let mut run = Interrupted { aw, pattern };
    await_members(&mut run.aw, root);

    drop(run.aw.stdout.take());
    std::fs::write(root.join("closed"), "").expect("closed");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !root.join("noticed").exists() {
        assert!(std::time::Instant::now() < deadline, "the fetch was left");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let ended = run.aw.try_wait().expect("try_wait");
    assert_eq!(ended, None, "aw did not wait for the updates");
    run
}

#[test]
fn an_update_running_when_the_reader_closes_finishes() {
    use std::io::Read as _;
    let root = tempfile::tempdir().expect("temp dir");
    let path = root.path();
    let workspace = slow_members(
        path,
        &format!(
            "while [ ! -e \"{}/release\" ]; do sleep 0.02; done",
            path.display()
        ),
    );
    // `b` also receives a file that git writes before the slow one.
    let b = workspace.join("b");
    let skip = ["-c", "filter.slow.smudge=cat"];
    git_in(
        &b,
        &[&skip[..], &["reset", "--quiet", "--hard", "origin/main"]].concat(),
    );
    std::fs::write(b.join("new"), "x\n").expect("new file");
    git_in(&b, &["add", "new"]);
    git_in(&b, &["commit", "--quiet", "-m", "3"]);
    git_in(&b, &["push", "--quiet"]);
    git_in(&b, &["reset", "--quiet", "--hard", "HEAD~2"]);
    let behind = git_in(&workspace.join("d"), &["rev-parse", "HEAD"]);
    let folder = path.file_name().expect("temp dir name");
    let pattern = folder.to_string_lossy().into_owned();
    let mut run = closed_reader_during_updates(path, &workspace, pattern);
    // Longer than an interrupt allows an update.
    std::thread::sleep(std::time::Duration::from_millis(5500));
    let ended = run.aw.try_wait().expect("try_wait");
    assert_eq!(ended, None, "aw gave up on the updates");
    std::fs::write(path.join("release"), "").expect("release");

    assert_eq!(run.aw.wait().expect("wait").code(), Some(141));
    let mut errors = String::new();
    let mut stderr = run.aw.stderr.take().expect("piped stderr");
    stderr.read_to_string(&mut errors).expect("read");
    assert_eq!(errors, "");
    assert_no_index_lock(&workspace);
    for name in ["b", "c"] {
        let member = workspace.join(name);
        assert_eq!(git_in(&member, &["status", "--porcelain"]), "", "{name}");
        assert_eq!(
            git_in(&member, &["rev-parse", "HEAD"]),
            git_in(&member, &["rev-parse", "origin/main"]),
            "{name}"
        );
    }
    let d = workspace.join("d");
    assert_eq!(git_in(&d, &["rev-parse", "HEAD"]), behind, "d");
}

#[test]
fn a_second_signal_after_the_reader_closed_ends_the_updates() {
    let tag = 70_000_000 + std::process::id();
    let root = tempfile::tempdir().expect("temp dir");
    let path = root.path();
    let workspace = slow_members(path, &format!("sleep {tag}"));
    let folder = path.file_name().expect("temp dir name");
    let pattern = format!("{}|sleep {tag}", folder.to_string_lossy());
    let mut run = closed_reader_during_updates(path, &workspace, pattern);
    send("INT", &run.aw);
    // Two of one signal merge if the second arrives before the first is taken.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let ended = run.aw.try_wait().expect("try_wait");
    assert_eq!(ended, None, "aw did not wait for the updates");

    let second = std::time::Instant::now();
    send("INT", &run.aw);

    assert_eq!(run.aw.wait().expect("wait").code(), Some(130));
    let waited = second.elapsed();
    assert!(waited < std::time::Duration::from_secs(3), "{waited:?}");
    assert_no_index_lock(&workspace);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let found = std::process::Command::new("pgrep")
        .args(["-f", &run.pattern])
        .output()
        .expect("pgrep");
    assert_eq!(String::from_utf8_lossy(&found.stdout), "");
}

#[test]
fn output_closed_from_the_start_ends_the_run_with_141() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "w", "");
    for verb in STOPPING_VERBS {
        aw_unread(&[verb], root.path());
    }
    for args in [&["status"][..], &["status", "--json"], &["bootstrap"]] {
        aw_unread(args, root.path());
    }
}

fn assert_ends_quietly_unread(command: &mut std::process::Command) {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    let (writer, reader) = UnixStream::pair().expect("socket pair");
    drop(reader);
    let output = command
        .env("AW_NO_UPDATE_CHECK", "1")
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::piped())
        .output()
        .expect("run aw");
    assert_eq!(output.status.code(), Some(141), "{command:?}: {output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "", "{command:?}");
}

fn aw_unread(args: &[&str], root: &Path) {
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"));
    assert_ends_quietly_unread(command.args(args).current_dir(root));
}

#[test]
fn lint_with_its_output_closed_ends_with_141() {
    let root = lint_fixture(
        "\n[template]\ncontract = 1\n",
        "---\nkind: doctrine\nstatus: live\nclass: standing\n---\n",
    );
    aw_unread(&["lint", "--all"], root.path());
    std::fs::write(
        root.path().join("context/artefacts.toml"),
        format!("{LINT_REGISTRY}\n[engagements.old]\nstatus = \"closed\"\nremits = [\"build\"]\n"),
    )
    .expect("write registry");
    aw_unread(&["lint", "--remits"], root.path());
}

#[test]
fn init_with_its_output_closed_leaves_no_clone() {
    let temp = tempfile::tempdir().expect("temp dir");
    let template = local_template(temp.path());
    let scratch = temp.path().join("scratch");
    std::fs::create_dir(&scratch).expect("scratch dir");

    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin("aw"));
    command
        .args(["init", "--trust-template", "--template"])
        .arg(&template)
        .arg(temp.path().join("demo.workspace"))
        .env("TMPDIR", &scratch);
    assert_ends_quietly_unread(&mut command);

    // Apple's `git` can leave a cache of its own here.
    let left = std::fs::read_dir(&scratch)
        .expect("scratch")
        .map(|entry| entry.expect("entry").file_name())
        .filter(|name| name.to_string_lossy().starts_with("aw-template-"))
        .count();
    assert_eq!(left, 0);
}

#[test]
fn adopt_with_its_output_closed_leaves_no_lock() {
    let root = tempfile::tempdir().expect("temp dir");
    write_manifest(root.path(), "w", "");
    git_in(
        root.path(),
        &["init", "-q", "--initial-branch=main", "member"],
    );
    let url = "https://host.invalid/member";
    git_in(
        &root.path().join("member"),
        &["remote", "add", "origin", url],
    );

    aw_unread(&["adopt", "member"], root.path());

    assert!(!root.path().join(".aw-adopt.lock").exists());
}

// --- links into a member ----------------------------------------------------

/// A workspace whose layer has committed links into one member, with a
/// publisher checkout to move the member's remote and a `garden` that clones
/// nothing and succeeds.
struct Linked {
    temp: tempfile::TempDir,
}

const SKILLS: &str = "skills = { only = [\"alpha\", \"beta\"] }\n";
const AGENTS: &str = "agents = { only = [\"helper\"] }\n";

impl Linked {
    fn new() -> Self {
        let fixture = Self::unlinked();
        fixture.link_and_commit();
        fixture
    }

    /// `alpha` came first; `beta` and the agent definition `helper` in a later
    /// commit, which the member checkout has pulled.
    fn unlinked() -> Self {
        let fixture = Self {
            temp: tempfile::tempdir().expect("temp dir"),
        };
        let base = fixture.temp.path();
        let remote = fixture.path("member.git");
        let remote = remote.to_str().expect("utf-8 path");
        git_in(
            base,
            &["init", "--quiet", "--bare", "--initial-branch=main", remote],
        );
        git_in(base, &["clone", "--quiet", remote, "publisher"]);
        fixture.publish_skill("alpha");

        std::fs::create_dir(fixture.ws()).expect("workspace dir");
        git_init(&fixture.ws());
        std::fs::write(fixture.ws().join(".gitignore"), "/member/\n/.aw/\n").expect("gitignore");
        fixture.write_member(&format!("{SKILLS}{AGENTS}"));
        git_in(&fixture.ws(), &["clone", "--quiet", remote, "member"]);

        seed_skill(&fixture.path("publisher"), ".claude/skills/beta");
        fixture.write_in("publisher", ".claude/agents/helper.md", "helper\n");
        fixture.publish("beta and helper");
        git_in(&fixture.member(), &["pull", "--quiet", "--ff-only"]);

        std::fs::create_dir(fixture.path("shim")).expect("shim dir");
        // Written by a child, so that no parallel test holds it open for
        // writing when it is run.
        let ok = std::process::Command::new("sh")
            .args([
                "-c",
                "printf '#!/bin/sh\\necho garden 2.8.0\\n' >garden && chmod +x garden",
            ])
            .current_dir(fixture.path("shim"))
            .status()
            .expect("write the garden stand-in")
            .success();
        assert!(ok, "garden stand-in");
        fixture
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.temp.path().join(relative)
    }

    fn ws(&self) -> std::path::PathBuf {
        self.path("ws")
    }

    fn member(&self) -> std::path::PathBuf {
        self.path("ws/member")
    }

    fn write_in(&self, checkout: &str, file: &str, text: &str) {
        let path = self.path(checkout).join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        std::fs::write(path, text).expect("write file");
    }

    fn write_member(&self, opt_ins: &str) {
        let remote = self.path("member.git");
        write_manifest(
            &self.ws(),
            "w",
            &format!(
                "\n[[repo]]\npath = \"member\"\nurl = \"{}\"\n{opt_ins}",
                remote.display()
            ),
        );
    }

    fn publish(&self, message: &str) {
        let publisher = self.path("publisher");
        git_in(&publisher, &["add", "-A"]);
        git_in(&publisher, &["commit", "--quiet", "-m", message]);
        git_in(&publisher, &["push", "--quiet", "origin", "HEAD"]);
    }

    fn publish_skill(&self, name: &str) {
        seed_skill(&self.path("publisher"), &format!(".claude/skills/{name}"));
        self.publish(name);
    }

    fn link_and_commit(&self) {
        self.run("bootstrap", 0);
        git_in(&self.ws(), &["add", "-A"]);
        git_in(&self.ws(), &["commit", "--quiet", "-m", "links"]);
        assert_eq!(self.changes(), "", "the fixture starts clean");
    }

    /// Run a verb, check its exit code and return what it printed.
    fn run(&self, verb: &str, code: i32) -> String {
        let path = std::env::var("PATH").expect("PATH");
        let output = aw()
            .arg(verb)
            .arg(self.ws())
            .env("PATH", format!("{}:{path}", self.path("shim").display()))
            .assert()
            .code(code)
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output).expect("utf-8 output")
    }

    fn changes(&self) -> String {
        git_in(&self.ws(), &["status", "--short"])
    }

    fn fall_behind(&self) {
        git_in(&self.member(), &["reset", "--quiet", "--hard", "HEAD~1"]);
    }

    /// Delete `beta` and `helper` in `checkout` and commit.
    fn delete_sources(&self, checkout: &str) {
        let dir = self.path(checkout);
        git_in(
            &dir,
            &[
                "rm",
                "--quiet",
                "-r",
                ".claude/skills/beta",
                ".claude/agents/helper.md",
            ],
        );
        git_in(&dir, &["commit", "--quiet", "-m", "drop"]);
    }

    fn has_link(&self, link: &str) -> bool {
        self.ws().join(link).is_symlink()
    }

    /// `sync` takes `beta`'s links and `bootstrap` also `helper`'s.
    fn assert_sources_pruned(&self) {
        self.run("sync", 0);
        assert!(!self.has_link(".claude/skills/beta"));
        assert!(!self.has_link(".agents/skills/beta"));
        assert!(self.has_link(".claude/agents/helper.md"));
        self.run("bootstrap", 0);
        assert!(!self.has_link(".claude/agents/helper.md"));
        assert!(self.has_link(".claude/skills/alpha"));
    }
}

/// The lines naming `name`, apart from the listing of linked entries.
fn lines_naming<'a>(output: &'a str, name: &str) -> Vec<&'a str> {
    output
        .lines()
        .filter(|line| line.contains(name))
        .filter(|line| !line.starts_with("skill ") && !line.starts_with("agent "))
        .collect()
}

#[test]
fn links_are_pruned_after_a_deletion_upstream() {
    let fixture = Linked::new();
    fixture.delete_sources("publisher");
    git_in(&fixture.path("publisher"), &["push", "--quiet"]);
    git_in(&fixture.member(), &["pull", "--quiet", "--ff-only"]);

    fixture.assert_sources_pruned();
}

#[test]
fn links_are_pruned_after_a_deletion_that_is_not_pushed() {
    let fixture = Linked::new();
    fixture.delete_sources("ws/member");

    fixture.assert_sources_pruned();
}

#[test]
fn links_are_pruned_after_a_deletion_inside_a_merged_branch() {
    let fixture = Linked::new();
    let publisher = fixture.path("publisher");
    git_in(&publisher, &["checkout", "--quiet", "-b", "side"]);
    fixture.delete_sources("publisher");
    git_in(&publisher, &["checkout", "--quiet", "main"]);
    git_in(
        &publisher,
        &["merge", "--quiet", "--no-ff", "-m", "merge", "side"],
    );
    git_in(&publisher, &["push", "--quiet"]);
    git_in(&fixture.member(), &["pull", "--quiet", "--ff-only"]);

    fixture.assert_sources_pruned();
}

#[test]
fn links_the_manifest_no_longer_asks_for_are_pruned_from_a_member_that_is_behind() {
    for (skills, agents) in [
        (
            "skills = { only = [\"alpha\"] }\n",
            "agents = { only = [\"other\"] }\n",
        ),
        ("", ""),
    ] {
        let fixture = Linked::new();
        fixture.fall_behind();
        fixture.write_member(&format!("{skills}{agents}"));

        fixture.run("sync", 0);
        assert!(!fixture.has_link(".claude/skills/beta"), "{skills}");
        assert!(!fixture.has_link(".agents/skills/beta"), "{skills}");
        fixture.run("bootstrap", 0);
        assert!(!fixture.has_link(".claude/agents/helper.md"), "{agents}");
    }
}

#[test]
fn a_link_kept_for_a_member_that_is_behind_is_named_once() {
    let fixture = Linked::new();
    fixture.fall_behind();

    for verb in ["sync", "bootstrap"] {
        let output = fixture.run(verb, 0);
        assert_eq!(
            lines_naming(&output, "beta"),
            ["skills    member kept link beta: the checkout is behind; run `aw fast-forward`"],
            "{output}"
        );
        assert!(!output.contains("matched no"), "{output}");
    }
    let output = fixture.run("bootstrap", 0);
    assert_eq!(
        lines_naming(&output, "helper"),
        ["agents    member kept link helper: the checkout is behind; run `aw fast-forward`"],
        "{output}"
    );
}

#[test]
fn a_link_kept_on_a_feature_branch_names_the_branch_that_has_its_source() {
    let fixture = Linked::new();
    git_in(
        &fixture.member(),
        &[
            "checkout",
            "--quiet",
            "--no-track",
            "-b",
            "feature",
            "HEAD~1",
        ],
    );

    let output = fixture.run("sync", 0);
    assert_eq!(
        lines_naming(&output, "beta"),
        ["skills    member kept link beta: this checkout lacks it; origin/main has it"],
        "{output}"
    );
}

#[test]
fn links_kept_for_a_member_not_on_disk_explain_its_missing_directories() {
    let fixture = Linked::new();
    fixture.write_member(
        "skills = { dirs = [\".claude/skills\"], only = [\"alpha\", \"beta\"] }\n\
         agents = { dirs = [\".claude/agents\"], only = [\"helper\"] }\n",
    );
    std::fs::remove_dir_all(fixture.member()).expect("remove member");

    let output = fixture.run("sync", 0);
    assert_eq!(
        lines_naming(&output, "beta"),
        ["skills    member kept link beta: no checkout; run `aw bootstrap`"],
        "{output}"
    );
    assert!(!output.contains("does not exist"), "{output}");
    assert!(!output.contains("matched no"), "{output}");

    std::fs::rename(fixture.path("member.git"), fixture.path("gone.git")).expect("move remote");
    let output = fixture.run("bootstrap", 1);
    assert_eq!(
        lines_naming(&output, "helper"),
        ["agents    member kept link helper: no checkout; run `aw bootstrap`"],
        "{output}"
    );
    assert!(!output.contains("does not exist"), "{output}");
    assert!(!output.contains("matched no"), "{output}");
}

#[test]
fn a_link_to_a_source_never_seen_is_kept_and_a_misspelt_entry_still_reported() {
    let fixture = Linked::new();
    fixture.write_member("skills = { only = [\"alpha\", \"never\", \"mispelt\"] }\n");
    std::os::unix::fs::symlink(
        "../../member/.claude/skills/never",
        fixture.ws().join(".claude/skills/never"),
    )
    .expect("link");

    let output = fixture.run("sync", 0);
    assert_eq!(
        lines_naming(&output, "never"),
        [
            "skills    member kept link never: cannot tell whether it was deleted; fetch the \
             member, or delete the link by hand"
        ],
        "{output}"
    );
    assert!(
        output.contains("skills    member `only` entry mispelt matched no skill"),
        "{output}"
    );
    assert!(fixture.has_link(".claude/skills/never"));
}

#[test]
fn doctor_names_a_kept_link_and_advises_fast_forward() {
    let fixture = Linked::new();
    fixture.fall_behind();

    let output = fixture.run("doctor", 1);
    assert!(
        output.contains("member kept link beta: the checkout is behind"),
        "{output}"
    );
    assert!(output.contains("remedy: run `aw fast-forward`"), "{output}");
    assert!(output.contains(".claude/skills/beta"), "{output}");
    assert!(!output.contains("aw bootstrap"), "{output}");
    assert!(!output.contains("`only`"), "{output}");
}

#[test]
fn status_reports_a_kept_link_as_dangling_even_with_ignored_files_left() {
    let fixture = Linked::new();
    fixture.fall_behind();
    std::fs::write(fixture.path("ws/member/.git/info/exclude"), "*.log\n").expect("exclude");
    fixture.write_in("ws/member", ".claude/skills/beta/cache.log", "x\n");

    let data = &skill_links(&fixture.ws())["data"];
    assert_eq!(
        data["dangling"]
            .as_array()
            .expect("dangling")
            .iter()
            .map(|link| link["path"].as_str().expect("path"))
            .collect::<Vec<_>>(),
        [".agents/skills/beta", ".claude/skills/beta"]
    );
    assert_eq!(data["pending"], serde_json::json!([]));
}

#[test]
fn fast_forward_then_sync_resolves_every_kept_link() {
    let fixture = Linked::new();
    fixture.fall_behind();
    fixture.run("sync", 0);

    fixture.run("fast-forward", 0);
    let output = fixture.run("sync", 0);

    assert_eq!(output.matches(" 0 link(s) changed").count(), 2, "{output}");
    for link in [
        ".claude/skills/alpha",
        ".claude/skills/beta",
        ".agents/skills/alpha",
        ".agents/skills/beta",
        ".claude/agents/helper.md",
    ] {
        assert!(fixture.ws().join(link).exists(), "{link}");
    }
    assert_eq!(fixture.changes(), "");
}

#[test]
fn links_into_a_member_that_is_behind_are_kept() {
    let fixture = Linked::new();
    fixture.fall_behind();

    for verb in ["sync", "bootstrap"] {
        fixture.run(verb, 0);
        assert_eq!(fixture.changes(), "", "{verb}");
    }
}

#[test]
fn sync_keeps_links_into_a_member_that_is_not_on_disk() {
    let fixture = Linked::new();
    std::fs::remove_dir_all(fixture.member()).expect("remove member");

    fixture.run("sync", 0);
    assert_eq!(fixture.changes(), "");
}

#[test]
fn sync_keeps_links_into_a_member_that_is_behind_when_its_fetch_fails() {
    let fixture = Linked::new();
    fixture.fall_behind();
    std::fs::rename(fixture.path("member.git"), fixture.path("gone.git")).expect("move remote");

    let output = fixture.run("sync", 1);
    assert_eq!(fixture.changes(), "");
    assert_eq!(
        lines_naming(&output, "beta"),
        ["skills    member kept link beta: the checkout is behind; run `aw fast-forward`"],
        "{output}"
    );
    assert!(!output.contains("matched no"), "{output}");
    assert!(!output.contains("does not exist"), "{output}");
}

#[test]
fn sync_keeps_links_into_a_member_on_an_older_feature_branch() {
    let fixture = Linked::new();
    git_in(
        &fixture.member(),
        &[
            "checkout",
            "--quiet",
            "--no-track",
            "-b",
            "feature",
            "HEAD~1",
        ],
    );

    fixture.run("sync", 0);
    assert_eq!(fixture.changes(), "");
}

#[test]
fn sync_keeps_a_link_held_by_the_unmerged_branch_the_member_is_behind_on() {
    let fixture = Linked::unlinked();
    fixture.write_member("skills = { only = [\"alpha\", \"beta\", \"gamma\"] }\n");
    git_in(
        &fixture.path("publisher"),
        &["checkout", "--quiet", "-b", "topic"],
    );
    fixture.publish_skill("gamma");
    git_in(&fixture.member(), &["fetch", "--quiet"]);
    git_in(&fixture.member(), &["checkout", "--quiet", "topic"]);
    fixture.link_and_commit();
    fixture.fall_behind();

    let output = fixture.run("sync", 0);
    assert_eq!(fixture.changes(), "");
    assert_eq!(
        lines_naming(&output, "gamma"),
        ["skills    member kept link gamma: this checkout lacks it; origin/topic has it"],
        "{output}"
    );
    assert!(!output.contains("matched no"), "{output}");
    assert!(!output.contains("does not exist"), "{output}");
}

#[test]
fn sync_keeps_a_link_to_a_skill_only_on_an_unmerged_branch() {
    let fixture = Linked::unlinked();
    fixture.write_member("skills = { only = [\"alpha\", \"beta\", \"gamma\"] }\n");
    git_in(
        &fixture.path("publisher"),
        &["checkout", "--quiet", "-b", "topic"],
    );
    fixture.publish_skill("gamma");
    git_in(&fixture.member(), &["fetch", "--quiet"]);
    git_in(&fixture.member(), &["checkout", "--quiet", "topic"]);
    fixture.link_and_commit();
    git_in(&fixture.member(), &["checkout", "--quiet", "main"]);
    git_in(&fixture.member(), &["branch", "--quiet", "-D", "topic"]);

    let output = fixture.run("sync", 0);
    assert_eq!(fixture.changes(), "");
    assert_eq!(
        lines_naming(&output, "gamma"),
        ["skills    member kept link gamma: this checkout lacks it; origin/topic has it"],
        "{output}"
    );
}

#[test]
fn a_link_kept_through_a_symlinked_member_path_explains_its_missing_directory() {
    let fixture = Linked::unlinked();
    seed_skill(&fixture.path("publisher"), "extra/skills/gamma");
    fixture.publish("gamma");
    git_in(&fixture.member(), &["pull", "--quiet", "--ff-only"]);
    std::fs::rename(fixture.member(), fixture.path("ws/real-member")).expect("move member");
    std::os::unix::fs::symlink("real-member", fixture.member()).expect("link member");
    std::fs::write(
        fixture.ws().join(".gitignore"),
        "/member\n/real-member/\n/.aw/\n",
    )
    .expect("gitignore");
    fixture.write_member(
        "skills = { dirs = [\".claude/skills\", \"extra/skills\"], \
         only = [\"alpha\", \"beta\", \"gamma\"] }\n",
    );
    fixture.link_and_commit();
    fixture.fall_behind();

    let output = fixture.run("sync", 0);
    assert_eq!(fixture.changes(), "");
    assert_eq!(
        lines_naming(&output, "gamma"),
        ["skills    member kept link gamma: the checkout is behind; run `aw fast-forward`"],
        "{output}"
    );
    assert!(!output.contains("does not exist"), "{output}");
}

#[test]
fn links_into_a_directory_the_manifest_no_longer_lists_are_pruned_while_behind() {
    let fixture = Linked::new();
    fixture.write_in("publisher", "notes", "x\n");
    fixture.publish("notes");
    git_in(&fixture.member(), &["fetch", "--quiet"]);
    fixture.write_member(
        "skills = { dirs = [\"other\"], only = [\"alpha\", \"beta\"] }\n\
         agents = { dirs = [\"other\"], only = [\"helper\"] }\n",
    );

    fixture.run("sync", 0);
    assert!(!fixture.has_link(".claude/skills/beta"));
    assert!(!fixture.has_link(".agents/skills/beta"));
    fixture.run("bootstrap", 0);
    assert!(!fixture.has_link(".claude/agents/helper.md"));
}

#[test]
fn bootstrap_keeps_links_into_a_member_it_cannot_clone() {
    let fixture = Linked::new();
    std::fs::remove_dir_all(fixture.member()).expect("remove member");
    std::fs::rename(fixture.path("member.git"), fixture.path("gone.git")).expect("move remote");

    fixture.run("bootstrap", 1);
    assert_eq!(fixture.changes(), "");
}
