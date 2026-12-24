# aw

Provision and report on reproducible multi-repository agentic workspaces.

A workspace is a git repository that tracks only its own thin layer: a manifest,
agent instructions and working context. The repositories you work on are cloned
inside it and stay separate, because the workspace ignores everything it does
not own. Clone the workspace on any machine, run one command, and the whole set
reassembles.

`aw` is the command line tool that does the provisioning and the reporting.
[The guide](https://github.com/aw-tools/agentic-workspace/blob/main/guide/01-what-this-is.md)
explains the whole toolkit for people.
[The contract](https://github.com/aw-tools/agentic-workspace/blob/main/SPEC.md)
says what any workspace must do, with a conformance suite beside it.

## Install

With [Homebrew](https://brew.sh), on macOS or Linux:

```sh
brew install aw-tools/tap/aw-cli
```

The formula is named for the project; the command is `aw`. `brew upgrade` keeps
it current.

Otherwise download the archive for your platform from the
[latest release](https://github.com/aw-tools/aw-cli/releases/latest), check it
against the published checksums and put the binary on your `PATH`:

```sh
target=x86_64-unknown-linux-gnu
base=https://github.com/aw-tools/aw-cli/releases/latest/download
curl -LO "$base/aw-$target.tar.gz" -O "$base/SHA256SUMS"
sha256sum -c SHA256SUMS --ignore-missing
tar xzf "aw-$target.tar.gz"
install -m 755 aw ~/.local/bin/aw
```

Other targets: `x86_64-unknown-linux-musl`, `aarch64-apple-darwin` and
`x86_64-apple-darwin`. On macOS, use
`shasum -a 256 -c SHA256SUMS --ignore-missing`.

Arm Linux: `aarch64-unknown-linux-musl` (from 0.5.0).

To uninstall, delete the binary: `aw` writes nothing outside the workspaces you
create.

Building from source needs a Rust toolchain at 1.85 or later:

```sh
cargo install --git https://github.com/aw-tools/aw-cli aw-cli
```

`aw` calls `git` and [`garden`](https://github.com/garden-rs/garden) at runtime,
so both must be on your `PATH`. `aw doctor` reports what is missing.

## Commands

| Command           | What it does                                                                     |
| ----------------- | -------------------------------------------------------------------------------- |
| `aw init`         | Create a new workspace from a cloned template                                    |
| `aw bootstrap`    | Clone missing repositories, converge configuration, link skills                  |
| `aw doctor`       | Check the environment, remotes, link health, and agent memory                    |
| `aw status`       | Report repository presence, working trees, upstream distance, and agent memory   |
| `aw sync`         | Fetch the workspace layer and every managed repository, report change            |
| `aw fast-forward` | Fetch, then fast-forward each clean repository on its default branch; alias `ff` |
| `aw adopt`        | Add an existing checkout to the workspace manifest                               |
| `aw lint`         | Check the pending commit, or `--all` artefacts, against the contract             |

`aw --help` and `aw <command> --help` describe each option.

About once a day, `aw sync` checks for a newer `aw` and newer template changes,
and says when there are any. `aw status` and `aw doctor` repeat what it found.
To turn that off, set `check = false` under `[updates]` in `workspace.toml`, or
set `AW_NO_UPDATE_CHECK=1`.

## Start a workspace

```sh
aw init my.workspace
cd my.workspace
aw bootstrap
```

`aw init` clones the
[workspace template](https://github.com/aw-tools/workspace.template) at its
latest stable release and lays it out under the directory you name. Pass
`--template <url>@<ref>` to seed from another template or another ref. Give a
local template as an absolute path: `aw sync` looks a relative one up from the
workspace folder. Then `aw bootstrap` clones every repository the manifest lists
and links the agent skills. The guide's third chapter walks through the first
session.

## Contributing

Not accepting external contributions yet. See
[CONTRIBUTING.md](CONTRIBUTING.md). Security reports are welcome at any time;
see [SECURITY.md](SECURITY.md).

## Licence

Copyright 2026 Front Seed Labs Ltd.

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option.
