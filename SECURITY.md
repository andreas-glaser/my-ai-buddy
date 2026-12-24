# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub: open the repository's
**Security** tab and choose **Report a vulnerability**. Do not open a public
issue. Include the version (`my-ai-buddy --version`) or commit, how to
reproduce, and the impact. Never include real API keys, recordings, or
transcripts.

## Supported versions

Only the latest release receives security fixes.

## What the app stores

- **API keys** live in the operating system keychain (the Secret Service, such
  as GNOME Keyring, on Linux; Keychain on macOS), service `my-ai-buddy`, never
  in the configuration file.
- **Settings** are stored in `~/.config/my-ai-buddy/config.json` (Linux) or
  `~/Library/Application Support/my-ai-buddy/config.json` (macOS). The file
  holds server URLs, model names, and preferences, but no keys.
- **History** is off by default. When you turn it on, finished jobs are written
  to `history.jsonl` in `~/.local/share/my-ai-buddy/` (Linux) or
  `~/Library/Application Support/my-ai-buddy/` (macOS): what you said and the
  resulting text, Ask questions and answers, the original and polished text
  you applied, Voice Inbox captures, image requests and results, and screenshot
  file names. Pictures and screenshots get a 1280 px JPEG preview in
  `history-images/` next to it.
  These files are readable by your user only. Clear history deletes both.
- **Stats** in `stats.json` next to the history hold counts, durations, model
  names, and translation languages, never text. Reset deletes the file.
- **Voice Inbox** notes captured with the Voice Inbox hotkey or Launcher `+`
  command are stored as plain `.md` files (mode 0600, atomic writes) in
  `~/Documents/MyAIBuddy` (or a folder you choose in Settings). Original voice
  transcripts and per-note revision snapshots are kept inside hidden HTML
  comments within each note's `.md` file so edits can be restored. Deleting a
  note removes its file from disk.
- **Keys**: on Windows, a keyboard hook runs only while you hold one of the
  app's hotkeys and drops the repeats of that one key, so it does not type into
  your document. It records nothing.
- **Recordings** for dictation, Ask, Translate, Voice edit, and Voice Inbox stay in memory (the last three that
  failed or were cancelled until you retry them or quit) and are never
  written to disk. Their transcripts and the last text written into an app (for
  **Copy last text** in the tray) are kept in memory the same way.
- **Screenshots** taken with the screenshot hotkeys are saved as PNG files to
  `~/Pictures/Screenshots` (or the folder you choose) when "Save to file" is on,
  which is the default, and copied to the clipboard.
- **Read aloud audio** is played from memory. It is written to disk only when
  you choose **Save audio…**, as a WAV file where you choose.
- Logs contain states, durations, sizes, and error categories, never keys,
  text, audio, or pictures.

## What the app sends

The app contacts only the servers you configure. It has no telemetry or update
checks.

- **Speech-to-text server:** your recordings.
- **Language model server:** transcripts, selected text you polish, Ask
  questions, and the pictures you ask it to read.
- **Text-to-speech server:** the text you ask it to read aloud.
- **Voice library** (optional, for cloned voices): when you create a voice,
  the recording you made or opened for it, its transcript, and your consent.
  Nothing is recorded until you tick the consent box. The recording stays in
  memory in the app, goes first to the speech-to-text server for its
  transcript, and is then uploaded to the voice library, which stores the
  voice.
