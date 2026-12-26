//! A local HTTP/1.1 server that plays a planner provider in tests: it
//! records each request and answers as the test scripts it, streaming
//! chunk by chunk. One request per connection.

use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How long a test waits for the client.
pub const WAIT: Duration = Duration::from_secs(5);

pub struct MockHttp {
    port: u16,
    requests: mpsc::Receiver<MockRequest>,
    task: JoinHandle<()>,
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct MockRequest {
    pub method: String,
    /// Path and query.
    pub path: String,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Value,
    stream: TcpStream,
}

impl MockHttp {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (tx, requests) = mpsc::channel(16);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(r) = read_request(stream).await {
                        let _ = tx.send(r).await;
                    }
                });
            }
        });
        MockHttp {
            port,
            requests,
            task,
        }
    }

    /// `http://127.0.0.1:<port>` followed by `path`.
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The next request.
    pub async fn request(&mut self) -> MockRequest {
        tokio::time::timeout(WAIT, self.requests.recv())
            .await
            .expect("a request in time")
            .expect("the server is running")
    }

    /// True if no request arrives within `d`.
    pub async fn quiet_for(&mut self, d: Duration) -> bool {
        tokio::time::timeout(d, self.requests.recv()).await.is_err()
    }
}

async fn read_request(mut stream: TcpStream) -> Option<MockRequest> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let (head_len, method, path, headers) = loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut hs = [httparse::EMPTY_HEADER; 64];
        let mut req = httparse::Request::new(&mut hs);
        if let httparse::Status::Complete(len) = req.parse(&buf).ok()? {
            let headers: Vec<(String, String)> = req
                .headers
                .iter()
                .map(|h| {
                    (
                        h.name.to_ascii_lowercase(),
                        String::from_utf8_lossy(h.value).into_owned(),
                    )
                })
                .collect();
            break (len, req.method?.to_string(), req.path?.to_string(), headers);
        }
    };
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let mut rest = buf.split_off(head_len);
    let body = if let Some(len) = header("content-length") {
        let len: usize = len.trim().parse().ok()?;
        while rest.len() < len {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            rest.extend_from_slice(&chunk[..n]);
        }
        rest.truncate(len);
        rest
    } else if header("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        dechunk(&mut stream, rest).await?
    } else {
        Vec::new()
    };
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).ok()?
    };
    Some(MockRequest {
        method,
        path,
        headers,
        body,
        stream,
    })
}

async fn dechunk(stream: &mut TcpStream, mut buf: Vec<u8>) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(i) = buf.windows(2).position(|w| w == b"\r\n") {
            let size_line = std::str::from_utf8(&buf[..i]).ok()?;
            let size = usize::from_str_radix(size_line.split(';').next()?.trim(), 16).ok()?;
            if buf.len() >= i + 2 + size + 2 {
                if size == 0 {
                    return Some(out);
                }
                out.extend_from_slice(&buf[i + 2..i + 2 + size]);
                buf.drain(..i + 2 + size + 2);
                continue;
            }
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        529 => "Overloaded",
        _ => "Status",
    }
}

impl MockRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// Answer with a whole body.
    pub async fn respond(
        mut self,
        status: u16,
        extra: &[(&str, &str)],
        content_type: &str,
        body: &str,
    ) {
        let mut head = format!(
            "HTTP/1.1 {status} {}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n",
            reason(status),
            body.len()
        );
        for (k, v) in extra {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = self.stream.write_all(head.as_bytes()).await;
        let _ = self.stream.write_all(body.as_bytes()).await;
        let _ = self.stream.shutdown().await;
    }

    /// Answer with a binary body.
    pub async fn respond_bytes(mut self, status: u16, content_type: &str, body: &[u8]) {
        let head = format!(
            "HTTP/1.1 {status} {}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            reason(status),
            body.len()
        );
        let _ = self.stream.write_all(head.as_bytes()).await;
        let _ = self.stream.write_all(body).await;
        let _ = self.stream.shutdown().await;
    }

    /// Send `head` (its lines, without the blank one) and `body` as they
    /// are, then close: for answers that break off, or have headers of
    /// their own.
    pub async fn respond_raw(mut self, head: &str, body: &[u8]) {
        let head = format!("{head}\r\nconnection: close\r\n\r\n");
        let _ = self.stream.write_all(head.as_bytes()).await;
        let _ = self.stream.write_all(body).await;
        let _ = self.stream.shutdown().await;
    }

    /// Start a chunked body, sent piece by piece.
    pub async fn stream(mut self, status: u16, content_type: &str) -> MockStream {
        let head = format!(
            "HTTP/1.1 {status} {}\r\ncontent-type: {content_type}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            reason(status)
        );
        self.stream
            .write_all(head.as_bytes())
            .await
            .expect("write the head");
        MockStream {
            stream: self.stream,
        }
    }
}

pub struct MockStream {
    stream: TcpStream,
}

impl MockStream {
    /// One chunk of the body. False if the client is gone.
    pub async fn send(&mut self, data: &str) -> bool {
        let frame = format!("{:x}\r\n{data}\r\n", data.len());
        self.stream.write_all(frame.as_bytes()).await.is_ok() && self.stream.flush().await.is_ok()
    }

    /// End the body.
    pub async fn end(mut self) {
        let _ = self.stream.write_all(b"0\r\n\r\n").await;
        let _ = self.stream.shutdown().await;
    }

    /// Break the connection mid-body.
    pub async fn cut(self) {
        drop(self.stream);
    }

    /// True once the client has closed the connection (within `within`).
    pub async fn closed_by_client(&mut self, within: Duration) -> bool {
        let mut b = [0u8; 64];
        let wait = async {
            loop {
                match self.stream.read(&mut b).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        };
        tokio::time::timeout(within, wait).await.is_ok()
    }
}

/// A planner that answers from a function, streaming the reply line by
/// line as a provider would: for tests and simulations. It keeps every
/// request it is sent.
pub struct ScriptedPlanner {
    model: String,
    answer: Box<Answer>,
    /// Why each reply stops, in order; past the last, `Done`.
    stops: Vec<super::StopReason>,
    /// Which replies ask no model.
    unasked: std::ops::Range<usize>,
    requests: std::sync::Mutex<Vec<super::PlanRequest>>,
}

type Answer = dyn Fn(&super::PlanRequest) -> Result<String, super::PlannerError> + Send + Sync;

impl ScriptedPlanner {
    pub fn new(
        model: &str,
        answer: impl Fn(&super::PlanRequest) -> Result<String, super::PlannerError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        ScriptedPlanner {
            model: model.into(),
            answer: Box::new(answer),
            stops: Vec::new(),
            unasked: 0..0,
            requests: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Why each reply stops, in order (a reply cut off at the output limit:
    /// [`super::StopReason::MaxTokens`]); past the last, `Done`.
    pub fn stopping(mut self, stops: impl IntoIterator<Item = super::StopReason>) -> Self {
        self.stops = stops.into_iter().collect();
        self
    }

    /// The replies for which no model is asked
    /// ([`super::PlanOutcome::asked`]).
    pub fn unasked(self, replies: std::ops::Range<usize>) -> Self {
        ScriptedPlanner {
            unasked: replies,
            ..self
        }
    }

    /// One reply per request, in order; past the last, an error.
    pub fn replies<S: Into<String>>(model: &str, replies: impl IntoIterator<Item = S>) -> Self {
        let replies: Vec<String> = replies.into_iter().map(Into::into).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        Self::new(model, move |_| {
            let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            replies.get(i).cloned().ok_or_else(|| {
                super::PlannerError::Protocol(format!("no reply scripted for request {}", i + 1))
            })
        })
    }

    /// The requests so far, oldest first.
    pub fn requests(&self) -> Vec<super::PlanRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl super::Planner for ScriptedPlanner {
    fn name(&self) -> &'static str {
        "scripted"
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn plan<'a>(&'a self, req: &'a super::PlanRequest) -> super::PlanFuture<'a> {
        let index = {
            let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            requests.push(req.clone());
            requests.len() - 1
        };
        let stop = self
            .stops
            .get(index)
            .cloned()
            .unwrap_or(super::StopReason::Done);
        let answer = (self.answer)(req);
        let model = self.model.clone();
        let asked = !self.unasked.contains(&index);
        // About four characters a token, as the accounting needs a count.
        let chars: usize = req.system.len()
            + req
                .turns
                .iter()
                .map(|t| match t {
                    super::Turn::User(parts) => super::joined_text(parts).len(),
                    super::Turn::Assistant(r) => r.text.len(),
                })
                .sum::<usize>();
        let input = (chars / 4) as u64;
        Box::pin(async move {
            let text = answer?;
            Ok(super::spawn_reply(
                std::time::Instant::now(),
                super::http::Redact::new(None),
                move |mut sink| async move {
                    for line in text.split_inclusive('\n') {
                        if !sink.push(line).await {
                            return Ok(sink.outcome(
                                super::StopReason::Abandoned,
                                super::Usage::default(),
                                model,
                                None,
                            ));
                        }
                    }
                    let output = (text.len() / 4) as u64;
                    let usage = super::Usage {
                        input_tokens: input,
                        output_tokens: output,
                        cached_tokens: 0,
                        total_tokens: input + output,
                    };
                    let mut out = sink.outcome(stop, usage, model, None);
                    out.asked = asked;
                    Ok(out)
                },
            ))
        })
    }
}
