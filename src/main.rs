//! `aw`: provision multi-repo workspaces that keep the agents' record in git.
//!
//! A thin orchestrator. Cloning and per-repository git configuration are
//! garden's job; `aw` owns the manifest, skill linking, and reporting.

mod adopt;
mod agents;
mod consent;
mod delivery;
mod fast_forward;
mod fetch;
mod garden;
mod git;
mod lint;
mod manifest;
mod memory;
mod pruning;
mod reporting;
mod skills;
mod status;
mod sync;
mod template;
mod updates;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use manifest::Manifest;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError, mpsc};

const HOOKS_DIR: &str = ".githooks";
const HOOKS_CONFIG_KEY: &str = "core.hooksPath";
const HOOKS_PRE_COMMIT: &str = "pre-commit";

#[derive(Parser)]
#[command(name = "aw", version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Verb,
}

#[derive(Subcommand)]
enum Verb {
    /// Create a new workspace from a cloned template.
    Init {
        /// Directory to create. Defaults to the current directory.
        dir: Option<PathBuf>,
        /// Workspace name recorded in the manifest. Defaults to the directory
        /// name with any `.workspace` suffix removed.
        #[arg(long)]
        name: Option<String>,
        /// Template URL or local path, optionally followed by `@ref`. A remote
        /// URL without a ref seeds from its latest stable vX.Y.Z tag.
        #[arg(long)]
        template: Option<String>,
        /// Use a template other than the default without asking first. Without
        /// a terminal to ask on, such a template is refused unless this is given.
        #[arg(long)]
        trust_template: bool,
    },
    /// Clone missing repositories, converge configuration, link skills.
    Bootstrap {
        /// Workspace root. Defaults to the nearest ancestor with a manifest.
        dir: Option<PathBuf>,
    },
    /// Check the environment, remotes, link health, and agent memory.
    Doctor {
        /// Workspace root. Defaults to the nearest ancestor with a manifest.
        dir: Option<PathBuf>,
    },
    /// Report repository presence, working-tree state, and agent memory.
    Status {
        /// Emit JSON (unstable during incubation).
        #[arg(long)]
        json: bool,
        /// Exit non-zero on a missing member, configuration drift, a dead
        /// pre-commit hook, agent memory left on, or a skill link that is
        /// dangling or that `aw bootstrap` would change.
        #[arg(long)]
        exit_code: bool,
        /// Workspace root. Defaults to the nearest ancestor with a manifest.
        dir: Option<PathBuf>,
    },
    /// Fetch the workspace layer and managed repositories, and report changes.
    /// Exits non-zero when any fetch fails, the layer's included.
    ///
    /// Also checks about once a day for a newer `aw` and newer template changes,
    /// and says when there are any. `aw status` and `aw doctor` repeat what was
    /// found. `AW_NO_UPDATE_CHECK=1`, or `check = false` under `[updates]` in
    /// `workspace.toml`, turns this off.
    Sync {
        /// Repositories to fetch at once. 0 or 1 fetches sequentially.
        /// Overrides `sync.concurrency` in the manifest.
        #[arg(long)]
        concurrency: Option<usize>,
        /// Workspace root. Defaults to the nearest ancestor with a manifest.
        dir: Option<PathBuf>,
    },
    /// Fetch the managed repositories, then fast-forward each one that is safe
    /// to move.
    ///
    /// A repository moves only when it is on the default branch origin names,
    /// tracks that branch on origin, has no tracked changes, has no merge, rebase,
    /// cherry-pick or revert in progress, and is behind its upstream without
    /// being ahead. Every other repository is reported and left as it is, and
    /// the workspace layer is never touched. Exits non-zero when any fetch or
    /// fast-forward fails.
    #[command(visible_alias = "ff")]
    FastForward {
        /// Report what would move, and move nothing.
        #[arg(long)]
        dry_run: bool,
        /// Repositories to fetch at once. 0 or 1 fetches sequentially.
        /// Overrides `sync.concurrency` in the manifest.
        #[arg(long)]
        concurrency: Option<usize>,
        /// Workspace root. Defaults to the nearest ancestor with a manifest.
        dir: Option<PathBuf>,
    },
    /// Add an existing checkout to the workspace manifest.
    Adopt {
        /// Existing checkout to add.
        path: PathBuf,
    },
    /// Check the workspace's artefacts against the contract revision
    /// `workspace.toml` declares, with any proposals it opts into: the staged
    /// tree and what it changes from `HEAD`, or with `--all` the working tree.
    /// Exits 1 on any failure, 2 when the check cannot run.
    Lint {
        /// Check every tracked artefact as it stands in the working tree.
        #[arg(long)]
        all: bool,
        /// List the engagements by remit instead, tab-separated: remit,
        /// engagement, status, activity, directory. With a remit, only that
        /// one; a workspace root then goes before the flag.
        #[arg(long, value_name = "REMIT", num_args = 0..=1, conflicts_with = "all")]
        #[expect(
            clippy::option_option,
            reason = "the flag is absent, bare or given a remit, as clap reads it"
        )]
        remits: Option<Option<String>>,
        /// Workspace root. Defaults to the nearest ancestor with a manifest.
        dir: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    // A signal that ends `aw` during a bounded git operation must end the
    // child's process group too, which `process_group(0)` has moved out of the
    // terminal's foreground group; without this the child and its helpers would
    // orphan.
    git::install_interrupt_forwarder();
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("aw: {err:#}");
            if let Some(refused) = err.downcast_ref::<consent::Refused>() {
                ExitCode::from(refused.code())
            } else if err.is::<lint::Refusal>() {
                ExitCode::from(lint::Refusal::CODE)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

/// Returns whether the command succeeded. `doctor` reports failures through
/// this rather than an error, because a failed check is a finding, not a crash.
fn run() -> Result<bool> {
    match Cli::parse().command {
        Verb::Init {
            dir,
            name,
            template,
            trust_template,
        } => {
            let mut stdin = std::io::stdin().lock();
            let answer = if trust_template {
                consent::Answer::Trusted
            } else if stdin.is_terminal() {
                consent::Answer::Ask(&mut stdin)
            } else {
                consent::Answer::NoTerminal
            };
            init(dir, name, template.as_deref(), answer).map(|()| true)
        }
        Verb::Bootstrap { dir } => bootstrap(&manifest::resolve_root(dir)?),
        Verb::Doctor { dir } => doctor(&manifest::resolve_root(dir)?),
        Verb::Status {
            dir,
            json,
            exit_code,
        } => status(&manifest::resolve_root(dir)?, json, exit_code),
        Verb::Sync { concurrency, dir } => sync::run(&manifest::resolve_root(dir)?, concurrency),
        Verb::FastForward {
            dry_run,
            concurrency,
            dir,
        } => fast_forward::run(&manifest::resolve_root(dir)?, concurrency, dry_run),
        Verb::Adopt { path } => adopt::run(&path).map(|()| true),
        Verb::Lint { all, remits, dir } => {
            let lint = || {
                let root = manifest::resolve_root(dir)?;
                if let Some(filter) = remits {
                    lint::run_remits(&root, filter.as_deref())
                } else if all {
                    lint::run_all(&root)
                } else {
                    lint::run_staged(&root)
                }
            };
            // Findings come back as `Ok(false)`; an error means no check ran.
            lint().map_err(lint::Refusal::from_error)
        }
    }
}

fn status(root: &Path, json: bool, exit_code: bool) -> Result<bool> {
    let report = status::build(root)?;
    if json {
        fetch::print_line(&serde_json::to_string_pretty(&report)?);
    } else {
        let text = report.render_human();
        fetch::print_line(text.strip_suffix('\n').unwrap_or(&text));
    }
    Ok(!exit_code || !report.has_findings())
}

fn init(
    dir: Option<PathBuf>,
    name: Option<String>,
    template: Option<&str>,
    answer: consent::Answer<'_>,
) -> Result<()> {
    // Validate an explicit name before any filesystem or template side effect,
    // so a rejected name leaves no created directory behind. The derived
    // default is validated below, where the resolved root is available.
    if let Some(name) = name.as_deref() {
        validate_name(name)?;
    }

    let dir = dir.unwrap_or_else(|| PathBuf::from("."));
    let created_dirs = create_target(&dir)?;
    let result = init_into(&dir, name, template, answer, !created_dirs.is_empty());
    if result.is_err() {
        remove_created(&created_dirs);
    }
    result
}

/// Create `dir` and any missing parents, one level at a time, returning each
/// directory this call created, outermost first. Recording what `mkdir`
/// actually made, rather than what looked missing beforehand, keeps a `..`
/// component from ever naming a directory that already existed.
fn create_target(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut levels: Vec<&Path> = dir
        .ancestors()
        .filter(|level| !level.as_os_str().is_empty())
        .collect();
    levels.reverse();
    let mut created = Vec::new();
    for level in levels {
        match std::fs::create_dir(level) {
            Ok(()) => created.push(level.to_path_buf()),
            Err(_) if level.is_dir() => {}
            Err(err) => {
                remove_created(&created);
                return Err(err).with_context(|| format!("creating {}", level.display()));
            }
        }
    }
    Ok(created)
}

/// Remove the directories a failed `aw init` created, innermost first, so a
/// path through a created parent still resolves when its turn comes. A failed
/// removal is reported and never replaces the error that caused the cleanup.
fn remove_created(created: &[PathBuf]) {
    for path in created.iter().rev() {
        match std::fs::remove_dir_all(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => eprintln!("aw: could not remove {}: {err}", path.display()),
        }
    }
}

/// `created` says whether this `aw init` created `dir`, which the message for
/// a declined template reports.
fn init_into(
    dir: &Path,
    name: Option<String>,
    template: Option<&str>,
    answer: consent::Answer<'_>,
    created: bool,
) -> Result<()> {
    let root =
        std::fs::canonicalize(dir).with_context(|| format!("resolving {}", dir.display()))?;

    let mut source = template::Source::parse(template)?;
    let recorded = manifest::recorded_template(&root)?;
    source.anchor(recorded.as_ref())?;
    source.pinned_by(recorded.as_ref());
    let prepared = template::prepare(&source)?;
    manifest::validate_template(&root, &source.url, &prepared.reference, &prepared.sha)?;
    let name = if let Some(name) = name {
        name
    } else {
        let name = default_name(&root);
        validate_name(&name)?;
        name
    };
    if consent::needed(&source.url, recorded.as_ref()) {
        let source_line = reporting::init_source(&source.url, &prepared.reference, &prepared.sha);
        consent::obtain(answer, &source_line, prepared.root(), dir, created)?;
    }
    let (created, kept) = template::materialise(&root, &prepared)?;
    let new_manifest = created.iter().any(|path| path == manifest::FILENAME);
    if new_manifest {
        set_workspace_name(&root, &name)?;
    }
    // Over a kept file, the age of what the workspace holds is unknown.
    let applied = prepared.applied.filter(|_| new_manifest && !kept);
    let manifest = manifest::record_template(
        &root,
        &source.url,
        &prepared.reference,
        &prepared.sha,
        applied,
    )?;
    let source_line = reporting::init_source(&source.url, &prepared.reference, &prepared.sha);
    // `print_line` can end the process, which would leave the clone behind.
    drop(prepared);

    if git::is_repo(&root) {
        fetch::print_line(&reporting::init_existing_repo());
    } else {
        git::init(&root)?;
        fetch::print_line(&reporting::init_new_repo());
    }

    for (key, value) in garden::identity_pairs(manifest.identity.as_ref()) {
        git::set_config(&root, key, &value)?;
    }

    fetch::print_line(&source_line);
    if created.is_empty() {
        fetch::print_line(&reporting::init_unchanged_template());
    } else {
        for path in &created {
            fetch::print_line(&reporting::init_created_template_path(path));
        }
    }
    fetch::print_line(&reporting::init_name(&name));

    eprintln!();
    eprintln!("{}", reporting::init_next_step());
    eprintln!("{}", reporting::init_no_commit());
    Ok(())
}

/// Workspace name from the directory, dropping the `.workspace` suffix the
/// naming convention adds.
fn default_name(root: &Path) -> String {
    let dir = root.file_name().map_or_else(
        || "workspace".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    dir.strip_suffix(".workspace")
        .map(ToOwned::to_owned)
        .unwrap_or(dir)
}

/// Reject a name that could not survive being written into the manifest as a
/// TOML basic string. Without this, a directory or `--name` containing a quote
/// or backslash would produce an unparseable `workspace.toml`.
fn validate_name(name: &str) -> Result<()> {
    anyhow::ensure!(!name.trim().is_empty(), "workspace name is empty");
    anyhow::ensure!(
        !name.contains(['"', '\\']) && !name.contains(char::is_control),
        "workspace name {name:?} contains characters that cannot appear in the manifest; \
         use letters, digits, dots, or dashes"
    );
    Ok(())
}

/// Rewrite only the placeholder name in the freshly copied template, leaving a
/// manifest the human has already edited untouched.
fn set_workspace_name(root: &Path, name: &str) -> Result<()> {
    let path = root.join(manifest::FILENAME);
    let metadata = std::fs::symlink_metadata(&path)
        .with_context(|| format!("reading metadata for {}", path.display()))?;
    anyhow::ensure!(
        metadata.file_type().is_file(),
        "{} must be a regular file",
        path.display()
    );
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let updated = manifest::replace_workspace_name(&text, name)?;
    std::fs::write(&path, updated).with_context(|| format!("writing {}", path.display()))
}

/// Returns whether every managed repository is present. A repo still missing
/// after garden reports success is a failure the exit code must reflect, so a
/// script or agent driving `aw` does not read it as a clean run.
fn bootstrap(root: &Path) -> Result<bool> {
    let manifest = Manifest::load(root)?;
    fetch::print_line(&reporting::bootstrap_workspace(&manifest.workspace.name));

    // Phase 1 — repositories.
    let regenerated = garden::write_trees(root, &manifest)?;
    fetch::print_line(&reporting::bootstrap_trees(
        regenerated,
        manifest.repos.len(),
    ));
    garden::grow(root, &manifest)?;
    for repo in &manifest.repos {
        let path = garden::checkout_path(root, &repo.path);
        fetch::print_line(&reporting::bootstrap_repo(&repo.path, git::is_repo(&path)));
    }

    // Phase 2 — configuration. Garden applies this to the trees it manages;
    // the workspace repository itself is not a tree, so `aw` owns it.
    let pairs = garden::identity_pairs(manifest.identity.as_ref());
    let mut changed = 0;
    for (key, value) in &pairs {
        if git::set_config(root, key, value)? {
            changed += 1;
        }
    }
    fetch::print_line(&reporting::bootstrap_config(changed, pairs.len()));
    if root.join(HOOKS_DIR).is_dir() {
        let changed = git::set_config_if_unset(root, HOOKS_CONFIG_KEY, HOOKS_DIR)?;
        let value = git::config_value(root, HOOKS_CONFIG_KEY)?.unwrap_or_default();
        fetch::print_line(&reporting::bootstrap_hooks(changed, &value));
    }

    // Phase 3 — skills.
    let resolution = skills::resolve(root, &manifest)?;
    for (harness, changed) in skills::link(root, &resolution)? {
        fetch::print_line(&reporting::bootstrap_skills(harness, changed));
    }
    for skill in &resolution.linked {
        fetch::print_line(&reporting::bootstrap_skill(
            &skill.name,
            skill.origin.label(),
        ));
    }
    for (loser, winner) in &resolution.shadowed {
        let path = loser.target.strip_prefix(root).unwrap_or(&loser.target);
        fetch::print_line(&reporting::bootstrap_shadowed(
            &loser.name,
            &path.display().to_string(),
            winner.label(),
        ));
    }
    for missing in &resolution.missing_dirs {
        fetch::print_line(&reporting::bootstrap_missing_skill_dir(
            &missing.repo,
            &missing.dir,
        ));
    }
    for unmatched in &resolution.unmatched_only {
        fetch::print_line(&reporting::bootstrap_unmatched_only(
            &unmatched.repo,
            &unmatched.entry,
        ));
    }
    for kept in pruning::one_per_name(&resolution.kept) {
        fetch::print_line(&reporting::kept_skill_link(
            &kept.repo,
            &kept.name,
            &kept.reason,
        ));
    }

    // Phase 3b — agent definitions.
    let agent_resolution = agents::resolve(root, &manifest)?;
    let agent_changed = agents::link(root, &agent_resolution)?;
    report_agent_resolution(root, agent_changed, &agent_resolution);

    // Phase 4 — verify.
    let missing = manifest
        .repos
        .iter()
        .filter(|r| !git::is_repo(&garden::checkout_path(root, &r.path)))
        .count();
    fetch::print_line(&reporting::bootstrap_verify(
        manifest.repos.len(),
        missing,
        resolution.linked.len(),
        resolution.shadowed.len(),
    ));
    Ok(missing == 0)
}

/// Print the agent-definition portion of `aw bootstrap`'s output. Split out of
/// `bootstrap` to keep that function under clippy's line-count lint.
fn report_agent_resolution(root: &Path, changed: usize, resolution: &agents::Resolution) {
    fetch::print_line(&reporting::bootstrap_agents(changed));
    for agent in &resolution.linked {
        fetch::print_line(&reporting::bootstrap_agent(&agent.name, &agent.repo));
    }
    for (loser, winner_repo) in &resolution.shadowed {
        let path = loser.target.strip_prefix(root).unwrap_or(&loser.target);
        fetch::print_line(&reporting::bootstrap_agent_shadowed(
            &loser.name,
            &path.display().to_string(),
            winner_repo,
        ));
    }
    for missing in &resolution.missing_dirs {
        fetch::print_line(&reporting::bootstrap_missing_agent_dir(
            &missing.repo,
            &missing.dir,
        ));
    }
    for unmatched in &resolution.unmatched_only {
        fetch::print_line(&reporting::bootstrap_unmatched_agent_only(
            &unmatched.repo,
            &unmatched.entry,
        ));
    }
    for kept in pruning::one_per_name(&resolution.kept) {
        fetch::print_line(&reporting::kept_agent_link(
            &kept.repo,
            &kept.name,
            &kept.reason,
        ));
    }
}

/// Whether `<hooks_dir>/pre-commit` would actually run: a regular file with the
/// owner-execute bit set. A proxy for git's own `access(X_OK)` gate — an absent
/// file, a broken symlink, or a directory named `pre-commit` all read as dead —
/// matched to the common single-owner `0755` workspace hook rather than to
/// git's full permission logic. `metadata` follows symlinks, so a live link to
/// an executable target reads live and a dangling one reads dead.
fn hook_is_live(hooks_dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(hooks_dir.join(HOOKS_PRE_COMMIT))
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o100 != 0)
}

fn doctor(root: &Path) -> Result<bool> {
    let mut ok = true;
    let mut check = |pass: bool, report: reporting::DoctorCheck| {
        fetch::print_line(&reporting::doctor_check(pass, &report));
        if !pass {
            fetch::print_line(&reporting::doctor_remedy(&report));
            ok = false;
        }
    };

    match git::version() {
        Ok(v) => check(true, reporting::doctor_git(&v)),
        Err(e) => check(false, reporting::doctor_git_error(&e)),
    }

    match garden::version() {
        Ok((major, minor)) => {
            let (want_major, want_minor) = garden::MIN_VERSION;
            let recent = (major, minor) >= (want_major, want_minor);
            check(
                recent,
                reporting::doctor_garden(major, minor, want_major, want_minor),
            );
        }
        Err(e) => check(false, reporting::doctor_garden_error(&e)),
    }

    let config = root.join(garden::CONFIG_FILE);
    check(config.is_file(), reporting::doctor_garden_config(&config));

    // A garden config whose include is missing resolves to zero trees and
    // exits successfully, so an absent generated file is silent at the garden
    // layer and has to be caught here.
    let generated = root.join(garden::GENERATED_FILE);
    check(
        generated.is_file(),
        reporting::doctor_generated_trees(&generated),
    );

    let hooks_dir = root.join(HOOKS_DIR);
    if hooks_dir.is_dir() {
        let configured = git::config_value(root, HOOKS_CONFIG_KEY)?;
        let pass = configured.as_deref() == Some(HOOKS_DIR);
        check(
            pass,
            reporting::doctor_pre_commit_hook(configured.as_deref()),
        );
        // Only when the redirect is correct does a dead hook become the live
        // concern; an unset or redirected `hooksPath` already carries its own
        // actionable remedy above.
        if pass {
            let live = hook_is_live(&hooks_dir);
            check(
                live,
                reporting::doctor_hook_live(&hooks_dir.join(HOOKS_PRE_COMMIT), live),
            );
        }
    }

    doctor_agent_memory(root);

    let manifest = Manifest::load(root)?;
    doctor_remotes(root, &manifest, &mut check);

    for harness in skills::HARNESSES {
        let dir = root.join(harness.dir);
        check(
            dir.is_dir(),
            reporting::doctor_discovery_dir(harness.name, &dir),
        );
    }

    let resolution = skills::resolve(root, &manifest)?;
    for missing in &resolution.missing_dirs {
        check(
            false,
            reporting::doctor_skill_dir(&missing.repo, &missing.dir),
        );
    }
    for unmatched in &resolution.unmatched_only {
        check(
            false,
            reporting::doctor_skill_unmatched_only(&unmatched.repo, &unmatched.entry),
        );
    }

    doctor_skill_links(root, &resolution, &mut check)?;

    for line in updates::report(root, &manifest).lines() {
        fetch::print_line(&line);
    }

    Ok(ok)
}

fn doctor_skill_links(
    root: &Path,
    resolution: &skills::Resolution,
    check: &mut impl FnMut(bool, reporting::DoctorCheck),
) -> Result<()> {
    let mut dangling = skills::dangling(root)?;
    dangling.retain(|path| !resolution.kept.iter().any(|k| k.path == *path));
    check(
        dangling.is_empty(),
        reporting::doctor_skill_links(dangling.len()),
    );
    for path in &dangling {
        fetch::print_line(&reporting::doctor_dangling_link(path));
    }
    for kept in pruning::one_per_name(&resolution.kept) {
        check(
            false,
            reporting::doctor_kept_link(&kept.repo, &kept.name, &kept.reason),
        );
        for link in &resolution.kept {
            if link.repo == kept.repo && link.name == kept.name {
                fetch::print_line(&reporting::doctor_dangling_link(&link.path));
            }
        }
    }
    Ok(())
}

fn doctor_remotes(
    root: &Path,
    manifest: &Manifest,
    check: &mut impl FnMut(bool, reporting::DoctorCheck),
) {
    let concurrency = fetch::resolve_concurrency(
        None,
        manifest.sync.as_ref().and_then(|sync| sync.concurrency),
    );
    let (queue, results): (Vec<_>, Vec<_>) = manifest
        .repos
        .iter()
        .map(|repo| {
            let (sender, result) = mpsc::channel();
            ((repo, sender), result)
        })
        .unzip();
    let queue = Mutex::new(queue.into_iter());

    std::thread::scope(|scope| {
        for _ in 0..concurrency.min(manifest.repos.len()) {
            scope.spawn(|| {
                loop {
                    // Bound on its own line so the lock is not held across the probe.
                    let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                    let Some((repo, sender)) = next else { break };
                    let probe = git::probe_remote(&repo.url, repo.branch.as_deref());
                    if sender.send(probe).is_err() {
                        break;
                    }
                }
            });
        }

        for (repo, result) in manifest.repos.iter().zip(results) {
            let Ok(probe) = result.recv() else { break };
            match probe {
                git::RemoteProbe::Reachable => {
                    check(true, reporting::doctor_remote_reachable(&repo.path));
                }
                git::RemoteProbe::Denied(why) => {
                    check(false, reporting::doctor_remote_denied(&repo.path, &why));
                }
                git::RemoteProbe::Unreachable(why) => {
                    check(
                        false,
                        reporting::doctor_remote_unreachable(&repo.path, &why),
                    );
                }
                git::RemoteProbe::MissingBranch(branch) => {
                    check(
                        false,
                        reporting::doctor_remote_missing_branch(&repo.path, &branch),
                    );
                }
            }
            // A member's delivery model is authoritative in its own instruction
            // files, read live (decision 45). Surface whether one is declared as
            // a plain informational line, outside the `check` closure: an absent
            // model is the conservative default, never a fault, so it must not
            // touch `ok`.
            let declared = delivery::declared_in(&root.join(&repo.path));
            fetch::print_line(&reporting::doctor_delivery_model(&repo.path, declared));
        }
    });
}

/// A warning only: it prints and never fails `doctor`.
fn doctor_agent_memory(root: &Path) {
    let Some(finding) = memory::check(root) else {
        return;
    };
    let settings = root.join(memory::SETTINGS_FILE);
    let report = match finding {
        memory::Finding::Enabled => reporting::doctor_agent_memory_enabled(&settings),
        memory::Finding::InvalidJson { error } => {
            reporting::doctor_agent_memory_invalid_json(&settings, &error)
        }
        memory::Finding::Unreadable { error } => {
            reporting::doctor_agent_memory_unreadable(&settings, &error)
        }
    };
    fetch::print_line(&reporting::doctor_warn(&report));
    fetch::print_line(&reporting::doctor_remedy(&report));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name_strips_the_workspace_suffix() {
        assert_eq!(default_name(Path::new("/x/demo.workspace")), "demo");
        assert_eq!(default_name(Path::new("/x/plain")), "plain");
    }

    #[test]
    fn validate_name_rejects_manifest_breaking_characters() {
        assert!(validate_name("client-alpha").is_ok());
        assert!(validate_name("bad\"quote").is_err());
        assert!(validate_name("bad\\slash").is_err());
        assert!(validate_name("bad\nnewline").is_err());
        assert!(validate_name("   ").is_err());
    }

    #[test]
    fn init_rejects_invalid_explicit_name_without_creating_the_directory() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("workspace");
        let result = init(
            Some(target.clone()),
            Some("bad\"quote".to_owned()),
            None,
            consent::Answer::NoTerminal,
        );
        assert!(result.is_err(), "an invalid explicit name must fail init");
        assert!(
            !target.exists(),
            "an invalid explicit name must not create the target directory"
        );
    }

    /// A template source that cannot be cloned, local so no test needs the
    /// network.
    fn missing_template(temp: &tempfile::TempDir) -> String {
        temp.path().join("no-such-template").display().to_string()
    }

    #[test]
    fn failed_init_removes_the_directory_it_created() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("workspace");
        let template = missing_template(&temp);
        assert!(
            init(
                Some(target.clone()),
                None,
                Some(&template),
                consent::Answer::NoTerminal
            )
            .is_err()
        );
        assert!(
            !target.exists(),
            "a failed init must remove the directory it created"
        );
    }

    #[test]
    fn failed_init_removes_every_parent_it_created() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("a/b/c");
        let template = missing_template(&temp);
        assert!(
            init(
                Some(target),
                None,
                Some(&template),
                consent::Answer::NoTerminal
            )
            .is_err()
        );
        assert!(
            !temp.path().join("a").exists(),
            "a failed init must remove every parent it created"
        );
        assert!(temp.path().is_dir(), "the existing ancestor must stay");
    }

    #[test]
    fn failed_init_keeps_an_existing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("workspace");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "mine\n").unwrap();
        let template = missing_template(&temp);
        assert!(
            init(
                Some(target.clone()),
                None,
                Some(&template),
                consent::Answer::NoTerminal
            )
            .is_err()
        );
        assert_eq!(
            std::fs::read_to_string(target.join("keep.txt")).unwrap(),
            "mine\n",
            "a failed init must leave an existing directory untouched"
        );
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 1);
    }

    #[test]
    fn failed_init_through_dot_dot_removes_only_what_it_created() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("sentinel"), "").unwrap();
        let target = temp.path().join("new/../other");
        let template = missing_template(&temp);
        assert!(
            init(
                Some(target),
                None,
                Some(&template),
                consent::Answer::NoTerminal
            )
            .is_err()
        );
        assert!(!temp.path().join("new").exists());
        assert!(!temp.path().join("other").exists());
        assert!(
            temp.path().join("sentinel").exists(),
            "cleanup must never reach the directory a `..` resolves to"
        );
    }

    /// A contract-valid template on disk, so consent is exercised without the
    /// network. Any local path is a non-default template.
    fn local_template(temp: &tempfile::TempDir) -> String {
        let seed = temp.path().join("template");
        std::fs::create_dir(&seed).unwrap();
        std::fs::write(seed.join(".gitignore"), "*\n!.gitignore\n!workspace.toml\n").unwrap();
        std::fs::write(
            seed.join("workspace.toml"),
            "[workspace]\nname = \"CHANGEME\"\n",
        )
        .unwrap();
        git::run(&seed, &["init", "--quiet", "--initial-branch=main"]).unwrap();
        git::run(&seed, &["add", "-A"]).unwrap();
        git::run(
            &seed,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "seed",
            ],
        )
        .unwrap();
        seed.display().to_string()
    }

    fn refusal_code(result: Result<()>) -> u8 {
        result
            .expect_err("the template must be refused")
            .downcast_ref::<consent::Refused>()
            .expect("the error is a refusal")
            .code()
    }

    #[test]
    fn declined_template_leaves_no_created_directory() {
        let temp = tempfile::tempdir().unwrap();
        let template = local_template(&temp);
        let target = temp.path().join("new/workspace");
        let mut no = "n\n".as_bytes();
        let result = init(
            Some(target),
            None,
            Some(&template),
            consent::Answer::Ask(&mut no),
        );
        assert_eq!(refusal_code(result), 1);
        assert!(!temp.path().join("new").exists());
    }

    #[test]
    fn declined_template_writes_nothing_to_an_existing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let template = local_template(&temp);
        let target = temp.path().join("workspace");
        std::fs::create_dir(&target).unwrap();
        let mut no = "\n".as_bytes();
        let result = init(
            Some(target.clone()),
            None,
            Some(&template),
            consent::Answer::Ask(&mut no),
        );
        assert_eq!(refusal_code(result), 1);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    }

    #[test]
    fn non_default_template_without_a_terminal_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let template = local_template(&temp);
        let target = temp.path().join("workspace");
        let result = init(
            Some(target.clone()),
            None,
            Some(&template),
            consent::Answer::NoTerminal,
        );
        assert_eq!(refusal_code(result), 2);
        assert!(!target.exists());
    }

    #[test]
    fn trusted_template_seeds_and_a_repeat_init_does_not_ask_again() {
        let temp = tempfile::tempdir().unwrap();
        let template = local_template(&temp);
        let target = temp.path().join("workspace");
        init(
            Some(target.clone()),
            None,
            Some(&template),
            consent::Answer::Trusted,
        )
        .expect("a trusted template seeds the workspace");
        assert!(target.join("workspace.toml").is_file());

        init(
            Some(target),
            None,
            Some(&template),
            consent::Answer::NoTerminal,
        )
        .expect("a repeat init of the recorded template needs no consent");
    }

    fn write_hook(dir: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        let hook = dir.join(HOOKS_PRE_COMMIT);
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn hook_is_live_for_an_executable_regular_file() {
        let temp = tempfile::tempdir().unwrap();
        write_hook(temp.path(), 0o755);
        assert!(hook_is_live(temp.path()));
    }

    #[test]
    fn hook_is_dead_when_not_executable() {
        let temp = tempfile::tempdir().unwrap();
        write_hook(temp.path(), 0o644);
        assert!(!hook_is_live(temp.path()));
    }

    #[test]
    fn hook_is_dead_when_absent() {
        let temp = tempfile::tempdir().unwrap();
        assert!(!hook_is_live(temp.path()));
    }

    #[test]
    fn hook_is_dead_for_a_broken_symlink() {
        let temp = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            temp.path().join("nowhere"),
            temp.path().join(HOOKS_PRE_COMMIT),
        )
        .unwrap();
        assert!(!hook_is_live(temp.path()));
    }

    #[test]
    fn workspace_name_rewrite_does_not_touch_identity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::write(
            root.join(manifest::FILENAME),
            "[identity]\nname = \"CHANGEME\"\n\n[workspace]\nname = \"CHANGEME\"\n",
        )
        .unwrap();

        set_workspace_name(root, "demo").unwrap();

        let text = std::fs::read_to_string(root.join(manifest::FILENAME)).unwrap();
        assert!(text.contains("[identity]\nname = \"CHANGEME\""));
        assert!(text.contains("[workspace]\nname = \"demo\""));
    }
}
