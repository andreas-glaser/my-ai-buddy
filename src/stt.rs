//! Speech-to-text through any OpenAI-compatible `/audio/transcriptions` server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::config::UploadFormat;
use crate::history::Upload;
use crate::http::{self, Timeouts};
use crate::{audio, audio_decode, flac};

/// How errors name this server; the UI calls it the speech model.
pub const SERVICE: &str = "Speech model server";

pub struct Server<'a> {
    pub base_url: &'a str,
    pub model: &'a str,
    /// Empty means the server detects the language.
    pub language: &'a str,
    pub api_key: Option<&'a str>,
}

pub fn endpoint(base_url: &str) -> String {
    http::join_endpoint(base_url, "/audio/transcriptions")
}

fn auth_headers(server: &Server) -> Vec<(&'static str, String)> {
    server
        .api_key
        .filter(|k| !k.is_empty())
        .map(|key| vec![("Authorization", format!("Bearer {key}"))])
        .unwrap_or_default()
}

/// An audio file to transcribe, named and typed as it is, because servers
/// tell the format from the file name.
pub struct AudioFile<'a> {
    pub filename: &'a str,
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

fn send_with_progress(
    server: &Server,
    audio: &AudioFile,
    timeouts: Timeouts,
    cancel: Option<&AtomicBool>,
    on_uploaded: impl FnOnce(),
) -> Result<http::Reply, String> {
    let mut fields = vec![("model", server.model), ("response_format", "json")];
    if !server.language.is_empty() {
        fields.push(("language", server.language));
    }
    let boundary = http::boundary();
    let file = http::FilePart {
        field: "file",
        filename: audio.filename,
        content_type: audio.content_type,
        bytes: audio.bytes,
    };
    let body = http::multipart(&boundary, &fields, &file);
    let url = endpoint(server.base_url);
    http::post_with_upload_done(
        &url,
        &auth_headers(server),
        &format!("multipart/form-data; boundary={boundary}"),
        &body,
        timeouts,
        cancel,
        on_uploaded,
    )
    .map_err(|e| format!("{SERVICE} at {url}: {e}"))
}

/// The total timeout for a clip of this many WAV bytes.
pub fn timeouts_for_wav(wav_len: usize) -> Timeouts {
    let bytes_per_second = audio::TARGET_RATE as usize * 2;
    Timeouts::stt_for_audio(Duration::from_secs((wav_len / bytes_per_second) as u64))
}

/// Sends a recording (16 kHz mono) in the chosen format, calling `on_uploaded`
/// once the server has it and works on the transcript, which may be empty when
/// nothing was said. Also returns what was sent.
pub fn transcribe_recording(
    server: &Server,
    samples: &[i16],
    format: UploadFormat,
    on_uploaded: impl FnOnce(),
) -> Result<(String, Upload), String> {
    let (filename, content_type, bytes) = match format {
        UploadFormat::Wav => (
            "audio.wav",
            "audio/wav",
            audio::encode_wav(samples, audio::TARGET_RATE),
        ),
        UploadFormat::Flac => ("audio.flac", "audio/flac", flac::encode(samples)),
    };
    let file = AudioFile {
        filename,
        content_type,
        bytes: &bytes,
    };
    // From the length of the sound: compressed bytes do not tell it.
    let length = Duration::from_secs(samples.len() as u64 / u64::from(audio::TARGET_RATE));
    let timeouts = Timeouts::stt_for_audio(length);
    let upload = Upload {
        format,
        bytes: bytes.len() as u64,
    };
    let text = transcribe_file_with_progress(server, &file, timeouts, on_uploaded)?;
    Ok((text, upload))
}

/// Transcribes audio in any format the server reads.
pub fn transcribe_file(
    server: &Server,
    audio: &AudioFile,
    timeouts: Timeouts,
) -> Result<String, String> {
    transcribe_file_with_progress(server, audio, timeouts, || {})
}

fn transcribe_file_with_progress(
    server: &Server,
    audio: &AudioFile,
    timeouts: Timeouts,
    on_uploaded: impl FnOnce(),
) -> Result<String, String> {
    transcribe_detailed(server, audio, timeouts, None, on_uploaded).map_err(|f| f.message)
}

/// A failed request: the message to show, and the HTTP status when the
/// server answered at all.
struct Failure {
    status: Option<u16>,
    message: String,
}

/// Servers answer 413 for audio that is too long or too large.
fn is_too_long(status: Option<u16>) -> bool {
    status == Some(413)
}

fn transcribe_detailed(
    server: &Server,
    audio: &AudioFile,
    timeouts: Timeouts,
    cancel: Option<&AtomicBool>,
    on_uploaded: impl FnOnce(),
) -> Result<String, Failure> {
    let unanswered = |message: String| Failure {
        status: None,
        message,
    };
    let reply =
        send_with_progress(server, audio, timeouts, cancel, on_uploaded).map_err(unanswered)?;
    let status = reply.status;
    let text = http::expect_success(SERVICE, reply).map_err(|message| Failure {
        status: Some(status),
        message,
    })?;
    let json: Value = serde_json::from_str(&text).map_err(|_| {
        unanswered(format!(
            "{SERVICE} sent a reply that is not JSON; is the URL an OpenAI-style /v1 endpoint?"
        ))
    })?;
    json["text"]
        .as_str()
        .map(|t| t.trim().to_string())
        .ok_or_else(|| unanswered(format!("{SERVICE} reply has no \"text\" field")))
}

/// Where a transcription of a long file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// The whole file was sent; the server is working.
    Transcribing,
    /// The server refused the file as too long; it is being split.
    Splitting,
    /// Sending piece `n`, of about `of` when the file's length is known.
    Part { n: usize, of: Option<usize> },
}

/// A finished transcription.
pub struct Transcript {
    pub text: String,
    /// The decoded length when the file was split, otherwise 0 (not known
    /// without decoding).
    pub audio_ms: u64,
}

/// Why splitting a file did not give a transcript.
enum SplitError {
    /// The file could not be decoded, or is too long to split.
    Unsplittable(String),
    /// A request failed, or the work was cancelled.
    Failed(String),
}

/// Sends the whole file; when the server refuses it as too long (HTTP 413),
/// decodes it here and sends pieces of at most a minute one after another,
/// joining the transcripts. `cancel` stops an upload and the pieces still to
/// send; a request already waiting for its reply finishes in the background.
pub fn transcribe_file_splitting(
    server: &Server,
    file: &AudioFile,
    extension: &str,
    timeouts: Timeouts,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> Result<Transcript, String> {
    let failure = match transcribe_detailed(server, file, timeouts, Some(cancel), || {
        on_progress(Progress::Transcribing);
    }) {
        Ok(text) => return Ok(Transcript { text, audio_ms: 0 }),
        Err(failure) => failure,
    };
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    if !is_too_long(failure.status) {
        return Err(failure.message);
    }
    on_progress(Progress::Splitting);
    match transcribe_pieces(server, file.bytes, extension, cancel, &mut on_progress) {
        Ok(transcript) => Ok(transcript),
        Err(SplitError::Unsplittable(why)) => {
            Err(format!("{}; splitting it failed: {why}", failure.message))
        }
        Err(SplitError::Failed(message)) => Err(message),
    }
}

fn transcribe_pieces(
    server: &Server,
    bytes: &[u8],
    extension: &str,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(Progress),
) -> Result<Transcript, SplitError> {
    let mut decoder =
        audio_decode::Decoder::open(bytes, extension).map_err(SplitError::Unsplittable)?;
    let of = decoder.estimated_pieces();
    let mut texts: Vec<String> = Vec::new();
    let mut n = 0;
    loop {
        let piece = match decoder.next_piece(cancel) {
            Ok(Some(piece)) => piece,
            Ok(None) => break,
            Err(audio_decode::Error::Cancelled) => {
                return Err(SplitError::Failed(CANCELLED.into()));
            }
            Err(audio_decode::Error::Failed(why)) => return Err(SplitError::Unsplittable(why)),
        };
        if cancel.load(Ordering::Acquire) {
            return Err(SplitError::Failed(CANCELLED.into()));
        }
        n += 1;
        if audio_decode::is_silent(&piece) {
            continue;
        }
        on_progress(Progress::Part { n, of });
        let wav = audio::encode_wav(&piece, audio::TARGET_RATE);
        drop(piece);
        let clip = AudioFile {
            filename: "audio.wav",
            content_type: "audio/wav",
            bytes: &wav,
        };
        match transcribe_detailed(
            server,
            &clip,
            timeouts_for_wav(wav.len()),
            Some(cancel),
            || {},
        ) {
            Ok(text) if text.is_empty() => {}
            Ok(text) => texts.push(text),
            Err(_) if cancel.load(Ordering::Acquire) => {
                return Err(SplitError::Failed(CANCELLED.into()));
            }
            Err(failure) if is_too_long(failure.status) => {
                return Err(SplitError::Failed(format!(
                    "{SERVICE} refused even a piece of under a minute as too long, so it \
                     cannot transcribe this file ({})",
                    failure.message
                )));
            }
            Err(failure) => {
                return Err(SplitError::Failed(format!("Part {n}: {}", failure.message)));
            }
        }
    }
    Ok(Transcript {
        text: texts.join(" "),
        audio_ms: decoder.decoded_ms(),
    })
}

/// The message of a transcription stopped by Cancel.
pub const CANCELLED: &str = "Cancelled";

fn models_endpoint(base_url: &str) -> String {
    http::models_endpoint(base_url, "/audio/transcriptions")
}

/// The models the server lists, for the Model picker.
pub fn list_models(server: &Server) -> Result<Vec<String>, String> {
    http::list_models(
        SERVICE,
        &models_endpoint(server.base_url),
        &auth_headers(server),
    )
}

const REJECTED: &str = "The server rejected the API key";

/// What a silent-clip request tells about the server.
fn judge_clip_status(status: u16) -> Option<Result<&'static str, &'static str>> {
    match status {
        200..=299 | 400 | 422 => Some(Ok("Connected (the server accepted the request)")),
        401 | 403 => Some(Err(REJECTED)),
        _ => None,
    }
}

/// Checks reachability and the key. Listing models is enough when the server
/// supports it; otherwise a short silent clip is sent, and the 400 or 422 a server
/// returns for "too little speech" still counts as connected.
pub fn test(server: &Server) -> Result<String, String> {
    let url = models_endpoint(server.base_url);
    match http::get(&url, &auth_headers(server), Timeouts::PROBE) {
        Ok(reply) if reply.is_success() => return Ok("Connected".into()),
        Ok(reply) if matches!(reply.status, 401 | 403) => return Err(REJECTED.into()),
        Ok(_) => {}
        Err(e) => return Err(format!("Could not reach {url}: {e}")),
    }
    let wav = audio::encode_wav(
        &vec![0i16; audio::TARGET_RATE as usize / 2],
        audio::TARGET_RATE,
    );
    let clip = AudioFile {
        filename: "audio.wav",
        content_type: "audio/wav",
        bytes: &wav,
    };
    let reply = send_with_progress(server, &clip, Timeouts::PROBE, None, || {})?;
    match judge_clip_status(reply.status) {
        Some(Ok(message)) => Ok(message.into()),
        Some(Err(message)) => Err(message.into()),
        None => http::expect_success(SERVICE, reply).map(|_| "Connected".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testing::{Behavior, request_text, serve, serve_sequence};

    fn server<'a>(base_url: &'a str, key: Option<&'a str>) -> Server<'a> {
        Server {
            base_url,
            model: "test-model",
            language: "en",
            api_key: key,
        }
    }

    fn wav() -> Vec<u8> {
        audio::encode_wav(&[1, 2, 3, 4], 16_000)
    }

    fn transcribe(server: &Server, wav: &[u8], timeouts: Timeouts) -> Result<String, String> {
        let audio = AudioFile {
            filename: "audio.wav",
            content_type: "audio/wav",
            bytes: wav,
        };
        transcribe_file(server, &audio, timeouts)
    }

    #[test]
    fn recordings_go_out_in_the_chosen_format() {
        for (format, part, magic) in [
            (
                UploadFormat::Wav,
                "filename=\"audio.wav\"\r\nContent-Type: audio/wav",
                "RIFF",
            ),
            (
                UploadFormat::Flac,
                "filename=\"audio.flac\"\r\nContent-Type: audio/flac",
                "fLaC",
            ),
        ] {
            let fake = serve(Behavior::Respond {
                status: 200,
                body: r#"{"text":"x"}"#.into(),
            });
            let mut uploaded = false;
            let (_, upload) =
                transcribe_recording(&server(&fake.base_url, None), &[1, 2, 3, 4], format, || {
                    uploaded = true;
                })
                .unwrap();
            assert!(uploaded);
            assert_eq!(upload.format, format);
            assert!(upload.bytes > 40, "the file, not the samples");
            let request = request_text(&fake);
            assert!(request.contains(part), "{request}");
            assert!(request.contains(magic));
        }
    }

    #[test]
    fn endpoint_joining() {
        assert_eq!(endpoint("http://h/v1/"), "http://h/v1/audio/transcriptions");
        assert_eq!(
            endpoint("http://h/v1/audio/transcriptions"),
            "http://h/v1/audio/transcriptions"
        );
    }

    #[test]
    fn transcribes_against_a_fake_server() {
        let fake = serve(Behavior::Respond {
            status: 200,
            body: r#"{"text": "  hello synthetic world  "}"#.into(),
        });
        let text = transcribe(
            &server(&fake.base_url, Some("sk-test")),
            &wav(),
            Timeouts::PROBE,
        )
        .unwrap();
        assert_eq!(text, "hello synthetic world");
        let request = request_text(&fake);
        assert!(request.starts_with("POST /v1/audio/transcriptions HTTP/1.1"));
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer sk-test")
        );
        assert!(request.contains("multipart/form-data; boundary="));
        assert!(request.contains("name=\"model\"\r\n\r\ntest-model"));
        assert!(request.contains("name=\"language\"\r\n\r\nen"));
        assert!(
            request.contains("name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav")
        );
        assert!(request.contains("RIFF"));
    }

    #[test]
    fn a_file_keeps_its_name_and_type() {
        let fake = serve(Behavior::Respond {
            status: 200,
            body: r#"{"text":"x"}"#.into(),
        });
        let audio = AudioFile {
            filename: "sample.mp3",
            content_type: "audio/mpeg",
            bytes: b"ID3data",
        };
        transcribe_file(&server(&fake.base_url, None), &audio, Timeouts::PROBE).unwrap();
        let request = request_text(&fake);
        assert!(
            request.contains("filename=\"sample.mp3\"\r\nContent-Type: audio/mpeg"),
            "{request}"
        );
    }

    #[test]
    fn sends_no_auth_header_without_a_key_and_omits_empty_language() {
        let fake = serve(Behavior::Respond {
            status: 200,
            body: r#"{"text":"x"}"#.into(),
        });
        let mut s = server(&fake.base_url, None);
        s.language = "";
        transcribe(&s, &wav(), Timeouts::PROBE).unwrap();
        let request = request_text(&fake).to_lowercase();
        assert!(!request.contains("authorization"));
        assert!(!request.contains("name=\"language\""));
    }

    #[test]
    fn client_errors_carry_status_and_server_message() {
        let fake = serve(Behavior::Respond {
            status: 401,
            body: r#"{"error": {"message": "invalid key"}}"#.into(),
        });
        let err = transcribe(
            &server(&fake.base_url, Some("bad")),
            &wav(),
            Timeouts::PROBE,
        )
        .unwrap_err();
        assert!(err.contains("HTTP 401"), "{err}");
        assert!(err.contains("invalid key"), "{err}");
    }

    #[test]
    fn a_silent_server_times_out() {
        let fake = serve(Behavior::Hang);
        let timeouts = Timeouts {
            connect: Duration::from_millis(500),
            total: Duration::from_millis(400),
        };
        let started = std::time::Instant::now();
        let err = transcribe(&server(&fake.base_url, None), &wav(), timeouts).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn connection_refused_is_explained() {
        let base = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/v1", l.local_addr().unwrap())
        };
        let err = transcribe(&server(&base, None), &wav(), Timeouts::PROBE).unwrap_err();
        assert!(err.contains("connection refused"), "{err}");
    }

    #[test]
    fn rejects_replies_without_text() {
        let fake = serve(Behavior::Respond {
            status: 200,
            body: "{}".into(),
        });
        assert!(transcribe(&server(&fake.base_url, None), &wav(), Timeouts::PROBE).is_err());
    }

    fn respond(status: u16, body: &str) -> Behavior {
        Behavior::Respond {
            status,
            body: body.into(),
        }
    }

    #[test]
    fn models_endpoint_strips_known_suffixes() {
        assert_eq!(models_endpoint("http://h/v1/"), "http://h/v1/models");
        assert_eq!(
            models_endpoint("http://h/v1/audio/transcriptions"),
            "http://h/v1/models"
        );
        assert_eq!(models_endpoint("http://h/v1/models"), "http://h/v1/models");
    }

    #[test]
    fn test_connection_succeeds_on_a_model_list() {
        let fake = serve(respond(200, r#"{"data": []}"#));
        let message = test(&server(&fake.base_url, Some("sk-test"))).unwrap();
        assert_eq!(message, "Connected");
        let request = request_text(&fake);
        assert!(request.starts_with("GET /v1/models HTTP/1.1"), "{request}");
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer sk-test")
        );
    }

    #[test]
    fn test_connection_reports_a_rejected_key_without_the_fallback() {
        for status in [401, 403] {
            let fake = serve(respond(status, "{}"));
            let err = test(&server(&fake.base_url, Some("bad"))).unwrap_err();
            assert_eq!(err, "The server rejected the API key");
        }
    }

    #[test]
    fn test_connection_falls_back_to_the_clip_and_accepts_422() {
        for status in [200, 400, 422] {
            let fake = serve_sequence(vec![
                respond(404, "{}"),
                respond(status, r#"{"detail": "too little speech"}"#),
            ]);
            let message = test(&server(&fake.base_url, None)).unwrap();
            assert_eq!(message, "Connected (the server accepted the request)");
            assert!(request_text(&fake).starts_with("GET /v1/models"));
            assert!(request_text(&fake).starts_with("POST /v1/audio/transcriptions"));
        }
    }

    #[test]
    fn test_connection_fallback_still_reports_auth_and_server_errors() {
        let fake = serve_sequence(vec![respond(404, "{}"), respond(401, "{}")]);
        assert_eq!(
            test(&server(&fake.base_url, None)).unwrap_err(),
            "The server rejected the API key"
        );
        let fake = serve_sequence(vec![respond(404, "{}"), respond(500, "boom")]);
        let err = test(&server(&fake.base_url, None)).unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
    }

    #[test]
    fn test_connection_names_network_failures() {
        let base = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/v1", l.local_addr().unwrap())
        };
        let err = test(&server(&base, None)).unwrap_err();
        assert!(err.contains("connection refused"), "{err}");
    }

    const TOO_LONG: &str = r#"{"error": {"message": "Audio exceeds the length limit"}}"#;

    fn tone_wav(seconds: usize) -> Vec<u8> {
        let samples: Vec<i16> = (0..seconds * 16_000)
            .map(|i| (8000.0 * (i as f32 * 0.17).sin()) as i16)
            .collect();
        audio::encode_wav(&samples, 16_000)
    }

    fn split(
        base_url: &str,
        bytes: &[u8],
        extension: &str,
        cancel: &AtomicBool,
    ) -> (Result<Transcript, String>, Vec<Progress>) {
        let file = AudioFile {
            filename: "audio.wav",
            content_type: "audio/wav",
            bytes,
        };
        let mut seen = Vec::new();
        let result = transcribe_file_splitting(
            &server(base_url, None),
            &file,
            extension,
            Timeouts::PROBE,
            cancel,
            |p| seen.push(p),
        );
        (result, seen)
    }

    #[test]
    fn only_413_means_too_long() {
        assert!(is_too_long(Some(413)));
        assert!(!is_too_long(Some(400)));
        assert!(!is_too_long(Some(500)));
        assert!(!is_too_long(None));
    }

    #[test]
    fn a_file_the_server_takes_is_not_split() {
        let fake = serve(respond(200, r#"{"text": " whole "}"#));
        let (result, seen) = split(&fake.base_url, &tone_wav(1), "wav", &AtomicBool::new(false));
        let transcript = result.unwrap();
        assert_eq!(
            (transcript.text.as_str(), transcript.audio_ms),
            ("whole", 0)
        );
        assert_eq!(seen, vec![Progress::Transcribing]);
    }

    #[test]
    fn a_too_long_file_is_split_and_the_transcripts_joined() {
        let fake = serve_sequence(vec![
            respond(413, TOO_LONG),
            respond(200, r#"{"text": "one"}"#),
            respond(200, r#"{"text": "  "}"#),
            respond(200, r#"{"text": "three"}"#),
        ]);
        let (result, seen) = split(
            &fake.base_url,
            &tone_wav(130),
            "wav",
            &AtomicBool::new(false),
        );
        let transcript = result.unwrap();
        assert_eq!(transcript.text, "one three", "empty parts add nothing");
        assert_eq!(transcript.audio_ms, 130_000);
        let part = |n| Progress::Part { n, of: Some(3) };
        assert_eq!(
            seen,
            vec![
                Progress::Transcribing,
                Progress::Splitting,
                part(1),
                part(2),
                part(3)
            ]
        );
        let whole = fake.request.recv_timeout(Duration::from_secs(5)).unwrap();
        let first = fake.request.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(whole.len() > 4_000_000, "the whole file goes first");
        assert!(
            (1_900_000..2_000_000).contains(&first.len()),
            "a piece is a minute of 16 kHz WAV, got {} bytes",
            first.len()
        );
    }

    #[test]
    fn a_silent_file_sends_no_pieces() {
        let fake = serve(respond(413, TOO_LONG));
        let silence = audio::encode_wav(&vec![0i16; 16_000 * 90], 16_000);
        let (result, seen) = split(&fake.base_url, &silence, "wav", &AtomicBool::new(false));
        assert_eq!(result.unwrap().text, "");
        assert_eq!(seen, vec![Progress::Transcribing, Progress::Splitting]);
    }

    #[test]
    fn a_piece_the_server_still_refuses_is_explained() {
        let fake = serve_sequence(vec![respond(413, TOO_LONG), respond(413, TOO_LONG)]);
        let (result, _) = split(
            &fake.base_url,
            &tone_wav(70),
            "wav",
            &AtomicBool::new(false),
        );
        let err = result.err().unwrap();
        assert!(err.contains("under a minute"), "{err}");
    }

    #[test]
    fn a_failing_piece_names_its_number() {
        let fake = serve_sequence(vec![
            respond(413, TOO_LONG),
            respond(200, r#"{"text": "one"}"#),
            respond(500, "boom"),
        ]);
        let (result, _) = split(
            &fake.base_url,
            &tone_wav(130),
            "wav",
            &AtomicBool::new(false),
        );
        let err = result.err().unwrap();
        assert!(err.starts_with("Part 2: "), "{err}");
        assert!(err.contains("HTTP 500"), "{err}");
    }

    #[test]
    fn an_undecodable_file_keeps_the_servers_message_and_says_why() {
        let fake = serve(respond(413, TOO_LONG));
        let (result, seen) = split(
            &fake.base_url,
            &[9u8; 2048],
            "opus",
            &AtomicBool::new(false),
        );
        let err = result.err().unwrap();
        assert!(
            err.starts_with(
                "Speech model server returned HTTP 413: Audio exceeds the length limit; \
                 splitting it failed: "
            ),
            "{err}"
        );
        assert!(err.contains("OPUS"), "{err}");
        assert_eq!(seen, vec![Progress::Transcribing, Progress::Splitting]);
    }

    #[test]
    fn other_errors_are_not_split_and_keep_their_text() {
        let fake = serve(respond(500, "boom"));
        let (result, seen) = split(&fake.base_url, &tone_wav(1), "wav", &AtomicBool::new(false));
        let err = result.err().unwrap();
        assert!(
            err.contains("HTTP 500") && !err.contains("splitting"),
            "{err}"
        );
        assert_eq!(seen, vec![Progress::Transcribing]);
    }

    #[test]
    fn cancelling_stops_the_upload() {
        let fake = serve(respond(200, r#"{"text": "never"}"#));
        let (result, seen) = split(&fake.base_url, &tone_wav(70), "wav", &AtomicBool::new(true));
        assert_eq!(result.err().as_deref(), Some(CANCELLED));
        assert!(seen.is_empty(), "the upload never finished: {seen:?}");
    }

    #[test]
    fn cancelling_while_splitting_sends_no_piece() {
        let fake = serve(respond(413, TOO_LONG));
        let file = AudioFile {
            filename: "audio.wav",
            content_type: "audio/wav",
            bytes: &tone_wav(70),
        };
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let result = transcribe_file_splitting(
            &server(&fake.base_url, None),
            &file,
            "wav",
            Timeouts::PROBE,
            &cancel,
            |p| {
                if p == Progress::Splitting {
                    cancel.store(true, Ordering::Release);
                }
                seen.push(p);
            },
        );
        assert_eq!(result.err().as_deref(), Some(CANCELLED));
        assert_eq!(seen, vec![Progress::Transcribing, Progress::Splitting]);
    }

    #[test]
    fn stt_timeout_grows_with_the_recording() {
        let one_minute = audio::encode_wav(&vec![0i16; 16_000 * 60], 16_000).len();
        assert_eq!(
            timeouts_for_wav(one_minute).total,
            std::time::Duration::from_secs(120)
        );
        assert_eq!(
            timeouts_for_wav(0).total,
            std::time::Duration::from_secs(60)
        );
    }
}
