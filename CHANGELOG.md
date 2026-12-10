# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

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

[Unreleased]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/andreas-glaser/my-ai-buddy/releases/tag/v0.1.0
