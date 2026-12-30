//! Thin wrappers over the `git` binary.
//!
//! `aw` shells out rather than linking a git library: the host's git is the
//! one whose credential helpers, SSH configuration, and signing setup already
//! work, and matching its behaviour exactly matters more than speed here.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How long `aw init` waits for each template Git operation to complete.
const TEMPLATE_GIT_TIMEOUT: Duration = Duration::from_secs(120);
const STDERR_LIMIT: usize = 64 * 1024;

/// How long `aw doctor` waits for a remote to answer before declaring it
/// unreachable. A host that accepts the connection but never replies would
/// otherwise hang the whole run. Fixed for now; a configurable bound can come
/// later.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `aw sync` allows a member fetch to transfer data.
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// How long `aw fast-forward` waits for origin to name its default branch: one
/// round trip, the same exchange a `doctor` probe makes.
const SET_HEAD_TIMEOUT: Duration = PROBE_TIMEOUT;

/// How long `aw fast-forward` allows a move. The merge is local, so the bound
/// exists for a hook that hangs, and so an interrupt reaches the child.
const MERGE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a child group has to end on SIGTERM before it is killed.
const TERM_GRACE: Duration = Duration::from_millis(500);

/// How long a child group that outlived `TERM_GRACE` keeps being killed.
const KILL_LIMIT: Duration = Duration::from_millis(500);

/// How long a running update may take to finish once a signal is ending `aw`.
const UPDATE_GRACE: Duration = Duration::from_secs(5);

/// State files git leaves while an operation is part-way through, with the
/// operation's name. `rebase-apply` also marks a `git am`.
const IN_PROGRESS_MARKERS: [(&str, &str); 5] = [
    ("MERGE_HEAD", "merge"),
    ("rebase-merge", "rebase"),
    ("rebase-apply", "rebase"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
];

/// Result of refreshing a repository's origin remote.
pub enum FetchOutcome {
    Fetched,
    Failed(String),
}

pub fn init(dir: &Path) -> Result<()> {
    run(dir, &["init", "--quiet", "--initial-branch=trunk"]).map(|_| ())
}

pub fn is_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// Whether repository metadata is present, preserving inspection failures.
pub fn is_repo_checked(dir: &Path) -> Result<bool> {
    match std::fs::metadata(dir.join(".git")) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error)
            .with_context(|| format!("inspecting repository metadata in {}", dir.display())),
    }
}

/// Whether a repository has tracked or untracked working-tree changes.
pub fn is_dirty(dir: &Path) -> Result<bool> {
    run(dir, &["status", "--porcelain"]).map(|output| !output.is_empty())
}

pub struct UpstreamComparison {
    pub ahead: u64,
    pub behind: u64,
}

/// Compare `HEAD` with its tracked upstream using local refs only.
pub fn upstream_comparison(dir: &Path) -> Result<Option<UpstreamComparison>> {
    let head = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()
        .context("reading the current branch")?;
    if head.status.code() == Some(1) {
        return Ok(None);
    }
    anyhow::ensure!(
        head.status.success(),
        "reading the current branch failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&head.stderr).trim()
    );
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    let upstream = run(
        dir,
        &["for-each-ref", "--format=%(upstream)", "--count=1", &head],
    )?;
    let upstream = upstream.trim();
    if upstream.is_empty() {
        return Ok(None);
    }
    if !ref_exists(dir, upstream)? {
        return Ok(None);
    }

    let range = format!("{upstream}...HEAD");
    let counts = run(dir, &["rev-list", "--left-right", "--count", &range])?;
    let mut counts = counts.split_whitespace();
    let behind = parse_count(counts.next(), "behind", dir)?;
    let ahead = parse_count(counts.next(), "ahead", dir)?;
    anyhow::ensure!(
        counts.next().is_none(),
        "reading ahead/behind counts failed in {}: unexpected output",
        dir.display()
    );
    Ok(Some(UpstreamComparison { ahead, behind }))
}

/// Return the time of the last fetch, taken from `FETCH_HEAD`'s modification
/// time, or `None` when nothing has fetched into this repository yet.
///
/// Git rewrites `FETCH_HEAD` on every fetch, including one that brings nothing
/// new, so this answers "when did we last look" rather than "when did a ref
/// last move". A remote-tracking reflog answers the latter, which reads as
/// stale after a successful fetch that found no new commits, and never appears
/// at all for a remote that has not moved since the clone.
pub fn last_fetch_timestamp(dir: &Path) -> Result<Option<u64>> {
    let marker = run(dir, &["rev-parse", "--git-path", "FETCH_HEAD"])?;
    let marker = Path::new(marker.trim());
    let marker = if marker.is_absolute() {
        marker.to_owned()
    } else {
        dir.join(marker)
    };
    let modified = match std::fs::metadata(&marker) {
        Ok(metadata) => metadata.modified().with_context(|| {
            format!("reading FETCH_HEAD modification time in {}", dir.display())
        })?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspecting FETCH_HEAD in {}", dir.display()));
        }
    };
    Ok(modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs()))
}

/// Return the timestamp of the clone entry in `HEAD`'s reflog, if retained.
pub fn clone_reflog_timestamp(dir: &Path) -> Result<Option<u64>> {
    let reflog = run(dir, &["rev-parse", "--git-path", "logs/HEAD"])?;
    let reflog = Path::new(reflog.trim());
    let reflog = if reflog.is_absolute() {
        reflog.to_owned()
    } else {
        dir.join(reflog)
    };
    match std::fs::metadata(&reflog) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("inspecting HEAD reflog in {}", dir.display()));
        }
    }

    let output = run(
        dir,
        &[
            "reflog",
            "show",
            "--date=unix",
            "--format=%gD%x09%gs",
            "HEAD",
        ],
    )?;
    for line in output.lines() {
        let Some((selector, subject)) = line.split_once('\t') else {
            anyhow::bail!(
                "reading HEAD reflog failed in {}: unexpected output",
                dir.display()
            );
        };
        if subject.starts_with("clone:") {
            return parse_optional_reflog_timestamp(selector, "HEAD clone entry", dir);
        }
    }
    Ok(None)
}

pub fn ref_exists(dir: &Path, reference: &str) -> Result<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["show-ref", "--verify", "--quiet", reference])
        .output()
        .with_context(|| format!("checking upstream ref in {}", dir.display()))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!(
            "checking upstream ref failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

fn parse_count(value: Option<&str>, label: &str, dir: &Path) -> Result<u64> {
    value
        .context("missing count")?
        .parse()
        .with_context(|| format!("parsing {label} count in {}", dir.display()))
}

fn parse_optional_reflog_timestamp(value: &str, source: &str, dir: &Path) -> Result<Option<u64>> {
    if value.is_empty() {
        return Ok(None);
    }
    let timestamp = value
        .rsplit_once("@{")
        .map(|(_, timestamp)| timestamp)
        .and_then(|timestamp| timestamp.strip_suffix('}'))
        .with_context(|| {
            format!(
                "parsing {source} reflog selector in {}: unexpected output",
                dir.display()
            )
        })?;
    timestamp
        .parse()
        .map(Some)
        .with_context(|| format!("parsing {source} reflog timestamp in {}", dir.display()))
}

/// Clone a template source without inheriting any working-tree state from a
/// local checkout.
pub fn clone_template(source: &str, destination: &Path) -> Result<()> {
    let mut command = Command::new("git");
    command
        .args(["clone", "--quiet", "--no-checkout", "--"])
        .arg(source)
        .arg(destination)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true");

    let Some(output) = run_bounded(&mut command, TEMPLATE_GIT_TIMEOUT)
        .with_context(|| format!("waiting for template clone {source}"))?
    else {
        anyhow::bail!(
            "cloning template {source} timed out after {}s; check your network and the template host",
            TEMPLATE_GIT_TIMEOUT.as_secs()
        );
    };
    anyhow::ensure!(
        output.status.success(),
        "cloning template {source} failed: {}; check the address and your access",
        output.stderr.trim()
    );
    Ok(())
}

pub struct BoundedOutput {
    pub status: ExitStatus,
    pub stderr: String,
}

/// The variables that point git at a repository other than the one a command
/// names: those git lists, less the two that carry the user's own settings,
/// and `GIT_NAMESPACE`, which its list leaves out.
pub fn repository_variables() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        run(Path::new("."), &["rev-parse", "--local-env-vars"])
            .unwrap_or_default()
            .lines()
            .filter(|name| !["GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT"].contains(name))
            .chain(["GIT_NAMESPACE"])
            .map(str::to_owned)
            .collect()
    })
}

/// The transports the update check may use: those `aw init` accepts, less any
/// that the user's `GIT_ALLOW_PROTOCOL` leaves out or, without that variable,
/// that git's configuration sets to `never`.
fn check_protocols(dir: &Path) -> String {
    let mut protocols = vec!["file", "http", "https", "ssh"];
    if let Some(allowed) = std::env::var_os("GIT_ALLOW_PROTOCOL") {
        let allowed = allowed.to_string_lossy();
        protocols.retain(|name| allowed.split(':').any(|held| held == *name));
    } else {
        // git exits non-zero when no key matches.
        let args = ["config", "--null", "--get-regexp", r"^protocol\."];
        let config = run_without(dir, &args, repository_variables()).unwrap_or_default();
        let setting = |key: &str| {
            config
                .split_terminator('\0')
                .filter_map(|entry| entry.split_once('\n'))
                .rfind(|(held, _)| *held == key)
                .map(|(_, value)| value)
        };
        protocols.retain(|name| {
            setting(&format!("protocol.{name}.allow"))
                .or_else(|| setting("protocol.allow"))
                .is_none_or(|value| !value.eq_ignore_ascii_case("never"))
        });
    }
    protocols.join(":")
}

/// Run a git command for the update check: from `dir`, over the transports
/// `check_protocols` leaves, without prompting, and ending at `deadline`, when
/// the result is `None`.
pub fn ask_remote(
    dir: &Path,
    args: &[&std::ffi::OsStr],
    stdout: Stdio,
    deadline: Instant,
) -> io::Result<Option<BoundedOutput>> {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout)
        .env("GIT_ALLOW_PROTOCOL", check_protocols(dir))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        // The failure is told apart by git's untranslated words.
        .env("LC_ALL", "C");
    for name in repository_variables() {
        command.env_remove(name);
    }
    run_bounded(
        &mut command,
        deadline.saturating_duration_since(Instant::now()),
    )
}

/// End entire process groups by their leader PIDs: SIGTERM, on which `git`
/// removes its lock files, then SIGKILL for whatever is left. Paired with a
/// child spawned via `process_group(0)` — so its PID is also the group id —
/// this reaches the transport and credential helpers `git` forks into the
/// group, which a leader-only `Child::kill` would leave orphaned holding
/// sockets or a TTY.
///
/// `each_poll` must reap any leader the caller owns: on Linux an unreaped
/// leader keeps its group alive.
///
/// A self-daemonizing helper that calls `setsid` (an SSH `ControlPersist`
/// master, a credential-cache daemon) leaves the group by design and is out of
/// reach; `GIT_ASKPASS`/`GIT_TERMINAL_PROMPT` already defang the credential
/// case.
fn end_groups(leaders: &[u32], mut each_poll: impl FnMut()) {
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};

    let mut alive: Vec<Pid> = leaders
        .iter()
        .filter_map(|&leader| Pid::from_raw(i32::try_from(leader).ok()?))
        .collect();
    // SIGTERM goes once, as sending it again restarts a hook's clean-up. A
    // stopped group acts on it only after SIGCONT.
    for &group in &alive {
        let _ = kill_process_group(group, Signal::TERM);
        let _ = kill_process_group(group, Signal::CONT);
    }
    let kill_from = Instant::now() + TERM_GRACE;
    let deadline = kill_from + KILL_LIMIT;
    loop {
        each_poll();
        let now = Instant::now();
        // Signalling fails once the group is empty, and on macOS once only
        // zombies are left in it. SIGKILL is repeated because one can miss a
        // process that is being forked as it runs.
        if now < kill_from {
            alive.retain(|&group| test_kill_process_group(group).is_ok());
        } else {
            alive.retain(|&group| kill_process_group(group, Signal::KILL).is_ok());
        }
        if alive.is_empty() || now >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// PIDs (== process-group ids) of the bounded git children currently running,
/// each with whether it is an update of a working tree. Read by the interrupt
/// forwarder so that a signal ending `aw` reaches every child group instead of
/// orphaning it.
///
/// A set rather than a single slot because `aw sync` fetches concurrently: with
/// one slot the child that started last would be the only one an interrupt
/// could reach, and every fetch still in flight beside it would orphan.
static ACTIVE_GROUPS: Mutex<Vec<(i32, bool)>> = Mutex::new(Vec::new());

/// Lock the registry, taking a poisoned mutex's contents rather than panicking:
/// a panic on one fetch thread must not cost the interrupt forwarder its reach
/// over the children the other threads are still running.
fn active_groups() -> MutexGuard<'static, Vec<(i32, bool)>> {
    ACTIVE_GROUPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Record an active bounded child group for the interrupt forwarder, removing
/// it on drop so an interrupt after that signals nothing.
struct ActiveGroup(i32);

impl ActiveGroup {
    fn record(groups: &mut Vec<(i32, bool)>, leader_pid: u32, update: bool) -> Self {
        let pgid = i32::try_from(leader_pid).unwrap_or(0);
        if pgid > 0 {
            groups.push((pgid, update));
        }
        Self(pgid)
    }
}

impl Drop for ActiveGroup {
    fn drop(&mut self) {
        // Remove this child's own entry only. `swap_remove` is safe here
        // because the registry is a set of live groups with no meaningful
        // order — the forwarder ends all of them.
        let mut groups = active_groups();
        if let Some(index) = groups.iter().position(|&(pgid, _)| pgid == self.0) {
            groups.swap_remove(index);
        }
    }
}

/// Set, under the registry lock, once the reader of `aw`'s output has gone.
static READER_GONE: AtomicBool = AtomicBool::new(false);

/// Spawn under the registry lock. Outside it, an interrupt can miss the new
/// child, and on macOS a sibling spawn can inherit its stderr pipe. Once
/// `READER_GONE` is set, this never returns.
fn spawn_recorded(command: &mut Command, update: bool) -> io::Result<(Child, ActiveGroup)> {
    let mut groups = active_groups();
    if READER_GONE.load(Ordering::Relaxed) {
        drop(groups);
        loop {
            std::thread::park();
        }
    }
    let child = command.spawn()?;
    let active = ActiveGroup::record(&mut groups, child.id(), update);
    Ok((child, active))
}

/// The child group an interrupt should forward to given a recorded pgid, or
/// `None` for the unset (0) or invalid sentinel. Split from the registry so the
/// guard is unit-testable without touching shared state.
fn interrupt_target_from(pgid: i32) -> Option<u32> {
    if pgid > 0 {
        u32::try_from(pgid).ok()
    } else {
        None
    }
}

/// Forward a signal that ends `aw` to every active bounded child group.
///
/// `process_group(0)` moves each bounded git child into its own group, out of
/// the terminal's foreground group, so a Ctrl-C would otherwise reach only `aw`
/// and orphan the children and their helpers. This installs a listener thread
/// that, on SIGINT, SIGTERM, SIGHUP or SIGQUIT, ends every recorded child group,
/// an update only after `UPDATE_GRACE` or a second signal other than SIGHUP, then
/// exits with the conventional signal status. The reaction runs off the handler,
/// so it needs no async-signal-safety dance.
///
/// A SIGHUP or SIGQUIT that was ignored when `aw` started stays ignored, as
/// under `nohup`.
pub fn install_interrupt_forwarder() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
    use signal_hook::iterator::Signals;

    let heeded = [SIGHUP, SIGQUIT]
        .into_iter()
        .filter(|&signal| !starts_ignored(signal));
    let Ok(mut signals) = Signals::new([SIGINT, SIGTERM].into_iter().chain(heeded)) else {
        return;
    };
    std::thread::spawn(move || {
        let Some(signal) = signals.forever().next() else {
            return;
        };
        // One closed terminal can send SIGHUP twice: from the kernel and from zsh.
        end_recorded_groups_and_exit(128 + signal, || {
            signals.pending().any(|signal| signal != SIGHUP)
        });
    });
}

/// Whether `signal` is set to be ignored.
#[allow(unsafe_code)]
fn starts_ignored(signal: i32) -> bool {
    // SAFETY: a zeroed `sigaction` is a valid value, and with a null new action
    // the call only writes the current one into it.
    unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &raw mut current) == 0
            && current.sa_sigaction == libc::SIG_IGN
    }
}

/// End every recorded child group and exit with `code`. An update is first given
/// `UPDATE_GRACE` to finish, unless `hurried` reports that it must not wait.
fn end_recorded_groups_and_exit(code: i32, mut hurried: impl FnMut() -> bool) -> ! {
    // Held until the exit: releasing it earlier lets a child start after the
    // signals.
    let recorded = active_groups();
    let leaders = |updates: bool| -> Vec<u32> {
        recorded
            .iter()
            .filter(|&&(_, update)| update == updates)
            .filter_map(|&(pgid, _)| interrupt_target_from(pgid))
            .collect()
    };
    let mut updates = leaders(true);
    let deadline = Instant::now() + UPDATE_GRACE;
    end_groups(&leaders(false), || {});
    while !updates.is_empty() && Instant::now() < deadline && !hurried() {
        std::thread::sleep(Duration::from_millis(1));
        // The thread waiting on an update reaps it without taking the registry.
        updates.retain(|&leader| group_exists(leader));
    }
    end_groups(&updates, || {});
    std::process::exit(code);
}

/// End every recorded child group except the updates, and exit with `code` once
/// those have ended, each within its own time limit.
pub fn exit_after_updates(code: i32) -> ! {
    {
        let recorded = active_groups();
        READER_GONE.store(true, Ordering::Relaxed);
        let others: Vec<u32> = recorded
            .iter()
            .filter(|&&(_, update)| !update)
            .filter_map(|&(pgid, _)| interrupt_target_from(pgid))
            .collect();
        end_groups(&others, || {});
    }
    loop {
        let recorded = active_groups();
        if !recorded.iter().any(|&(_, update)| update) {
            std::process::exit(code);
        }
        // A signal needs the lock to end the updates.
        drop(recorded);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn group_exists(leader: u32) -> bool {
    i32::try_from(leader)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .is_some_and(|group| rustix::process::test_kill_process_group(group).is_ok())
}

/// Run a child with a deadline, continuously draining but retaining only a
/// bounded diagnostic. The child leads its own process group so a timeout can
/// terminate the whole group, not just the `git` leader.
fn run_bounded(command: &mut Command, timeout: Duration) -> io::Result<Option<BoundedOutput>> {
    run_in_group(command, timeout, false)
}

/// `run_bounded`, where `update` marks a command that writes a working tree and
/// so may finish after a signal.
fn run_in_group(
    command: &mut Command,
    timeout: Duration,
    update: bool,
) -> io::Result<Option<BoundedOutput>> {
    let (mut stderr, stderr_writer) = UnixStream::pair()?;
    stderr.set_nonblocking(true)?;
    let stderr_writer: OwnedFd = stderr_writer.into();
    command.stderr(Stdio::from(stderr_writer)).process_group(0);
    let (mut child, active) = spawn_recorded(command, update)?;
    let mut bytes = Vec::new();
    let mut truncated = false;
    let status = wait_for_child(
        &mut child,
        &mut stderr,
        &mut bytes,
        &mut truncated,
        timeout,
        active,
    )?;
    drain_stderr(&mut stderr, &mut bytes, &mut truncated)?;
    let mut stderr = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        stderr.push_str("\n[stderr truncated]");
    }
    Ok(status.map(|status| BoundedOutput { status, stderr }))
}

fn drain_stderr(
    stderr: &mut UnixStream,
    bytes: &mut Vec<u8>,
    truncated: &mut bool,
) -> io::Result<()> {
    let mut chunk = [0_u8; 8192];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(count) => {
                let retained = count.min(STDERR_LIMIT.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&chunk[..retained]);
                *truncated |= retained < count;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

/// Takes ownership of the `ActiveGroup` guard. When the child exits by itself
/// the guard is dropped at once: the pgid can then be recycled, and a Ctrl-C
/// while the caller drains stderr could signal a stranger's group. On a timeout
/// the guard is held until the group has ended, so an interrupt still reaches
/// it.
fn wait_for_child(
    child: &mut Child,
    stderr: &mut UnixStream,
    bytes: &mut Vec<u8>,
    truncated: &mut bool,
    timeout: Duration,
    active: ActiveGroup,
) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        drain_stderr(stderr, bytes, truncated)?;
        match child.try_wait()? {
            Some(status) => {
                drop(active);
                return Ok(Some(status));
            }
            None if Instant::now() >= deadline => {
                end_groups(&[child.id()], || {
                    let _ = child.try_wait();
                    // A clean-up that prints blocks once the socket is full.
                    let _ = drain_stderr(stderr, bytes, truncated);
                });
                let _ = child.wait();
                drop(active);
                return Ok(None);
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Resolve a tag, SHA, or local/remote branch to a commit in a cloned
/// repository, fetching the named ref when the clone did not bring it across.
pub fn resolve_commit(dir: &Path, reference: Option<&str>) -> Result<String> {
    let Some(reference) = reference else {
        return rev_parse_commit(dir, "HEAD");
    };

    if reference.starts_with("refs/") {
        if let Ok(sha) = rev_parse_commit(dir, reference) {
            return Ok(sha);
        }
        fetch_ref(dir, reference)?;
        return rev_parse_commit(dir, "FETCH_HEAD")
            .with_context(|| format!("resolving template ref {reference:?}"));
    }

    let is_hex_object_id = (4..=64).contains(&reference.len())
        && reference
            .chars()
            .all(|character| character.is_ascii_hexdigit());
    if is_hex_object_id && let Ok(sha) = rev_parse_commit(dir, reference) {
        return Ok(sha);
    }

    let tag = format!("refs/tags/{reference}");
    let remote = format!("refs/remotes/origin/{reference}");
    let tag_sha = rev_parse_commit(dir, &tag).ok();
    let remote_sha = rev_parse_commit(dir, &remote).ok();
    match (tag_sha, remote_sha) {
        (Some(tag_sha), Some(remote_sha)) if tag_sha != remote_sha => {
            anyhow::bail!(
                "template ref {reference:?} is ambiguous: tag and branch resolve to different commits; \
                 use refs/tags/{reference} or refs/heads/{reference}"
            );
        }
        (Some(sha), _) | (_, Some(sha)) => return Ok(sha),
        (None, None) => {}
    }

    fetch_ref(dir, reference)?;
    rev_parse_commit(dir, "FETCH_HEAD")
        .with_context(|| format!("resolving template ref {reference:?}"))
}

fn fetch_ref(dir: &Path, reference: &str) -> Result<()> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["fetch", "--quiet", "origin", "--", reference])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true");
    let Some(output) = run_bounded(&mut command, TEMPLATE_GIT_TIMEOUT)
        .with_context(|| format!("waiting while fetching template ref {reference:?}"))?
    else {
        anyhow::bail!(
            "fetching template ref {reference:?} timed out after {}s; check your network and the template host",
            TEMPLATE_GIT_TIMEOUT.as_secs()
        );
    };
    anyhow::ensure!(
        output.status.success(),
        "fetching template ref {reference:?} failed: {}; name a tag or branch the template has",
        output.stderr.trim()
    );
    Ok(())
}

/// Every tag name in the repository, one per line from `git tag --list`.
pub fn tags(dir: &Path) -> Result<Vec<String>> {
    let out = run(dir, &["tag", "--list"])?;
    Ok(out.lines().map(str::to_owned).collect())
}

pub fn checkout_detached(dir: &Path, sha: &str) -> Result<()> {
    run(dir, &["checkout", "--quiet", "--detach", sha]).map(|_| ())
}

/// The first `limit` bytes of the regular file `path` holds at `commit`, or
/// `None` when the commit holds no regular file there.
pub fn read_file_at(
    dir: &Path,
    commit: &str,
    path: &str,
    limit: u64,
    unset: &[String],
) -> Result<Option<Vec<u8>>> {
    let entry = run_without(dir, &["ls-tree", "-z", commit, "--", path], unset)?;
    let mut fields = entry.split_ascii_whitespace();
    let (Some("100644" | "100755"), Some("blob"), Some(id)) =
        (fields.next(), fields.next(), fields.next())
    else {
        return Ok(None);
    };
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "blob", id])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in unset {
        command.env_remove(name);
    }
    let mut child = command.spawn().context("running `git cat-file`")?;
    let mut bytes = Vec::new();
    // The pipe closes with this statement, so git cannot block on the rest.
    let read = child
        .stdout
        .take()
        .expect("stdout is piped")
        .take(limit)
        .read_to_end(&mut bytes);
    let status = child.wait().context("waiting for `git cat-file`")?;
    read.with_context(|| format!("reading {path} at {commit}"))?;
    // A file cut at the limit leaves git with a broken pipe.
    anyhow::ensure!(
        status.success() || bytes.len() as u64 == limit,
        "`git cat-file` could not read {path} at {commit} in {}",
        dir.display()
    );
    Ok(Some(bytes))
}

/// Return tracked files selected by an exclude file. `git ls-files` gives
/// `.seedignore` gitignore-compatible globbing, directory patterns, comments,
/// and negation without duplicating that matcher in `aw`.
pub fn tracked_excluded(dir: &Path, exclude_file: &str) -> Result<Vec<String>> {
    let out = run(
        dir,
        &[
            "ls-files",
            "--cached",
            "--ignored",
            "-z",
            &format!("--exclude-from={exclude_file}"),
        ],
    )?;
    Ok(out.split_terminator('\0').map(ToOwned::to_owned).collect())
}

/// Whether the repository's own ignore files ignore `path`. The user's global
/// excludes file is switched off, so the answer depends on the repository alone.
pub fn is_ignored(dir: &Path, path: &str) -> Result<bool> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.excludesFile=/dev/null",
            "check-ignore",
            "--quiet",
        ])
        .arg(path)
        .output()
        .with_context(|| format!("checking ignore rules in {}", dir.display()))?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!(
            "checking ignore rules failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
}

/// Set a repository-local configuration value, returning whether it changed.
///
/// Repository-local configuration is last-wins over user and system scope,
/// which is what makes a bootstrapped workspace behave identically on a
/// laptop and on a runner.
pub fn set_config(dir: &Path, key: &str, value: &str) -> Result<bool> {
    if config_value(dir, key)?.as_deref() == Some(value) {
        return Ok(false);
    }
    run(dir, &["config", "--local", "--", key, value])?;
    Ok(true)
}

/// Return a repository-local configuration value, or `None` when it is unset.
pub fn config_value(dir: &Path, key: &str) -> Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["config", "--null", "--local", "--get", "--", key])
        .output()
        .with_context(|| format!("reading local git config {key}"))?;
    if output.status.success() {
        let value = String::from_utf8_lossy(&output.stdout);
        return Ok(Some(value.strip_suffix('\0').unwrap_or(&value).to_owned()));
    }
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    anyhow::bail!(
        "reading local git config {key} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
}

/// Set a repository-local configuration value only when the key is unset.
pub fn set_config_if_unset(dir: &Path, key: &str, value: &str) -> Result<bool> {
    if config_value(dir, key)?.is_some() {
        return Ok(false);
    }
    run(dir, &["config", "--local", "--", key, value])?;
    Ok(true)
}

/// Report whether the repository has an `origin` remote configured. A workspace
/// without one has nothing to fetch and is not a failure.
pub fn has_origin(dir: &Path) -> Result<bool> {
    Ok(config_value(dir, "remote.origin.url")?.is_some())
}

/// Fetch origin branches into remote-tracking refs without changing the
/// repository's working tree or checked-out commit.
pub fn fetch(dir: &Path) -> Result<FetchOutcome> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args([
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
            "+refs/heads/*:refs/remotes/origin/*",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true");

    let result = run_bounded(&mut command, FETCH_TIMEOUT)
        .with_context(|| format!("waiting for git fetch in {}", dir.display()))?;
    Ok(fetch_outcome(result, FETCH_TIMEOUT))
}

/// Map a bounded fetch result to an outcome. Split from `fetch` so the timeout
/// arm (`None`) can be unit-tested directly, without an unresponsive remote.
fn fetch_outcome(result: Option<BoundedOutput>, timeout: Duration) -> FetchOutcome {
    let Some(output) = result else {
        return FetchOutcome::Failed(format!(
            "fetch did not complete within {}s",
            timeout.as_secs()
        ));
    };
    if output.status.success() {
        return FetchOutcome::Fetched;
    }
    let detail = output
        .stderr
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or_else(
            || format!("git fetch exited with {}", output.status),
            |line| line.trim().to_owned(),
        );
    FetchOutcome::Failed(detail)
}

/// The branch `HEAD` is on, or `None` when it is detached.
pub fn current_branch(dir: &Path) -> Result<Option<String>> {
    symbolic_ref(dir, "HEAD", "refs/heads/")
}

/// The branch the local `refs/remotes/origin/HEAD` names, or `None` when that
/// ref is unset.
pub fn origin_default_branch(dir: &Path) -> Result<Option<String>> {
    symbolic_ref(dir, "refs/remotes/origin/HEAD", "refs/remotes/origin/")
}

/// The full ref a local branch tracks, such as `refs/remotes/origin/main`, or
/// `None` when it tracks nothing.
pub fn upstream_ref(dir: &Path, branch: &str) -> Result<Option<String>> {
    let head = format!("refs/heads/{branch}");
    let upstream = run(
        dir,
        &["for-each-ref", "--format=%(upstream)", "--count=1", &head],
    )?;
    let upstream = upstream.trim();
    Ok((!upstream.is_empty()).then(|| upstream.to_owned()))
}

/// Resolve a symbolic ref and strip `prefix` from its target, or `None` when
/// it is unset, not symbolic (which `--quiet` reports as exit 1), or points
/// outside `prefix`. The full name is read rather than `--short`, which
/// abbreviates ambiguously when a tag or branch shares the name.
fn symbolic_ref(dir: &Path, name: &str, prefix: &str) -> Result<Option<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--quiet", name])
        .output()
        .with_context(|| format!("reading {name} in {}", dir.display()))?;
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    anyhow::ensure!(
        output.status.success(),
        "reading {name} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout)
        .trim()
        .strip_prefix(prefix)
        .map(str::to_owned))
}

/// Whether the commit `reference` names holds `path`, taken literally.
pub fn tree_has(dir: &Path, reference: &str, path: &str) -> Result<bool> {
    run_offline(dir, &["ls-tree", "-z", reference, "--", path]).map(|out| !out.is_empty())
}

/// How many commits `to` has that `from` does not.
pub fn commits_between(dir: &Path, from: &str, to: &str) -> Result<u64> {
    let out = run_offline(dir, &["rev-list", "--count", &format!("{from}..{to}")])?;
    parse_count(Some(out.trim()), "commit", dir)
}

/// Whether any commit reachable from `revisions` touches `path`, taken
/// literally.
pub fn history_has(dir: &Path, revisions: &[&str], path: &str) -> Result<bool> {
    // `--full-history`, or a path added and dropped inside a merged branch is
    // simplified away.
    let mut args = vec![
        "log",
        "--no-show-signature",
        "--full-history",
        "-1",
        "--format=%H",
    ];
    args.extend_from_slice(revisions);
    args.extend(["--", path]);
    run_offline(dir, &args).map(|out| !out.is_empty())
}

/// The full ref of a branch, local or remote, that reaches the newest commit
/// adding or changing `path`. Its tip need not hold the path.
pub fn branch_adding(dir: &Path, path: &str) -> Result<Option<String>> {
    // `--glob`, not `--branches`, which makes `%S` print short names.
    let args = [
        "log",
        "--no-show-signature",
        "--glob=refs/heads",
        "--glob=refs/remotes",
        "--full-history",
        "--diff-filter=d",
        "-1",
        "--format=%S",
        "--",
        path,
    ];
    let out = run_offline(dir, &args)?;
    let branch = out.trim_end_matches('\n');
    Ok((!branch.is_empty()).then(|| branch.to_owned()))
}

/// Run a command that reads only what the repository already holds: paths are
/// not patterns, and a partial clone fails instead of fetching.
fn run_offline(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .arg("--literal-pathspecs")
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .with_context(|| format!("running `git {}`", args.join(" ")))?;
    anyhow::ensure!(
        out.status.success(),
        "`git {}` failed in {}: {}",
        args.join(" "),
        dir.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Create `refs/remotes/origin/HEAD` from the branch origin reports as its
/// default. This asks the remote, so it runs bounded and without prompting. The
/// inner error carries git's reason.
pub fn set_origin_head(dir: &Path) -> Result<std::result::Result<(), String>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["remote", "set-head", "origin", "--auto"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true");
    let result = run_bounded(&mut command, SET_HEAD_TIMEOUT)
        .with_context(|| format!("waiting for git remote set-head in {}", dir.display()))?;
    Ok(command_outcome(
        result,
        "git remote set-head",
        SET_HEAD_TIMEOUT,
    ))
}

/// Whether tracked files differ from `HEAD`. Untracked files do not count: a
/// fast-forward that would overwrite one refuses on its own.
pub fn has_tracked_changes(dir: &Path) -> Result<bool> {
    run(dir, &["status", "--porcelain", "--untracked-files=no"]).map(|output| !output.is_empty())
}

/// The operation the checkout is part-way through, if any.
pub fn operation_in_progress(dir: &Path) -> Result<Option<&'static str>> {
    let mut args = vec!["rev-parse", "--path-format=absolute"];
    for (marker, _) in IN_PROGRESS_MARKERS {
        args.extend(["--git-path", marker]);
    }
    let paths = run(dir, &args)?;
    for ((_, operation), path) in IN_PROGRESS_MARKERS.iter().zip(paths.lines()) {
        if Path::new(path).exists() {
            return Ok(Some(operation));
        }
    }
    Ok(None)
}

/// The abbreviated commit id a revision resolves to.
pub fn short_commit(dir: &Path, revision: &str) -> Result<String> {
    run(dir, &["rev-parse", "--short", "--end-of-options", revision])
        .map(|sha| sha.trim().to_owned())
}

/// Fast-forward the checked-out branch to its upstream. Git refuses anything
/// that is not a fast-forward, and anything that would overwrite an untracked
/// file; the inner error carries its reason either way, because the exit code
/// cannot tell a refusal from a real failure.
pub fn merge_ff_only(dir: &Path) -> Result<std::result::Result<(), String>> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["merge", "--ff-only", "--quiet", "@{u}"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true");
    let result = run_in_group(&mut command, MERGE_TIMEOUT, true)
        .with_context(|| format!("waiting for git merge in {}", dir.display()))?;
    Ok(command_outcome(result, "git merge", MERGE_TIMEOUT))
}

/// Map a bounded command's result to success or git's first line of complaint.
fn command_outcome(
    result: Option<BoundedOutput>,
    what: &str,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let Some(output) = result else {
        return Err(format!(
            "{what} did not complete within {}s",
            timeout.as_secs()
        ));
    };
    if output.status.success() {
        return Ok(());
    }
    Err(output
        .stderr
        .lines()
        .find(|line| !line.trim().is_empty())
        .map_or_else(
            || format!("{what} exited with {}", output.status),
            |line| line.trim().to_owned(),
        ))
}

/// Whether a remote is reachable. When `branch` is set, probes that branch's
/// ref (`refs/heads/<branch>`), so a member pinned to a non-default branch is
/// checked against the ref it actually uses rather than the remote's `HEAD`;
/// otherwise probes `HEAD`. Distinguishes authentication failures from
/// everything else so `aw doctor` can suggest the right remedy.
pub fn probe_remote(url: &str, branch: Option<&str>) -> RemoteProbe {
    let reference = branch.map_or_else(|| "HEAD".to_owned(), |name| format!("refs/heads/{name}"));
    let mut command = Command::new("git");
    command
        .args(["ls-remote", "--exit-code", "--"])
        .arg(url)
        .arg(reference)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true");

    let Ok(result) = run_bounded(&mut command, PROBE_TIMEOUT) else {
        return RemoteProbe::Unreachable("could not run git".to_owned());
    };
    let Some(output) = result else {
        return RemoteProbe::Unreachable(format!(
            "no response within {}s",
            PROBE_TIMEOUT.as_secs()
        ));
    };
    let stderr = output.stderr.trim();
    // A pinned-branch probe that connects but matches no ref exits non-zero
    // with empty stderr (`ls-remote --exit-code`): the remote is fine, the
    // branch just is not there.
    if let Some(name) = branch
        && !output.status.success()
        && stderr.is_empty()
    {
        return RemoteProbe::MissingBranch(name.to_owned());
    }
    classify_probe(output.status.success(), stderr)
}

/// Turn an `ls-remote` outcome into a probe result, separating an
/// authentication failure from any other unreachability so `doctor` can suggest
/// the right remedy.
pub fn classify_probe(success: bool, stderr: &str) -> RemoteProbe {
    if success {
        return RemoteProbe::Reachable;
    }
    let lowered = stderr.to_lowercase();
    if [
        "authentication",
        "permission denied",
        "could not read username",
        "access denied",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
    {
        RemoteProbe::Denied(stderr.to_owned())
    } else {
        RemoteProbe::Unreachable(stderr.to_owned())
    }
}

pub enum RemoteProbe {
    Reachable,
    Denied(String),
    Unreachable(String),
    /// The remote answered but the pinned branch does not exist on it — a
    /// distinct outcome from an unreachable host, carrying the branch name.
    MissingBranch(String),
}

pub fn version() -> Result<String> {
    let out = Command::new("git")
        .arg("--version")
        .output()
        .context("running `git --version`")?;
    anyhow::ensure!(out.status.success(), "`git --version` failed");
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub fn worktree_root(dir: &Path) -> Result<PathBuf> {
    resolved_git_path(dir, "--show-toplevel", "git worktree root")
}

pub fn per_worktree_git_dir(dir: &Path) -> Result<PathBuf> {
    resolved_git_path(dir, "--git-dir", "per-worktree git directory")
}

pub fn common_git_dir(dir: &Path) -> Result<PathBuf> {
    resolved_git_path(dir, "--git-common-dir", "common git directory")
}

/// Whether the repository has a `HEAD` commit; a fresh one has none.
pub fn has_head(dir: &Path) -> Result<bool> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()
        .context("running `git rev-parse --verify HEAD`")?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => anyhow::bail!(
            "`git rev-parse --verify HEAD` failed in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    }
}

/// A regular file's entry in a git tree.
#[derive(PartialEq, Eq)]
pub struct Blob {
    pub id: String,
    /// Mode `100755` rather than `100644`.
    pub executable: bool,
}

/// The regular files of the index, or of `HEAD` when `head` is set, each path
/// with its blob. Submodules, symbolic links and unmerged entries are left
/// out.
pub fn blobs(dir: &Path, head: bool) -> Result<BTreeMap<String, Blob>> {
    let listing = if head {
        run(dir, &["ls-tree", "-r", "-z", "--full-tree", "HEAD"])?
    } else {
        run(dir, &["ls-files", "--stage", "-z"])?
    };
    let mut blobs = BTreeMap::new();
    for entry in listing.split_terminator('\0') {
        let (meta, path) = entry
            .split_once('\t')
            .with_context(|| format!("unexpected git listing entry {entry:?}"))?;
        // `ls-tree`: mode, type, id. `ls-files --stage`: mode, id, stage.
        let fields: Vec<&str> = meta.split(' ').collect();
        let (mode, id, regular) = match fields[..] {
            [mode, "blob", id] if head => (mode, id, true),
            [mode, id, "0"] if !head => (mode, id, true),
            _ => ("", "", false),
        };
        if regular && matches!(mode, "100644" | "100755") {
            blobs.insert(
                path.to_owned(),
                Blob {
                    id: id.to_owned(),
                    executable: mode == "100755",
                },
            );
        }
    }
    Ok(blobs)
}

/// The contents of each blob, in order, read through one `git cat-file`.
pub fn read_blobs(dir: &Path, ids: &[&str]) -> Result<Vec<Vec<u8>>> {
    use std::io::Write as _;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running `git cat-file --batch`")?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut request = ids.join("\n");
    request.push('\n');
    // Written from a thread, so a full stdout pipe cannot stall the request.
    let writer = std::thread::spawn(move || stdin.write_all(request.as_bytes()));
    let out = child
        .wait_with_output()
        .context("reading `git cat-file --batch`")?;
    writer
        .join()
        .expect("the request writer does not panic")
        .context("writing to `git cat-file --batch`")?;
    anyhow::ensure!(
        out.status.success(),
        "`git cat-file --batch` failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );

    let mut rest = &out.stdout[..];
    let mut blobs = Vec::with_capacity(ids.len());
    for id in ids {
        let header_end = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .with_context(|| format!("`git cat-file` returned no header for {id}"))?;
        let header = String::from_utf8_lossy(&rest[..header_end]);
        let size: usize = match header.split(' ').collect::<Vec<_>>()[..] {
            [_, "blob", size] => size.parse()?,
            _ => anyhow::bail!("`git cat-file` could not read blob {id}: {header}"),
        };
        let body = header_end + 1;
        anyhow::ensure!(
            rest.len() > body + size,
            "`git cat-file` cut blob {id} short"
        );
        blobs.push(rest[body..body + size].to_vec());
        rest = &rest[body + size + 1..];
    }
    Ok(blobs)
}

/// The files the index renames from `HEAD`, each old path to its new one.
pub fn staged_renames(dir: &Path) -> Result<BTreeMap<String, String>> {
    let listing = run(
        dir,
        &[
            "diff",
            "--cached",
            "--no-ext-diff",
            "--find-renames",
            "--name-status",
            "-z",
            "HEAD",
            "--",
        ],
    )?;
    let mut fields = listing.split_terminator('\0');
    let mut renames = BTreeMap::new();
    while let Some(status) = fields.next() {
        let path = fields
            .next()
            .with_context(|| format!("`git diff` gave status {status} no path"))?;
        if status.starts_with('R') {
            let to = fields
                .next()
                .with_context(|| format!("`git diff` gave rename of {path} no target"))?;
            renames.insert(path.to_owned(), to.to_owned());
        }
    }
    Ok(renames)
}

fn resolved_git_path(dir: &Path, option: &str, description: &str) -> Result<PathBuf> {
    let output = run(dir, &["rev-parse", "--path-format=absolute", option])?;
    let path = PathBuf::from(output.trim());
    anyhow::ensure!(
        !path.as_os_str().is_empty(),
        "`git rev-parse {option}` returned an empty {description} in {}",
        dir.display()
    );
    std::fs::canonicalize(&path)
        .with_context(|| format!("resolving {description} {}", path.display()))
}

pub(crate) fn run(dir: &Path, args: &[&str]) -> Result<String> {
    run_without(dir, args, &[])
}

/// `run`, without the environment variables `unset` names.
pub(crate) fn run_without(dir: &Path, args: &[&str], unset: &[String]) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for name in unset {
        command.env_remove(name);
    }
    let out = command
        .output()
        .with_context(|| format!("running `git {}`", args.join(" ")))?;
    anyhow::ensure!(
        out.status.success(),
        "`git {}` failed in {}: {}",
        args.join(" "),
        dir.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn rev_parse_commit(dir: &Path, reference: &str) -> Result<String> {
    let commit = format!("{reference}^{{commit}}");
    run(dir, &["rev-parse", "--verify", "--end-of-options", &commit])
        .map(|sha| sha.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_is_reachable() {
        assert!(matches!(classify_probe(true, ""), RemoteProbe::Reachable));
    }

    #[test]
    fn auth_failure_is_denied() {
        assert!(matches!(
            classify_probe(false, "fatal: Authentication failed for 'https://x'"),
            RemoteProbe::Denied(_)
        ));
    }

    #[test]
    fn other_failure_is_unreachable() {
        assert!(matches!(
            classify_probe(false, "fatal: unable to access: Could not resolve host"),
            RemoteProbe::Unreachable(_)
        ));
    }

    #[test]
    fn bounded_command_times_out_and_kills_the_child() {
        let mut command = Command::new("sleep");
        command.arg("10");
        let started = Instant::now();

        let output = run_bounded(&mut command, Duration::from_millis(10)).unwrap();

        assert!(output.is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// Run `script` past its limit, with a SIGTERM trap that runs `clean_up`
    /// and then leaves a marker, and report whether the marker is there.
    fn cleans_up_on_timeout(clean_up: &str, script: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("cleaned");
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!(
            "trap '{clean_up} : >\"$0\"; exit 0' TERM; {script}"
        ));
        command.arg(&marker);

        let output = run_bounded(&mut command, Duration::from_millis(700)).unwrap();
        assert!(output.is_none(), "the command should have timed out");
        marker.exists()
    }

    #[test]
    fn bounded_timeout_lets_the_child_clean_up() {
        assert!(cleans_up_on_timeout("", "sleep 30 & wait"));
    }

    #[test]
    fn bounded_timeout_lets_a_stopped_child_clean_up() {
        assert!(cleans_up_on_timeout("", "kill -STOP $$; sleep 30 & wait"));
    }

    #[test]
    fn bounded_timeout_drains_stderr_while_the_child_cleans_up() {
        assert!(cleans_up_on_timeout(
            "dd if=/dev/zero bs=1000 count=400 >&2 2>/dev/null;",
            "sleep 30 & wait"
        ));
    }

    #[test]
    fn bounded_timeout_kills_a_child_that_ignores_sigterm() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("child.pid");
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!(
            "trap '' TERM; printf '%s' \"$$\" > '{}'; sleep 30",
            pidfile.display()
        ));

        let output = run_bounded(&mut command, Duration::from_millis(700)).unwrap();
        assert!(output.is_none(), "the command should have timed out");

        let pid = rustix::process::Pid::from_raw(read_pid(&pidfile)).expect("valid pid");
        assert_eq!(
            rustix::process::getpgid(Some(pid)),
            Err(rustix::io::Errno::SRCH)
        );
    }

    #[test]
    fn bounded_command_caps_stderr_while_the_child_runs() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "{ dd if=/dev/zero bs=1024 count=70 2>/dev/null; } >&2; exit 7",
        ]);

        let output = run_bounded(&mut command, Duration::from_secs(1))
            .unwrap()
            .expect("command finishes");

        assert!(!output.status.success());
        assert!(output.stderr.ends_with("\n[stderr truncated]"));
        assert_eq!(
            output.stderr.len(),
            STDERR_LIMIT + "\n[stderr truncated]".len()
        );
    }

    #[test]
    fn bounded_timeout_kills_a_forked_grandchild() {
        // The deterministic proof that the *group* is torn down, not just the
        // leader: the shell forks a long-sleeping grandchild that shares its
        // process group (non-interactive `sh` runs with job control off),
        // records the grandchild PID, then blocks past the timeout itself so
        // `run_bounded` takes the kill path. A leader-only kill would leave the
        // grandchild alive; only the group kill reaches it.
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("grandchild.pid");
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!(
            "sleep 30 & printf '%s' \"$!\" > '{}'; wait",
            pidfile.display()
        ));

        let output = run_bounded(&mut command, Duration::from_millis(100)).unwrap();
        assert!(output.is_none(), "the command should have timed out");

        let grandchild = read_pid(&pidfile);
        let pid = rustix::process::Pid::from_raw(grandchild).expect("valid pid");

        // The grandchild reparents to init after the leader dies and is reaped
        // there, so ESRCH appears only after a reaping chain — poll for death
        // rather than checking once.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match rustix::process::getpgid(Some(pid)) {
                Err(rustix::io::Errno::SRCH) => break,
                _ => assert!(
                    Instant::now() < deadline,
                    "grandchild {grandchild} survived the group kill"
                ),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Poll a pidfile until it holds a parseable PID; the shell writes it
    /// promptly but not before `run_bounded` returns.
    fn read_pid(path: &Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Ok(pid) = text.trim().parse::<i32>()
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "grandchild never reported its pid"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn exit_status(raw: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt as _;
        ExitStatus::from_raw(raw)
    }

    #[test]
    fn fetch_timeout_maps_to_failed() {
        let outcome = fetch_outcome(None, Duration::from_secs(120));
        let FetchOutcome::Failed(message) = outcome else {
            panic!("timeout should map to Failed");
        };
        assert!(
            message.contains("120s"),
            "message names the elapsed seconds"
        );
    }

    #[test]
    fn fetch_nonzero_exit_maps_to_failed_with_stderr() {
        let output = BoundedOutput {
            status: exit_status(1 << 8),
            stderr: "\nfatal: could not read from remote\nsecond line\n".to_owned(),
        };
        let FetchOutcome::Failed(message) = fetch_outcome(Some(output), FETCH_TIMEOUT) else {
            panic!("a non-zero exit should map to Failed");
        };
        assert_eq!(message, "fatal: could not read from remote");
    }

    /// Each marker names its own operation: the paths come back from one
    /// `rev-parse` call and are paired with the markers by position.
    #[test]
    fn each_in_progress_marker_names_its_operation() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        assert_eq!(operation_in_progress(dir.path()).unwrap(), None);
        let git_dir = dir.path().join(".git");
        for (marker, operation) in [
            ("MERGE_HEAD", "merge"),
            ("rebase-merge", "rebase"),
            ("rebase-apply", "rebase"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
        ] {
            let path = git_dir.join(marker);
            std::fs::write(&path, "").unwrap();
            assert_eq!(
                operation_in_progress(dir.path()).unwrap(),
                Some(operation),
                "{marker}"
            );
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn current_branch_ignores_a_tag_sharing_its_name() {
        let dir = tempfile::tempdir().unwrap();
        init(dir.path()).unwrap();
        run(
            dir.path(),
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "--message=initial",
            ],
        )
        .unwrap();
        run(dir.path(), &["-c", "tag.gpgsign=false", "tag", "trunk"]).unwrap();
        assert_eq!(
            current_branch(dir.path()).unwrap().as_deref(),
            Some("trunk")
        );
    }

    #[test]
    fn interrupt_target_guards_the_unset_sentinel() {
        assert_eq!(interrupt_target_from(0), None);
        assert_eq!(interrupt_target_from(-1), None);
        assert_eq!(interrupt_target_from(4321), Some(4321));
    }

    /// Concurrent fetches each register their own child group, and a guard
    /// dropped mid-run must retire only its own entry — under the previous
    /// single-slot design the survivors became unreachable to an interrupt.
    ///
    /// One test rather than several, and phrased as containment rather than
    /// exact contents: the registry is process-global, so sibling tests that
    /// run real bounded git children register their own pgids alongside these.
    /// Values above the maximum pid keep those siblings from colliding with
    /// the two entries under test.
    #[test]
    fn concurrent_groups_register_and_retire_independently() {
        const OUTER: i32 = i32::MAX - 1;
        const INNER: i32 = i32::MAX - 2;
        let holds = |pgid: i32| active_groups().contains(&(pgid, false));

        let record = |pgid: u32| ActiveGroup::record(&mut active_groups(), pgid, false);

        let outer = record(OUTER.try_into().unwrap());
        let inner = record(INNER.try_into().unwrap());
        assert!(holds(OUTER) && holds(INNER));

        // A pgid that does not survive the conversion is never registered, so
        // its guard has nothing to retire and evicts no live sibling.
        let unset = record(0);
        drop(unset);
        assert!(holds(OUTER) && holds(INNER));

        drop(outer);
        assert!(!holds(OUTER) && holds(INNER));

        drop(inner);
        assert!(!holds(OUTER) && !holds(INNER));
    }

    #[test]
    fn fetch_success_maps_to_fetched() {
        let output = BoundedOutput {
            status: exit_status(0),
            stderr: String::new(),
        };
        assert!(matches!(
            fetch_outcome(Some(output), FETCH_TIMEOUT),
            FetchOutcome::Fetched
        ));
    }
}
