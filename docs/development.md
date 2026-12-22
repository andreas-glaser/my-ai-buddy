# Development Guide

Engineering rules and workflows for MyAIBuddy. Scope and direction live in
the [vision](vision.md); contributor basics are in [CONTRIBUTING.md](../CONTRIBUTING.md).

## Process

- Read [the docs index](README.md), the [vision](vision.md), the
  [architecture](architecture.md), and the code you are about to change before
  making changes.
- Keep it lean: a feature earns its code and its dependencies. Remove what is
  no longer used, with its tests, settings, and docs, instead of hiding it
  behind a flag.
- Update the docs in the same change when behavior or architecture changes.

## Testing

Use plain cargo (the Rust version is pinned in `rust-toolchain.toml`):

| Command | What |
|---|---|
| `cargo check --all-targets --locked` | Type-check everything |
| `cargo test --locked [FILTER]` | Run tests, optionally only matching ones |
| `cargo fmt --check` and `cargo clippy --all-targets --locked -- -D warnings` | Format and lint |
| `python3 -m unittest discover -s packaging/linux -p 'test_*.py'` | Linux packaging script tests |
| `python3 -m unittest discover -s packaging/macos -p 'test_*.py'` | macOS packaging script tests |
| `python -m unittest discover -s packaging/windows -p 'test_*.py'` | Windows packaging script tests |
| `cargo fmt` | Format in place |
| `cargo run` | Build and run the app on this desktop |

On Linux you need the GTK 3, AppIndicator, X11, xkbcommon, OpenGL, ALSA,
and D-Bus development packages. `docker/toolchain/install.sh` installs
the exact list on Ubuntu 24.04. It runs as root and also installs Rust and the
AppImage runtime, so on your own desktop run only its `apt-get install` line.

The optional Docker toolchain gives the same environment CI uses. Build it
with the pins from `versions.env`, then run any command in it:

```sh
docker build -f docker/toolchain/Dockerfile -t my-ai-buddy-toolchain \
  $(sed -n 's/^\([A-Z0-9_]*=.*\)/--build-arg \1/p' versions.env) .
mkdir -p .cache/toolchain/home .cache/toolchain/cargo
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/src" -w /src \
  -e HOME=/src/.cache/toolchain/home -e CARGO_HOME=/src/.cache/toolchain/cargo \
  my-ai-buddy-toolchain cargo test --locked
```

CI (`.github/workflows/ci.yml`) runs `cargo fmt --check`, clippy, `cargo test`,
and the packaging tests on both Linux (in that pinned Ubuntu 24.04 image) and
macOS (`macos-15`), on every push to `main` and every pull request. A red run is
fixed, never skipped.

Rules for tests:

- Behavior changes get focused, deterministic tests next to the code
  (`#[cfg(test)]`). Network tests use a local fake HTTP server; tests never
  touch the real keychain, microphone, or clipboard, and never use real API
  keys, recordings, or transcripts.
- Hotkeys, the tray, paste, and focus behavior need a manual check on the
  desktop. Stop any other dictation app first: global hotkeys can be held by
  only one app.
- For UI work, run a second, isolated instance with its own config, data, and
  runtime folders and its own keychain service, so screenshots never show real
  dictations and your real config and API keys stay untouched. Its hotkeys
  cannot register while the main instance holds them; that is reported, not
  fatal.

  ```sh
  mkdir -p -m 700 /tmp/mab-preview/run
  XDG_CONFIG_HOME=/tmp/mab-preview/config XDG_DATA_HOME=/tmp/mab-preview/data \
  MAB_CONFIG_DIR=/tmp/mab-preview/config/my-ai-buddy \
  MAB_DATA_DIR=/tmp/mab-preview/data/my-ai-buddy \
  XDG_RUNTIME_DIR=/tmp/mab-preview/run MAB_KEYCHAIN_SERVICE=my-ai-buddy-preview \
    cargo run
  ```

## Packaging and releases

- `python3 packaging/linux/appimage.py build [--target TRIPLE] [--runtime PATH]`
  writes `dist/MyAIBuddy-<version>-<arch>.AppImage`, `<arch>` being `x86_64`
  or `aarch64`. The target defaults to the host
  (`x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`); there is no
  cross-compiling. It needs `rsvg-convert`, `mksquashfs`, and the pinned
  AppImage runtime, all present in the toolchain image, so run it there.
- `python3 packaging/linux/appimage.py install [APPIMAGE]` installs the build
  for the current user: `~/Applications/MyAIBuddy.AppImage`, a menu entry, and
  icons. Details: [architecture](architecture.md#packaging).
- `python3 packaging/macos/dmg.py build [--target TRIPLE] [--app-only] [--sign IDENTITY]`
  builds `.cache/macos/MyAIBuddy.app` and `dist/MyAIBuddy-<version>-<arch>.dmg`
  (`arm64` or `x86_64`) natively on macOS using built-in `sips`, `iconutil`,
  `codesign`, and `hdiutil`. Signing defaults to ad-hoc (`-`); pass `--sign` or
  set `MAB_CODESIGN_IDENTITY` to use a stable local certificate so macOS
  permissions and Keychain grants persist across rebuilds.
- `python3 packaging/macos/dmg.py install [APP_BUNDLE] [--dest DIR] [--no-relaunch]`
  stops any running copy launched from that bundle, installs `MyAIBuddy.app`
  into `/Applications` (or `--dest`), and reopens it if it was running.

- `python packaging/windows/package.py build [--target TRIPLE]` builds the
  release binary (`x86_64-pc-windows-msvc`) natively on Windows, exports
  `MyAIBuddy.ico` from `assets/logo/logo-dark.svg` via `export_icons`, collects
  `LICENSE`, `NOTICE`, and `THIRD-PARTY-LICENSES.txt`, and writes a portable
  `dist/MyAIBuddy-<version>-x86_64-windows.zip` archive.

To release version `X.Y.Z`:

1. Set `version = "X.Y.Z"` in `Cargo.toml` (and refresh `Cargo.lock`).
2. Give `CHANGELOG.md` a `## [X.Y.Z] - YYYY-MM-DD` section; its text becomes
   the release notes.
3. Merge to `main`, then push the tag `vX.Y.Z`.

`.github/workflows/release.yml` checks that the tag equals `v` plus the
`Cargo.toml` version, builds the Linux AppImages natively on x86_64 and arm64
runners and the macOS `.dmg` images natively on `macos-15` (arm64) and
`macos-15-intel` (x86_64), attests their build provenance, and publishes a
GitHub release with all packages and `SHA256SUMS`. Every push to `main`, and a
run started by hand, builds every package too and keeps them as workflow
artifacts for 14 days without publishing anything, so packaging on every
architecture is proven before a tag. Only tag a commit whose release run on
`main` is green.

## Security

- API keys, recorded audio, dictated transcripts, answers, and history are
  sensitive data. Never log, print, or commit them. Apart from files the user
  asks for (saved screenshots, Save audio…), only the opt-in history
  (`history.jsonl` and its `history-images/` previews, mode 0600, cleared by
  the user) stores text or pictures on disk; `stats.json`
  holds counts, model names, translation languages, and launched app names only.
- API keys are stored in the OS keychain (the Secret Service on Linux,
  Keychain on macOS), never in `config.json`.
- The app talks only to the servers the user configures. No telemetry, update
  checks, or third-party endpoints.
- Every network call uses explicit connect and total timeouts.
- Validate configured URLs and server responses at the boundary. Fail loudly
  with a useful message.
- Report vulnerabilities as described in [SECURITY.md](../SECURITY.md).

## Tech Stack

- App: one native Rust binary; egui/eframe UI, tray-icon, x11rb and xkeysym
  (Linux hotkeys and capture), global-hotkey (macOS and Windows hotkeys),
  objc2-app-kit (macOS focus handoff and icons), windows-sys (Windows GDI
  capture, focus handoff, registry autostart, launcher, and shell open/reveal),
  cpal, ureq, arboard, enigo, keyring-core with the Secret Service, Apple, and
  Windows Credential Manager stores, zbus, resvg, image, base64, symphonia and
  symphonia-opus (decoding long audio files). Why each:
  [architecture](architecture.md#stack-and-why).
- Targets: Linux X11 (AppImage, x86_64 and arm64), macOS (`.dmg`, arm64 and
  x86_64), and Windows 64-bit (portable `.zip`, `x86_64`).
- Toolchain: Rust pinned in `rust-toolchain.toml`; the optional container is
  `docker/toolchain/Dockerfile` plus `docker/toolchain/install.sh`, which CI
  uses too.
- Pins: `versions.env` holds the other build and CI pins (the Ubuntu image by
  digest, rustup and the AppImage runtime by version and SHA-256), each with
  where its checksum came from. Bump a pin there, with its checksum from the
  upstream release.
- License: Apache-2.0 (`LICENSE`, with the credit in `NOTICE`). A new
  dependency must carry a license compatible with it (MIT, Apache-2.0, BSD,
  ISC, Zlib, Unicode, or similar; for a dual license, one of these). MPL-2.0
  is allowed for crates used unmodified (today `option-ext`, under
  `directories`, and `symphonia` with `symphonia-opus`); GPL, LGPL, and AGPL are not allowed in the shipped binary.
  Both the AppImage and the `.dmg` ship `LICENSE`, `NOTICE`, and every
  linked crate's license texts (`THIRD-PARTY-LICENSES.txt`).

### Version policy

- Latest stable LTS where upstream offers one, otherwise latest stable. No
  prereleases. Never downgrade.
- Explicit versions, lockfiles, and image digests, and every download is
  verified: `Cargo.lock` (committed; checks run `--locked`), the toolchain
  base image by digest, rustup by SHA-256, and Rust by exact version in
  `rust-toolchain.toml`.
- Upgrade in small, tested steps: read the changelog and migration notes, adapt
  the callers, and run the affected checks.
- A version held back is recorded here with its blocker and reviewed at every
  dependency upgrade.
  - `zbus` stays on 5 (6 is released): `zbus-secret-service-keyring-store` 1.0.1
    requires `zbus ^5` and `secret-service ^5`, so moving the app alone would
    put two zbus majors in the tree. Revisit when the store supports `zbus 6`
    (`secret-service` 6.0.0 is already out).

## Git Workflow

- The project lives on GitHub: <https://github.com/andreas-glaser/my-ai-buddy>.
  `main` is the trunk and always builds.
- Work on a branch and open a pull request against `main`; CI must pass.
- Never commit secrets, temporary state (`.cache/`), build output (`target/`,
  `dist/`), or `.env` files.

### Dangerous operations

Get explicit agreement from a maintainer before any destructive or
history-rewriting git operation on shared branches: force pushes, hard resets,
`git clean -fd`, rewriting pushed history, or deleting remote branches or tags.

## Commit Guide

Use conventional commit subjects, `<type>(<scope>): <summary>` or
`<type>: <summary>`. Non-trivial changes add a blank line and a bulleted body.

**Types:**
- `feat`: New feature
- `fix`: Bug fix
- `improvement`: Enhancement to an existing feature or workflow
- `perf`: Performance improvement
- `docs`: Documentation only
- `style`: Code formatting
- `refactor`: Code restructuring
- `test`: Test additions or changes
- `chore`: Build, config, or dependencies
- `build`: Build system and packaging
- `ci`: CI/CD pipeline changes
- `revert`: Revert a previous commit
- `security`: Security fix or hardening

## Docs Structure

- `docs/README.md`: documentation index.
- `docs/vision.md`: purpose, scope, and plan.
- `docs/architecture.md`: how the app is built: stack, threads, windows, config,
  packaging.
- `docs/development.md`: engineering rules, testing, packaging and releases,
  security, git, and commit conventions.
- `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, and `CHANGELOG.md` at the root.

## Localization (i18n)

UI copy is localized via embedded, domain-split JSON catalogs under
`locales/<lang>/<domain>.json` (`common`, `settings`, `voice`, `launcher`,
`overlays`, `inbox`, `history`, `engine`), managed by `src/i18n/mod.rs`:

- `app.language` in `config.json` defaults to `"system"` (follows OS locale
  via `LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, `LANG`, macOS `AppleLanguages`, or
  Windows `LocaleName`), or an explicit BCP 47 tag (`"en"`, `"de"`, …).
  Unknown future codes are preserved in `config.json` and safely fall back to
  the OS locale / English.
- Switching languages in **Settings → General → Language** applies live across
  all open windows, window titles, the status pill, the Launcher, and the tray
  menu without restarting.
- AI prompts, config keys, log messages, and stored canonical values (such as
  `translate.target_language`) stay in English; only displayed labels are
  localized.

To add a new language (for example French, `fr`):

1. Copy `locales/en/*.json` to `locales/fr/*.json` and translate the values
   (keeping `{placeholders}` identical and providing required CLDR plural forms
   such as `one`/`other`, or `few`/`many` where the language needs them).
2. Add the variant to `Locale` in `src/i18n/mod.rs` (`ALL`, `code`,
   `native_name`, `is_rtl`, `plural_category`, `catalog_sources`,
   `required_plural_forms`) and add its `OnceLock<Catalog>` arm in `catalog()`.
3. Run `cargo test i18n` — automated parity checks validate JSON, exact key
   parity, placeholder parity, plural forms, and every literal `i18n::t*`
   reference across `src/`.
