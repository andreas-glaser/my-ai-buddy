//! Text-to-speech through any OpenAI-compatible `/audio/speech` server, plus the
//! server's library of cloned voices.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::http::{self, BinaryReply, FilePart, Timeouts};

/// How errors name this server; the UI calls it the voice model.
pub const SERVICE: &str = "Voice model server";
/// How errors name the cloned-voice collection.
pub const LIBRARY: &str = "Voice library";

/// The server rejects longer input; the caller splits text before this.
pub const MAX_INPUT_CHARS: usize = 4096;
pub const MAX_REFERENCE_AUDIO_BYTES: usize = 25 * 1024 * 1024;

/// Total time spent waiting out a busy server before giving up.
/// Longer than one request may take (`Timeouts::SPEECH`), so a reading started
/// right after a stopped one waits out the abandoned request instead of failing.
const BUSY_BUDGET: Duration = Duration::from_secs(250);
const WAIT_STEP: Duration = Duration::from_millis(100);
const REJECTED: &str = "The server rejected the API key";
/// Ids that name a cloned voice rather than a preset.
const CLONED_PREFIX: &str = "voice_";

pub struct Server<'a> {
    pub base_url: &'a str,
    pub model: &'a str,
    pub api_key: Option<&'a str>,
}

pub struct SpeakRequest<'a> {
    pub text: &'a str,
    /// A preset name, or a cloned voice id (`voice_...`).
    pub voice: &'a str,
    pub speed: f32,
}

/// What the server's `/models` lists: model ids, and per model the voice
/// presets it names (only models that name some).
#[derive(Debug, PartialEq, Eq)]
pub struct Discovery {
    pub models: Vec<String>,
    pub voices: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voice {
    pub id: String,
    pub name: String,
}

/// The collection URL of cloned voices, such as `https://host/v1/audio/voices`.
pub struct Library<'a> {
    pub voices_url: &'a str,
    pub api_key: Option<&'a str>,
}

pub struct NewVoice<'a> {
    pub name: &'a str,
    /// What is said in the reference clip.
    pub ref_text: &'a str,
    /// The user confirmed they may clone this voice.
    pub consent: bool,
    pub filename: &'a str,
    pub content_type: &'a str,
    pub audio: &'a [u8],
}

fn auth_headers(api_key: Option<&str>) -> Vec<(&'static str, String)> {
    api_key
        .filter(|k| !k.is_empty())
        .map(|key| vec![("Authorization", format!("Bearer {key}"))])
        .unwrap_or_default()
}

pub fn endpoint(base_url: &str) -> String {
    http::join_endpoint(base_url, "/audio/speech")
}

fn models_endpoint(base_url: &str) -> String {
    http::models_endpoint(base_url, "/audio/speech")
}

fn speak_body(server: &Server, request: &SpeakRequest) -> Value {
    let voice = if request.voice.starts_with(CLONED_PREFIX) {
        json!({ "id": request.voice })
    } else {
        json!(request.voice)
    };
    json!({
        "model": server.model,
        "input": request.text,
        "voice": voice,
        "response_format": "wav",
        "speed": (f64::from(request.speed) * 100.0).round() / 100.0,
    })
}

fn failure(service: &str, reply: &BinaryReply) -> String {
    let detail = http::error_detail(&String::from_utf8_lossy(&reply.body));
    if detail.is_empty() {
        format!("{service} returned HTTP {}", reply.status)
    } else {
        format!("{service} returned HTTP {}: {detail}", reply.status)
    }
}

fn speak_once(server: &Server, request: &SpeakRequest) -> Result<BinaryReply, String> {
    let url = endpoint(server.base_url);
    let body = speak_body(server, request).to_string();
    http::post_binary(
        &url,
        &auth_headers(server.api_key),
        "application/json",
        body.as_bytes(),
        Timeouts::SPEECH,
    )
    .map_err(|e| format!("{SERVICE} at {url}: {e}"))
}

/// A 200 with a JSON or text body is an error the server did not flag.
fn is_text_reply(reply: &BinaryReply) -> bool {
    reply
        .content_type
        .as_deref()
        .is_some_and(|t| t.starts_with("application/json") || t.starts_with("text/"))
}

/// 1 s, 2 s, 4 s, then 8 s for every further attempt.
fn busy_delay(retry: u32) -> Duration {
    Duration::from_secs(1 << retry.min(3))
}

/// Sleeps in short steps; false when cancelled meanwhile.
fn wait(total: Duration, cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(WAIT_STEP));
    }
}

/// The WAV bytes for the text. A busy server (HTTP 429: it renders one request at
/// a time) is retried with backoff for up to 250 s; `cancel` ends the wait.
pub fn speak(
    server: &Server,
    request: &SpeakRequest,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, String> {
    speak_with(server, request, cancel, busy_delay, BUSY_BUDGET)
}

fn speak_with(
    server: &Server,
    request: &SpeakRequest,
    cancel: &AtomicBool,
    delay: impl Fn(u32) -> Duration,
    budget: Duration,
) -> Result<Vec<u8>, String> {
    if request.text.chars().count() > MAX_INPUT_CHARS {
        return Err(format!(
            "The text is longer than the {MAX_INPUT_CHARS} characters the voice server accepts per request"
        ));
    }
    let mut waited = Duration::ZERO;
    let mut retry = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let reply = speak_once(server, request)?;
        if reply.is_success() {
            if is_text_reply(&reply) {
                return Err(format!(
                    "{SERVICE} sent text instead of audio: {}",
                    http::error_detail(&String::from_utf8_lossy(&reply.body))
                ));
            }
            return Ok(reply.body);
        }
        let pause = delay(retry);
        if reply.status != 429 || waited + pause > budget {
            return Err(failure(SERVICE, &reply));
        }
        if !wait(pause, cancel) {
            return Err("Cancelled".into());
        }
        waited += pause;
        retry += 1;
    }
}

/// Voice presets per model from each model object's `voices`: strings, or
/// objects with an `id` or `name`. Servers do not agree on this field.
fn parse_voice_presets(body: &Value) -> BTreeMap<String, Vec<String>> {
    let mut presets = BTreeMap::new();
    for model in body["data"].as_array().into_iter().flatten() {
        let Some(id) = model["id"].as_str() else {
            continue;
        };
        let mut voices: Vec<String> = model["voices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                v.as_str()
                    .or_else(|| v["id"].as_str())
                    .or_else(|| v["name"].as_str())
                    .map(str::to_string)
            })
            .filter(|v| !v.is_empty())
            .collect();
        voices.sort();
        voices.dedup();
        if !voices.is_empty() {
            presets.insert(id.to_string(), voices);
        }
    }
    presets
}

/// The models and voice presets the server lists, for the pickers.
pub fn discover(server: &Server) -> Result<Discovery, String> {
    let url = models_endpoint(server.base_url);
    let reply = http::get(&url, &auth_headers(server.api_key), Timeouts::PROBE)
        .map_err(|e| format!("{SERVICE} at {url}: {e}"))?;
    let text = http::expect_success(SERVICE, reply)?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|_| format!("{SERVICE} sent a model list that is not JSON"))?;
    let models = http::parse_model_ids(&json);
    if models.is_empty() {
        return Err(format!("{SERVICE} listed no models"));
    }
    Ok(Discovery {
        models,
        voices: parse_voice_presets(&json),
    })
}

/// Checks reachability and the key by listing models.
pub fn test(server: &Server) -> Result<String, String> {
    let url = models_endpoint(server.base_url);
    let reply = http::get(&url, &auth_headers(server.api_key), Timeouts::PROBE)
        .map_err(|e| format!("Could not reach {url}: {e}"))?;
    if matches!(reply.status, 401 | 403) {
        return Err(REJECTED.into());
    }
    let text = http::expect_success(SERVICE, reply)?;
    let listed = serde_json::from_str::<Value>(&text)
        .map(|json| !http::parse_model_ids(&json).is_empty())
        .unwrap_or(false);
    if listed {
        Ok("Connected".into())
    } else {
        Err(format!("{SERVICE} listed no models"))
    }
}

fn library_url(library: &Library) -> String {
    library.voices_url.trim().trim_end_matches('/').to_string()
}

fn library_error(url: &str, e: String) -> String {
    format!("{LIBRARY} at {url}: {e}")
}

fn parse_voice(item: &Value) -> Option<Voice> {
    let id = item["id"].as_str().filter(|id| !id.is_empty())?;
    let name = item["name"].as_str().filter(|n| !n.trim().is_empty());
    Some(Voice {
        id: id.to_string(),
        name: name.unwrap_or(id).to_string(),
    })
}

fn parse_voices(body: &Value) -> Vec<Voice> {
    let items = body["data"]
        .as_array()
        .or_else(|| body["voices"].as_array())
        .or_else(|| body.as_array());
    items
        .into_iter()
        .flatten()
        .filter_map(parse_voice)
        .collect()
}

/// What the voice library lists: the cloned voices, and the preset voice
/// names the server offers (`presets`, where it names them).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct VoiceList {
    pub voices: Vec<Voice>,
    pub presets: Vec<String>,
}

/// Preset names in their server order: strings, or objects with an id or name.
fn parse_presets(body: &Value) -> Vec<String> {
    let mut presets: Vec<String> = Vec::new();
    for v in body["presets"].as_array().into_iter().flatten() {
        if let Some(name) = v
            .as_str()
            .or_else(|| v["id"].as_str())
            .or_else(|| v["name"].as_str())
            .filter(|n| !n.is_empty())
            && !presets.iter().any(|p| p == name)
        {
            presets.push(name.to_string());
        }
    }
    presets
}

/// The cloned voices the server holds, and its presets.
pub fn list_voices(library: &Library) -> Result<VoiceList, String> {
    let url = library_url(library);
    let reply = http::get(&url, &auth_headers(library.api_key), Timeouts::PROBE)
        .map_err(|e| library_error(&url, e))?;
    let text = http::expect_success(LIBRARY, reply)?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|_| format!("{LIBRARY} sent a voice list that is not JSON"))?;
    Ok(VoiceList {
        voices: parse_voices(&json),
        presets: parse_presets(&json),
    })
}

/// Uploads a reference clip and returns the new voice.
pub fn create_voice(library: &Library, new: &NewVoice) -> Result<Voice, String> {
    if !new.consent {
        return Err("Confirm that you may clone this voice first".into());
    }
    let (name, ref_text) = (new.name.trim(), new.ref_text.trim());
    if name.is_empty() {
        return Err("Give the voice a name".into());
    }
    if ref_text.is_empty() {
        return Err("Enter the words spoken in the reference clip".into());
    }
    if new.audio.is_empty() {
        return Err("The reference clip is empty".into());
    }
    if new.audio.len() > MAX_REFERENCE_AUDIO_BYTES {
        return Err("The reference clip is larger than 25 MB".into());
    }
    let url = library_url(library);
    let boundary = http::boundary();
    let file = FilePart {
        // Voice-library servers name the clip `file`, like OpenAI's uploads.
        field: "file",
        filename: new.filename,
        content_type: new.content_type,
        bytes: new.audio,
    };
    let body = http::multipart(
        &boundary,
        &[("name", name), ("ref_text", ref_text), ("consent", "true")],
        &file,
    );
    let reply = http::post(
        &url,
        &auth_headers(library.api_key),
        &format!("multipart/form-data; boundary={boundary}"),
        &body,
        Timeouts::SPEECH,
    )
    .map_err(|e| library_error(&url, e))?;
    let text = http::expect_success(LIBRARY, reply)?;
    // The voice may come bare or wrapped (`{"request_id", "voice": {...}}`).
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|json| {
            json.get("voice")
                .filter(|v| v.is_object())
                .and_then(parse_voice)
                .or_else(|| parse_voice(&json))
        })
        .ok_or_else(|| format!("{LIBRARY} reply has no voice id"))
}

/// Ids go into the URL path, so only plain ones are accepted.
fn valid_voice_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn delete_voice(library: &Library, id: &str) -> Result<(), String> {
    if !valid_voice_id(id) {
        return Err("That voice id is not valid".into());
    }
    let url = format!("{}/{id}", library_url(library));
    let reply = http::delete(&url, &auth_headers(library.api_key), Timeouts::PROBE)
        .map_err(|e| library_error(&url, e))?;
    http::expect_success(LIBRARY, reply).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testing::{Behavior, request_text, serve, serve_sequence};
    use std::sync::Arc;

    fn server<'a>(base_url: &'a str, key: Option<&'a str>) -> Server<'a> {
        Server {
            base_url,
            model: "tts-test",
            api_key: key,
        }
    }

    fn request<'a>(text: &'a str, voice: &'a str) -> SpeakRequest<'a> {
        SpeakRequest {
            text,
            voice,
            speed: 1.1,
        }
    }

    fn respond(status: u16, body: &str) -> Behavior {
        Behavior::Respond {
            status,
            body: body.into(),
        }
    }

    fn audio_bytes() -> Vec<u8> {
        (0..=255u8).cycle().take(3000).collect()
    }

    fn audio(status: u16) -> Behavior {
        Behavior::RespondBytes {
            status,
            content_type: "audio/wav".into(),
            body: audio_bytes(),
        }
    }

    fn json_body(request: &str) -> Value {
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        serde_json::from_str(body).unwrap()
    }

    fn quick(_: u32) -> Duration {
        Duration::from_millis(2)
    }

    fn not_cancelled() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn speak_sends_the_openai_shape_and_returns_the_audio_intact() {
        let fake = serve(audio(200));
        let bytes = speak(
            &server(&fake.base_url, Some("sk-test")),
            &request("Hello there", "alloy"),
            &not_cancelled(),
        )
        .unwrap();
        assert_eq!(bytes, audio_bytes());
        let text = request_text(&fake);
        assert!(text.starts_with("POST /v1/audio/speech HTTP/1.1"), "{text}");
        assert!(
            text.to_lowercase()
                .contains("authorization: bearer sk-test")
        );
        let json = json_body(&text);
        assert_eq!(json["model"], "tts-test");
        assert_eq!(json["input"], "Hello there");
        assert_eq!(json["voice"], "alloy");
        assert_eq!(json["response_format"], "wav");
        assert_eq!(json["speed"], 1.1);
    }

    #[test]
    fn cloned_voice_ids_are_sent_as_an_object_and_no_key_sends_no_header() {
        let fake = serve(audio(200));
        speak(
            &server(&fake.base_url, None),
            &request("Hi", "voice_abc123"),
            &not_cancelled(),
        )
        .unwrap();
        let text = request_text(&fake);
        assert!(!text.to_lowercase().contains("authorization"));
        assert_eq!(json_body(&text)["voice"], json!({"id": "voice_abc123"}));
    }

    #[test]
    fn overlong_input_is_refused_without_a_request() {
        let fake = serve(audio(200));
        let long = "a".repeat(MAX_INPUT_CHARS + 1);
        let err = speak(
            &server(&fake.base_url, None),
            &request(&long, "alloy"),
            &not_cancelled(),
        )
        .unwrap_err();
        assert!(err.contains("4096"), "{err}");
        assert!(
            fake.request
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
        let exact = "a".repeat(MAX_INPUT_CHARS);
        assert!(
            speak(
                &server(&fake.base_url, None),
                &request(&exact, "alloy"),
                &not_cancelled()
            )
            .is_ok()
        );
    }

    #[test]
    fn a_success_reply_that_is_json_is_not_taken_for_audio() {
        let fake = serve(respond(200, r#"{"error":{"message":"model not loaded"}}"#));
        let err = speak(
            &server(&fake.base_url, None),
            &request("Hi", "alloy"),
            &not_cancelled(),
        )
        .unwrap_err();
        assert!(err.contains("model not loaded"), "{err}");
    }

    #[test]
    fn a_400_carries_the_servers_error_detail() {
        let fake = serve(respond(400, r#"{"error":{"message":"unknown voice"}}"#));
        let err = speak(
            &server(&fake.base_url, None),
            &request("Hi", "nope"),
            &not_cancelled(),
        )
        .unwrap_err();
        assert!(err.contains("HTTP 400"), "{err}");
        assert!(err.contains("unknown voice"), "{err}");
        assert!(err.starts_with(SERVICE) || err.contains(SERVICE), "{err}");
    }

    #[test]
    fn a_busy_server_is_retried_until_it_answers() {
        let fake = serve_sequence(vec![
            respond(429, r#"{"error":{"message":"busy"}}"#),
            respond(429, "{}"),
            audio(200),
        ]);
        let bytes = speak_with(
            &server(&fake.base_url, None),
            &request("Hi", "alloy"),
            &not_cancelled(),
            quick,
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(bytes, audio_bytes());
        for _ in 0..3 {
            assert!(request_text(&fake).starts_with("POST /v1/audio/speech"));
        }
    }

    #[test]
    fn retrying_stops_when_the_waiting_budget_is_spent() {
        let fake = serve_sequence(vec![
            respond(429, "{}"),
            respond(429, "{}"),
            respond(429, "{}"),
        ]);
        let err = speak_with(
            &server(&fake.base_url, None),
            &request("Hi", "alloy"),
            &not_cancelled(),
            quick,
            Duration::from_millis(3),
        )
        .unwrap_err();
        assert!(err.contains("HTTP 429"), "{err}");
    }

    #[test]
    fn other_errors_are_not_retried() {
        let fake = serve_sequence(vec![respond(500, "boom"), audio(200)]);
        let err = speak_with(
            &server(&fake.base_url, None),
            &request("Hi", "alloy"),
            &not_cancelled(),
            quick,
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
    }

    #[test]
    fn cancelling_during_the_backoff_returns_promptly() {
        let fake = serve_sequence(vec![respond(429, "{}"), audio(200)]);
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            flag.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = speak_with(
            &server(&fake.base_url, None),
            &request("Hi", "alloy"),
            &cancel,
            |_| Duration::from_secs(30),
            Duration::from_secs(60),
        )
        .unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err, "Cancelled");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn a_cancel_before_the_first_attempt_sends_nothing() {
        let fake = serve(audio(200));
        let cancel = AtomicBool::new(true);
        let err = speak(
            &server(&fake.base_url, None),
            &request("Hi", "alloy"),
            &cancel,
        )
        .unwrap_err();
        assert_eq!(err, "Cancelled");
        assert!(
            fake.request
                .recv_timeout(Duration::from_millis(200))
                .is_err()
        );
    }

    #[test]
    fn the_busy_schedule_is_1_2_4_then_8_seconds() {
        let secs: Vec<u64> = (0..6).map(|n| busy_delay(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 8, 8]);
    }

    #[test]
    fn discovery_reads_voices_in_every_tolerated_shape() {
        let body = r#"{"data":[
            {"id":"m2","voices":["nova","alloy"]},
            {"id":"m1","voices":[{"id":"echo","name":"Echo Name"},{"name":"onyx"},{"x":1}]},
            {"id":"m3"},
            {"id":"m4","voices":["alloy"]}
        ]}"#;
        let fake = serve(respond(200, body));
        let found = discover(&server(&fake.base_url, Some("k"))).unwrap();
        assert_eq!(found.models, ["m1", "m2", "m3", "m4"]);
        assert_eq!(found.voices["m2"], ["alloy", "nova"]);
        assert_eq!(found.voices["m1"], ["echo", "onyx"]);
        assert_eq!(found.voices["m4"], ["alloy"]);
        assert!(
            !found.voices.contains_key("m3"),
            "a model naming no voices is left out"
        );
        let text = request_text(&fake);
        assert!(text.starts_with("GET /v1/models HTTP/1.1"), "{text}");
        assert!(text.to_lowercase().contains("authorization: bearer k"));
    }

    #[test]
    fn discovery_without_voices_still_lists_models() {
        let fake = serve(respond(200, r#"{"data":[{"id":"only"}]}"#));
        let found = discover(&server(&fake.base_url, None)).unwrap();
        assert_eq!(found.models, ["only"]);
        assert!(found.voices.is_empty());
    }

    #[test]
    fn the_models_url_ignores_a_pasted_speech_endpoint() {
        assert_eq!(
            models_endpoint("http://h/v1/audio/speech"),
            "http://h/v1/models"
        );
    }

    #[test]
    fn test_connects_and_reports_a_rejected_key() {
        let fake = serve(respond(200, r#"{"data":[{"id":"m"}]}"#));
        assert_eq!(test(&server(&fake.base_url, None)).unwrap(), "Connected");
        for status in [401, 403] {
            let fake = serve(respond(status, "{}"));
            assert_eq!(
                test(&server(&fake.base_url, Some("bad"))).unwrap_err(),
                "The server rejected the API key"
            );
        }
        let fake = serve(respond(500, "boom"));
        let err = test(&server(&fake.base_url, None)).unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
    }

    fn library(url: &str) -> Library<'_> {
        Library {
            voices_url: url,
            api_key: Some("sk-lib"),
        }
    }

    fn voices_url(fake: &crate::http::testing::Fake) -> String {
        format!("{}/audio/voices/", fake.base_url)
    }

    #[test]
    fn the_library_lists_presets_in_the_servers_order() {
        let body = r#"{"schema_version":1,"voices":[{"id":"voice_a","name":"Me","duration_seconds":9.5}],
            "presets":["default","alloy",{"id":"nova"},"alloy",""]}"#;
        let fake = serve(respond(200, body));
        let url = voices_url(&fake);
        let list = list_voices(&library(&url)).unwrap();
        assert_eq!(list.presets, ["default", "alloy", "nova"]);
        assert_eq!(list.voices.len(), 1);
    }

    #[test]
    fn a_created_voice_may_come_wrapped() {
        let fake = serve(respond(
            201,
            r#"{"request_id":"r1","voice":{"id":"voice_0123","name":"Andy","duration_seconds":8.2}}"#,
        ));
        let url = voices_url(&fake);
        let voice = create_voice(&library(&url), &new_voice(b"RIFFDATA")).unwrap();
        assert_eq!(voice.id, "voice_0123");
        assert_eq!(voice.name, "Andy");
    }

    #[test]
    fn the_library_list_accepts_data_voices_and_bare_arrays() {
        let shapes = [
            r#"{"data":[{"id":"voice_a","name":"Anna"},{"name":"no id"},{"id":"voice_b"}]}"#,
            r#"{"voices":[{"id":"voice_a","name":"Anna"},{"name":"no id"},{"id":"voice_b"}]}"#,
            r#"[{"id":"voice_a","name":"Anna"},{"name":"no id"},{"id":"voice_b"}]"#,
        ];
        for body in shapes {
            let fake = serve(respond(200, body));
            let url = voices_url(&fake);
            let voices = list_voices(&library(&url)).unwrap().voices;
            assert_eq!(
                voices,
                [
                    Voice {
                        id: "voice_a".into(),
                        name: "Anna".into()
                    },
                    Voice {
                        id: "voice_b".into(),
                        name: "voice_b".into()
                    },
                ]
            );
            let text = request_text(&fake);
            assert!(text.starts_with("GET /v1/audio/voices HTTP/1.1"), "{text}");
            assert!(text.to_lowercase().contains("authorization: bearer sk-lib"));
        }
    }

    fn new_voice<'a>(audio: &'a [u8]) -> NewVoice<'a> {
        NewVoice {
            name: " Anna ",
            ref_text: " Hello world. ",
            consent: true,
            filename: "clip.wav",
            content_type: "audio/wav",
            audio,
        }
    }

    #[test]
    fn creating_a_voice_posts_the_form_and_parses_the_reply() {
        let fake = serve(respond(200, r#"{"id":"voice_new","name":"Anna"}"#));
        let url = voices_url(&fake);
        let voice = create_voice(&library(&url), &new_voice(b"RIFFDATA")).unwrap();
        assert_eq!(voice.id, "voice_new");
        let text = request_text(&fake);
        assert!(text.starts_with("POST /v1/audio/voices HTTP/1.1"), "{text}");
        assert!(text.to_lowercase().contains("authorization: bearer sk-lib"));
        assert!(text.contains("multipart/form-data; boundary="));
        assert!(text.contains("name=\"name\"\r\n\r\nAnna\r\n"));
        assert!(text.contains("name=\"ref_text\"\r\n\r\nHello world.\r\n"));
        assert!(text.contains("name=\"consent\"\r\n\r\ntrue\r\n"));
        assert!(text.contains(
            "name=\"file\"; filename=\"clip.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFDATA"
        ));
    }

    #[test]
    fn creating_a_voice_is_refused_locally_when_the_input_is_unfit() {
        let fake = serve(respond(200, r#"{"id":"voice_new"}"#));
        let url = voices_url(&fake);
        let lib = library(&url);
        let big = vec![0u8; MAX_REFERENCE_AUDIO_BYTES + 1];
        let cases = [
            NewVoice {
                consent: false,
                ..new_voice(b"x")
            },
            NewVoice {
                ref_text: "  \n",
                ..new_voice(b"x")
            },
            NewVoice {
                name: "   ",
                ..new_voice(b"x")
            },
            new_voice(b""),
            new_voice(&big),
        ];
        for case in &cases {
            assert!(create_voice(&lib, case).is_err());
        }
        assert!(
            fake.request
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "a request was sent"
        );
    }

    #[test]
    fn a_creation_reply_without_an_id_is_an_error() {
        let fake = serve(respond(200, "{}"));
        let url = voices_url(&fake);
        assert!(create_voice(&library(&url), &new_voice(b"x")).is_err());
    }

    #[test]
    fn deleting_a_voice_uses_the_id_in_the_path() {
        let fake = serve(respond(200, "{}"));
        let url = voices_url(&fake);
        delete_voice(&library(&url), "voice_a-1").unwrap();
        let text = request_text(&fake);
        assert!(
            text.starts_with("DELETE /v1/audio/voices/voice_a-1 HTTP/1.1"),
            "{text}"
        );
        assert!(text.to_lowercase().contains("authorization: bearer sk-lib"));
    }

    #[test]
    fn deleting_refuses_ids_that_could_change_the_url() {
        let fake = serve(respond(200, "{}"));
        let url = voices_url(&fake);
        let long = "a".repeat(129);
        for id in [
            "", "../x", "a/b", "a?b=1", "a#b", "a b", "voice_é", "a%2fb", &long,
        ] {
            assert!(delete_voice(&library(&url), id).is_err(), "{id:?}");
        }
        assert!(
            fake.request
                .recv_timeout(Duration::from_millis(200))
                .is_err(),
            "a request was sent"
        );
        assert!(valid_voice_id(&"a".repeat(128)));
    }

    #[test]
    fn library_errors_name_the_library() {
        let fake = serve(respond(403, r#"{"error":{"message":"not allowed"}}"#));
        let url = voices_url(&fake);
        let err = list_voices(&library(&url)).unwrap_err();
        assert!(err.starts_with(LIBRARY), "{err}");
        assert!(err.contains("not allowed"), "{err}");
    }
}
