# Contributing

Thanks for helping. Bug reports, feature ideas, fixes, docs, and testing on
more desktops are all welcome. For a bug, say which OS and desktop you use
(Linux distribution and X11 desktop, or macOS version). Never paste API keys,
transcripts, or audio into an issue.

## Build from source

MyAIBuddy targets Linux (X11) and macOS.

- **Linux:** install the build packages (the `apt-get install` line in
  `docker/toolchain/install.sh` has the exact list for Ubuntu 24.04 or Debian),
  then install Rust with [rustup](https://rustup.rs); the pinned toolchain in
  `rust-toolchain.toml` is picked up automatically. To build in a container
  instead, see [docs/development.md](docs/development.md#testing).
- **macOS:** install the Xcode Command Line Tools (`xcode-select --install`)
  and Rust with [rustup](https://rustup.rs).

```sh
cargo run
```

To try UI changes without touching your real settings and API keys, run a
second instance with its own config directory and keychain service; see
[docs/development.md](docs/development.md#testing).

## Before you open a pull request

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
python3 -m unittest discover -s packaging/linux -p 'test_*.py'
python3 -m unittest discover -s packaging/macos -p 'test_*.py'
```

These are the checks CI runs.

Add a focused test next to the code for behavior changes. Tests must not touch
the real keychain, microphone, or clipboard, and must never use real keys,
recordings, or transcripts.

## Commits

Use [Conventional Commits](https://www.conventionalcommits.org):
`type(scope): summary`, for example `fix(hotkeys): release keys on focus loss`.

## Privacy rules

- Never log, print, or commit API keys, audio, transcripts, or answers.
- The app contacts only the servers the user configures. No telemetry, update
  checks, or third-party endpoints.

See [docs/development.md](docs/development.md) for the rest of the
development guide.
