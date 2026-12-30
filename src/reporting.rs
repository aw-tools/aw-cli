//! Human-readable command output.
//!
//! Command bodies keep control flow and print each line at the point where its
//! values become available. This module owns only the text and its layout.

use crate::pruning::Reason;
use std::borrow::Cow;
use std::fmt::Display;
use std::path::Path;

pub fn init_existing_repo() -> String {
    "repo      already a git repository".to_owned()
}

pub fn init_new_repo() -> String {
    "repo      git init".to_owned()
}

pub fn init_source(url: &str, reference: &str, sha: &str) -> String {
    format!("source    {url}@{reference} ({sha})")
}

pub fn init_unchanged_template() -> String {
    "template  no changes — every file already present".to_owned()
}

pub fn init_created_template_path(path: &str) -> String {
    format!("template  + {path}")
}

pub fn init_name(name: &str) -> String {
    format!("name      {name}")
}

pub fn init_next_step() -> String {
    "Next: edit workspace.toml, then run aw bootstrap.".to_owned()
}

pub fn init_no_commit() -> String {
    "No commit was made — review `git status` first.".to_owned()
}

pub fn consent_intro() -> String {
    "This is not the default template. These files can run on this machine or steer an agent:"
        .to_owned()
}

pub fn consent_nothing_acts() -> String {
    "This is not the default template. No file in it runs on this machine or steers an agent."
        .to_owned()
}

pub fn consent_file(path: &Path) -> String {
    format!("  {}", path.display())
}

pub fn consent_folded(dir: &str, count: usize) -> String {
    format!("  {dir}/  {count} files")
}

pub fn consent_link(path: &Path, target: &Path) -> String {
    format!("  {} -> {}", path.display(), target.display())
}

pub fn consent_verify() -> String {
    "Verify the template before trusting it.".to_owned()
}

pub fn consent_question() -> String {
    "Use this template? [y/N] ".to_owned()
}

pub fn consent_cancelled_created(dir: &Path) -> String {
    format!("cancelled; {} was not created", dir.display())
}

pub fn consent_cancelled_existing(dir: &Path) -> String {
    format!("cancelled; nothing was written to {}", dir.display())
}

pub fn consent_no_terminal() -> String {
    "no terminal to ask on; pass --trust-template to use this template without asking".to_owned()
}

pub fn bootstrap_workspace(name: &str) -> String {
    format!("workspace {name}")
}

pub fn bootstrap_trees(regenerated: bool, entries: usize) -> String {
    let state = if regenerated {
        "regenerated"
    } else {
        "unchanged"
    };
    format!("trees     {state} ({entries} entries)")
}

pub fn bootstrap_repo(path: &str, present: bool) -> String {
    let state = if present { "present" } else { "MISSING" };
    format!("repo      {path:<24} {state}")
}

pub fn bootstrap_config(changed: usize, total: usize) -> String {
    format!("config    workspace repo: {changed} of {total} keys updated")
}

pub fn bootstrap_hooks(changed: bool, value: &str) -> String {
    let state = if changed { "set to" } else { "unchanged at" };
    format!("hooks     {} {state} {value}", crate::HOOKS_CONFIG_KEY)
}

pub fn bootstrap_skills(harness: &str, changed: usize) -> String {
    format!("skills    {harness:<12} {changed} link(s) changed")
}

pub fn bootstrap_skill(name: &str, origin: &str) -> String {
    format!("skill     {name:<24} {origin}")
}

pub fn bootstrap_shadowed(name: &str, path: &str, winner: &str) -> String {
    skill_shadowed(name, path, winner)
}

pub fn bootstrap_missing_skill_dir(repo: &str, dir: &str) -> String {
    skill_missing_dir(repo, dir)
}

pub fn bootstrap_unmatched_only(repo: &str, entry: &str) -> String {
    skill_unmatched_only(repo, entry)
}

pub fn bootstrap_agents(changed: usize) -> String {
    format!("agents    {changed} link(s) changed")
}

pub fn bootstrap_agent(name: &str, repo: &str) -> String {
    format!("agent     {name:<24} {repo}")
}

/// Report an agent definition that lost a first-appearance collision. The
/// winning name was already sourced from `winner_repo`; this one at `path` is
/// ignored.
pub fn bootstrap_agent_shadowed(name: &str, path: &str, winner_repo: &str) -> String {
    format!("shadowed  {name} at {path} is ignored because {winner_repo} is already sourced")
}

/// Report an explicitly configured agents source directory that does not
/// exist. A typo in the manifest surfaces here rather than silently
/// discovering nothing.
pub fn bootstrap_missing_agent_dir(repo: &str, dir: &str) -> String {
    format!("agents    {repo} configured agents directory {dir} does not exist")
}

/// Report an `only` allowlist entry that matched no discovered agent
/// definition. A typo in the manifest surfaces here rather than silently
/// narrowing to nothing.
pub fn bootstrap_unmatched_agent_only(repo: &str, entry: &str) -> String {
    format!("agents    {repo} `only` entry {entry} matched no agent definition")
}

pub fn bootstrap_verify(repos: usize, missing: usize, linked: usize, shadowed: usize) -> String {
    format!(
        "verify    {repos} repo(s), {missing} missing, {linked} skill(s) linked, {shadowed} shadowed"
    )
}

pub fn sync_workspace(name: &str) -> String {
    format!("workspace {name}")
}

pub fn sync_repo_fetched(path: &str) -> String {
    format!("repo      {path:<24} fetched")
}

pub fn sync_repo_failed(path: &str, why: &str) -> String {
    format!("repo      {path:<24} FAILED — {why}")
}

pub fn sync_repo_skipped(path: &str) -> String {
    format!("repo      {path:<24} not present, skipped")
}

// The workspace layer reports under its own prefix rather than `repo`, so a
// member may carry any path — including `workspace` — without producing a row
// indistinguishable from the layer's.

pub fn sync_layer_fetched(label: &str) -> String {
    format!("layer     {label:<24} fetched")
}

pub fn sync_layer_failed(label: &str, why: &str) -> String {
    format!("layer     {label:<24} FAILED — {why}")
}

pub fn sync_layer_absent(label: &str) -> String {
    format!("layer     {label:<24} not a repository, skipped")
}

pub fn sync_layer_no_origin(label: &str) -> String {
    format!("layer     {label:<24} no origin, skipped")
}

/// Render the live fetch indicator, naming the repositories still in flight so
/// a stalled run says which remote is holding it up rather than only how many
/// are left. Clipped to `width`, since a wrapped indicator would leave its tail
/// on screen when the next redraw rewrites a single row.
pub fn sync_progress(done: usize, total: usize, in_flight: &[&str], width: usize) -> String {
    let mut line = format!("fetching  {done} of {total}");
    if !in_flight.is_empty() {
        line.push_str(" — ");
        line.push_str(&in_flight.join(", "));
    }
    clip(&line, width)
}

/// Clip to a column count, marking the cut with an ellipsis. Counts characters
/// rather than display cells: repository paths are the only variable part and
/// a double-width glyph there would merely clip a column early.
fn clip(line: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if line.chars().count() <= width {
        return line.to_owned();
    }
    let kept: String = line.chars().take(width - 1).collect();
    format!("{kept}…")
}

pub fn sync_skills(harness: &str, changed: usize) -> String {
    format!("skills    {harness:<12} {changed} link(s) changed")
}

pub fn sync_skill(name: &str, origin: &str) -> String {
    format!("skill     {name:<24} {origin}")
}

pub fn sync_shadowed(name: &str, path: &str, winner: &str) -> String {
    skill_shadowed(name, path, winner)
}

pub fn sync_missing_skill_dir(repo: &str, dir: &str) -> String {
    skill_missing_dir(repo, dir)
}

pub fn sync_unmatched_only(repo: &str, entry: &str) -> String {
    skill_unmatched_only(repo, entry)
}

pub fn kept_skill_link(repo: &str, name: &str, reason: &Reason) -> String {
    let (why, advice) = kept_because(reason);
    format!("skills    {repo} kept link {name}: {why}; {advice}")
}

pub fn kept_agent_link(repo: &str, name: &str, reason: &Reason) -> String {
    let (why, advice) = kept_because(reason);
    format!("agents    {repo} kept link {name}: {why}; {advice}")
}

/// Why a link was kept, and the way out.
fn kept_because(reason: &Reason) -> (&'static str, String) {
    match reason {
        Reason::Behind => ("the checkout is behind", "run `aw fast-forward`".to_owned()),
        // No command: `aw fast-forward` skips such a checkout.
        Reason::OtherBranch(branch) => ("this checkout lacks it", format!("{branch} has it")),
        Reason::NoCheckout => ("no checkout", "run `aw bootstrap`".to_owned()),
        Reason::Unknown => (
            "cannot tell whether it was deleted",
            "fetch the member, or delete the link by hand".to_owned(),
        ),
    }
}

/// Report a skill that lost a first-appearance collision. The winning name was
/// already sourced from `winner`; this one at `path` is ignored.
fn skill_shadowed(name: &str, path: &str, winner: &str) -> String {
    format!("shadowed  {name} at {path} is ignored because {winner} is already sourced")
}

/// Report an explicitly configured source directory that does not exist. A
/// typo in the manifest surfaces here rather than silently discovering nothing.
fn skill_missing_dir(repo: &str, dir: &str) -> String {
    format!("skills    {repo} configured skills directory {dir} does not exist")
}

/// Report an `only` allowlist entry that matched no discovered skill. A typo in
/// the manifest surfaces here rather than silently narrowing to nothing.
fn skill_unmatched_only(repo: &str, entry: &str) -> String {
    format!("skills    {repo} `only` entry {entry} matched no skill")
}

pub fn sync_verify(
    repos: usize,
    skipped: usize,
    failed: usize,
    linked: usize,
    shadowed: usize,
) -> String {
    format!(
        "verify    {repos} repo(s), {skipped} skipped, {failed} failed, \
         {linked} skill(s) linked, {shadowed} shadowed"
    )
}

pub fn sync_awaiting_updates() -> String {
    "waiting   for the update check".to_owned()
}

pub fn update_aw([major, minor, patch]: [u64; 3], running: &str) -> String {
    format!("update    aw {major}.{minor}.{patch} is available, this is {running}")
}

pub fn update_template([major, minor, patch]: [u64; 3], count: usize, url: &str) -> String {
    let changes = if count == 1 { "change" } else { "changes" };
    format!(
        "update    template v{major}.{minor}.{patch} is available, {count} {changes} to apply. \
         Agents: ask first, then follow CONTRACT.md in {url}"
    )
}

pub fn update_template_unknown([major, minor, patch]: [u64; 3]) -> String {
    format!(
        "update    template v{major}.{minor}.{patch} is available, position unknown: \
         set applied in workspace.toml"
    )
}

/// Each failure is the source that failed and why.
pub fn update_check_failed(failures: &[(&str, &str)]) -> String {
    format!("update    check failed: {}", source_failures(failures))
}

fn source_failures(failures: &[(&str, &str)]) -> String {
    let failures: Vec<String> = failures
        .iter()
        .map(|(source, why)| format!("{source} {why}"))
        .collect();
    failures.join(", ")
}

pub fn update_checks_off(switch: &str) -> String {
    format!("update    checks are off ({switch})")
}

/// Ages are in seconds: since the last success, and since the latest failed
/// attempt with what failed.
pub fn update_state(succeeded: Option<u64>, failed: Option<(u64, &[(&str, &str)])>) -> String {
    let checked = succeeded.map_or_else(
        || "never checked".to_owned(),
        |age| format!("checked {}", age_in_words(age)),
    );
    let rest = match failed {
        Some((age, failures)) => format!(
            "; last try {} failed: {}",
            age_in_words(age),
            source_failures(failures)
        ),
        None if succeeded.is_none() => ", run aw sync".to_owned(),
        None => String::new(),
    };
    format!("update    {checked}{rest}")
}

fn age_in_words(seconds: u64) -> String {
    let (count, unit) = match seconds {
        0..=59 => return "just now".to_owned(),
        60..=3_599 => (seconds / 60, "minute"),
        3_600..=86_399 => (seconds / 3_600, "hour"),
        _ => (seconds / 86_400, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

pub fn fast_forward_workspace(name: &str) -> String {
    format!("workspace {name}")
}

pub fn fast_forward_advanced(path: &str, old: &str, new: &str, commits: u64) -> String {
    format!("repo      {path:<24} advanced {old}..{new} ({commits} commit(s))")
}

pub fn fast_forward_would_advance(path: &str, old: &str, new: &str, commits: u64) -> String {
    format!("repo      {path:<24} would advance {old}..{new} ({commits} commit(s))")
}

pub fn fast_forward_up_to_date(path: &str) -> String {
    format!("repo      {path:<24} up to date")
}

pub fn fast_forward_absent(path: &str) -> String {
    format!("repo      {path:<24} not present, skipped")
}

pub fn fast_forward_failed(path: &str, why: &str) -> String {
    format!("repo      {path:<24} FAILED — {why}")
}

/// Why a present member was left where it is.
pub enum FastForwardSkip {
    Detached,
    NotDefault { branch: String, default: String },
    NoDefault(String),
    NoUpstream,
    OtherUpstream { upstream: String, default: String },
    TrackedChanges,
    InProgress(&'static str),
    Ahead { ahead: u64, behind: u64 },
}

pub fn fast_forward_skipped(path: &str, reason: &FastForwardSkip) -> String {
    let why = match reason {
        FastForwardSkip::Detached => "detached HEAD".to_owned(),
        FastForwardSkip::NotDefault { branch, default } => {
            format!("on {branch}, not the default branch {default}")
        }
        FastForwardSkip::NoDefault(why) => format!("default branch unknown: {why}"),
        FastForwardSkip::NoUpstream => "no upstream branch".to_owned(),
        FastForwardSkip::OtherUpstream { upstream, default } => {
            format!("tracks {upstream}, not origin/{default}")
        }
        FastForwardSkip::TrackedChanges => "tracked changes".to_owned(),
        FastForwardSkip::InProgress(operation) => format!("{operation} in progress"),
        FastForwardSkip::Ahead { ahead, behind } => format!("ahead {ahead}, behind {behind}"),
    };
    format!("repo      {path:<24} skipped — {why}")
}

pub fn fast_forward_verify(
    advanced: usize,
    up_to_date: usize,
    skipped: usize,
    failed: usize,
    dry_run: bool,
) -> String {
    let moved = if dry_run { "would advance" } else { "advanced" };
    format!(
        "verify    {advanced} {moved}, {up_to_date} up to date, {skipped} skipped, {failed} failed"
    )
}

pub struct DoctorCheck {
    label: &'static str,
    detail: String,
    remedy: Cow<'static, str>,
}

impl DoctorCheck {
    fn new(label: &'static str, detail: String, remedy: impl Into<Cow<'static, str>>) -> Self {
        Self {
            label,
            detail,
            remedy: remedy.into(),
        }
    }
}

pub fn doctor_check(pass: bool, check: &DoctorCheck) -> String {
    let status = if pass { "PASS" } else { "FAIL" };
    format!("{status}  {:<22} {}", check.label, check.detail)
}

pub fn doctor_warn(check: &DoctorCheck) -> String {
    format!("WARN  {:<22} {}", check.label, check.detail)
}

pub fn doctor_remedy(check: &DoctorCheck) -> String {
    format!("      {:<22} remedy: {}", "", check.remedy)
}

pub fn doctor_git(version: &str) -> DoctorCheck {
    DoctorCheck::new("git", version.to_owned(), "")
}

pub fn doctor_git_error(error: &impl Display) -> DoctorCheck {
    DoctorCheck::new("git", format!("{error:#}"), "install git")
}

pub fn doctor_garden(major: u32, minor: u32, want_major: u32, want_minor: u32) -> DoctorCheck {
    DoctorCheck::new(
        "garden",
        format!("{major}.{minor} (minimum {want_major}.{want_minor})"),
        "brew upgrade garden",
    )
}

pub fn doctor_garden_error(error: &impl Display) -> DoctorCheck {
    DoctorCheck::new("garden", format!("{error:#}"), "brew install garden")
}

pub fn doctor_garden_config(path: &Path) -> DoctorCheck {
    DoctorCheck::new(
        "garden.yaml",
        path.display().to_string(),
        "run `aw init` in this directory to restore it",
    )
}

pub fn doctor_generated_trees(path: &Path) -> DoctorCheck {
    DoctorCheck::new(
        "generated trees",
        path.display().to_string(),
        "run `aw bootstrap`",
    )
}

pub fn doctor_pre_commit_hook(configured: Option<&str>) -> DoctorCheck {
    let detail = configured.map_or_else(
        || format!("{} is unset", crate::HOOKS_CONFIG_KEY),
        |value| format!("{} = {value}", crate::HOOKS_CONFIG_KEY),
    );
    let remedy = if configured.is_some() {
        "unset core.hooksPath, then run `aw bootstrap`"
    } else {
        "run `aw bootstrap`"
    };
    DoctorCheck::new("pre-commit hook", detail, remedy)
}

pub fn doctor_hook_live(hook: &Path, live: bool) -> DoctorCheck {
    let detail = if live {
        format!("{} is executable", hook.display())
    } else {
        format!("{} is missing or not executable", hook.display())
    };
    DoctorCheck::new(
        "hook script",
        detail,
        "restore the hook or `chmod +x` it, then run `bin/install-hooks`",
    )
}

pub fn doctor_remote_reachable(path: &str) -> DoctorCheck {
    DoctorCheck::new("remote", format!("{path:<24} reachable"), "")
}

pub fn doctor_remote_denied(path: &str, why: &str) -> DoctorCheck {
    DoctorCheck::new(
        "remote",
        format!("{path:<24} access denied — {why}"),
        "check credentials for this host",
    )
}

pub fn doctor_remote_unreachable(path: &str, why: &str) -> DoctorCheck {
    DoctorCheck::new(
        "remote",
        format!("{path:<24} unreachable — {why}"),
        "check the URL and network",
    )
}

pub fn doctor_remote_missing_branch(path: &str, branch: &str) -> DoctorCheck {
    DoctorCheck::new(
        "remote",
        format!("{path:<24} pinned branch {branch} not found on remote"),
        "push the branch to the remote, or correct the manifest `branch`",
    )
}

pub fn doctor_discovery_dir(harness: &str, path: &Path) -> DoctorCheck {
    DoctorCheck::new(
        "discovery dir",
        format!("{harness:<12} {}", path.display()),
        "run `aw bootstrap`",
    )
}

pub fn doctor_skill_dir(repo: &str, dir: &str) -> DoctorCheck {
    DoctorCheck::new(
        "skills dir",
        format!("{repo} configured skills directory {dir} does not exist"),
        "create the directory or correct the manifest `dirs`",
    )
}

pub fn doctor_skill_unmatched_only(repo: &str, entry: &str) -> DoctorCheck {
    DoctorCheck::new(
        "skills only",
        format!("{repo} `only` entry {entry} matched no skill"),
        "correct the manifest `only` or drop the entry",
    )
}

pub fn doctor_skill_links(dangling: usize) -> DoctorCheck {
    DoctorCheck::new(
        "skill links",
        format!("{dangling} dangling"),
        "run `aw bootstrap` to re-link, or remove the stale entry",
    )
}

pub fn doctor_kept_link(repo: &str, name: &str, reason: &Reason) -> DoctorCheck {
    let (why, advice) = kept_because(reason);
    DoctorCheck::new(
        "skill link",
        format!("{repo} kept link {name}: {why}"),
        advice,
    )
}

pub fn doctor_agent_memory_enabled(path: &Path) -> DoctorCheck {
    DoctorCheck::new(
        "agent memory",
        format!("{} does not set autoMemoryEnabled to false", path.display()),
        "set \"autoMemoryEnabled\": false in that file",
    )
}

pub fn doctor_agent_memory_invalid_json(path: &Path, why: &str) -> DoctorCheck {
    DoctorCheck::new(
        "agent memory",
        format!("{} is not valid JSON — {why}", path.display()),
        "make it valid JSON that sets \"autoMemoryEnabled\": false",
    )
}

pub fn doctor_agent_memory_unreadable(path: &Path, why: &str) -> DoctorCheck {
    DoctorCheck::new(
        "agent memory",
        format!("{} could not be read — {why}", path.display()),
        "make the file readable, then set \"autoMemoryEnabled\": false in it",
    )
}

pub fn doctor_dangling_link(path: &Path) -> String {
    format!("      {:<22} {}", "", path.display())
}

/// Report a member's delivery model. Informational only: a member that declares
/// none is not a fault, it is the conservative default, so this renders no
/// PASS/FAIL marker and prints outside `doctor`'s pass/fail channel.
pub fn doctor_delivery_model(path: &str, declared: Option<&str>) -> String {
    let state = match declared {
        Some(file) => format!("declared ({file})"),
        None => "none — conservative default applies".to_owned(),
    };
    format!("      {:<22} {path:<24} {state}", "delivery")
}

/// The delivery-model notice printed to stderr after an adoption, alongside the
/// review-and-commit guidance. A freshly adopted member that declares none takes
/// the conservative default; that is informational, not an error.
pub fn adopt_delivery_model(declared: Option<&str>) -> String {
    match declared {
        Some(file) => format!("Delivery model declared in {file}; honour it for this repository."),
        None => "No delivery model declared; the conservative default applies.".to_owned(),
    }
}

/// One `aw lint` finding: the file, what is wrong, and the rule's name.
pub fn lint_finding(path: &str, message: &str, rule: &str) -> String {
    format!("{path}: {message} [{rule}]")
}

/// A finding that does not fail the run, on stderr.
pub fn lint_warning(finding: &str) -> String {
    format!("warning: {finding}")
}

/// Words a format change removes or inserts, quoted, or `nothing`.
pub fn lint_words(words: &[String]) -> String {
    if words.is_empty() {
        "nothing".to_owned()
    } else {
        format!("\"{}\"", words.join(" "))
    }
}

/// The line opening the report on a commit declaring a format change, on
/// stderr.
pub fn lint_format_change(paths: &[String], groups: usize) -> String {
    let plural = if groups == 1 { "" } else { "s" };
    format!(
        "format change declared in {}: {groups} group{plural} of changed words",
        paths.join(", ")
    )
}

/// One group of a format change's changes of words: what each removes and
/// inserts, how many there are, and each artefact they fall in with the
/// recorded entries they touch there. Nothing is cut short.
pub fn lint_format_group(
    removed: &[String],
    inserted: &[String],
    changes: usize,
    places: &[(String, Vec<u64>)],
) -> String {
    let plural = if changes == 1 { "" } else { "s" };
    let places: Vec<String> = places
        .iter()
        .map(|(path, entries)| {
            let numbers: Vec<String> = entries.iter().map(u64::to_string).collect();
            match entries.len() {
                0 => path.clone(),
                1 => format!("{path} entry {}", numbers[0]),
                _ => format!("{path} entries {}", numbers.join(", ")),
            }
        })
        .collect();
    format!(
        "  {} -> {}, {changes} change{plural} in {}",
        lint_words(removed),
        lint_words(inserted),
        places.join("; ")
    )
}

/// The count closing an `aw lint` run, on stderr.
pub fn lint_count(failures: usize, warnings: usize) -> String {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    format!(
        "{failures} failure{}, {warnings} warning{}",
        plural(failures),
        plural(warnings)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lint_finding_names_the_rule_last() {
        assert_eq!(
            lint_finding(
                "context/STATE.md",
                "frontmatter has no 'kind'",
                "kind-missing"
            ),
            "context/STATE.md: frontmatter has no 'kind' [kind-missing]"
        );
    }

    #[test]
    fn lint_warning_prefixes_the_finding() {
        assert_eq!(
            lint_warning("context/a.md: still open [ephemeral-open]"),
            "warning: context/a.md: still open [ephemeral-open]"
        );
    }

    #[test]
    fn a_format_change_report_names_every_touched_entry_with_its_artefact() {
        let words = |words: &[&str]| -> Vec<String> {
            words.iter().map(|word| (*word).to_owned()).collect()
        };
        assert_eq!(
            lint_format_change(&["context/DECISIONS.md".to_owned()], 1),
            "format change declared in context/DECISIONS.md: 1 group of changed words"
        );
        assert_eq!(
            lint_format_group(
                &words(&["**Rejected:**"]),
                &words(&["**Set", "aside:**"]),
                3,
                &[("context/DECISIONS.md".to_owned(), vec![1, 4, 9])]
            ),
            "  \"**Rejected:**\" -> \"**Set aside:**\", 3 changes in context/DECISIONS.md \
             entries 1, 4, 9"
        );
        assert_eq!(
            lint_format_group(
                &words(&["##"]),
                &[],
                1,
                &[
                    ("verdicts/1.md".to_owned(), vec![1]),
                    ("verdicts/2.md".to_owned(), Vec::new())
                ]
            ),
            "  \"##\" -> nothing, 1 change in verdicts/1.md entry 1; verdicts/2.md"
        );
    }

    #[test]
    fn an_age_is_in_whole_units_rounded_down() {
        for (seconds, words) in [
            (0, "just now"),
            (59, "just now"),
            (60, "1 minute ago"),
            (3_599, "59 minutes ago"),
            (3_600, "1 hour ago"),
            (86_399, "23 hours ago"),
            (86_400, "1 day ago"),
            (3 * 86_400 + 86_399, "3 days ago"),
        ] {
            assert_eq!(age_in_words(seconds), words);
        }
    }

    #[test]
    fn lint_count_agrees_in_number() {
        assert_eq!(lint_count(2, 1), "2 failures, 1 warning");
        assert_eq!(lint_count(1, 0), "1 failure, 0 warnings");
    }

    #[test]
    fn pre_commit_hook_unset_points_at_bootstrap() {
        let check = doctor_pre_commit_hook(None);
        assert_eq!(check.detail, "core.hooksPath is unset");
        assert_eq!(check.remedy, "run `aw bootstrap`");
    }

    #[test]
    fn pre_commit_hook_redirected_points_at_unset() {
        let check = doctor_pre_commit_hook(Some("hooks"));
        assert_eq!(check.detail, "core.hooksPath = hooks");
        assert_eq!(
            check.remedy,
            "unset core.hooksPath, then run `aw bootstrap`"
        );
    }

    #[test]
    fn hook_live_renders_fail_with_remedy_when_dead() {
        let check = doctor_hook_live(Path::new("/w/.githooks/pre-commit"), false);
        assert!(doctor_check(false, &check).starts_with("FAIL"));
        assert!(check.detail.contains("missing or not executable"));
        assert_ne!(check.remedy, "");
    }

    #[test]
    fn hook_live_renders_pass_when_live() {
        let check = doctor_hook_live(Path::new("/w/.githooks/pre-commit"), true);
        assert!(doctor_check(true, &check).starts_with("PASS"));
    }

    #[test]
    fn agent_memory_renders_warn_with_remedy() {
        let check = doctor_agent_memory_enabled(Path::new("/w/.claude/settings.json"));
        assert_eq!(
            doctor_warn(&check),
            "WARN  agent memory           /w/.claude/settings.json does not set autoMemoryEnabled to false"
        );
        assert!(doctor_remedy(&check).ends_with("set \"autoMemoryEnabled\": false in that file"));
    }

    #[test]
    fn agent_memory_invalid_json_renders_warn_naming_the_file() {
        let check = doctor_agent_memory_invalid_json(
            Path::new("/w/.claude/settings.json"),
            "EOF while parsing an object at line 1 column 27",
        );
        assert_eq!(
            doctor_warn(&check),
            "WARN  agent memory           /w/.claude/settings.json is not valid JSON — EOF while parsing an object at line 1 column 27"
        );
        assert!(
            doctor_remedy(&check)
                .ends_with("remedy: make it valid JSON that sets \"autoMemoryEnabled\": false")
        );
    }

    #[test]
    fn agent_memory_unreadable_renders_warn_naming_the_file_and_error() {
        let check = doctor_agent_memory_unreadable(
            Path::new("/w/.claude/settings.json"),
            "Permission denied (os error 13)",
        );
        assert_eq!(
            doctor_warn(&check),
            "WARN  agent memory           /w/.claude/settings.json could not be read — Permission denied (os error 13)"
        );
        assert!(!doctor_remedy(&check).contains("JSON"));
    }

    #[test]
    fn delivery_model_declared_names_the_file() {
        let line = doctor_delivery_model("member", Some("AGENTS.md"));
        assert!(line.contains("delivery"));
        assert!(line.contains("member"));
        assert!(line.contains("declared (AGENTS.md)"));
    }

    #[test]
    fn delivery_model_absent_states_the_conservative_default() {
        let line = doctor_delivery_model("member", None);
        assert!(line.contains("none — conservative default applies"));
        // Informational only: never a PASS/FAIL marker that would read as a
        // check and never fail the doctor exit code.
        assert!(!line.contains("PASS") && !line.contains("FAIL"));
    }

    #[test]
    fn adopt_delivery_model_declared_names_the_file() {
        let line = adopt_delivery_model(Some("AGENTS.md"));
        assert!(line.contains("declared in AGENTS.md"));
    }

    #[test]
    fn adopt_delivery_model_absent_states_the_conservative_default() {
        let line = adopt_delivery_model(None);
        assert!(line.contains("No delivery model declared"));
        assert!(line.contains("conservative default"));
    }

    #[test]
    fn sync_progress_names_the_repositories_in_flight() {
        let line = sync_progress(2, 7, &["skills", "lore-bench"], 80);
        assert_eq!(line, "fetching  2 of 7 — skills, lore-bench");
    }

    #[test]
    fn sync_progress_without_anything_in_flight_is_the_count_alone() {
        assert_eq!(sync_progress(7, 7, &[], 80), "fetching  7 of 7");
    }

    #[test]
    fn sync_progress_clips_to_the_terminal_width() {
        let line = sync_progress(2, 7, &["a-very-long-repository-name"], 24);
        assert_eq!(line.chars().count(), 24);
        assert!(line.ends_with('…'));
        assert!(line.starts_with("fetching  2 of 7"));
    }

    /// A one-column terminal still gets a well-formed line rather than a panic
    /// on a `width - 1` underflow.
    #[test]
    fn sync_progress_survives_a_degenerate_width() {
        assert_eq!(sync_progress(2, 7, &[], 0), "");
        assert_eq!(sync_progress(2, 7, &[], 1), "…");
    }
}
