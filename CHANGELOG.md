# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.8.0] - 2026-12-30

- Switch the language you speak with one hotkey:
  - Add your languages in **Settings → Dictation & writing → Switch languages**, then press `Ctrl+Alt+K` to step through them. It applies to everything you say: dictation, Ask, Translate, voice edits, voice notes, and voice commands.
  - It works while you are recording too: the whole recording is transcribed in the language set when it ends.
  - The status pill shows the language while you record (click it to switch), and names the new one after a switch.
  - The tray has a **Spoken language** menu, and the Launcher and voice commands know "switch language".
  - If another of your hotkeys already uses `Ctrl+Alt+K`, the new one starts switched off.
- MyAIBuddy speaks French: every window, the tray, Launcher search, and voice commands ("ouvre Firefox", "baisse le volume de 10 %"). It follows a French system, or pick **Français** in **Settings → General → Language**.
- "Lower the volume to 30%" now sets it to 30% instead of lowering it by 30%.
- Launcher search no longer lists commands whose keywords only share scattered letters with what you typed.
- Language lists are sorted by the names you see, also in German and French.
- Every dropdown works with the keyboard: type the first letters to jump to an entry (`G` for German, again for Greek), move with the arrow keys, and pick with Enter.
- macOS and Windows: a hotkey another app already uses now says so in plain words.
- Updated the library behind every server connection (`ureq` 3.6.1), with fixes for connection errors, timeouts, and size limits.
- Linux: updated the libraries for the tray, the keyring, and desktop messages (`tray-icon` 0.29, `zbus` 6).

## [0.7.3] - 2026-12-24

- Recordings are no longer lost:
  - When a server does not answer, a request fails, or you cancel a recording of 5 seconds or more, the recording is kept in memory (the last three, until you quit). **Retry** in the status pill, the tray, or **Settings → General** sends it again with your current settings.
  - When a server takes longer than 15 seconds, the pill says that Cancel keeps the recording.
  - Text is pasted only after you let go of the hotkey. Before, a recording that reached the time limit while the keys were still held could paste into nothing, without an error.
  - The pill says when the time limit ended a recording, and the default limit is now 5 minutes instead of 2. A limit already saved in your settings stays as it is.
  - **Last problem** in Settings shows how long ago it happened and is no longer cleared by the next success.
  - **Copy last text** in the tray brings back the last text the app wrote, for when a paste landed nowhere. It is kept in memory until you quit.
  - When the language model fails, dictation is pasted as you said it, and the pill says it was not polished.
  - Retry reuses a transcript that was already made instead of sending the audio again.
  - With history on, a finished text is saved there even when pasting it fails.
- Windows: holding a hotkey no longer types its key into the document when you let go of the modifier first (such as a row of spaces with `AltGr+Space`).
- History shows the format and size of the recording that was sent, such as "Recording 2.0 s (WAV, 63 KB)". Older entries stay as they are. Fun facts in Stats add up the size of the recordings sent, counted from this version on.
- Text in single-line fields, such as the History search, sits in the middle of the field instead of slightly too high.
- New **Recording format** setting for the speech-to-text server: WAV (default) or FLAC, which is lossless and sends about a third less data.

## [0.7.2] - 2026-12-23

- Better Windows keyboard layout & `AltGr` hotkey support:
  - Recording shortcuts in Settings now recognizes `AltGr` on Windows layouts (such as `AltGr+Space` on German keyboards) as `Ctrl+Alt` to match `RegisterHotKey`.
  - Recording layout-remapped keys on Windows (such as QWERTZ `Y`/`Z`, `-`, `#`, `Ö`, `Ä`, `Ü`, `ß`, `+`) now binds to the virtual key of the active keyboard layout instead of the US scancode.
  - Displayed keycaps and tooltips on Windows now show the actual printed key for the active layout (for example, `Ctrl+#` on German keyboards for the default `Ctrl+/` dictation shortcut).
  - Localized the hotkey modifier-required and capture-timeout messages in English and German.
- Updated `eframe` to `0.38.1`, `resvg` to `0.51`, and `windows-sys` to `0.101`.

## [0.7.1] - 2026-12-22

- More reliable audio on Linux, macOS, and Windows:
  - A brief audio glitch ("A buffer underrun or overrun occurred") no longer discards the recording or stops Read aloud.
  - Larger audio buffers on Linux and Windows make such glitches less likely when the computer is busy.
  - If the microphone changes, disconnects, or stops sending audio while recording (such as a Bluetooth headset switching modes), the app opens the current default microphone and keeps recording. If none is available, what was said so far is still transcribed.

## [0.7.0] - 2026-12-22

Full English (`en`) and German (`de`) localization with automatic OS language detection and live switching, plus instant live refresh for newly installed apps in the Launcher.

- Internationalization & German (`de`) localization:
  - Embedded domain-split JSON catalogs under `locales/<lang>/<domain>.json` (`common`, `settings`, `voice`, `launcher`, `overlays`, `inbox`, `history`, `engine` — 1,163 keys per language) with zero new dependencies.
  - Managed by `src/i18n/mod.rs` with BCP 47 / POSIX locale tag parsing, CLDR cardinal plural rules, `{placeholder}` interpolation, locale-aware number/decimal formatting, fallback chain (`active` → `en` → key), and automated parity tests checking keys, placeholders, plural forms, and every literal `i18n::t*` reference in `src/`.
  - OS language auto-detection (`app.language = "system"` by default) via `LC_ALL`, `LC_MESSAGES`, `LANGUAGE`, `LANG`, macOS `AppleLanguages`, and Windows `LocaleName`; explicit codes (such as `"en"` or `"de"`) apply live across all windows, window titles, the status pill, the Launcher, the tray menu, and the Read aloud sample text without restarting.
  - Unknown future language tags are preserved in `config.json` and safely fall back to the OS locale / English.
  - All 29 speech/translation language display names are localized while stored `translate.target_language` values stay canonical English.
  - German Launcher search keywords, `notiz ` inline note capture, Unicode umlaut normalization, and German voice commands (`öffne`, `starte`, `schließe`, `lautstärke`, `stumm`, `herunterfahren`, etc.), plus dynamic label/button widths for longer German strings.
  - Added **Localization (i18n)** contributor guide in `docs/development.md` for adding future languages.
- Launcher live app-index refresh:
  - Replaces the bare 60-second cached index with a panic-safe `IndexStore` tracking generation and in-flight state, coalescing concurrent background rescans (with at most one bounded rerun), and waking callbacks outside the lock.
  - Adds cross-platform watched-directory mtime fingerprinting (detecting newly created directories such as `~/Applications` and `~/.local/share/applications` as well as newly installed apps) so both Launcher searches and voice commands find newly installed apps immediately.
  - Opening the Launcher shows cached apps instantly (0 ms) while refreshing in the background and live-updates results as soon as the scan completes; retries previously failed icon lookups and shows `"Indexing installed apps…"` when empty during an active scan.
  - Hardens macOS bundle scanning with case-insensitive `.app` directory checks (skipping regular files and broken symlinks) and orders `/System/Applications/Utilities` before `/System/Applications` so utility apps keep their category.

## [0.6.0] - 2026-12-21

Native Windows 64-bit (`x86_64`) support and portable release packaging, unified `<kbd>` keycap shortcuts across the UI, and native macOS app icons in the Launcher.

- Windows 64-bit (`x86_64`) support:
  - Portable zip release (`MyAIBuddy-0.6.0-x86_64-windows.zip`) containing `MyAIBuddy.exe`, `MyAIBuddy.ico` (multi-size PNG-in-ICO built from the logo SVG), `LICENSE`, `NOTICE`, `THIRD-PARTY-LICENSES.txt`, and `README.txt` with tester notes.
  - Native Windows backends: Credential Manager API key storage (`windows-native-keyring-store`), `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` autostart, nonce-authenticated loopback single-instance lock, main-thread system tray icon with left-click Settings, and `global-hotkey` global shortcuts with Settings key-event capture.
  - Desktop integration: Win32 focus/yield/modifier-release paste handling, built-in GDI primary-monitor screen capture with the region-selector overlay, `ShellExecuteW` file/folder open and Explorer `/select,` reveal, PowerShell WinForms Open/Save/Folder dialogs, Windows drive-path paste parsing, Start Menu `.lnk` Launcher indexing, `EnumWindows` running-window switcher/closer, system controls (lock, sleep, restart, shutdown, log out, volume up/down, mute toggle), and Segoe UI / Segoe UI Symbol / CJK system fonts.
  - Release binaries use the Windows GUI subsystem (no background console window).
  - CI and release workflows now run `check-windows` and `build-windows` natively on `windows-latest`.
- Unified keycap shortcut UI & coherent modifier ordering: replaced muted inline shortcut text across Settings, History, Shortcuts, Launcher, Voice Inbox, Image, Polish, Read aloud, and Transcribe with tactile `<kbd>` keycap chips, crisp vector modifier glyphs on macOS, plain-text tooltips without `+` on macOS, and consistent modifier order (`⇧`, `⌃`, `⌥`, `⌘`).
- macOS Launcher polish: renders native `.app` bundle icons via `NSWorkspace` / `NSBitmapImageRep`, deduplicates running apps against installed entries, indexes Finder and Utilities, keeps guarded destructive actions out of 1-character queries, and places overlay scrollbars cleanly in the right gutter.

## [0.5.0] - 2026-12-14

Voice-directed text edits, a local-first Markdown Voice Inbox, unified native vector icon buttons across every screen, and UI/UX polish.

- Voice-directed edits (`Ctrl+Alt+E`): select text in any app, press `Ctrl+Alt+E`, and speak an editing instruction (for example, *"make this friendlier and turn it into three bullet points"*). Checks that text is selected *before* recording so you never dictate against an empty selection, opens Polish with a word-level Before/After diff (`Ctrl+Enter` replaces), or replaces in place when **Settings → Features → Dictation & writing → Replace immediately** is enabled. Also adds an inline microphone button inside the Polish window for spoken follow-up refinements and inside the Image window to speak questions about a picture.
- Voice Inbox (`Ctrl+Alt+N` capture / `Ctrl+Alt+I` triage window / Launcher `+ <note>`):
  - Zero-friction capture anywhere without stealing focus; when an LLM is configured, automatically generates a title, cleaned Markdown body or `- [ ]` task list, and `#tags` while keeping the raw voice transcript accessible.
  - Local-first plain `.md` files in `~/Documents/MyAIBuddy` (configurable in **Settings → Features → Voice Inbox**) with clean `YYYY-MM-DD-slug.md` filenames and Obsidian-compatible YAML frontmatter (preserving unknown frontmatter fields and block-list tags). External `.md` files created or edited in the folder appear automatically via live folder sync.
  - Floating glass triage window with **Inbox**, **Tasks**, **Pinned**, and **Archived** tabs, instant search (`/`), `#tag` filter pills, date section headers, interactive `- [ ]` checkboxes, inline composer (`n`), manual editor, 1-click **Voice edit** and inline **Prompt** (`a`) per note, collapsible **History & transcript** with per-note revision snapshots and 1-click **Restore**, a 6-second **Undo** banner, handoff to Polish/Read aloud, and **Digest inbox** to synthesize active notes.
  - Integrated across History (`Voice Inbox` filter + **Open in Inbox** button), Stats (new **Voice Inbox** section and 11-feature breakdown), Tray, Launcher, Settings, and the Shortcuts cheat sheet.
- Unified native vector icon buttons: cohesive crisp vector icons paired with clear labels across every screen (Copy, Paste, Mic/Speak, Stop, Cancel/Close, Done, Read aloud, Play/Pause, Folder, Delete, Pin, Edit, Polish/Prompt, New, Save, Refresh, Capture) with proper contrast in Light, Dark, and Dead dark themes.
- Stats breakdown ordering: the **By feature** bar and list in Settings → Activity → Stats are now sorted most-used-first.
- X11 focus polish: hardened window activation retries in `ui/focus.rs` and wired the Shortcuts cheat sheet (`Ctrl+Alt+/`) through it so it reliably grabs focus on X11 and closes immediately on `Escape`.

## [0.4.0] - 2026-12-11

Spotlight-style app & AI launcher, direct voice commands, unified floating overlays with Light/Dark/Dead dark themes, and a floating shortcuts cheat sheet.

- App & AI Launcher (`Ctrl+Space`): instant fuzzy search across installed desktop apps (with native SVG/PNG app icons on Linux and `.app` bundles on macOS), running windows (`Enter` to switch, `Tab` to close gracefully), volume and mute controls, guarded session/power actions (Sleep, Restart, Shut down, Log out), MyAIBuddy tools, and inline Ask AI (`? <question>`). Supports single-quoted desktop entry wrappers such as Linux Mint WebApps and Steam.
- Voice commands (`Ctrl+Shift+Space`): speak commands like *"start Firefox"*, *"close Firefox"*, *"set volume to 50%"*, *"lower volume by 10%"*, or *"mute"*. Deterministic local matching handles common commands instantly with zero LLM latency; natural phrasing falls back to a strictly allowlisted JSON intent router, ambiguous commands open the launcher to clarify, and destructive session/power commands always require explicit confirmation.
- Launcher & OS settings: new **Settings -> Features -> Launcher & OS** page with per-capability allowlist switches, in-memory app index rescan, AI phrasing fallback toggle, and default volume step.
- Unified themes and floating overlays: new **Settings -> General -> Appearance** selector defaulting to **Follow system**, with **Light**, **Dark**, and **Dead dark** modes applied live across every window. Ask, Polish, Image, Transcribe, Read aloud, Launcher, and Shortcuts share a borderless floating glass shell with draggable headers.
- Labeled status pill and touch-friendly hit targets: the status pill now shows a concentric tinted role/state badge on the left (**Dictate**, **Translate**, **Ask**, **Command**, **Polish**, **Screen**, **Screenshot**, **Read aloud**, **Done**, **Error**) symmetrical with its right-side action capsules, with expanded invisible touch hit targets on pill buttons, overlay close buttons, and Settings switches.
- Settings hotkey & Shortcuts cheat sheet: press `Ctrl+Alt+,` anytime to open or focus Settings, and `Ctrl+Alt+/` to toggle a two-column floating keyboard shortcuts cheat sheet.
- History & Stats: Launcher actions, voice commands (with local vs AI routing timings), and inline Launcher AI asks now appear in History and Stats, alongside a dedicated **Launcher and commands** section (including top launched apps and local match rate) and a **Fun facts** section.

## [0.3.0] - 2026-12-10

Native macOS support and `.dmg` releases for Apple Silicon and Intel.

- macOS packages: native `MyAIBuddy.app` bundle (menu-bar accessory, no Dock icon) packed as `.dmg` images for Apple Silicon (`arm64`) and Intel (`x86_64`), alongside Linux `x86_64` and `aarch64` AppImages, with `SHA256SUMS` and build provenance.
- macOS hotkeys & UI: global hotkeys (including F1–F20), native macOS keycap labels (`⌃`, `⌥`, `⇧`, `⌘`, arrows, etc.) rendered in SF Pro, fixed hotkey recording in Settings for modifier chords, opaque native window titlebars, and `⌘W` window closing.
- macOS focus, permissions & files: returns focus directly to the previous app for Polish Replace and Image Insert (even while Settings is open), polls modifier release before copying or pasting, checks Screen Recording and hints on Microphone permission, and supports Finder-copied audio and image files for Transcribe and Image.
- Keychain: caches API key reads per process and skips reading unused keys when sharing the speech server, avoiding repeated macOS Keychain prompts on startup.

## [0.2.0] - 2026-12-09

Transcribe audio files.

- Transcribe: open, paste, or drop an audio file (MP3, M4A, WAV, OGG, Opus, FLAC, WebM, up to 100 MB) in the new Transcribe window (hotkey Ctrl+Alt+F, or the tray) to get its transcript from your speech-to-text server. A file copied in your file manager starts at once; audio dropped on the Image window goes there too.
- Transcribe: a file too long for the server is decoded locally and sent in pieces of up to a minute, cut at pauses, with progress and Cancel.
- Transcribe: a Language dropdown (default: detect automatically), separate from the dictation language.
- Transcribe: under a transcript, read it aloud, polish, translate, or summarize it, or ask questions about it in a running conversation; each result has Copy and Read aloud.
- Transcriptions and their follow-ups appear in History (when on); transcribed files and words in the stats.

## [0.1.0] - 2026-12-08

First release, for Linux on X11.

- Voice typing: press a hotkey, speak, and polished text is pasted at the cursor.
- Ask: speak a question and read the answer in a small window.
- Translate: dictate and translate in one step.
- Polish selected text, with a before/after view, word-level changes, and one-click replace.
- Read the screen: text, tables, or descriptions from a screen area, the full screen, or a pasted or opened picture, with follow-up questions.
- Screenshots of an area or the full screen, copied to the clipboard and/or saved as PNG.
- Read aloud: selected text, answers, and pasted text read to you with preset or cloned voices, with pause, volume, part skipping, and saving as WAV.
- Global hotkeys for every feature, each configurable and switchable.
- Works with the speech-to-text, chat, and text-to-speech servers you choose, local or hosted (OpenAI-compatible, or the Anthropic API for chat).
- Optional local history and counts-only usage stats; API keys are kept in the system keyring.
- AppImages for x86_64 and arm64 (aarch64), with SHA-256 checksums and build provenance.

[Unreleased]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.7.1...HEAD
[0.7.1]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/andreas-glaser/my-ai-buddy/releases/tag/v0.1.0
