<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo/logo-dark.svg">
    <img src="assets/logo/logo-light.svg" alt="MyAIBuddy logo" width="112">
  </picture>
</p>

<h1 align="center">MyAIBuddy</h1>

<p align="center">
  Lightning-fast, private everyday tools for getting work done on your computer.<br>
  Voice typing and more, on the AI servers you choose.
</p>

<p align="center">
  <a href="https://github.com/andreas-glaser/my-ai-buddy/actions/workflows/ci.yml"><img src="https://github.com/andreas-glaser/my-ai-buddy/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/andreas-glaser/my-ai-buddy/releases/latest"><img src="https://img.shields.io/github/v/release/andreas-glaser/my-ai-buddy" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache-2.0"></a>
</p>

<!-- screenshot: docs/images/overview.png -->

## Features

- **Voice typing**: press <kbd>Ctrl</kbd>+<kbd>/</kbd>, speak, and press again (or hold the key while you talk). Polished text is pasted where your cursor is.
- **Ask**: <kbd>Ctrl</kbd>+<kbd>.</kbd>, speak a question, and the answer shows in a small window.
- **Translate**: <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>/</kbd> dictates and translates in one go.
- **Polish selected text**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> shows before and after with word-level changes, and replaces the selection.
- **Read the screen**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>4</kbd> (area) or <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>3</kbd> (full screen) reads text or tables, or describes a picture. Pasted, dropped, or opened images work too. Needs a model that reads images.
- **Screenshots**: <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>4</kbd> (area) or <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>3</kbd> (full screen) to the clipboard and/or a PNG in `~/Pictures/Screenshots`.
- **Read aloud**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>R</kbd> reads the selection or the clipboard, with preset or cloned voices, and can save the speech as a WAV file. Needs an OpenAI-compatible text-to-speech model.
- **Transcribe**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F</kbd> opens the Transcribe window (and starts at once on an audio file you copied in your file manager). Open, paste, or drop an audio file (MP3, M4A, WAV, OGG, Opus, FLAC, WebM, up to 100 MB) in the Transcribe window (tray) to get the text from your speech-to-text server, ready to copy. Then read it aloud, polish it, translate it, summarize it, or ask questions about it, right in the window.
- **History and stats**: optional local history (off by default), plus counts such as words written, time saved, and tokens.

Every hotkey can be changed or switched off in Settings.

## Install

Download the AppImage for your machine from the
[latest release](https://github.com/andreas-glaser/my-ai-buddy/releases/latest):
`x86_64` for most PCs, `aarch64` for 64-bit ARM. Each release lists SHA-256
checksums in `SHA256SUMS`. macOS is next. Then:

```sh
chmod +x MyAIBuddy-*.AppImage
./MyAIBuddy-*.AppImage
```

Or [build from source](#building-from-source). The app starts at
login by default; you can switch that off in Settings, under General.

Requirements:

- An X11 session. Wayland is not supported, since it gives apps no global
  hotkeys or synthetic typing.
- glibc 2.39 or newer (Ubuntu 24.04, Linux Mint 22, or similar), with the
  desktop's GTK 3, libayatana-appindicator, ALSA, and OpenGL libraries.
- A Secret Service keyring such as GNOME Keyring, if your servers need API keys.
- Optional: zenity or kdialog for the Open and Save file dialogs.

## Getting started

Open Settings from the tray icon, go to Models, and enter your servers. Any
OpenAI-compatible Whisper server for speech, and any OpenAI-compatible or
Anthropic chat server, work, whether local (Ollama and similar) or hosted.
Read aloud uses any OpenAI-compatible text-to-speech server. One server can do
it all. Then press <kbd>Ctrl</kbd>+<kbd>/</kbd> and talk.

It uses open standards and common formats: OpenAI-compatible APIs, the Secret
Service, XDG folders, plain JSON settings, PNG, and WAV, and it keeps
dependencies to a minimum.

Where things live on Linux:

- Settings: `~/.config/my-ai-buddy/config.json` (no secrets).
- API keys: your system keyring, under the service `my-ai-buddy`.
- History and stats: `~/.local/share/my-ai-buddy/` (`history.jsonl`,
  `history-images/`, `stats.json`), readable by your user only.

## Privacy

It talks only to the servers you configure: no accounts, telemetry, or update
checks. What you dictate is recorded in memory only and sent only to your
speech-to-text server.
History is off unless you turn it on, and stats hold counts, never text.
[SECURITY.md](SECURITY.md#what-the-app-stores) lists exactly what is stored
and sent.

## Building from source

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/development.md](docs/development.md).
Project docs start at [docs/README.md](docs/README.md).

## License

[Apache License 2.0](LICENSE). Keep the copyright and the [NOTICE](NOTICE).
