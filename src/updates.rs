//! The check for newer releases of `aw` and of the workspace's template, the
//! save file it keeps, and the notice and state read from it.

use crate::manifest::{self, Manifest};
use crate::{git, reporting, template};
use serde::{Deserialize, Serialize, Serializer};
use std::fs::File;
use std::io::Read as _;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DIRECTORY: &str = ".aw";
const SAVE_FILE: &str = "updates.json";
const SCRATCH_PREFIX: &str = "update-check-";
const OFF_VARIABLE: &str = "AW_NO_UPDATE_CHECK";
const AW_URL: &str = "https://github.com/aw-tools/aw-cli.git";

/// How long the whole check may wait for its remotes.
const TIME_LIMIT: Duration = Duration::from_secs(10);
const SUCCESS_INTERVAL: u64 = 24 * 60 * 60;
const ATTEMPT_INTERVAL: u64 = 60 * 60;
const SCRATCH_AGE: Duration = Duration::from_secs(SUCCESS_INTERVAL);
/// How much of the save file, and of a tag listing, is read.
const READ_LIMIT: u64 = 1024 * 1024;
const ENTRY_LIMIT: usize = 1000;

pub type Version = [u64; 3];

/// Why a check failed. Remote text never reaches the user: it only picks one of
/// these.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Unreachable,
    TimedOut,
    AccessDenied,
    UnsupportedAddress,
    NoRelease,
    NoChangelog,
}

impl Failure {
    fn phrase(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::TimedOut => "timed out",
            Self::AccessDenied => "access denied",
            Self::UnsupportedAddress => "unsupported address",
            Self::NoRelease => "no release",
            Self::NoChangelog => "no changelog",
        }
    }
}

/// The contents of `.aw/updates.json`.
#[derive(Default, Serialize, Deserialize)]
pub struct Saved {
    template: Option<TemplateCheck>,
    #[serde(default)]
    aw: Check<Version>,
}

#[derive(Serialize, Deserialize)]
struct TemplateCheck {
    #[serde(flatten)]
    target: Target,
    check: Check<TemplateResult>,
}

/// The template a result is for. Both are empty when `workspace.toml` holds
/// either with a control character in it, or an address with credentials or one
/// git could read them from.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
    url: String,
    sha: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Check<T> {
    succeeded: Option<u64>,
    attempted: Option<u64>,
    failure: Option<Failure>,
    /// The last good result, which a later failure keeps.
    result: Option<T>,
}

#[derive(Default, Serialize, Deserialize)]
struct TemplateResult {
    release: Version,
    entries: Vec<i64>,
    /// The newest entry at the recorded commit; `None` when the template no
    /// longer has that commit.
    start: Option<i64>,
}

impl<T> Check<T> {
    fn due(&self, now: u64) -> bool {
        // A time in the future counts as no time at all.
        let older = |then: Option<u64>, interval| {
            then.and_then(|then| now.checked_sub(then))
                .is_none_or(|age| age > interval)
        };
        older(self.succeeded, SUCCESS_INTERVAL) && older(self.attempted, ATTEMPT_INTERVAL)
    }

    /// Note an attempt made at `now`, returning its failure.
    fn record(&mut self, now: u64, outcome: Result<T, Failure>) -> Option<Failure> {
        self.attempted = Some(now);
        match outcome {
            Ok(result) => {
                self.succeeded = Some(now);
                self.result = Some(result);
                self.failure = None;
            }
            Err(failure) => self.failure = Some(failure),
        }
        self.failure
    }
}

/// Run whatever checks are due, save what they found, and return the lines
/// `aw sync` prints. Nothing here fails the run.
pub fn run(root: &Path, manifest: &Manifest) -> Vec<String> {
    if is_off(manifest) {
        return Vec::new();
    }
    let directory = root.join(DIRECTORY);
    let mut saved = load(root);
    saved.template = target(manifest).map(|target| {
        saved
            .template
            .take()
            .filter(|held| held.target == target)
            .unwrap_or_else(|| TemplateCheck {
                target,
                check: Check::default(),
            })
    });
    let now = now();
    let template_due = saved
        .template
        .as_ref()
        .filter(|held| held.check.due(now))
        .map(|held| held.target.clone());
    let aw_due = saved.aw.due(now);
    if template_due.is_none() && !aw_due {
        return notice(&saved, manifest);
    }

    // Without this write first, an `.aw/` that cannot be written to reports a
    // failed check on every sync.
    if std::fs::create_dir_all(&directory)
        .and_then(|()| save(&directory, &saved))
        .is_err()
    {
        return notice(&saved, manifest);
    }

    remove_stale_scratch(&directory);
    let deadline = Instant::now() + TIME_LIMIT;
    let (template, aw) = std::thread::scope(|scope| {
        let template =
            template_due.map(|target| scope.spawn(move || check_template(root, &target, deadline)));
        let aw = aw_due.then(|| check_aw(root, deadline));
        (template.and_then(|handle| handle.join().ok()), aw)
    });

    let mut failures = Vec::new();
    if let (Some(held), Some(outcome)) = (saved.template.as_mut(), template) {
        if let Some(failure) = held.check.record(now, outcome) {
            failures.push(("template", failure.phrase()));
        }
    }
    if let Some(outcome) = aw {
        if let Some(failure) = saved.aw.record(now, outcome) {
            failures.push(("aw", failure.phrase()));
        }
    }
    // An unsaved result is checked for again by the next sync.
    let _ = save(&directory, &saved);

    let mut lines = Vec::new();
    if !failures.is_empty() {
        lines.push(reporting::update_check_failed(&failures));
    }
    lines.extend(notice(&saved, manifest));
    lines
}

/// What was last saved. A missing or damaged file reads as never checked.
pub fn load(root: &Path) -> Saved {
    let path = root.join(DIRECTORY).join(SAVE_FILE);
    // Opening a pipe would block.
    if !path.is_file() {
        return Saved::default();
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(READ_LIMIT).read_to_end(&mut bytes))
        .ok()
        .and_then(|_| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The notice lines, `aw` first.
pub fn notice(saved: &Saved, manifest: &Manifest) -> Vec<String> {
    notices(saved, manifest).iter().map(Notice::line).collect()
}

/// A newer release the workspace has yet to take.
#[derive(Serialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum Notice {
    Aw {
        #[serde(serialize_with = "dotted")]
        release: Version,
    },
    Template {
        #[serde(serialize_with = "dotted")]
        release: Version,
        /// `None` when the starting point is unknown.
        #[serde(skip_serializing_if = "Option::is_none")]
        changes: Option<usize>,
        #[serde(skip)]
        url: String,
    },
}

impl Notice {
    fn line(&self) -> String {
        match self {
            Self::Aw { release } => reporting::update_aw(*release, env!("CARGO_PKG_VERSION")),
            Self::Template {
                release,
                changes: Some(count),
                url,
            } => reporting::update_template(*release, *count, url),
            Self::Template {
                release,
                changes: None,
                ..
            } => reporting::update_template_unknown(*release),
        }
    }
}

fn dotted<S: Serializer>(release: &Version, serializer: S) -> Result<S::Ok, S::Error> {
    let [major, minor, patch] = release;
    serializer.collect_str(&format_args!("{major}.{minor}.{patch}"))
}

/// `applied` and the running version are read here, not from the save file, so
/// a notice goes once the work is done.
fn notices(saved: &Saved, manifest: &Manifest) -> Vec<Notice> {
    let mut notices = Vec::new();
    if is_off(manifest) {
        return notices;
    }
    if let Some(release) = saved.aw.result {
        if is_newer(release, env!("CARGO_PKG_VERSION")) {
            notices.push(Notice::Aw { release });
        }
    }

    let target = target(manifest).filter(|target| !target.url.is_empty());
    let result = target.as_ref().and_then(|target| {
        let held = saved.template.as_ref()?;
        (held.target == *target)
            .then_some(held.check.result.as_ref())
            .flatten()
    });
    if let (Some(target), Some(result)) = (target.as_ref(), result) {
        let applied = manifest
            .template
            .as_ref()
            .and_then(|block| block.applied.as_ref())
            .and_then(toml::Value::as_integer);
        let changes = applied
            .or(result.start)
            .map(|start| result.entries.iter().filter(|&&id| id > start).count());
        if changes != Some(0) {
            notices.push(Notice::Template {
                release: result.release,
                changes,
                url: target.url.clone(),
            });
        }
    }
    notices
}

/// What `aw status` and `aw doctor` say about newer releases.
#[derive(Serialize)]
pub struct Report {
    #[serde(flatten)]
    state: State,
    notices: Vec<Notice>,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum State {
    Off {
        switch: Switch,
    },
    /// Some source that applies here has never succeeded.
    NeverChecked {
        #[serde(skip_serializing_if = "Option::is_none")]
        last_failure: Option<LastFailure>,
    },
    Checked {
        as_of: AsOf,
        #[serde(skip_serializing_if = "Option::is_none")]
        last_failure: Option<LastFailure>,
    },
}

/// The older of the sources' last successes.
#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum AsOf {
    Checked { timestamp: u64 },
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Switch {
    Environment,
    Manifest,
}

/// The sources whose latest attempt failed.
#[derive(Serialize)]
struct LastFailure {
    /// The most recent of those attempts.
    timestamp: u64,
    reasons: Vec<SourceFailure>,
}

#[derive(Serialize)]
struct SourceFailure {
    source: &'static str,
    reason: Failure,
}

/// Read what there is to say from the save file, writing and asking nothing.
pub fn report(root: &Path, manifest: &Manifest) -> Report {
    if let Some(switch) = off_switch(manifest) {
        return Report {
            state: State::Off { switch },
            notices: Vec::new(),
        };
    }
    let saved = load(root);
    Report {
        state: state(&saved, manifest),
        notices: notices(&saved, manifest),
    }
}

fn state(saved: &Saved, manifest: &Manifest) -> State {
    let mut successes = Vec::new();
    let mut failures = Vec::new();
    let mut note = |source, succeeded, attempted: Option<u64>, failure: Option<Failure>| {
        successes.push(succeeded);
        if let Some((attempted, reason)) = attempted.zip(failure) {
            failures.push((attempted, SourceFailure { source, reason }));
        }
    };
    if let Some(target) = target(manifest) {
        match saved.template.as_ref().filter(|held| held.target == target) {
            Some(TemplateCheck { check, .. }) => {
                note("template", check.succeeded, check.attempted, check.failure);
            }
            None => note("template", None, None, None),
        }
    }
    note(
        "aw",
        saved.aw.succeeded,
        saved.aw.attempted,
        saved.aw.failure,
    );

    let last_failure = failures
        .iter()
        .map(|(attempted, _)| *attempted)
        .max()
        .map(|timestamp| LastFailure {
            timestamp,
            reasons: failures.into_iter().map(|(_, failure)| failure).collect(),
        });
    // `None` orders first, so one source without a success decides.
    match successes.into_iter().min().flatten() {
        Some(timestamp) => State::Checked {
            as_of: AsOf::Checked { timestamp },
            last_failure,
        },
        None => State::NeverChecked { last_failure },
    }
}

impl Report {
    /// The notice lines, then one line for the state of the check.
    pub fn lines(&self) -> Vec<String> {
        let now = now();
        let state = match &self.state {
            State::Off { switch } => reporting::update_checks_off(match switch {
                Switch::Environment => OFF_VARIABLE,
                Switch::Manifest => manifest::FILENAME,
            }),
            State::NeverChecked { last_failure } => state_line(now, None, last_failure.as_ref()),
            State::Checked {
                as_of: AsOf::Checked { timestamp },
                last_failure,
            } => state_line(now, Some(*timestamp), last_failure.as_ref()),
        };
        let mut lines: Vec<String> = self.notices.iter().map(Notice::line).collect();
        lines.push(state);
        lines
    }
}

fn state_line(now: u64, succeeded: Option<u64>, last_failure: Option<&LastFailure>) -> String {
    let age = |then| now.saturating_sub(then);
    let failed = last_failure.map(|last| {
        let sources: Vec<_> = last
            .reasons
            .iter()
            .map(|failed| (failed.source, failed.reason.phrase()))
            .collect();
        (age(last.timestamp), sources)
    });
    reporting::update_state(
        succeeded.map(age),
        failed.as_ref().map(|(age, sources)| (*age, &sources[..])),
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

pub fn is_off(manifest: &Manifest) -> bool {
    off_switch(manifest).is_some()
}

fn off_switch(manifest: &Manifest) -> Option<Switch> {
    if std::env::var_os(OFF_VARIABLE).is_some_and(|value| !value.is_empty()) {
        Some(Switch::Environment)
    } else {
        manifest
            .updates
            .as_ref()
            .is_some_and(|updates| updates.check == Some(false))
            .then_some(Switch::Manifest)
    }
}

fn target(manifest: &Manifest) -> Option<Target> {
    let recorded = manifest.template.as_ref()?.provenance().ok()??;
    let usable = [&recorded.url, &recorded.sha]
        .iter()
        .all(|value| manifest::check_printable("template", value).is_ok())
        && is_supported(&recorded.url);
    Some(if usable {
        Target {
            url: recorded.url,
            sha: recorded.sha,
        }
    } else {
        Target {
            url: String::new(),
            sha: String::new(),
        }
    })
}

/// Whether the check may give `url` to git and save it. An HTTP address must
/// show a plain host, as git and curl find credentials in many other forms.
fn is_supported(url: &str) -> bool {
    let names_helper = url.split_once("::").is_some_and(|(helper, _)| {
        helper
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    });
    let well_formed = url.split_once("://").is_none_or(|(scheme, rest)| {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        // The colons inside brackets belong to the host.
        let bracketed = authority
            .strip_prefix('[')
            .and_then(|inner| inner.find(']'))
            .map_or(0, |end| end + 2);
        let (host, port) = match authority[bracketed..].find(':') {
            Some(colon) => {
                let (host, port) = authority.split_at(bracketed + colon);
                (host, Some(&port[1..]))
            }
            None => (authority, None),
        };
        let is_number = |port: &str| port.bytes().all(|byte| byte.is_ascii_digit());
        match scheme {
            "http" | "https" => is_host(host) && port.is_none_or(is_number),
            "ssh" | "git" | "file" | "git+ssh" | "ssh+git" => true,
            _ => {
                let is_http =
                    scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
                !rest.contains('@')
                    && (!is_http || port.is_none_or(|port| !port.is_empty() && is_number(port)))
            }
        }
    });
    !names_helper
        && url.trim() == url
        && well_formed
        && template::reject_http_credentials(url).is_ok()
}

/// A host name, or an IPv6 address in square brackets with or without a zone.
fn is_host(host: &str) -> bool {
    let is_name = |name: &str| {
        name.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
    };
    match host.strip_prefix('[') {
        Some(inner) => inner.strip_suffix(']').is_some_and(|inner| {
            let (address, zone) = inner.split_once('%').unwrap_or((inner, ""));
            address.parse::<Ipv6Addr>().is_ok() && is_name(zone)
        }),
        None => !host.is_empty() && is_name(host),
    }
}

/// Whether the stable release `newest` is ahead of the version `running`, which
/// as a pre-release is older than the stable version it leads to.
fn is_newer(newest: Version, running: &str) -> bool {
    let release = running.split('+').next().unwrap_or(running);
    let (core, pre_release) = release
        .split_once('-')
        .map_or((release, false), |(core, _)| (core, true));
    template::stable_version(&format!("v{core}")).is_some_and(|(major, minor, patch)| {
        let current = [major, minor, patch];
        newest > current || (pre_release && newest == current)
    })
}

fn newest_stable<'a>(tags: impl Iterator<Item = &'a str>) -> Result<(&'a str, Version), Failure> {
    let tag = template::pick_latest_stable(tags).ok_or(Failure::NoRelease)?;
    let (major, minor, patch) = template::stable_version(tag).ok_or(Failure::NoRelease)?;
    Ok((tag, [major, minor, patch]))
}

/// Run a git command that lists tags as `ls-remote` does, into the file
/// `listing`, and pick the newest stable one from what is read of it.
fn newest_listed(
    dir: &Path,
    args: &[&std::ffi::OsStr],
    listing: &Path,
    deadline: Instant,
) -> Result<(String, Version), Failure> {
    let file = File::create(listing).map_err(|_| Failure::Unreachable)?;
    ask(dir, args, file.into(), deadline)?;

    let mut bytes = Vec::new();
    File::open(listing)
        .and_then(|file| file.take(READ_LIMIT).read_to_end(&mut bytes))
        .map_err(|_| Failure::Unreachable)?;
    let text = String::from_utf8_lossy(&bytes);
    let tags = text
        .lines()
        .filter_map(|line| line.split_once('\t')?.1.strip_prefix("refs/tags/"));
    newest_stable(tags).map(|(tag, version)| (tag.to_owned(), version))
}

fn check_aw(root: &Path, deadline: Instant) -> Result<Version, Failure> {
    let scratch = Scratch::new(&root.join(DIRECTORY))?;
    let args = ["ls-remote", "--tags", "--", AW_URL].map(AsRef::as_ref);
    newest_listed(root, &args, &scratch.0.join("tags"), deadline).map(|(_, version)| version)
}

fn check_template(
    root: &Path,
    target: &Target,
    deadline: Instant,
) -> Result<TemplateResult, Failure> {
    if target.url.is_empty() {
        return Err(Failure::UnsupportedAddress);
    }
    let scratch = Scratch::new(&root.join(DIRECTORY))?;
    let clone = scratch.0.join("clone");
    let clone = clone.as_path();
    // `--no-local` leaves behind the commits a local template no longer
    // reaches.
    let args = [
        "clone".as_ref(),
        "--quiet".as_ref(),
        "--no-checkout".as_ref(),
        "--no-local".as_ref(),
        "--".as_ref(),
        template::read_address(&target.url).as_ref(),
        clone.as_os_str(),
    ];
    ask(root, &args, Stdio::null(), deadline)?;

    let args = [
        "for-each-ref",
        "--format=%(objectname)%09%(refname)",
        "refs/tags",
    ]
    .map(AsRef::as_ref);
    let (tag, release) = newest_listed(clone, &args, &scratch.0.join("tags"), deadline)?;
    let unset = git::repository_variables();
    let entries_at = |commit: &str| {
        template::entries_at(clone, commit, unset)
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let mut entries = entries_at(&format!("refs/tags/{tag}^{{commit}}"));
    entries.sort_unstable();
    entries.dedup();
    entries.drain(..entries.len().saturating_sub(ENTRY_LIMIT));
    if entries.is_empty() {
        return Err(Failure::NoChangelog);
    }

    // Anything but an object id could reach git as an option or a ref name.
    let is_id = (4..=64).contains(&target.sha.len())
        && target.sha.bytes().all(|byte| byte.is_ascii_hexdigit());
    let commit = format!("{}^{{commit}}", target.sha);
    let start = (is_id && git::run_without(clone, &["cat-file", "-e", &commit], unset).is_ok())
        .then(|| entries_at(&target.sha).into_iter().max().unwrap_or(0));
    Ok(TemplateResult {
        release,
        entries,
        start,
    })
}

fn ask(
    root: &Path,
    args: &[&std::ffi::OsStr],
    stdout: Stdio,
    deadline: Instant,
) -> Result<(), Failure> {
    match git::ask_remote(root, args, stdout, deadline) {
        Ok(Some(output)) if output.status.success() => Ok(()),
        Ok(Some(output)) => Err(classify(&output.stderr)),
        Ok(None) => Err(Failure::TimedOut),
        Err(_) => Err(Failure::Unreachable),
    }
}

fn classify(stderr: &str) -> Failure {
    if stderr.contains("fatal: transport '") && stderr.contains("' not allowed") {
        Failure::UnsupportedAddress
    } else if matches!(
        git::classify_probe(false, stderr),
        git::RemoteProbe::Denied(_)
    ) || stderr.contains("returned error: 401")
        || stderr.contains("returned error: 403")
    {
        Failure::AccessDenied
    } else {
        Failure::Unreachable
    }
}

fn save(directory: &Path, saved: &Saved) -> std::io::Result<()> {
    let temporary = directory.join(format!("{SAVE_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&temporary, serde_json::to_vec(saved)?)
        .and_then(|()| std::fs::rename(&temporary, directory.join(SAVE_FILE)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
}

/// A directory under `.aw/` that one check works in, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(directory: &Path) -> Result<Self, Failure> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!("{SCRATCH_PREFIX}{}-{id}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(Failure::Unreachable),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Remove what an interrupted check left behind.
fn remove_stale_scratch(directory: &Path) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_string_lossy()
            .starts_with(SCRATCH_PREFIX);
        let stale = entry.metadata().is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata
                    .modified()
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > SCRATCH_AGE)
        });
        if ours && stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_is_due_after_a_day_without_success_and_an_hour_without_trying() {
        let now = 1_000_000;
        let due = |succeeded: Option<u64>, attempted: Option<u64>| {
            Check::<()> {
                succeeded: succeeded.map(|age| now - age),
                attempted: attempted.map(|age| now - age),
                failure: None,
                result: None,
            }
            .due(now)
        };
        assert!(due(None, None));
        assert!(!due(Some(SUCCESS_INTERVAL), Some(SUCCESS_INTERVAL)));
        assert!(due(Some(SUCCESS_INTERVAL + 1), Some(SUCCESS_INTERVAL + 1)));
        assert!(!due(None, Some(ATTEMPT_INTERVAL)));
        assert!(due(None, Some(ATTEMPT_INTERVAL + 1)));
        assert!(!due(Some(SUCCESS_INTERVAL + 1), Some(0)));
    }

    #[test]
    fn only_an_address_that_cannot_carry_an_http_credential_is_supported() {
        let refused = [
            "http:///user:pw@host/t.git",
            "http:////user:pw@host/t.git",
            "HTTP:///user:pw@host/t.git",
            "git+http://user:pw@host/t.git",
            "\u{200b}http://user:pw@host/t.git",
            "\u{feff}http://user:pw@host/t.git",
            "http::http://user:pw@host/t.git",
            "  http://user:pw@host/t.git",
            "http://user:pw@host/t.git ",
            "http://user:pw/rest@host/t.git",
            "http://user:pw@host/t.git",
            "https://user@host/t.git",
            "http://@host/t.git",
            "HTTP://user:pw@host/t.git",
            "HTTP://host:pw/t.git",
            "https://host/t.git?token=pw",
            "https://host/t.git#pw",
            "https://",
            "https:///t.git",
            "https://:8443/t.git",
            "https://host:pw/t.git",
            "https://ho st/t.git",
            "https://user%3Apw%40host/t.git",
            "http://user:pw\\@host/t.git",
            "http://[user:pw]/t.git",
            "http://[::1]pw/t.git",
            "http://[::1/t.git",
            "ext::sh -c true",
        ];
        for url in refused {
            assert!(!is_supported(url), "{url:?}");
        }
        let legal = [
            "https://host/t.git",
            "http://host",
            "https://host/a@b/t.git",
            "https://host:8443/t.git",
            "https://host:/t.git",
            "https://my_host-1.example./t.git",
            "http://127.0.0.1:80/t.git",
            "http://[::1]:8080/t.git",
            "http://[fe80::1%25eth0]/t.git",
            "http://bob:12/pw@host/t.git",
            "HTTP://host/t.git",
            "ssh://git@host/t.git",
            "git://host/t.git",
            "git+ssh://git@host/t.git",
            "ssh+git://git@host/t.git",
            "git@host:o/t.git",
            "user@host:path",
            "[::1]:t.git",
            "[::1]:path",
            "file:///x/t.git",
            "/srv/a@b/t",
            "/srv/a:b/t",
            "../t",
            "t.git",
            "ftp://host/t.git",
            "https://host:443",
            "http://localhost/t.git",
            "host:t.git",
        ];
        for url in legal {
            assert!(is_supported(url), "{url:?}");
        }
    }

    #[test]
    fn a_pre_release_is_older_than_the_version_it_leads_to() {
        assert!(is_newer([0, 8, 0], "0.7.1"));
        assert!(!is_newer([0, 7, 1], "0.7.1"));
        assert!(is_newer([0, 8, 0], "0.8.0-rc.1"));
        assert!(!is_newer([0, 7, 1], "0.8.0-rc.1"));
        assert!(!is_newer([0, 8, 0], "0.8.0+build-1"));
    }
}
