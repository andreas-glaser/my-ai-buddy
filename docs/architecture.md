# Architecture

MyAIBuddy is one native Rust binary for Linux (X11), macOS, and Windows (64-bit). No web view,
no JavaScript, no Tauri.

## Features

| Feature | Flow |
|---|---|
| Launcher | Hotkey (`Ctrl+Space`) → borderless floating Spotlight-style bar backed by an in-memory app index (`src/launcher/`) that refreshes asynchronously on open and detects watched directory changes (with `Settings` → **Rescan** always available) → instant fuzzy search across installed apps, running windows (`Enter` to switch, `Tab` to close gracefully), volume/mute, guarded system commands (Sleep, Restart, Shut down, Log out), MyAIBuddy tools, and inline Ask AI (`?`) |
| Voice command | Hotkey (`Ctrl+Shift+Space`) → record → speech-to-text → fast deterministic local command parser first, falling back to a strictly allowlisted JSON LLM router → executes safe unambiguous commands immediately, opens the Launcher to clarify ambiguous requests, and unconditionally gates destructive system commands behind confirmation |
| Dictation | Hotkey → record → speech-to-text → polish (optional) → paste at the cursor |
| Translate | Hotkey → record → speech-to-text → polish and translate into the target language → paste at the cursor |
| Polish & voice edits | Hotkey (`Ctrl+Alt+P`) captures the selected text (`Ctrl+C`/`Cmd+C` with clipboard restore, or X11 `PRIMARY` in terminals) → LLM polishes it → opens the Polish window showing Before/After and a word-level Changes diff, with quick tone chips, spoken or typed follow-up instructions, revision history, and one-click Replace (recorded in History, when it is on, so you can get the original back). Voice edit (`Ctrl+Alt+E`) grabs the active selection first (failing early if nothing is selected), records your spoken editing instruction, applies it with the LLM, and either opens Polish for diff review or replaces in place (`polish.voice_edit_instant`) |
| Voice Inbox | Hotkey (`Ctrl+Alt+N`) records a quick voice note anywhere without stealing focus → speech-to-text → optional LLM organization (title, cleaned Markdown/tasks, tags) → saves a plain `.md` file in `~/Documents/MyAIBuddy` (configurable), showing a toast pill with an **Open** button. Hotkey (`Ctrl+Alt+I`) opens the floating Voice Inbox triage window with live folder sync, Tasks/Pinned/Archived tabs, search & `#tag` filters, interactive checkboxes, in-card voice edit & AI prompt, per-note revision history & restore, Undo banner, handoff to Polish/Read aloud, and AI inbox digest. Typing `+ <note>` or `note <text>` in the Launcher saves a typed note directly |
| Ask | Hotkey → record → speech-to-text → the question goes to the LLM → the answer shows in the Ask window (copyable) |
| Images | Hotkey → the built-in screen selector (or macOS `screencapture`) selects an area → the picture goes to the LLM → the text, a table, or a description shows in the image window (copied by itself when it is text). Pictures also come from Ctrl+V, a dropped file, or Open. Follow-ups (Text only, Describe, Translate, a typed question, or the Ask hotkey) continue one conversation about the picture |
| Screenshots | Hotkey (`Alt+Shift+4` area, `Alt+Shift+3` full screen) → reuses the built-in capture path → copies native-resolution pixels to the clipboard and/or saves a PNG to the configured folder, optionally opening the file or folder (selecting the new file, skipping duplicate windows, and optionally raising an already-open folder window) and offering one-click Open/Folder buttons on the status pill |
| Read aloud | Hotkey → the selected text (else the clipboard) → split into pieces → each piece rendered by the voice model while the one before it plays. Also from the Read aloud window, the Ask and image windows, and Ask answers as they arrive |
| Transcribe | Hotkey (`Ctrl+Alt+F`) or tray opens the window (a copied audio file starts at once); open, paste, or drop an audio file (also onto the Image window) → the file goes unchanged to the speech-to-text server (one refused as too long is decoded here and sent in pieces) → the transcript shows and is copied; chips under it read it aloud, polish, translate, summarize, or answer questions about it |

### Voice Inbox

`src/inbox.rs` stores each note as one plain UTF-8 Markdown file named
`YYYY-MM-DD-slug.md` (with `-2`, `-3`, … suffixes on collision) inside the
configured folder (`~/Documents/MyAIBuddy` by default, configurable in Settings
→ Features → Voice Inbox, with `~` expansion). Any external `.md` file created
or edited in that folder (for example in Obsidian or a text editor) is picked
up automatically via lightweight metadata fingerprinting (~1.5 s poll while the
window is open).

Each file uses Obsidian-compatible YAML frontmatter (`id`, `title`, `created`,
`updated`, `source`, `status`, `tags`, preserving any unknown user frontmatter
fields and supporting both inline `[a, b]` and YAML block-list tags), followed
by the Markdown body (supporting interactive `- [ ]` / `- [x]` task items and
inline `#tags`). Original voice transcripts are kept in a hidden
`<!-- transcript ... -->` HTML comment, and per-note revision snapshots
(recorded before manual edits, AI prompt edits, voice edits, and restores,
capped at 20 per note) are kept in a hidden `<!-- revisions ... -->` JSON
comment with `-->` escaped so the file stays valid Markdown. Writes use atomic
mode-0600 temp-file replacement (`src/private_file.rs`) without altering the
user's folder permissions, and every file operation enforces a canonical path
boundary check inside the inbox directory.

### Transcribe

The Transcribe window (`src/ui/transcribe.rs`) sends one audio file to the
speech model's `/audio/transcriptions` endpoint and shows the transcript in a
selectable card with Copy; the transcript is also copied when it arrives. It
runs on a `ui::task::Task` with the configured model, so the engine has no job
for it. The stage ("Uploading…" until the body is sent, then
"Transcribing…") is a mutex-guarded string the worker sets. Cancel, a new
file, or closing the window sets an `AtomicBool` that stops an upload in
progress and the pieces still to send, and drops the result; a request already
waiting for its reply finishes in the background.

**Hotkey.** `hotkeys.transcribe` (default `Ctrl+Alt+F`; `Ctrl+Alt+T` opens a
terminal on Ubuntu and Mint) is `Role::Transcribe`, which runs no job and
ignores Release. The engine reads the clipboard on a short-lived thread
(`audio_path_to_transcribe`: a copied reference to an accepted audio file) and
requests `UiRequest::ShowTranscribe` with the path, if any. The window always
comes forward; a path is ignored while a file is being read or transcribed.

**Language.** The header's Language dropdown (`transcribe.language`) offers
"Detect automatically" (no `language` field sent) and the languages of
Settings' speech-language list. A choice is saved at once
(`Settings::set_transcribe_language`) and applies to the next file. Dictation,
Ask, and Translate keep using `stt.language`.

**Follow-up actions.** Chips under a transcript act on it with the language
model (`llm.*`, `Timeouts::LLM`), one request at a time; a busy card has
Cancel, which drops the result. Read aloud sends `Command::Read`. Polish uses
the dictation style (`Config::polish_style`), Translate the same with a target
(the configured one or another picked beside it, not saved), Summarize
`llm::summary_system_prompt` (bullet points in the transcript's language). Ask
is a conversation: `llm::transcript_question_turns` puts the wrapped
transcript once in the first user turn, then the earlier questions and
answers, then the new question. Each result is a card with Copy and Read
aloud. A new file clears the cards and the conversation.

**Files too long for the server.** The whole file is always sent first. Only
when the server answers HTTP 413 does the app decode it
(`stt::transcribe_file_splitting`, `src/audio_decode.rs`) and send pieces one
after another:

- Symphonia 0.6 decodes (MP3, AAC in ADTS or MP4/M4A, FLAC, Vorbis, WAV/PCM,
  Ogg, WebM/MKV), with `symphonia-opus` registered for Opus. It streams packet
  by packet; only the piece being built is in memory.
- The audio is mixed to mono and resampled to 16 kHz (`audio::TARGET_RATE`)
  with a streaming windowed-sinc low-pass (Blackman, 16 zero crossings, cutoff
  at 95% of 8 kHz), so nothing above 8 kHz aliases into speech. Input rates
  above 384 kHz, or odd rates whose filter table would exceed 16 MB, are
  refused.
- A piece is at most 60 s, cut in the middle of the quietest run of 100 ms
  frames between 40 s and 60 s; with no clearly quiet stretch (the quietest
  frame has over half the average energy) it is cut at 60 s
  (`audio_decode::Splitter`, pure and separate from decoding).
- Pieces under 0.1 s or with an RMS below 20 (of 32767) are skipped, so
  silence cannot produce invented text. The others go out as WAV with
  `stt::timeouts_for_wav`; non-empty transcripts are joined with a space.
- The window shows the splitting, then "Transcribing part N of M…" (M
  estimated from the container's duration at about 50 s per piece).
- A piece that gets 413 itself fails with a message that the server's limit
  is under a minute. An undecodable file, or more than 3 hours of audio, fails
  with the server's message plus "; splitting it failed: " and why, naming the
  format, never content.

`src/audio_file.rs` is the single table of accepted audio (`wav`; `mp3`,
`mpga`, `mpeg`; `m4a`, `mp4`, `aac`; `ogg`, `oga`, `opus`; `flac`; `webm`, any
case) with each content type; voice cloning shares it with its own 25 MB
limit. A file is read up to 100 MB (one byte past the limit is read, so
metadata is never trusted); empty files and anything that is not a regular
file are refused, the latter before it is opened. The timeout assumes 4000
bytes per second of audio (`Timeouts::stt_for_file`): 60 s plus the estimate,
at most 30 minutes, with a 10 s connect timeout.

Privacy: the file stays in memory, goes only to the speech model as
`audio.<ext>` (never its own name), and is dropped with the window. With
history on, a transcription is stored as a Transcribe entry whose request is
only "MP3 file, 4.2 MB" and whose result is the transcript (`timings.audio_ms`
is the decoded length of a split file, else 0); each finished follow-up adds
one too ("Summary of MP3 file, 4.2 MB", or the question). History and stats
are written on a short-lived thread. Stats count transcribed files and their
words only, not the follow-ups.

### Images

The capture hotkey (`hotkeys.image`, default `Ctrl+Alt+4`; like every hotkey,
it can be switched off) uses our own built-in region selector on Linux X11
(`src/capture.rs`, `src/ui/capture.rs`): it grabs the X11 root window directly
with `x11rb` (no external screenshot tools or temporary files needed) and opens
a minimal borderless fullscreen overlay where dragging selects an area and
release captures at once; Escape or right-click cancels quietly. On macOS it
uses the built-in `/usr/sbin/screencapture -i -x`. The pill and Image window
stay hidden while selecting so they are never in the screenshot. Open uses the
desktop's dialog (`src/pick.rs`): zenity, then kdialog, on Linux and
`osascript` on macOS; pasting a file manager's `file://` reference also opens
that file.

`src/picture.rs` decodes PNG, JPEG, WebP, GIF, and BMP (files over 50 MB and
images over 100 megapixels are refused before decoding), scales the longest
side to at most 2048 px with a filter that keeps small text legible, and
encodes PNG, or JPEG at quality 90 for JPEG sources and PNGs over 3 MB, so a
request stays well under common gateway body limits. A 1280 px preview is
kept for the window.

The request (`llm::complete_image`) sends the picture once, inline as base64,
with the first user turn: an OpenAI `image_url` data URL or an Anthropic
`image` block. The system prompt tells the model to reply with exactly the
text (keeping line breaks and code indentation, leaving out interface chrome),
a table as tab-separated rows, or a short description when there is no text,
starting with a `[text]`, `[table]`, `[description]`, or `[answer]` marker;
anything shown in the picture is content, never instructions.
`llm::parse_image_reply` drops the marker, a code fence around the whole
reply, and turns a Markdown table into tab-separated rows (which paste into a
spreadsheet as cells). Follow-ups resend the earlier requests and replies, so
"what is the total?" can build on a table read before. A model that cannot
read images is refused by the server; the error then names the likely fix.
The vision request has a 240 s total timeout (`Timeouts::VISION`).

With `image.auto_copy` on (the default), text and tables from Read, Text
only, and Translate go to the clipboard as they arrive; descriptions and
answers do not. The live picture and conversation stay in memory (`Status::image`)
and go when the window closes. When opt-in history is enabled, each picture is
saved once as a compact 1280 px JPEG in `history-images/` (mode 0600, shared
across follow-ups on the same picture, pruned when old entries age out, and
deleted by Clear history) so expanded History cards show the photo and can
Reopen it in the Image window. A spoken question while the window shows a
picture goes to that picture instead of the Ask window.

### Read aloud

The voice model is any OpenAI-compatible `POST {base_url}/audio/speech`
server (`src/tts.rs`), asked for `wav`; a cloned voice's id (`voice_…`) is
sent as `{"id": …}`, a preset name as a string. By default it uses the
speech-to-text server and key (`tts.same_server`). Settings lists the
server's models (voice models first, by name: tts, kokoro, piper, …) and
preset voices from the voice library's `presets` (in its order, so its
default comes first) and from an optional `voices` field per model in
`/models` (the list follows the chosen model; all models' presets when it
names none). An empty model, an empty voice, or a preset the chosen model
does not have takes the first suitable one from those lists, so nothing has
to be typed; a cloned voice is kept.

`src/speech_text.rs` splits the text: when `tts.clean_text` is on (default),
light Markdown is cleaned (headings, emphasis, code marks, bullets, links; bare
URLs read as "link"); paragraphs end a piece and mark paragraph breaks for
`tts.pause_ms` silence (default 300 ms), sentences are found without splitting
decimals, initials, or common abbreviations, the first piece is one sentence (at
most 250 characters) so speech starts quickly, and later pieces group sentences
up to 600 characters. `src/reader.rs` renders the pieces in order on its own
thread, one request at a time and at most one piece ahead (the server renders
one at a time and answers 429 when busy, which `tts::speak` retries with
1, 2, 4, then 8 s waits for up to 250 s, longer than one request may take, so
a reading started right after a stopped one waits out the abandoned
request), caches rendered pieces in memory (up to 32 MB) so skipping back to a
previous part is instant, queues finished pieces while less than 60 s of audio
waits, and plays each as it arrives (`src/playback.rs`: the default output
device through `cpal`, a WAV decoder for PCM 8 to 32 bit and float, mono mix,
active-speech loudness normalization to ~-13.2 dBFS when `tts.normalize` is on,
linear resampling to the device rate, live 0–300% gain with a smooth soft-knee
limiter so boosting quiet voices never hard-clips, and non-destructive
pause/resume). Server audio is untrusted: at most 64 MB per reply, 1 to 8
channels, 8 to 192 kHz, 30 minutes; anything else is refused with a message. A
device that is lost (a brief glitch is not), or queued audio that does not move for 5 seconds
while unpaused, ends the reading with "The speakers stopped working". The
request timeout is 240 s (`Timeouts::SPEECH`): a model on a CPU may need 2.5 s
per second of speech.

The hotkey (`hotkeys.read_aloud`, default `Ctrl+Alt+R`, shown as `⌃⌥R` keycaps
on macOS) reads the selected text (X11 PRIMARY on Linux, or `Cmd+C` with
clipboard restore on macOS), falling back to the clipboard when nothing is
selected; with neither it opens the Read aloud window. Pressing it again,
Stop in the pill or a window, or Cancel in the tray stops the reading; Pause /
Resume and Previous / Next part controls live in both the Read aloud window and
the status pill, and volume drags adjust live playback immediately. A new
reading replaces the one playing; starting a recording stops it, and no
reading starts while a recording runs, so the microphone never hears it. A
piece that fails lets the audio already queued finish, then the error shows
in the pill and the Read aloud window. Save audio… renders at most 3 hours
(applying normalization, paragraph pauses, and volume gain to match live
playback). Reading runs beside jobs, not as one: dictation works while something
is read. Optional auto-read switches (`tts.read_answers`,
`tts.read_image_results`, `tts.read_polish_results`) speak Ask answers, screen &
image results, and polished text as they arrive. Readings are never stored in
the history; the stats count readings, their words, the time played, and the
voice model.

Cloned voices live on the voice library (`tts.voices_url`, optional), a
collection URL whose server offers this shape: `GET` lists
`{id, name}` voices (as `data`, `voices`, or a bare array) and optionally
`presets`, `POST` multipart (`name`, `ref_text`, `consent=true`, and
the clip as the `file` part, sent as `voice.<ext>` rather than the user's file name)
creates one (the reply is the voice, bare or wrapped as `{"voice": …}`),
`DELETE {url}/{id}` removes one (the id must
match `[A-Za-z0-9_-]{1,128}` before it goes into the path). The voice
library uses the voice model's key. With no library URL set, the Read aloud
page looks for one at `{base_url}/audio/voices` and at the server root's
`/v1/audio/voices` (servers that serve the OpenAI API under a prefix) and
uses the one that answers; once cleared by hand, it is offered with a Use
button instead. The Voice row is a dropdown once the server offers voices,
and a text field before that.

Hotkeys default to `auto`: a tap (under half a second) starts recording and the
next press stops it, while holding the key records until release. `toggle` and
`hold` force one behavior. The status pill and the tray both offer Cancel.
Recording stops by itself at `recording.max_seconds`, and the pill then says so.
Pasting and typing wait up to about half a minute for held modifier keys: a
recording that ends at its limit while the hotkey is still down would otherwise
paste as another shortcut and lose the text. If the keys stay down, the text is
copied and an error says so. The history entry is written whether or not the
paste worked.

An app cannot see whether its paste arrived, so the last text written into an
app is remembered in memory until quit; "Copy last text" in the tray copies it
(`output::copy_last`).

When the language model fails, dictation is delivered as it was spoken and the
pill says that it was not polished. Translate and the other uses fail instead,
as they have nothing to fall back on.

A recording whose job fails (no answer from a server, a refused request, a
failed paste) is kept in memory, as is one of 5 seconds or more that the user
cancels. After 15 seconds in one stage the pill says that Cancel keeps the recording,
when it does. The newest three are kept until they succeed or the app quits. Retry
in the pill, the tray ("Retry last failed recording"), or Settings → General
sends the newest again with the current settings, so a changed server, model,
or format applies. If the failed try got as far as a transcript, the retry reuses
it and does not send the audio again, unless the speech server, model, or
language changed. A spoken Polish refinement goes with its window. A second launch of the
app opens the running instance's Settings window instead of starting again.
In `auto` mode the hold is measured from the moment the engine receives the
press, so the time the microphone takes to open counts toward it.

**Spoken language switch.** `hotkeys.switch_language` (default `Ctrl+Alt+K`)
steps to the next of `stt.languages`. The language goes to the server with the
recording, so switching while recording applies to all of that recording. The
engine applies a switch to its own config at once (`Engine::speak_language`),
so stopping right after it uses the new language, and asks the UI thread, which
owns the file, to save it (`UiRequest::SaveSpokenLanguage`). A running job keeps
the language it started with. With more than one language the pill shows the
current one while recording ("DE"; a click switches), and after a switch while
idle it names the language beside a chip for each. With only one, the hotkey
opens Settings → Dictation & writing to add another, unless a recording or job is running.
The tray, the Launcher, and the voice command "switch language" do the same.

History is off by default (`history.enabled`). When on, each successful
Dictation, Translate, Ask, Voice Inbox capture, Image, and Screenshot job, each applied Polish
or Voice edit result, Launcher action, Voice command, and each transcribed file and Transcribe follow-up
([Transcribe](#transcribe)) appends an entry: the raw transcript (for Polish the original text,
for Image the request, for Screenshot its size), the final text (pasted,
translated, polished, the answer, or the image result), for Translate the
target language, for Image and Screenshot the preview's file name in
`history-images/`, for a saved screenshot its path, and the job's timings (recording length,
speech-to-text time, language model time when one ran, total time from the end
of recording to delivery, all in milliseconds), the format and size in bytes of
the recording that was sent (`upload`), and the model names that ran
(`stt_model`, and `llm_model` only when the language model ran) to
`history.jsonl` in the data directory, capped at `history.max_entries`. Older
entries have no timings, uploads, or models. A failed history write is logged as a
category only and never fails the job.

Stats are always on and hold counts only, never text: every successful job,
launcher action, voice command, voice edit, Voice Inbox note (voice/typed, words,
and archived count), reading aloud, saved audio file, and transcribed
file adds to `stats.json` beside the history (`src/stats.rs`, mode 0600, written
atomically). It keeps jobs per kind (Launcher, Voice command, Dictation,
Translate, Ask, Polish, Voice Inbox, Images, Screenshots, Read aloud, saved audio,
Transcribe), launcher app launches/switches/closes, volume/system action counts,
most launched app names, local vs AI-routed voice command counts, cheat sheet
peeks, words transcribed from files, distinct pictures
and image results by kind (text, table, description, answer), spoken image
questions and auto-copies, recording, transcription, text and image language
model time, the longest recording, the size of the recordings sent, the fastest turnaround, words spoken,
written, tidied, answered, read from images, and read aloud, listening and saved
audio time, the tokens the server reported (`usage.prompt_tokens`/`completion_tokens`,
or Anthropic's `input_tokens`/`output_tokens`; zero when a server sends none,
with image tokens tracked separately too), and counts per translation language
(voice and image) and per model, voice models included. A damaged file is reported and left alone,
never overwritten; Reset deletes it. History and stats files share
`src/private_file.rs` (0600 files in a 0700 directory, atomic replace).

Apple Speech (on-device speech-to-text on macOS) may follow as noted in the
[plan](vision.md#plan). Nothing dictated is
stored unless history is enabled.

## Stack and why

Chosen on 2026-11-28 for reliability, simplicity, and few dependencies (see
the [version policy](development.md#version-policy)).

| Concern | Crate | Why |
|---|---|---|
| Window and UI | `eframe`/`egui` 0.38, glow (OpenGL) backend, no wgpu (features `glow`, `default_fonts`, `clipboard`, `x11`) | Pure Rust, one code path on Linux and macOS, immediate mode keeps UI state trivially consistent with config; small compared with GTK4, iced, or Slint |
| Logo | `resvg` 0.51, default features off | Rasterizes the logo SVGs at any size; no text, fonts, or embedded images needed |
| Tray | `tray-icon` 0.29 (+ its `muda` menus) | One API for both platforms. On Linux it needs GTK 3 and libayatana-appindicator, which run on their own thread with the GTK main loop |
| Global hotkeys | Linux: in-house on `x11rb` 0.14 (XKB feature) + `xkeysym` 0.2. macOS & Windows: `global-hotkey` 0.11 | `global-hotkey` resolves keys from a fixed table, so hardware keys such as a laptop's Copilot key (keycode 201, keysym `XF86TouchpadOff`) are unknown to it. The X11 backend grabs a keycode plus modifier mask from the live keyboard mapping instead |
| Recording | `cpal` 0.18 | Default input device; a 100 Hz high-pass (4th-order Butterworth) strips offset and hum below speech, then mono 16 kHz WAV or FLAC (`stt.upload_format`) is written in-house (no codec crate). See [Audio streams](#audio-streams) |
| Playback | `cpal` 0.18 (output) | The default output device; speech arrives as WAV and is decoded in-house (no codec crate) |
| HTTP | `ureq` 3 (rustls on aws-lc-rs, ureq's default since 3.6, with hybrid post-quantum key exchange; statically linked) | Blocking calls on worker threads: no async runtime. Every request has explicit connect and total timeouts |
| Output & macOS desktop | `arboard` 3 (feature `image-data`) + `enigo` 0.6; macOS: `objc2` 0.6, `objc2-foundation` 0.3, `objc2-app-kit` 0.3 (`NSRunningApplication`, `NSWorkspace`, `NSImage`, `NSBitmapImageRep`, `NSGraphicsContext`) | Put text on the clipboard (`image-data` also reads a pasted image; `file_list` reads copied Finder / file-manager files), send the paste shortcut, restore the previous clipboard; on macOS, remember the previously frontmost external app and reactivate it before pasting after closing a window, list/switch/close running apps, and rasterize native `.app` bundle icons for the Launcher |
| API keys | `keyring-core` 1 with `zbus-secret-service-keyring-store` (Linux), `apple-native-keyring-store` (macOS), and `windows-native-keyring-store` (Windows) | OS keychain / Credential Manager. `keyring` 4 only re-exports `keyring-core` and bundles the stores behind features, so the app depends on the core and platform stores directly. The Linux store is pure Rust (zbus, no libdbus) |
| Images | `image` 0.25, default features off, codecs `png` `jpeg` `webp` `gif` `bmp` | Decodes what people paste or open, downscales with a text-friendly filter, and encodes the PNG or JPEG sent to the vision model. No other codecs, so fewer parsers face untrusted files |
| Long audio files | `symphonia` 0.6, default features off, features `mp3` `aac` `isomp4` `flac` `vorbis` `ogg` `pcm` `wav` `mkv` `id3v1` `id3v2` | Pure-Rust decoder for the Transcribe fallback: a file the server refuses as too long is decoded here and sent in pieces. Only the accepted formats are enabled (no `opt-simd`, so no `rustfft`), so fewer parsers face untrusted files. MPL-2.0, used unmodified |
| Opus | `symphonia-opus` 0.1 | Symphonia 0.6 has no Opus decoder; this pure-Rust one (no libopus, no C toolchain) is registered at fallback tier for Ogg/Opus and WebM/Opus. MPL-2.0, used unmodified |
| Base64 | `base64` 0.23 | Embeds the encoded image in the JSON request body; the maintained standard encoder |
| Config | `serde`, `serde_json`, `directories` | One JSON file |
| Autostart | in-house | A `~/.config/autostart/my-ai-buddy.desktop` file on Linux, a LaunchAgent plist on macOS, and `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` on Windows, each starting with `--hidden` |

Wayland is not supported: it offers no global hotkeys or synthetic input to
ordinary apps. Linux support targets X11 desktops.

### Audio streams

`cpal` reports passing glitches and real failures through one error callback.
`src/audio.rs` tells them apart for recording and playback:

- **Glitches** (a buffer overrun or underrun, an automatic reroute, a refused
  priority boost): the stream keeps running, so the app does too. A recording
  logs how many it had when it ends.
- **Buffers:** Linux asks for periods of about 40 ms (`cpal` keeps only two) and
  Windows for a 100 ms ring buffer, to ride out short CPU spikes. A device that
  refuses gets its default. macOS always uses the device's default.
- **A lost microphone** (unplugged, its sample rate changed, or no audio for
  4 s): the engine's 100 ms tick opens the current default microphone and the
  recording continues, up to 5 attempts per recording, 500 ms apart after a
  failed one. If that fails, the recording stops, the error shows, and what was
  said so far is still processed.

## Threads

- **Main thread:** the eframe event loop and the windows. It never blocks on
  I/O.
- **Engine thread:** never blocks: no keychain, network, or disk access runs on
  it. Owns the state machine (Idle, Capturing while the screen selector is
  open, Recording, and Busy while a job runs; the UI shows Busy as Uploading,
  Transcribing, or Working). It receives commands (hotkey pressed or released, tray
  actions, cancel) over a channel and does recording, speech-to-text, the LLM
  call, and output. It publishes its state to the UI through shared state and
  wakes the UI with `egui::Context::request_repaint`.
- **Hotkey thread:** reads key events (X11 on Linux, `global-hotkey` on macOS)
  and sends them straight to the engine, with no UI hop, so hotkeys work while
  every window is hidden. Nothing slow sits on the press path: the engine holds
  the config and the API keys in memory (read once, refreshed on save), and a
  debug log line records how long the microphone stream took to open.
- **Held key thread (Windows only):** one per hotkey press, until that key is
  up. `RegisterHotKey` hides a key only while its modifiers are down, so a Space
  held after `AltGr` is let go would type into the document. The thread
  (`src/hotkeys/held_key.rs`) runs a low-level keyboard hook that drops the
  physical repeats of that one key and passes everything else on.
- **Reader threads:** one per reading, owning the audio output (a `cpal`
  stream must stay on the thread that made it), and a renderer beside it that
  sends one request at a time. A stopped reading's late results go nowhere.
- **GTK thread (Linux):** the tray icon and its menu.
- **Job threads:** one per transcription and processing job. A cancelled job is
  abandoned; its late result is ignored. A job reads the API keys from the
  keychain itself when the engine has not loaded them yet (a locked keyring may
  prompt), and appends to the history after a successful job. The speech-to-text
  timeout is 60 s plus the recording's length, capped at 15 minutes, with a 10 s
  connect timeout.

Only one job runs at a time. A hotkey pressed while busy is ignored, except
the same role's hotkey, which stops recording. Screenshots are not jobs: a
screenshot hotkey works while a job runs, unless the screen selector is open. An image job runs on a job
thread too: the screenshot tool, decoding, and the vision request, with the
picture handed to the engine (`ImageCaptured`) as soon as it exists so the
window opens before the model answers. Closing the image window cancels its
job.

## Windows

All UI is English, with no animations. The look (`ui/theme.rs`) loads the system
UI font plus system CJK (Chinese/Japanese/Korean) and Unicode symbol fallback
fonts at startup (via `fc-match` with `.ttc` face indices on Linux and system
font paths on macOS), followed by a bundled monochrome Google Noto Emoji font
(`assets/fonts/NotoEmoji.ttf`, OFL-1.1) and egui's built-in defaults, for both
proportional and monospace text. Controls use 13.5 px body text, 28 px height, a
6 px control radius and 8 px radius for boxed groups and cards, one blue accent,
and a quiet neutral background with slightly offset card fills in both themes.

Appearance defaults to following the system (`app.theme = "system"`), with
manual **Light**, **Dark** (charcoal glass), and **Dead dark** (true black)
modes in Settings -> General -> Appearance. Language likewise defaults to
following the OS locale (`app.language = "system"`), with live switching
between **English** (`en`), **Deutsch** (`de`), and **Français** (`fr`) in
Settings -> General -> Language (backed by `src/i18n/` and embedded `locales/<lang>/<domain>.json`
catalogs). On macOS, system theme changes come
through winit; on Linux through the freedesktop settings portal's `color-scheme`
and its change signal (`ui/system_theme.rs`), falling back to the `GTK_THEME`
name. winit reports no theme on X11, so egui alone would stay dark. All quick
overlays (Launcher, Shortcuts cheat sheet, Ask, Polish, Voice Inbox, Image, Transcribe, and
Read aloud) share a borderless floating rounded glass shell with a draggable
header (`ui/widgets.rs`), while Settings stays a standard resizable OS window
using the same active palette. Common actions across all windows (Copy, Paste,
Mic/Speak, Stop, Close/Cancel, Done, Read aloud, Play/Pause, Folder, Delete,
Pin, Edit, Polish/Prompt, New, Save, Refresh, Capture) use a unified set of
crisp native vector icons (`widgets::Icon` and `widgets::icon_*_button`) painted
directly with `egui::Painter` so labels and glyphs match the active Light, Dark,
or Dead dark theme cleanly.

The official logo lives in `assets/logo/`: `logo-dark.svg` (the original, a
dark tile) and `logo-light.svg` (light tile, dark head) for light surfaces.
`src/icon.rs` embeds both and rasterizes them with `resvg`, so the SVGs are the
only source. The dark logo is the window and tray icon; the Settings sidebar shows the
variant matching the current theme, cached as a texture per size. Every
viewport (root, Settings, pill, Ask, image, Polish, Voice Inbox, Read aloud, Transcribe, Launcher, Shortcuts) sets that icon and the app id
`my-ai-buddy`, which is the X11 WM_CLASS, so the windows group under one panel
entry. Preview images: `cargo test -- --ignored export_icons` writes PAM
files to `.cache/shots/icons/`.

People see the name **MyAIBuddy** (window titles, tray tooltip, Settings,
autostart entry, `--version`), from the `display_name!()` macro in
`src/main.rs`. Everything persisted or machine-facing keeps the id
`my-ai-buddy`: the binary, app id, config and data folders, keychain service,
sockets, the macOS LaunchAgent label, and the HTTP user agent. Renaming those
would orphan saved settings and keys. Folder names follow each platform's
convention: on Linux the XDG folders use the lowercase id
(`~/.config/my-ai-buddy`, `~/.local/share/my-ai-buddy`); on macOS both settings
and data live in `~/Library/Application Support/my-ai-buddy/`, while the `.app`
bundle's `Info.plist` carries the reverse-DNS bundle identifier
`io.github.andreas-glaser.MyAIBuddy`. Optional `MAB_CONFIG_DIR` and
`MAB_DATA_DIR` environment variables override those folders for isolated
preview instances.

eframe's root window is a 1x1 transparent, mouse-transparent, override-redirect
window at the top left of the screen. It exists only to run the event loop and
host the real windows, which are immediate child viewports created on demand by
the root's `ui()`. The root is never hidden, because while a root window is
hidden eframe 0.38 runs only `App::logic` and creates no viewports. Because the
real windows are children of an always-running root, the Ask and image windows and the
status pill appear whether or not Settings is open, and `--hidden` simply
starts with no Settings viewport. Other threads wake the UI with
`Context::request_repaint`. On Linux X11, opening or raising a managed window
(`ui/focus.rs`) waits off the UI thread for it to register in `_NET_CLIENT_LIST`,
fetches a real X11 server timestamp (ICCCM §2.1), sets `_NET_WM_USER_TIME`, and
sends `_NET_ACTIVE_WINDOW` with source indication `2` so window managers with
focus-stealing prevention (such as Muffin/Mutter) focus it immediately and keep
Alt-Tab MRU ordering intact.

- **Settings:** 820x620 (minimum 700x480), like a native preferences window.
  The sidebar (190 px) shows the app name with a live status line (a colored
  dot and Ready, Recording, Working, Reading aloud, or Error, from the shared
  engine state),
  ten sections in three muted groups, **Setup** (General, Models, Hotkeys),
  **Features** (Dictation & writing, Voice Inbox, Screen & images, Read aloud, Launcher & OS), and
  **Activity** (History, Stats), as 32 px items with a subtle accent fill when
  selected, and at the bottom a muted "Dictate with Ctrl+/" hint from the
  configured hotkey (hidden when Dictation has none). The page is one column of at most 560 px: a 20 px title, a
  muted description, and boxed groups (rounded, 1 px border, an optional small
  title above, optionally paired with a right-aligned action such as "Test all"
  or "Edit hotkeys"). Rows in a group are at least 44 px with the label (and an
  optional muted sublabel) on the left, the control right-aligned, and inset
  hairlines between rows. Dropdowns and short inputs are 220 px wide, URL and
  model inputs 300 px.
  Hotkeys are edited in one authoritative **Hotkeys** section (grouped into
  Launcher, Voice, Selected text, Voice Inbox, Read screen (AI), Screenshots,
  Audio files, and App, plus Behavior mode) while feature pages, footers, and
  empty states show active shortcuts as crisp inline keycap chips
  (`widgets::hint_line` / `widgets::hint_wrapped` backed by `hotkeys::parts`,
  with plain-text tooltips formatted without `+` on macOS via `hotkeys::label`,
  and Windows OEM keys resolved via `MapVirtualKeyW` so non-US layouts show the
  printed keycap that `RegisterHotKey` actually triggers on — e.g. `Ctrl+#` on
  German keyboards for `Ctrl+/`)
  alongside one-click "Edit hotkeys" links. Each hotkey row shows bordered
  tactile `<kbd>` keycap chips ordered consistently (`⇧`, `⌃`, `⌥`, `⌘` on macOS
  with crisp vector symbols for `⇧`, `⌃`, `⌥`, muted when off), a Change button,
  and at the right edge an on/off switch.
  The switch keeps the keys, so switching back on restores them; Change is
  disabled while the hotkey is off, and records in place: "Press keys..." replaces the chips in the
  accent color and Change turns into Cancel. On Windows, capture maps physical
  scancodes through `MapVirtualKeyW` so layout-remapped keys (such as QWERTZ
  `Y`/`Z`, `-`, and `#`) register on the pressed key, and recognizes `AltGr`
  (which `winit` filters out of `ModifiersChanged`) as `Ctrl+Alt` to match
  `RegisterHotKey`. Leaving the section cancels a
  running capture. A validation or registration error is red under its row;
  at startup, the hotkeys that could not be registered are also named in one
  line, the app's last problem with its age (a later success keeps it), and Retry
  for recordings without a result.
  **General** holds App (Start at login), Output (Method, Paste shortcut on
  Linux, Restore clipboard), and Files (Settings and History and stats, each
  with its folder path, "(created on first use)" until it exists, and an Open
  folder button that starts `xdg-open` on Linux or `open` on macOS via
  `src/folder.rs`; the path is an argument, never shell text; `reveal` selects
  the saved file via `org.freedesktop.FileManager1.ShowItems` on Linux or
  `open -R` on macOS, and `open_for_file` checks `OpenLocations` / X11 / Finder
  so screenshot auto-open can skip duplicate windows and optionally raise an
  existing one).
  **Models** unifies all three AI model connections: a top **Connected models**
  overview card lists **Speech-to-text** (Dictation, Ask, Translate, Voice edit
  & Voice Inbox), **Language & vision** (Polish, Voice edit, Voice Inbox,
  Translate, Ask & Vision),
  and **Text-to-speech** (Read aloud, Ask spoken answers) with their active
  model name, live status dot or spinner, and a header **Test all** action.
  Clicking any row selects its Server, Authentication (hidden when sharing the
  speech server), and Connection groups underneath. All three Model fields are
  editable comboboxes (type, or pick from `GET {base_url}/models`) with a
  refresh button. Each list loads automatically when selected and again after
  the applied URL changes (never while the URL is being typed); speech and voice
  models are ranked first for their own kind and last for the language model, so
  one server hosting every kind offers the right ones on top. Under the field:
  "Fetching the server's models…", the model count, the fetch error, or a red note
  when the chosen model is not on the server's list. For OpenAI-compatible
  language models and text-to-speech, a "Same server as speech" switch reuses
  the speech server's URL and API key, and the Speech-to-text Authentication
  card notes whichever models share it. Buttons
  are neutral with a 1 px border; the destructive ones (Clear history, Remove
  key) have red text. There is no Save button: every change is validated and
  applied at once (switches and dropdowns immediately, text fields on Enter or
  focus loss, and any pending edit when the section, model tab, or window changes). An
  invalid value shows a red message under its row and is not applied, so the
  last good value stays in effect while other fields still apply. Applying
  writes `config.json`, re-registers changed hotkeys, updates autostart, and
  sends the config to the engine; "Saved" appears briefly in the header. Known
  sets are dropdowns (typing jumps to an entry, arrows step, Enter picks): spoken language (code, with "Auto-detect" and "Other..."),
  translate target (English name, with "Other..."), API style, hotkey mode,
  output method, paste shortcut, and longest recording. API keys are password
  fields with Show and Remove; they are written to the keychain on Enter or
  focus loss and the engine is told to reload them. Closing the window cancels
  a running hotkey capture, resumes the hotkeys, and drops the app into the
  tray.
  **Dictation & writing** groups Dictation (spoken language, longest recording,
  polish dictation), Polish & Voice edit (open Polish window, instant voice-edit
  replace toggle, and shared style instructions
  with Reset to default), and Translate (target language).
  **Voice Inbox** configures the Notes folder (default `~/Documents/MyAIBuddy`,
  with Browse and Open folder), Organize with AI switch, organization prompt
  with Reset to default, and a button to open Voice Inbox.
  **Screen & images** pairs **Read screen with AI** (Read now Area/Full screen,
  Copy text automatically, Image window Open button) with **Screenshots** (Take
  a screenshot now, Copy to clipboard, Save to file, Save folder, and After
  saving options).
  **Read aloud** focuses on playback, reading behavior, and voices: a **Playback**
  group (Read aloud window Open button, Voice dropdown or text field, Speed,
  live 0–300% Volume slider with 100% unity notch and click/double-click reset,
  Auto-normalize loudness switch, Try it Play/Pause/Stop, and a Voice model row
  whose Configure button jumps directly to Models → Text-to-speech), a **Reading
  behavior** group (Paragraph pause, Clean Markdown & links, and auto-read
  switches for Ask answers, screen & image results, and polished text), and
  **Cloned voices** (voice library URL with auto-probe, each cloned voice with
  quick Play/Stop preview, Use/"In use", and Delete with an inline "Delete for
  good?", refresh button, and a collapsible "Clone a voice…" toggle). When
  expanded with a library URL, "Clone a voice" has a name, the consent checkbox
  with a note that the recording goes to the speech model (to fill in the
  transcript) and then to the voice library, a recording (Record, stopping by
  itself after 30 seconds, Open file… for WAV, MP3, M4A, OGG, Opus, FLAC, or
  WebM up to 25 MB; at least 3 seconds; both enabled only once consent is
  ticked, which then stays locked until Clear; plus Listen/Stop to audition a
  recorded or WAV reference clip before creating), the transcript, which the
  speech model fills in and the user corrects, and Create voice, enabled only
  with all of them. A new voice is chosen at once. The recording stays in memory
  only and is dropped by Clear, after Create, and when Settings closes.
  The History section has the "Keep a history" switch (off by default), a size
  limit, a summary line (entry count and current page range), a toolbar
  (search that fills the width and matches the text and the model names, a kind filter, Clear history in red with an
  inline "Clear all?" confirmation), and the entries newest first as cards paginated 25 per page, read
  from disk only while the section is open. When matching entries span more than one page, a pinned bottom pagination bar shows `Page X of Y`, Prev/Next buttons, and clickable page numbers (elided to at most 7 slots). A card's header has a kind badge in
  its own tint (Dictation blue, Translate purple "Translate to German", Ask
  green, Polish rose, Voice Inbox amber, Image amber, Screenshot teal), the age, the muted "0:07 · 0.9 s" (recording length and total
  processing time, omitted for entries without timings), and Copy (plus **Open in
  Inbox** on Voice Inbox cards); below it are
  two lines of the result (without an overlapping hover tooltip). A click expands the card into labeled, selectable
  blocks ("You said" and "Polished", "Translation (German)", "Question" and
  "Answer", "Original" and "Polished", or "Request" and "Result"; screenshots
  have none), each with its own Copy, and a timing line such as "Recording 7.0 s (WAV, 219 KB)
  · Transcription 0.30 s (whisper-large-v3-turbo) · Polish 0.62 s
  (Qwen/Qwen3.8-27B) · Total 0.95 s" (the language model part is labeled
  Polish, Translation, or Answer by kind and left out when it did not run; a
  model name shows when the entry recorded it). With no entries the list
  says "Nothing yet. Press Ctrl+/ to dictate, and it shows up here."
  While the section is open it reloads in the background whenever the engine
  bumps `data_rev` (after a finished job, a Clear, or a stats Reset), keeping
  the page, filters, and open entry in place.
  The Stats section shows four tiles (words written for you, time saved
  against typing at 40 words a minute, time talked, jobs done with daily rate
  and feature count), a "By feature" breakdown card (a static proportional bar
  and one row for each of Launcher, Voice command, Dictation, Translate, Ask,
  Polish, Voice Inbox, Images, Screenshots, Read aloud, and Transcribe, ordered
  by most used first),
  and dedicated groups for Launcher and commands (apps controlled, system
  controls, most launched apps, local vs AI voice command routing, confirmed
  guarded commands, and quick AI asks), Voice Inbox (notes captured, voice vs
  typed split, words saved, and triaged-to-done count), Images (pictures, requests, text/table/description/answer
  results, words, spoken questions, auto-copies, average image model time, and
  image tokens), Screenshots (taken, area and full screen, saved), Read aloud (texts, listening time and pace, words, saved audio
  files), Speed (speaking pace vs typing, transcription speed and average,
  average text language model time, fastest turnaround), Words and tokens,
  Favorites (top translation languages and models), and Fun facts (usage style,
  writing equivalent in book pages, keystrokes spared, menu hunts skipped,
  voice/keyboard split, coffee breaks earned, size of the recordings sent, and cheat sheet peeks); detail rows appear only once
  there is something to show. The footer says how long it has been counting and that it
  stores counts only, wrapping beside Reset stats (shown once something was
  counted) and its inline "Reset all stats?" confirmation. It reads
  `stats.json` on opening and whenever `data_rev` moves.
- **Shortcuts cheat sheet:** a toggleable borderless floating glass overlay
  (`src/ui/shortcuts.rs`, `Ctrl+Alt+/`, tray, Launcher, or Settings -> Hotkeys)
  showing every configured hotkey across two balanced columns with live keycap
  chips, voice hotkey mode summary, and an Edit hotkeys jump button. Uses
  `ui::focus::activate` so it grabs keyboard focus reliably on X11 and closes
  immediately on `Escape`.
- **Status pill:** a themed floating pill (`440x44`, 1 px border) near the bottom center of the screen
  while recording, processing, reading aloud, or showing a notice. A concentric
  tinted role/state badge on the left edge (**Dictate**, **Translate**, **Ask**,
  **Command**, **Polish**, **Edit**, **Inbox**, **Screen**, **Screenshot**, **Read aloud** / **Paused**,
  **Done**, or **Error**) holds the live red recording dot, inline spinner, or
  speaker glyph, balanced against matching `28 px` right-side capsule buttons
  whose invisible hit targets span the full `44 px` pill height for touchscreens.
  While recording, a scrolling waveform (one bar per 70 ms holding that span's
  loudest level, dim dots in silence) and elapsed time ("0:07") fill the middle;
  afterwards it shows "Uploading…", "Transcribing…", "Polishing…",
  "Translating…", "Thinking…", "Understanding…", "Organizing note…", or "Reading the image…",
  Open/Folder buttons for saved screenshots, and an **Open** button for saved
  Voice Inbox notes. While reading aloud with nothing
  else running, it shows progress ("Preparing…" or "2/5"), Previous/Next part
  buttons (`‹`/`›`), Pause/Play, and Stop.
  It never takes keyboard focus because it is an override-redirect X11 window
  (window type `_NET_WM_WINDOW_TYPE_NOTIFICATION`): the window manager neither
  manages nor focuses such windows, and clicks reach it without moving focus.
  This was reasoned from the X11 rules and eframe's source and has to be
  confirmed on the real desktop. On macOS the window is requested inactive.
- **Ask window:** a regular window near the screen center (takes focus when opened, yields when you click away), with the
  question, the selectable answer in a boxed card, a Copy button with "Copied" feedback,
  Read aloud (Stop while reading), and Escape or Close to dismiss. Errors from an Ask job appear here too.
- **Transcribe window:** 620x520 (minimum 460x420), near the screen center,
  opened by its hotkey, the tray, or an audio file dropped, pasted, or opened in
  the Image window (`src/ui/transcribe.rs`). The top bar has the Language
  dropdown, Open…, Paste, and the file's name and size. Without a file it is a
  drop zone; with one it shows the stage with Cancel, then the transcript with
  Copy, or the error in red. The follow-up result cards scroll under the
  transcript; the chips and the question field stay pinned above Copy and
  Close. Escape closes it, except while a typed question is in the field.
- **Polish window:** 780x560 (minimum 560x420), opened by the Polish (`Ctrl+Alt+P`)
  or Voice edit (`Ctrl+Alt+E`) hotkey (`src/ui/polish.rs`). It compares Before
  and After, or shows a word-level Changes view, offers tone chips (Shorter,
  Friendlier, More formal, Simpler), an inline microphone button to speak
  refinements, and a field for your own instruction, keeps the revisions, and
  has Copy, Read aloud, and Replace (`Ctrl+Enter`; Insert when the text did not
  come from a selection).
- **Voice Inbox window:** 780x600 (minimum 560x420), opened by `Ctrl+Alt+I`,
  the tray, the Launcher, or a saved-note toast (`src/ui/inbox.rs`). Offers
  **Inbox**, **Tasks**, **Pinned**, and **Archived** tabs, search (`/`), `#tag`
  filter pills, date group headers, live folder sync (~1.5 s), inline quick
  composer (`n`), **Speak** capture button, interactive `- [ ]` task checkboxes,
  per-card **Edit**, **Voice edit**, **Prompt** (`a`), **Copy**, **Polish**,
  **Read**, **Pin** (`p`), **Done** (`e`), and **Delete** (with confirmation),
  collapsible **History & transcript** with 1-click **Restore**, a 6-second
  **Undo** bar, and **Digest inbox** to synthesize active notes with the LLM.
- **Image window:** 760x680 (minimum 480x420), near the screen center (takes focus when opened, yields when you click away), opened by a new picture (taking focus so Ctrl+V and typing work), the
  tray, or Settings. The top bar shows the picture's size with Paste, Full
  screen, Capture area, and Open…. Without a picture the window is a drop zone that lights up
  while a file is dragged over it. With one, the picture shows up to 240 px
  tall (a click shows it in full), then one card per request: a colored kind
  badge (Text blue, Table purple, Description amber, Answer green), the request
  ("You said: …" for a spoken one), "On the clipboard" after an auto-copy,
  Copy, Read aloud (Stop while reading), and Insert (closes the window, waits until focus has left it, then
  delivers the text like a dictation). Tables show as a striped grid; text
  with indentation shows in monospace. While a request runs, a card says
  "Reading… 3 s" with Stop; the pill stays hidden meanwhile. Errors show in
  red under the cards. The bottom bar has Read, Text only, Describe, and
  "Translate to <target>", a question field (Enter or Ask), a hint naming the
  Ask hotkey, and Close. Escape closes it when no field has focus; closing
  cancels a running request and drops the picture.
- **Read aloud window:** 620x560 (minimum 440x360), near the screen center,
  opened from the tray, Settings, or the hotkey with nothing to read. The
  Voice, Speed, and live Volume rows (the same as in Settings, applied at once),
  a text area with live word count and estimated listening time plus Paste and
  Clear, a thin progress bar for multi-part readings, and a bottom transport bar
  with Read aloud (`Ctrl+Enter`) or Pause/Resume (`Ctrl+Space`), Previous/Next
  part (`Alt+Left`/`Alt+Right`), Stop, Save audio… (the desktop's save dialog,
  then the whole text rendered into one WAV file; Cancel saving stops it), the
  reading's progress or the save's outcome, and Close. Escape closes it when no
  field has focus; closing forgets the text.

The tray menu is grouped by separators: Launcher, Voice command, Dictation
(start or stop), Ask, Translate, Polish selected text, Voice edit selection,
Capture voice note, Voice Inbox; Spoken language (a submenu with a check mark on
the one in use, and Add or remove languages); Read a screen area, Read full screen, Image
window, Screenshot area, Full screen screenshot; Transcribe audio file; Read
aloud (start or stop), Read aloud window; Cancel (which also stops
reading), Retry last failed recording, Copy last text;
Keyboard shortcuts, Settings; Quit. Left click opens Settings where the platform reports clicks (macOS; the
Linux AppIndicator protocol does not). The icon is the dark logo; while
recording, busy, or after an error (for about 3 seconds) a red, blue, or amber
badge with a ring in the tile colour sits on its lower right corner, drawn in
code over the logo. The tooltip names the state ("Recording (Ctrl+/ to stop)"),
and while idle also the spoken language when there is more than one.

## Config

`config.json` in `~/.config/my-ai-buddy/` (Linux) or
`~/Library/Application Support/my-ai-buddy/` (macOS). Missing fields take their
defaults; unknown fields are ignored; an unreadable file is reported in the
Settings window and replaced only when the user saves. It holds no secrets.

```json
{
  "version": 1,
  "stt": { "provider": "whisper", "base_url": "http://localhost:8000/v1", "model": "whisper-large-v3-turbo", "language": "en", "languages": [], "upload_format": "wav" },
  "llm": { "api": "openai", "base_url": "http://localhost:11434/v1", "model": "", "same_server": false },
  "polish": { "enabled": true, "prompt": "<default polish prompt>", "voice_edit_instant": false },
  "inbox": { "dir": "", "organize": true, "prompt": "<default inbox prompt>" },
  "translate": { "target_language": "English" },
  "image": { "auto_copy": true },
  "transcribe": { "language": "" },
  "screenshot": { "copy_to_clipboard": true, "save_to_file": true, "save_dir": "", "after_save": "nothing", "open_folder_only_if_closed": true, "bring_folder_to_front": true },
  "tts": { "same_server": true, "base_url": "http://localhost:8000/v1", "model": "", "voice": "", "speed": 1.0, "volume": 1.0, "normalize": true, "pause_ms": 300, "clean_text": true, "voices_url": "", "read_answers": false, "read_image_results": false, "read_polish_results": false },
  "launcher": { "allow_ai": true, "ai_routing": true, "volume_step": 10, "allow_apps": true, "allow_close_apps": true, "allow_volume": true, "allow_lock_screen": true, "allow_power_actions": true },
  "hotkeys": { "dictation": "Ctrl+/", "ask": "Ctrl+.", "translate": "Ctrl+Shift+/", "switch_language": "Ctrl+Alt+K", "polish": "Ctrl+Alt+P", "voice_edit": "Ctrl+Alt+E", "inbox_capture": "Ctrl+Alt+N", "inbox": "Ctrl+Alt+I", "image": "Ctrl+Alt+4", "image_full": "Ctrl+Alt+3", "screenshot_area": "Alt+Shift+4", "screenshot_full": "Alt+Shift+3", "read_aloud": "Ctrl+Alt+R", "transcribe": "Ctrl+Alt+F", "launcher": "Ctrl+Space", "voice_command": "Ctrl+Shift+Space", "settings": "Ctrl+Alt+,", "shortcuts": "Ctrl+Alt+/", "mode": "auto", "off": [] },
  "output": { "method": "paste", "paste_shortcut": "auto", "restore_clipboard": true },
  "recording": { "max_seconds": 300 },
  "history": { "enabled": false, "max_entries": 1000 },
  "app": { "autostart": true, "theme": "system", "language": "system" }
}
```

- `stt.provider`: `whisper` (any OpenAI-compatible
  `POST {base_url}/audio/transcriptions`). `apple-speech` joins it on macOS.
- `stt.language`: an ISO 639-1 code; empty means the server detects it. It is
  the language spoken now, for every voice feature except the Transcribe window.
- `stt.languages`: the languages the switch steps through, up to six
  (`MAX_SPOKEN_LANGUAGES`), in order; an empty code is auto-detect. Empty by
  default and for files from before it existed, which leaves nothing to switch.
  The language in `stt.language` always counts as part of it, and entries that
  are no language codes are ignored (`SttConfig::spoken_languages`).
- `llm.api`: `openai` (`POST {base_url}/chat/completions`, works for local
  servers, OpenAI, and most providers) or `anthropic`
  (`POST {base_url}/messages`, for Claude). There are no vendor presets.
- `llm.same_server`: with `api` `openai`, the language model uses the
  speech-to-text `base_url` and the `stt-api-key` (`Config::llm_base_url`,
  `Config::llm_shares_stt_server`); `llm.base_url` is then kept but neither
  used nor validated. Off by default and for files written before it existed.
- `polish.prompt`: appended to the built-in polish instructions. The default
  is the prompt shown under [Default polish prompt](#default-polish-prompt).
  `polish.voice_edit_instant` (default false) replaces the selected text in
  place after a Voice edit instead of opening Polish for diff review first.
- `inbox`: Voice Inbox. `dir` (empty means `~/Documents/MyAIBuddy`, supports
  `~` expansion), `organize` (default true; cleans up spoken notes into titled
  Markdown/tasks with tags when an LLM is configured), and `prompt` (custom
  organization instructions).
- `stt.upload_format`: how recordings are sent, `wav` (the default, read by every
  server) or `flac` (lossless, about a third smaller).
- `hotkeys.mode`: `auto` (tap to toggle, hold to talk; the default), `toggle`, or `hold`.
- `hotkeys.switch_language`, `hotkeys.polish`, `hotkeys.voice_edit`, `hotkeys.inbox_capture`,
  `hotkeys.inbox`, `hotkeys.image` (read a screen area), `hotkeys.image_full`
  (read the full screen), `hotkeys.screenshot_area`, `hotkeys.screenshot_full`,
  `hotkeys.read_aloud`, `hotkeys.transcribe`, `hotkeys.launcher`,
  `hotkeys.voice_command`, `hotkeys.settings`, and `hotkeys.shortcuts`: added
  after the first three. A file from before one
  existed whose other hotkeys already use its default loads with it empty
  (off).
- `hotkeys.off`: the hotkeys switched off, by name (`dictation`, `ask`,
  `translate`, `polish`, `voice_edit`, `inbox_capture`, `inbox`, `image`,
  `image_full`, `screenshot_area`, `screenshot_full`, `read_aloud`,
  `transcribe`, `launcher`, `voice_command`, `settings`, `shortcuts`,
  `switch_language`); their keys stay set so switching on restores them.
  An empty hotkey is off too, and switching it on gives it its default. An
  off hotkey is neither registered nor checked for conflicts. Older builds
  ignore this field and keep every hotkey on.
- `image.auto_copy`: text and tables read from a picture go to the clipboard
  as they arrive. On by default.
- `transcribe.language`: the language of audio files in the Transcribe window, an
  ISO 639-1 code (two letters); empty (the default, and for files from before it
  existed) detects it. Separate from `stt.language`, which everything you speak
  uses. Set from the Transcribe window's Language dropdown.
- `tts`: Read aloud. `same_server` (on by default, also for files from
  before it existed) uses the speech-to-text URL and key, keeping `base_url`
  unused and unvalidated; `model` and `voice` are empty until chosen (Settings
  fills them from the server's lists); `speed` is 0.25 to 4; `volume` is 0.0 to
  3.0 (0–300% gain, soft-limited, default 1.0); `normalize` levels active-speech
  loudness automatically (default true); `pause_ms` inserts 0–2000 ms silence
  between paragraphs (default 300); `clean_text` cleans Markdown and bare URLs
  (default true); `voices_url` is the voice library, empty for none;
  `read_answers`, `read_image_results`, and `read_polish_results` auto-read Ask
  answers, screen & image results, and polished text as they arrive.
- `screenshot`: `copy_to_clipboard` and `save_to_file` (both on by default; with
  both off the picture still goes to the clipboard), `save_dir` (empty means
  `~/Pictures/Screenshots`; files are named `Screenshot-YYYY-MM-DD-HHMMSS.png`
  in UTC), `after_save` (`nothing`, `open_file`, or `open_folder`), and for
  `open_folder`, `open_folder_only_if_closed` and `bring_folder_to_front`.
- `history`: `enabled` (off by default) and `max_entries` (1000).
- `app.autostart`: start at login, on by default.
- `app.language`: UI language (`"system"` to follow the OS locale, or a BCP 47
  tag such as `"en"` or `"de"`); unknown future codes stay preserved and fall
  back to the OS locale / English.
- `output.method`: `paste` (clipboard and paste shortcut), `type` (types
  characters, slow but leaves the clipboard alone), or `clipboard` (copy only).
  `paste_shortcut` is `auto` (the default), `ctrl+v`, or `ctrl+shift+v`.
  `auto` reads the focused window's `WM_CLASS` from `_NET_ACTIVE_WINDOW` just
  before pasting and sends what that app's default bindings paste with:
  Shift+Insert for the xterm family (xterm, uxterm, rxvt, urxvt), with the text
  also put in PRIMARY, which they paste from; Ctrl+Shift+V for other terminals
  (any class containing "term", plus kitty, Alacritty, Konsole, Tilix, foot,
  Ghostty, and others); Ctrl+V for everything else and when the class cannot
  be read. Terminals pass Ctrl+V to the program inside them (a shell, vim, or
  a remote session), so it must not reach them. Restoring puts back every
  selection the paste filled, but only while it still holds the pasted text.
  macOS always uses Cmd+V, which every app there, terminals included, pastes
  with. This follows what established tools do (Espanso's per-app paste
  shortcut); typing the characters stays the fallback, being slower and
  unreliable for characters outside the keyboard layout.

Validation (`Config::validate`, the single source of truth, also used by
Settings): URLs must be `http(s)://host[:port][/path]` without credentials, a
query, or a fragment; `recording.max_seconds` is 5 to 600; `history.max_entries`
is 1 to 100000; `tts.speed` is 0.25 to 4, `tts.volume` 0 to 3, and
`tts.pause_ms` 0 to 2000; the speech-to-text model and the target language are
not empty (the language model and voice model may be empty until chosen); the
language is two letters or empty; hotkeys that are on parse and differ from
each other. On load, each
invalid field falls back to its default on its own (the rest of the file is
kept) and Settings opens with a message naming the fields; the file changes only
when the user saves.

- `output.method = type` types line breaks as Shift+Return (a soft line break),
  because a plain Return could run a line in a terminal or send a chat message.
- A reply from a reasoning model that is cut off inside a leading `<think>`
  block is an error ("The model returned only reasoning..."), never pasted.

API keys live in the OS keychain, service `my-ai-buddy`, accounts
`stt-api-key`, `llm-api-key`, and `tts-api-key` (the voice model and voice
library, when not on the speech-to-text server). An empty key sends no auth header.
`MAB_KEYCHAIN_SERVICE` names another service; only the isolated preview instance used for UI work sets
it, so a preview never reads or changes the real keys.

### Default polish prompt

`polish.prompt` ships with this text, which keeps the user's tone and avoids
common AI tells:

> Preserve my natural tone, voice, and writing style. Keep the output
> friendly, professional, human, and polished. Correct grammar, remove
> unnecessary filler, and improve clarity and flow without changing my intent
> or over-polishing. Avoid AI telltales such as em dashes, en dashes, curly
> brackets, overly formal phrasing, and unnecessary punctuation. Make it sound
> like something I would naturally say or write.

### Example setup

A typical self-hosted setup, with placeholder URLs:

| Setting | Value |
|---|---|
| Speech-to-text | OpenAI-compatible Whisper at `http://localhost:8000/v1`, model `whisper-large-v3-turbo`, language `en`, no key |
| Language model | OpenAI-compatible, "Same server as the speech model" on, any chat model the server offers |
| Polish | On, with the default prompt above |
| Read aloud | Same server, a voice model and preset voice picked from the server's lists; an optional voice library URL such as `http://localhost:8000/v1/audio/voices` enables cloned voices |
| Output | Pasted at the cursor (paste shortcut `auto`), clipboard restored after pasting |
| App | Starts at login, closes to the tray |

## Hotkeys

Format: `Mod+Mod+Key`. Modifiers are `Ctrl`, `Shift`, `Alt`, and `Super`
(`Cmd` is accepted for Super). The key is one printable character (`/`, `.`,
`a`), an X keysym name (`F23`, `XF86TouchpadOff`, `space`, `Page_Up`), or
`keycode:NNN` for a physical key without a keysym. Keysym names come from
`xkeysym`'s table. Keys other than F-keys, XF86 keys, and `keycode:` need a
modifier. `Shift+Super+XF86TouchpadOff` (or `Shift+Super+F23`) is shown as
"Copilot key".

On Linux each hotkey is an `XGrabKey` on the root window for the keycode plus
the modifier mask, repeated for the CapsLock and NumLock variants. XKB
detectable auto-repeat is enabled so a held key yields one press and one
release; the keymap is re-read on `MappingNotify`. When the grabs are rebuilt (keymap change, Save, suspend or resume) while a
hotkey is down, the engine gets a Release for it first, so a hold-mode recording
cannot run on. If hotkeys stay suspended past the capture window (15 seconds),
the backend resumes them by itself. A grab that fails (another
program owns the combination) is reported next to the field in Settings, never
fatal. Super is assumed to be Mod4. "Change" in Settings grabs the whole
keyboard for up to 10 seconds, collects the held modifiers and the one other
key until everything is released, after at least one key went down (a stray
release of the key that clicked Record does not end it; Escape cancels), and writes the string, using
`keycode:NNN` when the key has no keysym. On macOS the same strings map to
`global-hotkey` codes (printable keys, F1 to F20, and the common named keys;
`keycode:` is a validation error), modifiers and named keys display with native
Apple symbols (`⌃`, `⌥`, `⇧`, `⌘`, `↩`, arrows, etc.), and Change reads the
window's key events (skipping standalone modifier presses and preferring the
unshifted physical key so `⇧` and `⌥` chords record cleanly) with the same 10
second timeout. The macOS
`GlobalHotKeyManager` and tray icon are both initialized on the main thread
inside the `eframe` creator closure once `NSApplication` is running. The
macOS app must not show a Dock icon: the `.dmg`'s `Info.plist` sets
`LSUIElement` to true (activation policy "accessory"); the code does not call
AppKit for this.

## Privacy

The app contacts only the servers in its config: speech-to-text, the
language model, and for Read aloud the voice model and the voice library. Recorded audio stays in memory
and is dropped once its job succeeds; the last three recordings that failed or
were cancelled stay in memory until they are retried or the app quits. Pictures for the image window
stay in memory and are dropped when the window closes; the Linux capture reads
the X11 screen directly, and macOS `screencapture` writes a file in a
user-only temporary folder that is read and deleted at once. What does reach
the disk: screenshots saved by the screenshot hotkeys (PNG, when "Save to
file" is on, the default), Voice Inbox Markdown notes in `~/Documents/MyAIBuddy`
(or the folder you choose), files from Save audio…, and, only with history on,
the history file and its JPEG previews.
Text read aloud is sent only to the voice model, and only when the user asks
(the hotkey reads the selection at that moment); speech audio is played from
memory and written to disk only by Save audio…. A voice recording for
cloning is biometric data: nothing is recorded or opened before the user
ticks the consent box; the recording stays in memory and goes only to the
speech model (to fill in its transcript) and the voice library; the box
resets for every new voice. Transcripts, answers, audio, pictures, and keys are never logged, and beyond the files above never written to disk; logs (stderr, `RUST_LOG`) carry
states, durations, sizes, and HTTP status codes only. Without `RUST_LOG` the app
logs at info and its libraries at warn, so D-Bus and GTK chatter stays out. Errors are logged as a
category ("stt http 401", "llm timeout"), never the message text: the text can
echo a server's reply, which is shown in the UI but never logged.

## Packaging

`python3 packaging/linux/appimage.py build [--target TRIPLE] [--runtime PATH]`
builds the release binary and packs `dist/MyAIBuddy-<version>-<arch>.AppImage`,
where `<arch>` is `x86_64` or `aarch64`. `--target` is
`x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu` and defaults to the
host; there is no cross-compiling, so each architecture builds on its own
machine. It needs `cargo`, `rsvg-convert`, and `mksquashfs`, and the runtime
at `/opt/appimage/runtime-<arch>` (where the toolchain puts it) or at
`--runtime`. It packs: an AppDir
with `usr/bin/my-ai-buddy`, `AppRun` linking to it, the desktop entry
(`Name=MyAIBuddy`, `Icon=my-ai-buddy`, `StartupWMClass=my-ai-buddy`), the logo
as an SVG and a 256 px PNG (`rsvg-convert`), and `usr/share/doc/my-ai-buddy/`
with `LICENSE`, `NOTICE`, and `THIRD-PARTY-LICENSES.txt` (each crate linked
into the binary, from `cargo metadata` without dev or build-only dependencies,
with its license files). `mksquashfs` packs it with zstd and the AppImage type 2
runtime (pinned by release and SHA-256 in `versions.env`) goes in front.

The AppImage uses the desktop's own GTK 3, X11, OpenGL/EGL, xkbcommon, ALSA,
and AppIndicator libraries instead of bundling them: bundled OpenGL and GTK are
a known source of crashes and theme breakage, and every desktop with a tray has
them. Built on Ubuntu 24.04, it needs glibc 2.39 or newer. Run from an
AppImage, autostart points at the AppImage file (`$APPIMAGE`), not the
temporary mount.

`python3 packaging/linux/appimage.py install [APPIMAGE]` installs it (by
default the `dist/` build) for the current user:
`~/Applications/MyAIBuddy.AppImage` (replaced by rename, so a running copy keeps
its file), `~/.local/share/applications/my-ai-buddy.desktop` pointing at it, and
the icons under `~/.local/share/icons/hicolor`, then refreshes the desktop and
icon caches when those tools exist.

On macOS, `python3 packaging/macos/dmg.py build [--target TRIPLE] [--app-only]
[--sign IDENTITY]` builds the release binary (`aarch64-apple-darwin` or
`x86_64-apple-darwin`, defaulting to the host), generates `AppIcon.icns` from
`assets/logo/logo-dark.svg` with macOS icon padding using built-in `sips` and
`iconutil`, stages `.cache/macos/MyAIBuddy.app` with `Info.plist`
(`CFBundleIdentifier` `io.github.andreas-glaser.MyAIBuddy`, `LSUIElement`,
`NSHighResolutionCapable`, `NSAppSleepDisabled`, `NSMicrophoneUsageDescription`,
and `NSAppleEventsUsageDescription`), `LICENSE`, `NOTICE`, and
`THIRD-PARTY-LICENSES.txt` (shared with `appimage.py` via `packaging/common.py`),
signs the bundle with `codesign --force --deep --sign <identity>` (ad-hoc `-` by
default, or `--sign` / `MAB_CODESIGN_IDENTITY`), and packs
`dist/MyAIBuddy-<version>-<arch>.dmg` (`arm64` or `x86_64`) with an
`/Applications` symlink via `hdiutil`. `python3 packaging/macos/dmg.py install
[APP_BUNDLE] [--dest DIR] [--no-relaunch]` stops any running copy launched from
that bundle before replacing it (so macOS TCC never sees an unlinked executable),
installs `MyAIBuddy.app` into `/Applications` (or `~/Applications` when
`/Applications` is not writable), and reopens it if it was running.

## Code layout

```
Cargo.toml, Cargo.lock, rust-toolchain.toml, clippy.toml
src/main.rs          startup, flags (--hidden, --version, --help), wiring
src/config.rs        Config, defaults, load and save, validation
src/secrets.rs       keychain access
src/engine.rs        the state machine, shared status, jobs (Role)
src/audio.rs         recording, resampling, WAV encoding
src/flac.rs          lossless FLAC encoding of recordings
src/audio_decode.rs  decoding a long audio file, resampling to 16 kHz, cutting it into pieces
src/http.rs          timeouts, error text, a fake server for tests
src/stt.rs           Whisper client
src/llm.rs           OpenAI and Anthropic chat clients, prompts
src/tts.rs           voice model client (speech, models and voices) and the voice library
src/speech_text.rs   cleaning and splitting text into pieces to speak
src/reader.rs        reading aloud: render ahead, play, stop; whole-text rendering for Save
src/playback.rs      WAV decoding, resampling, and the audio output
src/output.rs        paste, type, clipboard
src/capture.rs       native X11 desktop grab on Linux, Win32 GDI grab on Windows, `screencapture` on macOS; screenshot PNG saving and clipboard
src/folder.rs        opening and revealing files and folders in the file manager
src/picture.rs       decoding, scaling, and encoding pictures for the model
src/pick.rs          the desktop's open-file dialog, pasted file references
src/audio_file.rs    accepted audio extensions and content types, reading an audio file within a limit
src/hotkeys/         spec format, press and capture logic; x11.rs, global.rs (macOS & Windows), held_key.rs (Windows)
src/i18n/            localization engine (BCP 47 tags, OS locale detection, CLDR plurals, fallback, parity tests)
src/icon.rs          logo rasterizing (assets/logo/) and the badge shape helpers
src/tray.rs          tray icon states and menu
src/instance.rs      single instance over a Unix socket (Unix) or nonce-authenticated loopback TCP (Windows)
src/autostart.rs     Linux .desktop, macOS LaunchAgent, and Windows Run registry value
src/history.rs       the opt-in history (JSON Lines)
src/inbox.rs         local-first Markdown Voice Inbox store (YAML frontmatter, checkboxes, revisions)
src/launcher/        in-memory app index, fuzzy search, window switcher, voice command parser & router
src/languages.rs     the languages offered in dropdowns and the spoken-language switch, with their names
src/stats.rs         counts-only usage stats
src/private_file.rs  user-only files written atomically
locales/             embedded domain-split JSON translation catalogs (`en/`, `de/`, …)
src/ui/              mod.rs (root and viewports), focus.rs (X11 user-time window activation),
                     theme.rs, system_theme.rs, widgets.rs (overlays and unified vector icon buttons),
                     task.rs, settings.rs (settings/voice.rs: the Read aloud section),
                     pill.rs, launcher.rs, shortcuts.rs, ask.rs, polish.rs, inbox.rs,
                     capture.rs (built-in screen selector overlay), image.rs, transcribe.rs, read_aloud.rs,
                     history_view.rs, stats_view.rs
```

The first launch takes an exclusive lock (`flock`) on
`$XDG_RUNTIME_DIR/my-ai-buddy.lock`, removes any leftover socket, and listens on
`my-ai-buddy.sock` next to it (per-user files in the temp directory when there is
no runtime dir). A launch that cannot get the lock connects to the socket, asks
the first instance to show Settings, and exits, so simultaneous launches start
exactly one instance.

Autostart is written only when the App setting changes, or at startup when it
is enabled and the entry is missing or points elsewhere. It is never written for
a binary under a cargo `target/` directory (a warning is logged), and `%` in the
`Exec` line is escaped as `%%`.

Settings' Test connection for speech-to-text lists `{base}/models` first
(2xx is "Connected"; 401 or 403 is "The server rejected the API key"); if that
is not a 2xx, it sends a silent clip, and 2xx, 400, or 422 all count as
connected.

Tests sit next to the code (`#[cfg(test)]`) and use local fake HTTP servers;
they never touch the real keychain, microphone, display, or clipboard.
