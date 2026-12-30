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

- **Launcher**: press <kbd>Ctrl</kbd>+<kbd>Space</kbd> for a fast, Spotlight-style bar to launch or switch to apps, close running windows (`Tab`), adjust system volume or mute, trigger guarded system actions (Sleep, Restart, Shut down, Log out), save a quick Voice Inbox note (`+`), or ask AI inline (`?`).
- **Voice command**: press <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>Space</kbd> and say what you want (for example, *"start Firefox"*, *"close Firefox"*, *"set volume to 50%"*, *"lower volume by 10%"*, or *"mute"*). Clear commands execute immediately; ambiguous ones open the launcher to clarify, and destructive system commands always ask for confirmation.
- **Voice typing**: press <kbd>Ctrl</kbd>+<kbd>/</kbd>, speak, and press again (or hold the key while you talk). Polished text is pasted where your cursor is.
- **Ask**: <kbd>Ctrl</kbd>+<kbd>.</kbd>, speak a question, and the answer shows in a small window.
- **Translate**: <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>/</kbd> dictates and translates in one go.
- **Switch language**: speak more than one language? Add them in **Settings → Dictation & writing**, then <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>K</kbd> steps through them. It works even while recording, so a sentence started in the wrong language is not lost. The status pill shows the language in use, and the tray can switch it too.
- **Polish & voice edit selected text**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> polishes selected text with before/after word-level diffs, quick tone chips, and spoken or typed follow-ups; <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>E</kbd> lets you speak an editing instruction directly for the selection (reviewing in Polish first or replacing in place).
- **Voice Inbox**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>N</kbd> captures a quick voice note anywhere without stealing focus (automatically titled, tidied, tagged, and turned into `- [ ]` tasks when an LLM is configured) as plain Obsidian-compatible Markdown files in `~/Documents/MyAIBuddy` (or any folder you choose); <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>I</kbd> opens the floating triage window with live folder sync, a **Tasks** tab with interactive checkboxes, in-card voice edit & AI prompt, per-note revision history with 1-click restore, pinning, archiving with Undo, handoff to Polish/Read aloud, and AI inbox digest.
- **Read the screen**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>4</kbd> (area) or <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>3</kbd> (full screen) reads text or tables, or describes a picture. Pasted, dropped, or opened images work too. Needs a model that reads images.
- **Screenshots**: <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>4</kbd> (area) or <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>3</kbd> (full screen) to the clipboard and/or a PNG in `~/Pictures/Screenshots`.
- **Read aloud**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>R</kbd> reads the selection or the clipboard, with preset or cloned voices, and can save the speech as a WAV file. Needs an OpenAI-compatible text-to-speech model.
- **Transcribe**: <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>F</kbd> transcribes an audio file you open, paste, or drop (MP3, M4A, WAV, OGG, Opus, FLAC, WebM, up to 100 MB; a file copied in your file manager starts at once). Long files are split for your server automatically. Then read the text aloud, polish, translate, or summarize it, or ask questions about it.
- **History and stats**: optional local history (off by default), plus counts such as words written, time saved, and tokens.
- **Languages**: localized into **English** (`en`), **German** (`de`), and **French** (`fr`), automatically following the OS language or switchable live in **Settings → General → Language** (including German and French Launcher search and voice commands).

Every hotkey can be changed or switched off in Settings (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>,</kbd>). Press <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>/</kbd> anytime for a floating shortcuts cheat sheet.

## Install

Download the package for your machine from the
[latest release](https://github.com/andreas-glaser/my-ai-buddy/releases/latest).
Each release lists SHA-256 checksums in `SHA256SUMS`.

**Linux (X11):** download `MyAIBuddy-<version>-x86_64.AppImage` (most PCs) or
`aarch64` (64-bit ARM), then:

```sh
chmod +x MyAIBuddy-*.AppImage
./MyAIBuddy-*.AppImage
```

**macOS:** download `MyAIBuddy-<version>-arm64.dmg` (Apple Silicon) or
`x86_64.dmg` (Intel), open it, and drag **MyAIBuddy.app** into **Applications**.
Because the app is ad-hoc signed rather than notarized, macOS quarantines
downloaded copies; on first launch, open **System Settings → Privacy & Security**
and click **Open Anyway**, or run:

```sh
xattr -dr com.apple.quarantine /Applications/MyAIBuddy.app
```

**Windows (64-bit):** download `MyAIBuddy-<version>-x86_64-windows.zip`,
unzip it anywhere you like, and run **MyAIBuddy.exe**. Because the build is
unsigned, Windows SmartScreen may show a warning on first launch; click
**More info → Run anyway**. The app runs in the system tray.

Or [build from source](#building-from-source). The app starts at
login by default; you can switch that off in Settings, under General.

Requirements on Linux:

- An X11 session. Wayland is not supported, since it gives apps no global
  hotkeys or synthetic typing.
- glibc 2.39 or newer (Ubuntu 24.04, Linux Mint 22, or similar), with the
  desktop's GTK 3, libayatana-appindicator, ALSA, and OpenGL libraries.
- A Secret Service keyring such as GNOME Keyring, if your servers need API keys.
- Optional: zenity or kdialog for the Open and Save file dialogs.

Requirements on macOS:

- macOS 11 (Big Sur) or newer.
- Grant **Accessibility** (for pasting, typing, and reading selected text),
  **Microphone** (for voice recording), and **Screen & System Audio Recording**
  (for screenshots and reading the screen) in **System Settings → Privacy & Security**
  when prompted.

Requirements on Windows:

- Windows 10 or Windows 11 (64-bit `x86_64`).
- The app stores API keys in **Windows Credential Manager**, starts at login via
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, and uses built-in
  PowerShell WinForms dialogs for Open/Save/Folder pickers.

## Getting started

Open Settings from the tray icon, go to Models, and enter your servers. Any
OpenAI-compatible Whisper server for speech, and any OpenAI-compatible or
Anthropic chat server, work, whether local (Ollama and similar) or hosted.
Read aloud uses any OpenAI-compatible text-to-speech server. One server can do
it all. Then press <kbd>Ctrl</kbd>+<kbd>/</kbd> and talk.

It uses open standards and common formats: OpenAI-compatible APIs, the Secret
Service / macOS Keychain, XDG / Application Support folders, plain JSON
settings, Markdown notes, PNG, and WAV, and it keeps dependencies to a minimum.

Where things live on Linux:

- Settings: `~/.config/my-ai-buddy/config.json` (no secrets).
- API keys: your system keyring, under the service `my-ai-buddy`.
- History and stats: `~/.local/share/my-ai-buddy/` (`history.jsonl`,
  `history-images/`, `stats.json`), readable by your user only.
- Voice Inbox notes: `~/Documents/MyAIBuddy/` (plain `.md` files, configurable in Settings).

Where things live on macOS:

- Settings, history, and stats: `~/Library/Application Support/my-ai-buddy/`
  (`config.json`, `history.jsonl`, `history-images/`, `stats.json`).
- Voice Inbox notes: `~/Documents/MyAIBuddy/` (plain `.md` files, configurable in Settings).
- API keys: macOS Keychain, under the service `my-ai-buddy`.
- Autostart: `~/Library/LaunchAgents/my-ai-buddy.plist`.

Where things live on Windows:

- Settings, history, and stats: `%APPDATA%\my-ai-buddy\`
  (`config.json`, `history.jsonl`, `history-images/`, `stats.json`).
- Voice Inbox notes: `%USERPROFILE%\Documents\MyAIBuddy\` (plain `.md` files, configurable in Settings).
- API keys: Windows Credential Manager, under the service `my-ai-buddy`.
- Autostart: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`MyAIBuddy`).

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
