# MyAIBuddy: Vision

Status: Agreed 2026-11-28, updated 2026-12-14. Released for Linux (X11
AppImages for x86_64 and arm64) and macOS (`.dmg` for arm64 and x86_64), built
by GitHub Actions. How it is built:
[architecture](architecture.md).

## What it is

MyAIBuddy is a set of lightning-fast, private, useful everyday tools for
getting work done on a computer. Each tool sits behind a global hotkey and
works in whatever app you are using: app & AI launcher, direct voice commands,
voice typing, Ask, Translate, Polish & voice-directed edits, Voice Inbox,
reading text from the screen or an image, screenshots, read aloud, and
transcribing audio files, with an optional local history and usage stats.

Voice typing is the flagship: press a hotkey, speak, and clean, polished text
appears at the cursor. The other tools follow the same pattern of one hotkey
and a quick result, and none of them may slow voice typing down.

The AI runs on servers you choose, ideally your own. The app is one native
binary with no account, no cloud service of its own, and no telemetry.

## Principles

1. **Lightning fast.** It starts quickly and gets from hotkey to result in as
   few steps as possible. Nothing slow sits on the hotkey path, and a new
   feature must not make an existing one slower.
2. **Useful every day.** Each tool solves a common task at the computer in one
   hotkey or one click. A few tools that work reliably beat many that work
   badly.
3. **Private.** Built for your own local or self-hosted models first. Nothing
   is stored unless it has to be: history is off by default, and recordings
   stay in memory.
4. **No third-party spying.** No telemetry, analytics, Google services, vendor
   cloud or "phone home". If you point it at a third-party AI, that provider
   sees what you send, and that is acceptable. The app itself sends nothing
   anywhere else.
5. **Any compatible server, nothing paid.** Any OpenAI-compatible or
   Anthropic-compatible server works through the same generic connection
   settings, so a hosted model like Claude or ChatGPT is a setting away. There
   are no paid tiers, subscriptions, accounts or checkout.
6. **Open standards, minimal dependencies.** It uses open standards and
   widely supported formats for maximum compatibility: OpenAI-compatible HTTP
   APIs for speech-to-text, chat, and text-to-speech (plus the Anthropic
   Messages API), the Secret Service API for keys, freedesktop conventions
   (XDG folders, desktop entries for the menu and autostart, the settings
   portal for light and dark mode), plain JSON settings, JSON Lines history,
   Markdown notes, PNG screenshots, WAV audio, and AppImage packaging. It depends on as little
   as the job allows: a short list of direct crates, only common desktop libraries at run time,
   and no services beyond the AI servers you configure.
7. **Minimal, native UI.** One Rust binary with a native UI: no web view, no
   JavaScript, no Tauri. Light, clean, and dependable, with no animations or
   decoration.
8. **Linux and macOS.** Linux (X11) as an AppImage for x86_64 and arm64, and
   macOS as a `.dmg`, each with a native code path rather than a web wrapper.
   Windows may follow once macOS ships.
9. **Fully configurable.** Every server, model, prompt, hotkey, and output
   option is a setting. The UI is in English, German, and French; the speech language is
   separate, English by default, and one hotkey switches it.

## Features

| Feature | Description |
|---|---|
| Launcher | Hotkey (`Ctrl+Space`): Spotlight-style bar to launch or switch apps, close running windows (`Tab`), control volume/mute, run guarded system commands, add a Voice Inbox note (`+`), or ask AI inline (`?`) |
| Voice commands | Hotkey (`Ctrl+Shift+Space`): speak desktop commands (open/close apps, adjust volume/mute, guarded system actions) routed locally first with an allowlisted LLM fallback |
| Voice typing | Hotkey (`Ctrl+/`) → speech-to-text → LLM polish with your own prompt (optional) → text typed into the active app |
| Ask | Hotkey (`Ctrl+.`): speak a question to the LLM and see the answer in a small window |
| Translate | Hotkey (`Ctrl+Shift+/`): dictate, then translate into the target language (English by default) and type the result |
| Switch language | Hotkey (`Ctrl+Alt+K`), the status pill, or the tray: step through the languages you speak, even while recording, for everything you say |
| Polish & voice edits | Select text in any app and press `Ctrl+Alt+P` to polish it in a before/after window with a word-level diff, tone chips, and spoken or typed follow-ups; press `Ctrl+Alt+E` to speak an editing instruction directly for the selection (reviewing in Polish or replacing in place) |
| Voice Inbox | Hotkey (`Ctrl+Alt+N`) captures a quick voice note anywhere without stealing focus into plain Obsidian-compatible `.md` files in `~/Documents/MyAIBuddy`; `Ctrl+Alt+I` opens the floating triage window with live folder sync, Tasks tab and checkboxes, voice edit & AI prompt per note, per-note revision history & restore, pinning, archiving with Undo, and AI inbox digest |
| Read screen and images | Hotkeys capture a screen area (`Ctrl+Alt+4`) or the full screen (`Ctrl+Alt+3`) with the built-in capture, or you paste, drop, or open a picture; the language model returns its text, a table, or a description, and answers typed or spoken questions about it. Needs a model that reads images |
| Screenshots | Area (`Alt+Shift+4`) and full-screen (`Alt+Shift+3`) screenshots without AI: copy to the clipboard and/or save as PNG (by default to `~/Pictures/Screenshots`), optionally opening the file or folder |
| Read aloud | A hotkey (`Ctrl+Alt+R`) reads the selected text aloud (or the clipboard), a window reads pasted text and saves it as WAV, and Ask answers, image results, and polished text can be read too, through a text-to-speech model with preset or cloned voices |
| Transcribe | A hotkey (`Ctrl+Alt+F`) or the tray opens a window that sends an audio file you open, paste, or drop to the speech-to-text server and shows the transcript to copy, read aloud, polish, translate, summarize, or ask about; only a file the server refuses as too long is decoded locally and sent in pieces |
| History | Optional, off by default: a local, searchable list of dictations, translations, questions and answers, polished text, Voice Inbox captures, image results, transcribed files, and screenshots (with previews), stored only on the device |
| Stats | Running totals, never text: words written, time saved, time talked, jobs per feature (ordered most used first), tokens, top languages and models; stored only on the device, with Reset |
| Hotkeys & shortcuts sheet | Global and configurable, and each can be switched off; recording hotkeys work as toggle, hold, or auto (tap toggles, hold talks); any key, including a laptop's Copilot key; `Ctrl+Alt+/` opens a floating shortcuts cheat sheet |
| Tray and autostart | Runs in the tray, starts at login (on by default), closes to the tray |
| API keys | Optional keys for the speech, language, and voice servers, stored in the OS keychain (the Secret Service on Linux). Blank means no auth header |

Connections:

- **Speech-to-text:** one generic OpenAI-compatible Whisper client (base URL,
  model, language, optional key).
- **LLM:** one generic chat client (base URL, model, optional key) speaking
  either the OpenAI-compatible API (local servers, OpenAI, most providers) or
  the Anthropic Messages API (Claude). No vendor presets. Reading images needs
  a model that accepts images.
- **Text-to-speech:** one generic OpenAI-compatible speech client
  (`/audio/speech`; base URL, model, voice, speed, optional key), by default
  on the speech-to-text server. Cloned voices use an optional voice library
  URL whose server offers a list, create from a recording with its transcript
  and consent, and delete (see [architecture](architecture.md#read-aloud));
  without it, preset voices still work.

## Out of scope

- Accounts, subscriptions, upgrades, checkout, and payments of any kind
- A managed cloud service of our own for speech-to-text or the LLM
- Vendor speech-to-text: Deepgram, AssemblyAI, Aliyun Qwen, Volcengine
- Vendor LLM presets (OpenAI, Anthropic, OpenRouter, Groq, DeepSeek and
  others). A generic connection covers any of them
- Auto-updater, deep links, telemetry, anything from Google
- Scenes, a custom dictionary, context adaptation, and per-app behavior beyond
  choosing the right paste keys
- UI translations beyond English, German, and French
- Web views, JavaScript, and Tauri
- Wayland: it gives ordinary apps no global hotkeys or synthetic input

## Defaults and example setup

The default polish prompt and a placeholder example setup live in the
[architecture](architecture.md#default-polish-prompt): the polish prompt is the
app's default, and any OpenAI-compatible server works.

## Constraints

- **Release builds use Ubuntu 24.04** (glibc 2.39) in a pinned container, the
  same one CI uses, so the AppImage runs on current desktop distributions.
  Locally, plain `cargo` works too.
- **The macOS `.dmg` cannot be built on Linux.** It builds natively on
  GitHub's hosted macOS runners (free for public repositories), or on a Mac.
- Dictated speech and transcripts are personal data, and the API key is a
  credential. Never log them, and never put them in fixtures or test data.
  A voice recording made for cloning is biometric data: nothing is recorded
  before the user gives explicit consent, it stays in memory, and it is sent
  only to the user's own speech model (for its transcript) and voice library.

## Plan

1. **Done: native Rust app for Linux.** Voice typing, polish, Translate, Ask,
   Polish selected text, images, screenshots, read aloud, history, stats,
   tray, hotkeys, settings, and keychain storage, per
   [architecture](architecture.md).
2. **Done: Linux packaging and CI.** `.github/workflows/release.yml` builds
   AppImages for x86_64 and arm64 (aarch64) on `v*` tags and publishes them
   with checksums on GitHub Releases; `.github/workflows/ci.yml` checks format,
   lint, and tests on every push to `main` and every pull request
   ([testing](development.md#testing)).
3. **Done: first release.** `v0.1.0` for Linux.
4. **Done: transcribe audio files.** `v0.2.0`: the Transcribe window, with
   follow-up actions on the transcript.
5. **Done: macOS.** `v0.3.0`: native macOS runtime (Keychain storage, global hotkeys,
   focus handoff, Screen Recording / Microphone permission handling, Finder
   file clipboard, `.app` and `.dmg` packaging) and GitHub Actions macOS CI and
   release builds; on-device Apple Speech as an alternative to the Whisper
   server may follow.
6. **Done: Launcher, voice commands, themes, and shortcuts sheet.** `v0.4.0`:
   Spotlight-style app & AI launcher (`Ctrl+Space`), direct voice commands
   (`Ctrl+Shift+Space`), unified Light/Dark/Dead dark floating overlays, and
   floating shortcuts cheat sheet (`Ctrl+Alt+/`).
7. **Done: Voice-directed edits, Voice Inbox, and unified UI icons.** `v0.5.0`:
   speak editing instructions directly for selected text (`Ctrl+Alt+E`),
   local-first Markdown Voice Inbox (`Ctrl+Alt+N` / `Ctrl+Alt+I`) in
   `~/Documents/MyAIBuddy` with live folder sync, checkboxes, in-card voice edit
   and AI prompt, revision history & restore, and unified native vector icon
   buttons across every screen.
8. **Done: Windows.** `v0.6.0`: native Windows 64-bit (`x86_64`) support
   (Credential Manager, Registry autostart, loopback single-instance lock,
   system tray, global hotkeys, Win32 paste/capture/focus, Start Menu `.lnk`
   Launcher, portable `.zip` release packaging, and Windows CI/release builds).
9. **Done: Localization (`en`, `de`) & live Launcher refresh.** `v0.7.0`:
   embedded domain-split JSON catalogs (`locales/`), OS language auto-detection
   and live switching (`Settings → General → Language`), German Launcher search
   and voice commands, and instant live refresh for newly installed apps across
   macOS, Linux, and Windows. French (`fr`) followed in `v0.8.0`.

## Open questions

- Which everyday tools come next. Reading QR codes and barcodes locally,
  without the model, is the likely next step for images.
