//! Shared HTTP plumbing: agents with explicit timeouts and readable errors.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

const STT_BASE_TOTAL: Duration = Duration::from_secs(60);
const STT_MAX_TOTAL: Duration = Duration::from_secs(900);
/// The longest a transcription of an audio file may take.
const STT_FILE_MAX_TOTAL: Duration = Duration::from_secs(1800);
/// A conservative low bitrate (32 kbps), so a file's duration is not overestimated.
const STT_FILE_BYTES_PER_SECOND: u64 = 4000;
const MAX_BINARY_BODY: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub connect: Duration,
    pub total: Duration,
}

impl Timeouts {
    pub const LLM: Self = Self::secs(10, 120);
    /// A request with an image: the model first reads up to a few thousand image
    /// tokens, which a local model on one GPU takes tens of seconds for.
    pub const VISION: Self = Self::secs(10, 240);
    /// Speech synthesis on a CPU server, which may need 2.5 s per second of
    /// speech: a 600-character piece (about 40 s of speech) takes over a minute.
    pub const SPEECH: Self = Self::secs(10, 240);
    /// Connection tests and the model list.
    pub const PROBE: Self = Self::secs(10, 15);

    /// Speech-to-text: a fixed allowance for the server plus one second per second of
    /// audio (recordings run up to 10 minutes), capped at 15 minutes.
    pub fn stt_for_audio(audio: Duration) -> Self {
        let total = (STT_BASE_TOTAL + audio).min(STT_MAX_TOTAL);
        Self {
            connect: Duration::from_secs(10),
            total,
        }
    }

    /// Speech-to-text for a file of unknown duration: assume 4000 bytes per second
    /// (32 kbps, a low bitrate, so long files get enough time), capped at 30 minutes.
    pub fn stt_for_file(bytes: usize) -> Self {
        let estimate = Duration::from_secs(bytes as u64 / STT_FILE_BYTES_PER_SECOND);
        Self {
            connect: Duration::from_secs(10),
            total: (STT_BASE_TOTAL + estimate).min(STT_FILE_MAX_TOTAL),
        }
    }

    const fn secs(connect: u64, total: u64) -> Self {
        Self {
            connect: Duration::from_secs(connect),
            total: Duration::from_secs(total),
        }
    }
}

pub struct Reply {
    pub status: u16,
    pub body: String,
}

impl Reply {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// A reply whose body is raw bytes, such as synthesized audio.
pub struct BinaryReply {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl BinaryReply {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

fn agent(timeouts: Timeouts) -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_connect(Some(timeouts.connect))
            .timeout_global(Some(timeouts.total))
            .http_status_as_error(false)
            .user_agent(concat!("my-ai-buddy/", env!("CARGO_PKG_VERSION")))
            .build(),
    )
}

fn explain(error: ureq::Error) -> String {
    match error {
        ureq::Error::Timeout(which) => format!("timed out ({which})"),
        ureq::Error::HostNotFound => "host not found".into(),
        ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            "connection refused (is the server running?)".into()
        }
        other => other.to_string(),
    }
}

fn read(mut response: ureq::http::Response<ureq::Body>) -> Result<Reply, String> {
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(8 * 1024 * 1024)
        .lossy_utf8(true)
        .read_to_string()
        .map_err(explain)?;
    Ok(Reply { status, body })
}

const UPLOAD_CHUNK: usize = 16 * 1024;

struct UploadReader<'a, F: FnOnce()> {
    body: &'a [u8],
    pos: usize,
    on_uploaded: Option<F>,
    cancel: Option<&'a AtomicBool>,
}

impl<F: FnOnce()> std::io::Read for UploadReader<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Failing the read aborts the request, so a cancelled upload stops sending.
        if self.cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(std::io::Error::other("cancelled"));
        }
        let remaining = &self.body[self.pos..];
        if remaining.is_empty() {
            if let Some(done) = self.on_uploaded.take() {
                done();
            }
            return Ok(0);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        // Hold back the final byte for one last read() so `on_uploaded` fires
        // only after ureq has finished writing all preceding chunks to the
        // transport (ureq stops calling read() once Content-Length bytes are
        // satisfied, without an extra EOF read).
        let n = if remaining.len() > 1 {
            (remaining.len() - 1).min(buf.len()).min(UPLOAD_CHUNK)
        } else {
            1
        };
        buf[..n].copy_from_slice(&remaining[..n]);
        self.pos += n;
        if self.pos == self.body.len()
            && let Some(done) = self.on_uploaded.take()
        {
            done();
        }
        Ok(n)
    }
}

pub fn post(
    url: &str,
    headers: &[(&str, String)],
    content_type: &str,
    body: &[u8],
    timeouts: Timeouts,
) -> Result<Reply, String> {
    let mut request = agent(timeouts).post(url).content_type(content_type);
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    read(request.send(body).map_err(explain)?)
}

/// Sends a POST request with an explicit `Content-Length` while streaming
/// `body` in chunks, calling `on_uploaded` once all bytes have been handed off
/// to the connection and the client is waiting for the server's reply. Setting
/// `cancel` stops the upload; the wait for the reply cannot be interrupted.
pub fn post_with_upload_done(
    url: &str,
    headers: &[(&str, String)],
    content_type: &str,
    body: &[u8],
    timeouts: Timeouts,
    cancel: Option<&AtomicBool>,
    on_uploaded: impl FnOnce(),
) -> Result<Reply, String> {
    let mut request = agent(timeouts)
        .post(url)
        .content_type(content_type)
        .header("Content-Length", body.len().to_string());
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let mut reader = UploadReader {
        body,
        pos: 0,
        on_uploaded: Some(on_uploaded),
        cancel,
    };
    read(
        request
            .send(ureq::SendBody::from_reader(&mut reader))
            .map_err(explain)?,
    )
}

pub fn get(url: &str, headers: &[(&str, String)], timeouts: Timeouts) -> Result<Reply, String> {
    let mut request = agent(timeouts).get(url);
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    read(request.call().map_err(explain)?)
}

pub fn post_binary(
    url: &str,
    headers: &[(&str, String)],
    content_type: &str,
    body: &[u8],
    timeouts: Timeouts,
) -> Result<BinaryReply, String> {
    let mut request = agent(timeouts).post(url).content_type(content_type);
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let mut response = request.send(body).map_err(explain)?;
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_BINARY_BODY)
        .read_to_vec()
        .map_err(explain)?;
    Ok(BinaryReply {
        status,
        content_type,
        body,
    })
}

pub fn delete(url: &str, headers: &[(&str, String)], timeouts: Timeouts) -> Result<Reply, String> {
    let mut request = agent(timeouts).delete(url);
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    read(request.call().map_err(explain)?)
}

/// A file attached to a multipart form.
pub struct FilePart<'a> {
    pub field: &'a str,
    pub filename: &'a str,
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

pub fn boundary() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "mab-{nanos:x}-{:x}",
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

// Reuse(http, multipart): build a multipart/form-data body with one file part
/// Text fields first, then the file part. Quotes and line breaks in names are
/// replaced, so no name can end its header or start another part.
pub fn multipart(boundary: &str, fields: &[(&str, &str)], file: &FilePart) -> Vec<u8> {
    let safe = |name: &str| name.replace(['"', '\r', '\n'], "_");
    let mut body = Vec::with_capacity(file.bytes.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{value}\r\n",
                safe(name)
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            safe(file.field),
            safe(file.filename),
            safe(file.content_type)
        )
        .as_bytes(),
    );
    body.extend_from_slice(file.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// `base` without a trailing slash, plus `suffix`, unless `base` already ends with it.
pub fn join_endpoint(base: &str, suffix: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with(suffix) {
        base.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

/// A short, single-line description of an error response body.
pub fn error_detail(body: &str) -> String {
    let from_json = serde_json::from_str::<Value>(body).ok().and_then(|v| {
        let candidates = [
            &v["error"]["message"],
            &v["error"],
            &v["message"],
            &v["detail"],
        ];
        candidates
            .iter()
            .find_map(|c| c.as_str().map(str::to_string))
    });
    let text = from_json.unwrap_or_else(|| body.to_string());
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let shortened: String = one_line.chars().take(200).collect();
    if one_line.chars().count() > 200 {
        format!("{shortened}...")
    } else {
        shortened
    }
}

/// The body of a successful reply, or a message naming the service and the status.
pub fn expect_success(service: &str, reply: Reply) -> Result<String, String> {
    if reply.is_success() {
        return Ok(reply.body);
    }
    let detail = error_detail(&reply.body);
    Err(if detail.is_empty() {
        format!("{service} returned HTTP {}", reply.status)
    } else {
        format!("{service} returned HTTP {}: {detail}", reply.status)
    })
}

// Reuse(http, models): fetch an OpenAI-style /models list as sorted ids
/// Fetches an OpenAI-style model list (`{"data": [{"id": ...}]}`) and returns
/// its ids, sorted and unique.
pub fn list_models(
    service: &str,
    url: &str,
    headers: &[(&str, String)],
) -> Result<Vec<String>, String> {
    let reply =
        get(url, headers, Timeouts::PROBE).map_err(|e| format!("{service} at {url}: {e}"))?;
    let text = expect_success(service, reply)?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|_| format!("{service} sent a model list that is not JSON"))?;
    let models = parse_model_ids(&json);
    if models.is_empty() {
        return Err(format!("{service} listed no models"));
    }
    Ok(models)
}

/// The `/models` URL for a base URL that may already end in the service's own
/// endpoint (`endpoint_suffix`) or in `/models`.
pub fn models_endpoint(base_url: &str, endpoint_suffix: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let root = [endpoint_suffix, "/models"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base);
    format!("{root}/models")
}

pub(crate) fn parse_model_ids(body: &Value) -> Vec<String> {
    let mut ids: Vec<String> = body["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[cfg(test)]
pub mod testing {
    //! A one-shot fake HTTP server for tests.

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    pub enum Behavior {
        Respond {
            status: u16,
            body: String,
        },
        /// Raw bytes with their own Content-Type, such as audio.
        RespondBytes {
            status: u16,
            content_type: String,
            body: Vec<u8>,
        },
        /// Accept and read the request, then never answer.
        Hang,
    }

    pub struct Fake {
        pub base_url: String,
        pub request: mpsc::Receiver<Vec<u8>>,
    }

    fn header_end(buf: &[u8]) -> Option<usize> {
        buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
    }

    fn content_length(head: &str) -> usize {
        head.lines()
            .find_map(|l| {
                let (name, value) = l.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())?
            })
            .unwrap_or(0)
    }

    pub fn serve(behavior: Behavior) -> Fake {
        serve_sequence(vec![behavior])
    }

    /// Answers one connection per behavior, in order.
    pub fn serve_sequence(behaviors: Vec<Behavior>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base_url = format!("http://{}/v1", listener.local_addr().expect("addr"));
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for behavior in behaviors {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                handle(&mut stream, behavior, &tx);
            }
        });
        Fake {
            base_url,
            request: rx,
        }
    }

    fn handle(stream: &mut std::net::TcpStream, behavior: Behavior, tx: &mpsc::Sender<Vec<u8>>) {
        {
            let mut data = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                if let Some(end) = header_end(&data) {
                    let head = String::from_utf8_lossy(&data[..end]).to_string();
                    if data.len() >= end + content_length(&head) {
                        break;
                    }
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => data.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = tx.send(data);
            match behavior {
                Behavior::Respond { status, body } => {
                    let reply = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes());
                }
                Behavior::RespondBytes {
                    status,
                    content_type,
                    body,
                } => {
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
                Behavior::Hang => thread::sleep(Duration::from_secs(5)),
            }
        }
    }

    /// The next raw request as text (binary parts are lossy-converted).
    pub fn request_text(fake: &Fake) -> String {
        let bytes = fake
            .request
            .recv_timeout(Duration::from_secs(5))
            .expect("request seen");
        String::from_utf8_lossy(&bytes).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use testing::{Behavior, request_text, serve};

    #[test]
    fn binary_posts_return_the_bytes_and_content_type_intact() {
        let audio: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        let fake = serve(Behavior::RespondBytes {
            status: 200,
            content_type: "audio/wav".into(),
            body: audio.clone(),
        });
        let url = format!("{}/x", fake.base_url);
        let reply = post_binary(&url, &[], "application/json", b"{}", Timeouts::PROBE).unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.content_type.as_deref(), Some("audio/wav"));
        assert_eq!(reply.body, audio);
    }

    #[test]
    fn delete_sends_a_delete_with_headers() {
        let fake = serve(Behavior::Respond {
            status: 204,
            body: String::new(),
        });
        let url = format!("{}/voices/a", fake.base_url);
        let reply = delete(
            &url,
            &[("Authorization", "Bearer k".into())],
            Timeouts::PROBE,
        )
        .unwrap();
        assert!(reply.is_success());
        let request = request_text(&fake);
        assert!(
            request.starts_with("DELETE /v1/voices/a HTTP/1.1"),
            "{request}"
        );
        assert!(request.to_lowercase().contains("authorization: bearer k"));
    }

    #[test]
    fn multipart_layout() {
        let file = FilePart {
            field: "audio",
            filename: "a.wav",
            content_type: "audio/wav",
            bytes: b"DATA",
        };
        let text = String::from_utf8(multipart("B", &[("name", "n")], &file)).unwrap();
        assert!(
            text.starts_with("--B\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nn\r\n")
        );
        assert!(text.ends_with(
            "name=\"audio\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nDATA\r\n--B--\r\n"
        ));
    }

    #[test]
    fn names_cannot_break_out_of_their_header() {
        let file = FilePart {
            field: "audio",
            filename: "x\"\r\nContent-Type: text/evil\r\n\r\n",
            content_type: "audio/wav",
            bytes: b"DATA",
        };
        let text = String::from_utf8(multipart("B", &[], &file)).unwrap();
        assert!(!text.contains("\nContent-Type: text/evil"), "{text}");
        assert!(
            text.contains("filename=\"x___Content-Type: text/evil____\""),
            "{text}"
        );
    }

    #[test]
    fn parses_model_lists() {
        let body =
            serde_json::json!({"data": [{"id": "b"}, {"id": "a"}, {"id": "b"}, {"object": "x"}]});
        assert_eq!(parse_model_ids(&body), vec!["a", "b"]);
        assert!(parse_model_ids(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn joins_endpoints_without_doubling() {
        assert_eq!(
            join_endpoint("http://h/v1", "/audio/transcriptions"),
            "http://h/v1/audio/transcriptions"
        );
        assert_eq!(
            join_endpoint("http://h/v1/", "/models"),
            "http://h/v1/models"
        );
        assert_eq!(
            join_endpoint("http://h/v1/models", "/models"),
            "http://h/v1/models"
        );
    }

    #[test]
    fn error_detail_prefers_the_servers_message() {
        assert_eq!(
            error_detail(r#"{"error":{"message":"bad model"}}"#),
            "bad model"
        );
        assert_eq!(error_detail(r#"{"detail":"nope"}"#), "nope");
        assert_eq!(error_detail("plain\ntext  here"), "plain text here");
        assert!(error_detail(&"x".repeat(500)).ends_with("..."));
    }

    #[test]
    fn post_with_upload_done_sends_content_length_and_fires_before_reply() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, mpsc};
        use std::time::Instant;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = mpsc::channel();
        let uploaded = Arc::new(AtomicBool::new(false));
        let uploaded_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
        let server_replied_at = Arc::new(std::sync::Mutex::new(None::<Instant>));
        let server_replied_at_bg = Arc::clone(&server_replied_at);

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut expected = None;
            loop {
                if let Some(want) = expected
                    && data.len() >= want
                {
                    break;
                }
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        data.extend_from_slice(&chunk[..n]);
                        if expected.is_none()
                            && let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            let head = String::from_utf8_lossy(&data[..end]);
                            let len = head
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            expected = Some(end + 4 + len);
                        }
                    }
                }
            }
            let _ = req_tx.send(data);
            // Simulate server-side transcription work after upload finishes.
            std::thread::sleep(Duration::from_millis(120));
            *server_replied_at_bg.lock().unwrap() = Some(Instant::now());
            let body = r#"{"text":"ok"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        });

        let payload = vec![b'a'; 40_000];
        let uploaded_flag = Arc::clone(&uploaded);
        let uploaded_time = Arc::clone(&uploaded_at);
        let reply = post_with_upload_done(
            &format!("http://{addr}/v1/audio/transcriptions"),
            &[],
            "application/octet-stream",
            &payload,
            Timeouts::PROBE,
            None,
            move || {
                uploaded_flag.store(true, Ordering::SeqCst);
                *uploaded_time.lock().unwrap() = Some(Instant::now());
            },
        )
        .unwrap();
        handle.join().unwrap();

        assert_eq!(reply.status, 200);
        assert!(uploaded.load(Ordering::SeqCst), "on_uploaded must fire");
        let up = uploaded_at.lock().unwrap().unwrap();
        let rep = server_replied_at.lock().unwrap().unwrap();
        assert!(
            up <= rep,
            "on_uploaded should fire before the server finishes replying"
        );
        let raw = req_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..head_end]).to_lowercase();
        assert!(
            head.contains(&format!("content-length: {}", payload.len())),
            "expected explicit Content-Length header, got:\n{head}"
        );
        assert!(
            !head.contains("transfer-encoding: chunked"),
            "must not fall back to chunked encoding:\n{head}"
        );
        assert_eq!(&raw[head_end + 4..], payload.as_slice());
    }

    #[test]
    fn a_cancelled_upload_stops_sending() {
        // Never accepted: the connection still opens, and nothing is replied.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = AtomicBool::new(true);
        let mut uploaded = false;
        let result = post_with_upload_done(
            &format!("http://{addr}/v1/audio/transcriptions"),
            &[],
            "application/octet-stream",
            &[b'a'; 40_000],
            Timeouts::PROBE,
            Some(&cancel),
            || uploaded = true,
        );
        assert!(result.is_err());
        assert!(!uploaded);
        drop(listener);
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn stt_total_scales_with_audio_and_is_capped() {
        let short = Timeouts::stt_for_audio(Duration::from_secs(3));
        assert_eq!(short.total, Duration::from_secs(63));
        assert_eq!(short.connect, Duration::from_secs(10));
        let longest = Timeouts::stt_for_audio(Duration::from_secs(600));
        assert_eq!(longest.total, Duration::from_secs(660));
        let absurd = Timeouts::stt_for_audio(Duration::from_secs(100_000));
        assert_eq!(absurd.total, Duration::from_secs(900));
    }

    #[test]
    fn file_total_estimates_from_size_and_is_capped() {
        let small = Timeouts::stt_for_file(4_000 * 120);
        assert_eq!(small.total, Duration::from_secs(60 + 120));
        assert_eq!(small.connect, Duration::from_secs(10));
        let huge = Timeouts::stt_for_file(100 * 1024 * 1024);
        assert_eq!(huge.total, Duration::from_secs(1800));
    }
}
