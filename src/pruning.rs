//! Which links into a member stay although nothing resolves to them. A checkout
//! can lack a source that nobody deleted, so a link goes only when its source
//! was really deleted or the manifest no longer asks for it.

use crate::manifest::Manifest;
use crate::{garden, git, skills};
use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Skill,
    AgentDefinition,
}

/// Why a link stays.
#[derive(Debug, PartialEq, Eq)]
pub enum Reason {
    /// The default branch is checked out and only needs fast-forwarding.
    Behind,
    /// The named branch holds the source and this checkout lacks it.
    OtherBranch(String),
    NoCheckout,
    /// Never seen here, neither branch is known, or git could not answer.
    Unknown,
}

#[derive(Debug)]
pub struct KeptLink {
    pub path: PathBuf,
    pub name: String,
    pub repo: String,
    /// What the link points at, with `.` and `..` resolved.
    pub source: PathBuf,
    pub reason: Reason,
}

/// Judge the link at `path`, which resolves to no source. `None` deletes it.
pub fn keeps(
    root: &Path,
    manifest: &Manifest,
    kind: Kind,
    path: PathBuf,
    source: PathBuf,
) -> Option<KeptLink> {
    let (repo, checkout, relative) = manifest
        .repos
        .iter()
        .filter_map(|repo| {
            let checkout = garden::checkout_path(root, &repo.path);
            let relative = source
                .strip_prefix(skills::normalise(&checkout))
                .map(Path::to_path_buf)
                .ok()
                .or_else(|| {
                    let real = std::fs::canonicalize(&checkout).ok()?;
                    source.strip_prefix(real).map(Path::to_path_buf).ok()
                })?;
            Some((repo, checkout, relative))
        })
        // Members can nest; the innermost one owns the source.
        .min_by_key(|(_, _, relative)| relative.components().count())?;

    let name = match kind {
        Kind::Skill => source.file_name(),
        Kind::AgentDefinition => source.file_stem(),
    }?
    .to_string_lossy()
    .into_owned();
    let admitted = match kind {
        Kind::Skill => repo.skill_config().is_some_and(|c| c.admits(&name)),
        Kind::AgentDefinition => repo.agent_config().is_some_and(|c| c.admits(&name)),
    };
    if !admitted {
        return None;
    }

    let file = match kind {
        // Not the folder: ignored files can outlive the skill in it.
        Kind::Skill => relative.join("SKILL.md"),
        Kind::AgentDefinition => relative,
    };
    if checkout.join(&file).is_file() {
        return None;
    }

    let reason =
        judge(&checkout, &file, repo.branch.as_deref()).unwrap_or(Some(Reason::Unknown))?;
    Some(KeptLink {
        path,
        name,
        repo: repo.path.clone(),
        source,
        reason,
    })
}

/// Ask git about a source the checkout lacks. `None` means it was deleted.
fn judge(checkout: &Path, file: &Path, branch: Option<&str>) -> Result<Option<Reason>> {
    if !git::is_repo_checked(checkout)? {
        return Ok(Some(Reason::NoCheckout));
    }
    let Some(file) = file.to_str() else {
        return Ok(Some(Reason::Unknown));
    };

    let current = git::current_branch(checkout)?;
    let upstream = match &current {
        Some(current) => git::upstream_ref(checkout, current)?,
        None => None,
    };
    let default = git::origin_default_branch(checkout)?.or_else(|| branch.map(str::to_owned));
    let default_ref = default
        .as_ref()
        .map(|default| format!("refs/remotes/origin/{default}"));

    let mut history = vec!["HEAD"];
    for reference in [&upstream, &default_ref].into_iter().flatten() {
        if !git::ref_exists(checkout, reference)? {
            continue;
        }
        history.push(reference);
        if !git::tree_has(checkout, reference, file)?
            || git::commits_between(checkout, "HEAD", reference)? == 0
        {
            continue;
        }
        // `aw fast-forward` moves only this checkout.
        let movable = current == default
            && upstream == default_ref
            && upstream.as_ref() == Some(reference)
            && git::commits_between(checkout, reference, "HEAD")? == 0;
        return Ok(Some(if movable {
            Reason::Behind
        } else {
            other_branch(reference)
        }));
    }

    // Only `HEAD` in the list means neither branch is known.
    if history.len() == 1 {
        return Ok(Some(Reason::Unknown));
    }
    if git::history_has(checkout, &history, file)? {
        return Ok(None);
    }
    Ok(Some(match git::branch_adding(checkout, file)? {
        Some(branch) if git::tree_has(checkout, &branch, file)? => other_branch(&branch),
        _ => Reason::Unknown,
    }))
}

fn other_branch(reference: &str) -> Reason {
    let short = reference
        .strip_prefix("refs/remotes/")
        .or_else(|| reference.strip_prefix("refs/heads/"))
        .unwrap_or(reference);
    Reason::OtherBranch(short.to_owned())
}

/// One entry for each skill or definition, however many directories link it.
pub fn one_per_name(kept: &[KeptLink]) -> Vec<&KeptLink> {
    let mut found: Vec<&KeptLink> = kept.iter().collect();
    found.sort_by(|a, b| (&a.repo, &a.name).cmp(&(&b.repo, &b.name)));
    found.dedup_by(|a, b| a.repo == b.repo && a.name == b.name);
    found
}

/// Whether a kept link accounts for an `only` entry that matched nothing.
pub fn explains_entry(kept: &[KeptLink], repo: &str, entry: &str) -> bool {
    kept.iter().any(|k| k.repo == repo && k.name == entry)
}

/// Whether a kept link accounts for a configured directory that does not exist.
pub fn explains_dir(kept: &[KeptLink], root: &Path, repo: &str, dir: &str) -> bool {
    let checkout = garden::checkout_path(root, repo);
    let written = skills::normalise(&checkout.join(dir));
    let real = std::fs::canonicalize(&checkout)
        .ok()
        .map(|real| skills::normalise(&real.join(dir)));
    kept.iter().any(|k| {
        k.repo == repo
            && (k.source.starts_with(&written)
                || real.as_ref().is_some_and(|real| k.source.starts_with(real)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const SKILL: &str = ".claude/skills/deploy/SKILL.md";

    fn git_in(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} succeeds");
    }

    fn write(dir: &Path, file: &str) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        std::fs::write(path, "x\n").expect("write file");
    }

    fn commit(dir: &Path, message: &str) {
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "--quiet", "--allow-empty", "-m", message]);
    }

    fn publish(dir: &Path, message: &str) {
        commit(dir, message);
        git_in(dir, &["push", "--quiet", "origin", "HEAD"]);
    }

    fn remove(dir: &Path, message: &str) {
        std::fs::remove_file(dir.join(SKILL)).expect("remove skill");
        commit(dir, message);
    }

    /// A remote, a publisher and the workspace's `member`, both at one commit
    /// that holds no skill.
    struct Fixture {
        temp: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let fixture = Self {
                temp: tempfile::tempdir().expect("temp dir"),
            };
            let base = fixture.temp.path();
            git_in(
                base,
                &[
                    "init",
                    "--quiet",
                    "--bare",
                    "--initial-branch=main",
                    "remote.git",
                ],
            );
            git_in(base, &["clone", "--quiet", "remote.git", "publisher"]);
            publish(&fixture.publisher(), "first");
            std::fs::create_dir(fixture.root()).expect("workspace dir");
            git_in(
                &fixture.root(),
                &["clone", "--quiet", "../remote.git", "member"],
            );
            fixture
        }

        fn root(&self) -> PathBuf {
            self.temp.path().join("ws")
        }

        fn publisher(&self) -> PathBuf {
            self.temp.path().join("publisher")
        }

        fn member(&self) -> PathBuf {
            self.root().join("member")
        }

        /// Publish the skill and leave the member holding it.
        fn with_skill() -> Self {
            let fixture = Self::new();
            write(&fixture.publisher(), SKILL);
            publish(&fixture.publisher(), "skill");
            fixture.pull();
            fixture
        }

        fn pull(&self) {
            git_in(&self.member(), &["pull", "--quiet", "--ff-only"]);
        }

        fn fetch(&self) {
            git_in(&self.member(), &["fetch", "--quiet"]);
        }

        fn verdict(&self) -> Option<Reason> {
            self.verdict_of("deploy", "")
        }

        /// `extra` is appended to the member's manifest entry.
        fn verdict_of(&self, skill: &str, extra: &str) -> Option<Reason> {
            let manifest: Manifest = toml::from_str(&format!(
                "[workspace]\nname = \"w\"\n\
                 [[repo]]\npath = \"member\"\nurl = \"u\"\nskills = true\n{extra}"
            ))
            .expect("fixture parses");
            let root = self.root();
            keeps(
                &root,
                &manifest,
                Kind::Skill,
                root.join(".claude/skills").join(skill),
                root.join("member/.claude/skills").join(skill),
            )
            .map(|kept| kept.reason)
        }
    }

    /// Replace `HEAD` with a copy that carries a signature header.
    fn sign_head(dir: &Path) {
        let output = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?} succeeds");
            String::from_utf8(out.stdout).expect("utf-8")
        };
        let signed = output(&["cat-file", "commit", "HEAD"]).replacen(
            "\n\n",
            "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n\n",
            1,
        );
        std::fs::write(dir.join(".git/signed"), signed).expect("write commit");
        let id = output(&["hash-object", "-t", "commit", "-w", ".git/signed"]);
        git_in(dir, &["reset", "--quiet", "--soft", id.trim()]);
    }

    #[test]
    fn keeps_a_source_never_fetched() {
        let fixture = Fixture::new();
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "skill");

        assert_eq!(fixture.verdict(), Some(Reason::Unknown));
    }

    #[test]
    fn keeps_a_source_the_checkout_is_behind_on() {
        let fixture = Fixture::new();
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "skill");
        fixture.fetch();

        assert_eq!(fixture.verdict(), Some(Reason::Behind));
    }

    #[test]
    fn keeps_a_source_of_a_member_with_no_checkout() {
        let fixture = Fixture::with_skill();
        std::fs::remove_dir_all(fixture.member()).expect("remove member");

        assert_eq!(fixture.verdict(), Some(Reason::NoCheckout));
    }

    #[test]
    fn keeps_a_source_newer_than_a_branch_with_no_upstream() {
        let fixture = Fixture::with_skill();
        git_in(
            &fixture.member(),
            &["checkout", "--quiet", "--no-track", "-b", "old", "HEAD~1"],
        );

        assert_eq!(
            fixture.verdict(),
            Some(Reason::OtherBranch("origin/main".to_owned()))
        );
    }

    #[test]
    fn keeps_a_source_on_the_unmerged_branch_the_checkout_is_behind_on() {
        let fixture = Fixture::new();
        git_in(
            &fixture.publisher(),
            &["checkout", "--quiet", "-b", "topic"],
        );
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "skill");
        fixture.fetch();
        git_in(&fixture.member(), &["checkout", "--quiet", "topic"]);
        git_in(&fixture.member(), &["reset", "--quiet", "--hard", "HEAD~1"]);

        assert_eq!(
            fixture.verdict(),
            Some(Reason::OtherBranch("origin/topic".to_owned()))
        );
    }

    #[test]
    fn keeps_a_source_only_on_an_unmerged_branch() {
        let fixture = Fixture::new();
        git_in(
            &fixture.publisher(),
            &["checkout", "--quiet", "-b", "topic"],
        );
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "skill");
        fixture.fetch();

        assert_eq!(
            fixture.verdict(),
            Some(Reason::OtherBranch("origin/topic".to_owned()))
        );
    }

    #[test]
    fn keeps_a_source_added_again_upstream_while_behind() {
        let fixture = Fixture::with_skill();
        remove(&fixture.publisher(), "drop");
        git_in(&fixture.publisher(), &["push", "--quiet"]);
        fixture.pull();
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "again");
        fixture.fetch();

        assert_eq!(fixture.verdict(), Some(Reason::Behind));
    }

    #[test]
    fn keeps_a_source_whose_folder_holds_only_ignored_files() {
        let fixture = Fixture::new();
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "skill");
        fixture.fetch();
        write(&fixture.member(), ".claude/skills/deploy/cache.log");
        std::fs::write(fixture.member().join(".git/info/exclude"), "*.log\n").expect("exclude");

        assert_eq!(fixture.verdict(), Some(Reason::Behind));
    }

    #[test]
    fn deletes_a_source_deleted_upstream_when_current() {
        let fixture = Fixture::with_skill();
        remove(&fixture.publisher(), "drop");
        git_in(&fixture.publisher(), &["push", "--quiet"]);
        fixture.pull();

        assert_eq!(fixture.verdict(), None);
    }

    #[test]
    fn deletes_a_source_whose_deletion_is_not_pushed() {
        let fixture = Fixture::with_skill();
        remove(&fixture.member(), "drop");

        assert_eq!(fixture.verdict(), None);
    }

    #[test]
    fn deletes_a_source_deleted_in_the_working_tree() {
        let fixture = Fixture::with_skill();
        std::fs::remove_file(fixture.member().join(SKILL)).expect("remove skill");

        assert_eq!(fixture.verdict(), None);
    }

    #[test]
    fn deletes_a_source_added_and_dropped_inside_a_merge() {
        let fixture = Fixture::new();
        let publisher = fixture.publisher();
        git_in(&publisher, &["checkout", "--quiet", "-b", "side"]);
        write(&publisher, SKILL);
        commit(&publisher, "add");
        remove(&publisher, "drop");
        git_in(&publisher, &["checkout", "--quiet", "main"]);
        git_in(
            &publisher,
            &["merge", "--quiet", "--no-ff", "-m", "merge", "side"],
        );
        git_in(&publisher, &["push", "--quiet"]);
        fixture.pull();

        assert_eq!(fixture.verdict(), None);
    }

    #[test]
    fn deletes_a_source_deleted_since_the_commit_the_checkout_is_detached_at() {
        let fixture = Fixture::with_skill();
        remove(&fixture.publisher(), "drop");
        git_in(&fixture.publisher(), &["push", "--quiet"]);
        fixture.pull();
        git_in(
            &fixture.member(),
            &["checkout", "--quiet", "--detach", "HEAD~2"],
        );

        assert_eq!(fixture.verdict(), None);
    }

    #[test]
    fn names_the_branch_when_log_shows_signatures() {
        let fixture = Fixture::new();
        git_in(
            &fixture.publisher(),
            &["checkout", "--quiet", "-b", "topic"],
        );
        write(&fixture.publisher(), SKILL);
        commit(&fixture.publisher(), "skill");
        sign_head(&fixture.publisher());
        git_in(&fixture.publisher(), &["push", "--quiet", "origin", "HEAD"]);
        fixture.fetch();
        git_in(&fixture.member(), &["config", "log.showSignature", "true"]);
        // A verifier that prints a complaint, so no key or gpg is needed.
        git_in(&fixture.member(), &["config", "gpg.program", "git"]);

        assert_eq!(
            fixture.verdict(),
            Some(Reason::OtherBranch("origin/topic".to_owned()))
        );
    }

    #[test]
    fn keeps_a_deleted_source_when_neither_branch_is_known() {
        let fixture = Fixture::with_skill();
        remove(&fixture.member(), "drop");
        git_in(&fixture.member(), &["branch", "--unset-upstream"]);
        git_in(
            &fixture.member(),
            &["remote", "set-head", "origin", "--delete"],
        );

        assert_eq!(fixture.verdict(), Some(Reason::Unknown));
    }

    #[test]
    fn names_the_upstream_when_the_default_branch_has_diverged() {
        let fixture = Fixture::new();
        write(&fixture.publisher(), SKILL);
        publish(&fixture.publisher(), "skill");
        commit(&fixture.member(), "local");
        fixture.fetch();

        assert_eq!(
            fixture.verdict(),
            Some(Reason::OtherBranch("origin/main".to_owned()))
        );
    }

    #[test]
    fn keeps_a_source_when_git_cannot_answer() {
        let fixture = Fixture::with_skill();
        remove(&fixture.member(), "drop");
        let out = Command::new("git")
            .arg("-C")
            .arg(fixture.member())
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("run git");
        let id = String::from_utf8(out.stdout).expect("utf-8");
        let (folder, file) = id.trim().split_at(2);
        let object = fixture
            .member()
            .join(".git/objects")
            .join(folder)
            .join(file);
        std::fs::remove_file(object).expect("remove HEAD commit");

        assert_eq!(fixture.verdict(), Some(Reason::Unknown));
    }

    #[test]
    fn takes_the_default_branch_from_the_manifest_without_origin_head() {
        let fixture = Fixture::with_skill();
        git_in(
            &fixture.member(),
            &["checkout", "--quiet", "--no-track", "-b", "old", "HEAD~1"],
        );
        git_in(
            &fixture.member(),
            &["remote", "set-head", "origin", "--delete"],
        );

        assert_eq!(
            fixture.verdict_of("deploy", "branch = \"main\"\n"),
            Some(Reason::OtherBranch("origin/main".to_owned()))
        );
    }

    #[test]
    fn matches_a_skill_folder_name_literally() {
        let fixture = Fixture::with_skill();
        remove(&fixture.publisher(), "drop");
        git_in(&fixture.publisher(), &["push", "--quiet"]);
        fixture.pull();

        // Each pattern would match the deleted `deploy`.
        for name in ["deplo[y]", "dep*"] {
            assert_eq!(
                fixture.verdict_of(name, ""),
                Some(Reason::Unknown),
                "{name}"
            );
        }
    }
}
