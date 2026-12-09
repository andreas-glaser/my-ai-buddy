//! Speech-to-text through any OpenAI-compatible `/audio/transcriptions` server.

use serde_json::Value;

use crate::audio;
use crate::http::{self, Timeouts};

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
        on_uploaded,
    )
    .map_err(|e| format!("{SERVICE} at {url}: {e}"))
}

/// The total timeout for a clip of this many WAV bytes.
pub fn timeouts_for_wav(wav_len: usize) -> Timeouts {
    let bytes_per_second = audio::TARGET_RATE as usize * 2;
    Timeouts::stt_for_audio(std::time::Duration::from_secs(
        (wav_len / bytes_per_second) as u64,
    ))
}

/// Returns the transcript, which may be empty when nothing was said.
#[cfg_attr(not(test), allow(dead_code))]
pub fn transcribe(server: &Server, wav: &[u8], timeouts: Timeouts) -> Result<String, String> {
    transcribe_with_progress(server, wav, timeouts, || {})
}

/// Like [`transcribe`], calling `on_uploaded` once the audio request body has
/// been sent to the server and we are waiting for the transcript.
pub fn transcribe_with_progress(
    server: &Server,
    wav: &[u8],
    timeouts: Timeouts,
    on_uploaded: impl FnOnce(),
) -> Result<String, String> {
    let audio = AudioFile {
        filename: "audio.wav",
        content_type: "audio/wav",
        bytes: wav,
    };
    transcribe_file_with_progress(server, &audio, timeouts, on_uploaded)
}

/// Like `transcribe`, for audio in any format the server reads.
pub fn transcribe_file(
    server: &Server,
    audio: &AudioFile,
    timeouts: Timeouts,
) -> Result<String, String> {
    transcribe_file_with_progress(server, audio, timeouts, || {})
}

pub fn transcribe_file_with_progress(
    server: &Server,
    audio: &AudioFile,
    timeouts: Timeouts,
    on_uploaded: impl FnOnce(),
) -> Result<String, String> {
    let reply = send_with_progress(server, audio, timeouts, on_uploaded)?;
    let text = http::expect_success(SERVICE, reply)?;
    let json: Value = serde_json::from_str(&text).map_err(|_| {
        format!("{SERVICE} sent a reply that is not JSON; is the URL an OpenAI-style /v1 endpoint?")
    })?;
    json["text"]
        .as_str()
        .map(|t| t.trim().to_string())
        .ok_or_else(|| format!("{SERVICE} reply has no \"text\" field"))
}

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
    let reply = send_with_progress(server, &clip, Timeouts::PROBE, || {})?;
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
    use std::time::Duration;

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
