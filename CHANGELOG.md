# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

- Transcribe: a new window (tray: "Transcribe an audio file") sends an audio file you open, paste, or drop (MP3, M4A, WAV, OGG, Opus, FLAC, WebM, up to 100 MB) to your speech-to-text server and shows the transcript to copy. Audio files dropped on the Image window open it too. A file too long for the server (HTTP 413) is decoded locally and transcribed in pieces of up to a minute, cut at pauses, with progress and Cancel. Finished transcriptions appear in History (when on) and in the stats. The Transcribe hotkey (default Ctrl+Alt+F, changeable or off in Settings) opens the window, and starts at once on an audio file copied to the clipboard. A Language dropdown in the window (default: Detect automatically) sets the audio's language, independent of the dictation language. Under a transcript, one-click chips read it aloud, polish it (your dictation style), translate it (to your target or another language from a dropdown), summarize it as bullet points, or answer questions about it in a running conversation. Each result is a card with Copy and Read aloud, and finished actions appear in History (when on).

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

[Unreleased]: https://github.com/andreas-glaser/my-ai-buddy/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/andreas-glaser/my-ai-buddy/releases/tag/v0.1.0
