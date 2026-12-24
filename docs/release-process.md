# Release process

## Overview

A release starts when you push a `v*` tag from `main`. The release workflow runs
the quality gate with `just ci` on the tagged commit, cross-compiles five
binaries, writes a `SHA256SUMS` file and publishes a GitHub release. The release
body is the matching section of `CHANGELOG.md`. The publish job waits at the
`release` GitHub Environment for the owner's approval.

The five targets are `x86_64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`,
`aarch64-unknown-linux-musl`, `aarch64-apple-darwin` and `x86_64-apple-darwin`.
Each archive is named `aw-<target>.tar.gz` and holds the binary, both licence
files and the README. The name carries no version, so the README's install
snippet points at `releases/latest/download/` and never goes stale.

The build fails unless `aw` is executable and, on x86_64 Linux, reports the
tagged version.

## Prerequisites

The owner sets up the `release` Environment once. It has two halves, and both
are needed. Required reviewers gate the publish job, and a deployment rule says
which refs may reach the gate at all.

Add the owner as a required reviewer:

```sh
USER_ID=$(gh api /users/<your-handle> --jq .id)
gh api -X PUT /repos/aw-tools/aw-cli/environments/release \
  -F "reviewers[][type]=User" \
  -F "reviewers[][id]=$USER_ID"
```

GitHub rejects tag deployments by default, so allow tags matching `v*`:

```sh
gh api -X PUT /repos/aw-tools/aw-cli/environments/release \
  -F "deployment_branch_policy[protected_branches]=false" \
  -F "deployment_branch_policy[custom_branch_policies]=true"
gh api -X POST /repos/aw-tools/aw-cli/environments/release/deployment-branch-policies \
  -F "name=v*" \
  -F "type=tag"
```

Check both halves:

```sh
gh api /repos/aw-tools/aw-cli/environments/release \
  --jq '{reviewers: .protection_rules[] | select(.type=="required_reviewers").reviewers[].reviewer.login,
         deployment_policy: .deployment_branch_policy}'
gh api /repos/aw-tools/aw-cli/environments/release/deployment-branch-policies \
  --jq '.branch_policies[] | {name, type}'
```

Without reviewers the publish job ships unapproved. Configure them before you
push a tag. Without the tag rule the publish job fails at the gate. Add the
rule, then rerun as under "Rerun or retag".

Never empty the reviewers list. It is the boundary between pushing code and
shipping a release.

On your machine you need `just`, `dprint` and `gh` installed and configured.
Start every release from a clean working tree on `main`.

## Versioning before 1.0

| Version shape        | When to use it                                       |
| -------------------- | ---------------------------------------------------- |
| `vX.Y.Z-rc.N`        | No known blockers, a last check before stable.       |
| `vX.Y.Z` (no suffix) | Stable. Before 1.0 a minor release may still break.  |
| `v1.0.0`             | A public stability promise the project has not made. |

Bump the minor version (`v0.X.0`) for a new capability or a change to what the
manifest, `workspace.toml`, accepts. Bump the patch version (`v0.0.Z`) for fixes
alone.

The first release is `v0.1.0`. Tag `v0.1.0-rc.1` first, to prove the pipeline on
a tag that nobody installs.

### What an upgrade may change

Within `0.x`, a release may add optional keys to `workspace.toml`. It never
removes or renames one. A removal or a rename is a minor release, and its
changelog entry says how to migrate. An upgrade never edits your manifest for
you.

## Cadence

Cut a release when there is something worth releasing. There is no fixed
schedule, because a schedule pushes out empty releases.

## Cutting a release

1. Decide the version from the table above.

2. Read the `[Unreleased]` block in `CHANGELOG.md`. Every pull request added its
   own line when it merged, so read it for order and sense, not new content.
   `just changelog` prints candidate lines and edits nothing.

3. Run the preparation recipe:

   ```sh
   just release-prep 0.1.0
   ```

   It bumps `Cargo.toml`, rotates the block into a dated `## [0.1.0]` section,
   formats both files and runs `just ci` against the result. It refuses to touch
   anything on an invalid version, a missing `[Unreleased]` heading, an existing
   section for that version or an empty block.

4. Open a pull request from a `ci/` branch, as release plumbing sits closest to
   CI:

   ```sh
   git checkout -b ci/release-0.1.0
   git commit -am 'chore(release): prepare 0.1.0'
   git push --set-upstream origin HEAD
   gh pr create --draft --title 'chore(release): prepare 0.1.0' --body-file body.md
   ```

   Wait for CI. The owner merges.

5. Tag from `main` and nowhere else. Sign the tag:

   ```sh
   git checkout main
   git pull origin main
   git tag -s v0.1.0 -m v0.1.0
   git push origin v0.1.0
   ```

6. Approve the publish job. When the run pauses at the `release` gate, open it
   under Actions and choose "Review deployments", then "Approve". Only a
   required reviewer can approve, in the browser or through the API:

   ```sh
   RUN_ID=<workflow-run-id>
   ENV_ID=$(gh api /repos/aw-tools/aw-cli/environments/release --jq .id)
   gh api -X POST "/repos/aw-tools/aw-cli/actions/runs/$RUN_ID/pending_deployments" \
     -F "environment_ids[]=$ENV_ID" \
     -F "state=approved" \
     -F "comment=approving v0.1.0"
   ```

## Post-release verification

Set `VERSION` to the new release, without the `v`, and check at least one
machine:

```sh
cd "$(mktemp -d)"
VERSION=X.Y.Z
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) TARGET=x86_64-unknown-linux-gnu ;;
  Linux-aarch64) TARGET=aarch64-unknown-linux-musl ;;
  Darwin-arm64) TARGET=aarch64-apple-darwin ;;
  Darwin-x86_64) TARGET=x86_64-apple-darwin ;;
esac
base="https://github.com/aw-tools/aw-cli/releases/download/v${VERSION}"
curl -fLO "$base/aw-${TARGET}.tar.gz"
curl -fLO "$base/SHA256SUMS"
shasum -a 256 -c SHA256SUMS --ignore-missing
tar xzf "aw-${TARGET}.tar.gz"
./aw --version
```

The checksum matches and the binary reports the tagged version. Then run
`./aw doctor` with the path of an existing workspace.

## The Homebrew formula

The publish job bumps the formula in `aw-tools/homebrew-tap` as its last step.
It runs `scripts/bump-tap-formula.sh`, which rewrites the tag in every download
URL and the checksum beside it.

It commits through the GitHub API with a token from a GitHub App on the tap. The
app id and private key live on the `release` environment. Prereleases are
skipped.

If only the bump failed, the release is public and a rerun is refused. Print the
published checksums:

```sh
gh release download v0.1.0 --repo aw-tools/aw-cli --pattern SHA256SUMS --output -
```

In the tap's `Formula/aw-cli.rb`, put the new tag in all four download URLs and
the matching checksum below each. Push that as a signed commit; the tap rejects
an unsigned one. Fix the cause on `main` before the next release.

Verify after a release on a clean machine:

```sh
brew install aw-tools/tap/aw-cli
aw --version
```

## Hotfix path

A hotfix follows the same merge-then-tag flow, with one constraint: the branch
starts at the tagged commit, not at the head of `main`.

```sh
git checkout v0.1.0
git checkout -b fix/critical-thing
# fix and commit
git push --set-upstream origin HEAD
gh pr create --draft --title 'fix: critical thing' --body-file body.md
# the owner merges to main
git checkout main && git pull
just release-prep 0.1.1
# it rotated the whole block: move unrelated lines back under [Unreleased]
git commit -am 'chore(release): prepare 0.1.1'
# pull request, merge and tag from main as usual
```

Never tag a hotfix branch, so that every released commit is reachable from
`main`. If the fix conflicts with `main` beyond a clean cherry-pick, cut a minor
release instead of forcing a hotfix.

## Prerelease promotion

When a candidate becomes stable, keep its tags and releases. GitHub leaves
prereleases out of `latest`, so `latest` moves to the stable release on its own.

## Failure modes

### Rerun or retag

Until the tag has a public release, rerunning failed jobs is safe. A network
fault needs a rerun, not a new version.

```sh
gh run rerun <run-id> --failed
```

After 7 days the build artifacts are gone. Cancel a run still waiting for
approval, then rerun all jobs without `--failed`, within 30 days of the run.
Later, delete the tag and retag that commit.

A rerun uses the tagged commit, so it cannot fix a failing `just ci`, the
changelog section, a workflow bug or a wrong version in `Cargo.toml`. For these,
if the tag has no public release, delete it, fix on `main` and cut the next
version. For a mistyped or misplaced tag, see "The tag points at the wrong
commit".

The next version is the next patch version, or the next `rc.N` for a candidate.
Before preparing it, move the unreleased version's changelog section back under
`[Unreleased]`, or `just release-prep` refuses. After a public release of the
wrong commit, keep its section and add an entry saying what the new version
replaces.

Delete a tag:

```sh
git push origin :refs/tags/v0.1.0
git tag -d v0.1.0
```

### The tag points at the wrong commit

Cancel the run with `gh run cancel <run-id>`, which may come too late or leave a
draft. Never rerun: that publishes the wrong commit. Once the run stops, look
for a release:

```sh
gh release view v0.1.0 --json isDraft
```

On `false` it is public: see "A public release has the wrong commit". On `true`,
delete the draft with `gh release delete v0.1.0 --yes`.

With no release left, delete the tag. If the right commit is on `main`, tag it
with the version you meant. If `main` needs a change, make it and cut the next
version.

### One build target fails

No release exists yet. A version that differs from the tag fails the x86_64
Linux builds; for that, see "Rerun or retag". For one broken target:

- Ship without the target. Only `x86_64-unknown-linux-musl` may be left out: the
  formula installs every other target, and its bump fails on a missing one.
  Delete the tag, edit the matrix, state the gap in the changelog and cut the
  next version.
- Block the release. Delete the tag, fix the build in a pull request and cut the
  next version.

### The publish job fails

`gh` publishes only after every upload, and deletes its draft on failure. A
cancelled job can leave a draft behind. Look first:

```sh
gh release view v0.1.0 --json isDraft
```

Delete only on `true`, because `false` means the release is public:

```sh
gh release delete v0.1.0 --yes
```

With no release left ("release not found" is normal), go to "Rerun or retag". On
`false`, only the formula bump can be missing: see
[The Homebrew formula](#the-homebrew-formula).

### A public release has the wrong commit

Delete a public release only for this; a defect goes to "Withdrawing a release".
First revert its formula commit, if any, in `aw-tools/homebrew-tap`. Then delete
the release and its tags and cut the next version:

```sh
gh release delete v0.1.0 --cleanup-tag --yes
git tag -d v0.1.0
```

Never reuse a version whose release was public.

## Withdrawing a release

Withdraw a release for a defect found after publication. The archives stay on
the release page, keeping checksums on record, and `latest` skips it.

```sh
# 1. Mark it a prerelease so latest moves back to the last good release.
gh release edit v0.1.0 --prerelease

# 2. Say what is wrong and where the fix is.
$EDITOR notice.md
gh release edit v0.1.0 --notes-file notice.md

# 3. Cut the fix at the next patch version, following the steps above.
```

The install instructions point at `latest` and need no change. Homebrew serves
the withdrawn version until the next bump, or until you revert its formula
commit in `aw-tools/homebrew-tap`. `aw sync` reads tags, so it names the
withdrawn version until the fix is tagged. Edit `CHANGELOG.md` after the fact
only when the defect put data or security at risk.

## Auditability

Writes to this repository use the workflow token and land in its audit log.
Match a release's creation time against the workflow run. The formula bump lands
in the tap's history, attributed to the tap App.

## Cross-compile workarounds

None are known.

`just ci` omits cross-compilation and the Rust 1.85.0 check. Before tagging,
confirm that all five builds passed on the preparation pull request. Record
workarounds here with their failure and removal condition.
