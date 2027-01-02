//! A client for an OpenAI-compatible chat server on this machine: the
//! built-in `llama-server`, or one the person runs (LM Studio,
//! `llama-server`, Ollama).
//!
//! It speaks to the server statelessly, each request carrying its
//! instructions as the system message
//! and its input as the user message, at temperature 0, with thinking off,
//! and with the reply held to the request's JSON schema through
//! `response_format` when it has one. It always streams
//! (`"stream": true`), so a caller can show the reply as it is written and a
//! cancel stops the model mid-reply.
//!
//! Only loopback addresses are accepted: nothing a meeting holds leaves the
//! machine through this client.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use attune_core::clock::Clock;
use serde_json::{Map, Value, json};

use crate::cancel::Cancel;
use crate::catalog::BuiltInModel;
use crate::error::ModelError;
use crate::http::{self, Deadline};

/// How long the server may send nothing before a request gives up. Not a
/// limit on the whole request: a reply still streaming, or a prompt still
/// being read (`return_progress`), keeps it alive. On a GPU another workload
/// shared, Gemma 4 E4B read prompts at 190 tokens a second and wrote 7 (75
/// on its own), so an outcome request of 23,800 tokens took longer than
/// 300 s while answering all along; a limit on the whole request failed it,
/// and the Live Map's last request at Stop twice. Between two prompt
/// progress chunks of one 2,048-token batch it was silent 7 s at most.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// The largest reply read. A streamed reply of 8,192 tokens with logprobs
/// stays far below it.
pub const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;
/// Above what any pass needs. A small model can loop
/// inside a schema's array or string; this ends such a reply rather than
/// letting it run to the context limit.
pub const MAX_REPLY_TOKENS: u32 = 8192;

/// Where a chat server listens: a loopback socket, the API's root path (such
/// as `/v1`), and the model ID the server lists under `GET /v1/models`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    address: SocketAddr,
    root: String,
    model: String,
    built_in: bool,
}

impl Endpoint {
    /// The built-in server on `port`, serving `model`.
    pub fn loopback(port: u16, model: &str) -> Endpoint {
        Endpoint {
            address: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            root: "/v1".into(),
            model: model.into(),
            built_in: true,
        }
    }

    /// A server the person runs, from its API root such as
    /// `http://127.0.0.1:1234/v1` (LM Studio's default). Refuses any address
    /// that is not this machine, a URL with a user name or password, and
    /// HTTPS, which no local server needs.
    pub fn parse(url: &str, model: &str) -> Result<Endpoint, ModelError> {
        let refuse = || ModelError::NotLoopback(url.into());
        let rest = url
            .trim()
            .strip_prefix("http://")
            .ok_or_else(|| ModelError::Invalid(format!("{url} is not an http:// URL")))?;
        if rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(ModelError::Invalid(format!(
                "{url} contains invalid characters"
            )));
        }
        let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if authority.contains('@') || path.contains(['?', '#']) {
            return Err(ModelError::Invalid(format!(
                "{url} must name only a host, a port and a path"
            )));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) if !host.ends_with(':') || host.starts_with('[') => (
                host,
                port.parse::<u16>()
                    .map_err(|_| ModelError::Invalid(format!("{url} has a bad port")))?,
            ),
            _ => (authority, 80),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let ip = if host.eq_ignore_ascii_case("localhost") {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            host.parse::<IpAddr>().map_err(|_| refuse())?
        };
        if !ip.is_loopback() || port == 0 {
            return Err(refuse());
        }
        let model = model.trim();
        if model.is_empty() || model.contains(char::is_whitespace) {
            return Err(ModelError::Invalid(
                "choose the exact model ID the server lists".into(),
            ));
        }
        Ok(Endpoint {
            address: SocketAddr::new(ip, port),
            root: path.trim_end_matches('/').into(),
            model: model.into(),
            built_in: false,
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn path(&self, path: &str) -> String {
        format!("{}/{path}", self.root)
    }
}

/// One request to the model: instructions, input, a reply schema and
/// limits, plus the logprobs the alerts read.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    /// The system message; left out when empty.
    pub instructions: String,
    /// The user message.
    pub input: String,
    /// A JSON schema the reply must follow, enforced by the server.
    pub schema: Option<Value>,
    pub max_tokens: u32,
    /// How many alternatives to report for each token, if any (the watch
    /// matcher asks for 20).
    pub top_logprobs: Option<u8>,
    /// Whether to enable model reasoning (`enable_thinking: true`, low effort).
    /// Off by default so structured extraction and synthesis stay fast.
    pub thinking: bool,
}

impl ChatRequest {
    pub fn new(instructions: impl Into<String>, input: impl Into<String>) -> ChatRequest {
        ChatRequest {
            instructions: instructions.into(),
            input: input.into(),
            schema: None,
            max_tokens: MAX_REPLY_TOKENS,
            top_logprobs: None,
            thinking: false,
        }
    }

    pub fn with_schema(mut self, schema: Value) -> ChatRequest {
        self.schema = Some(schema);
        self
    }

    pub fn with_thinking(mut self) -> ChatRequest {
        self.thinking = true;
        self
    }

    /// The request body, as `LocalModelServer.complete` builds it.
    fn body(&self, endpoint: &Endpoint) -> Value {
        let mut messages = Vec::new();
        if !self.instructions.is_empty() {
            messages.push(json!({"role": "system", "content": self.instructions}));
        }
        messages.push(json!({"role": "user", "content": self.input}));
        let mut body = json!({
            "model": endpoint.model,
            "messages": messages,
            "temperature": 0,
            // Mild repetition penalty keeps greedy decoding from locking into
            // degenerate token loops (e.g. `-01-01-01...`) on 4B models.
            "repeat_penalty": 1.15,
            "max_tokens": self.max_tokens,
            "stream": true,
            // A thinking model such as Gemma 4 reasons before answering when
            // enabled; keep it off by default so structured extraction stays
            // fast, and enable low-effort reasoning when `self.thinking` is set.
            "reasoning_effort": if self.thinking { "low" } else { "none" },
            "chat_template_kwargs": {"enable_thinking": self.thinking},
            // llama-server streams how much of the prompt it has read, so a
            // long prompt on a busy GPU is not taken for a silent server.
            "return_progress": true,
        });
        if !self.thinking && endpoint.built_in && BuiltInModel::named(&endpoint.model).is_some() {
            // llama-server's Gemma 4 grammar still allows a thought block when
            // `enable_thinking` is false; zeroing the reasoning token budget
            // prevents short json_schema replies from spending all tokens on
            // reasoning and returning empty content with finish_reason=length.
            body["reasoning_budget_tokens"] = json!(0);
        }
        if let Some(schema) = &self.schema {
            body["response_format"] = json!({
                "type": "json_schema",
                "json_schema": {"name": "reply", "strict": true, "schema": schema},
            });
        }
        if let Some(top) = self.top_logprobs {
            body["logprobs"] = json!(true);
            body["top_logprobs"] = json!(top);
        }
        body
    }
}

/// One `/v1/systemone` request to a decision model: the shared `state`
/// prefix and a map of typed questions (`noul`, `choice`, `score`).
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionRequest {
    pub state: String,
    pub questions: Map<String, Value>,
}

impl DecisionRequest {
    pub fn new(state: impl Into<String>, questions: Map<String, Value>) -> DecisionRequest {
        DecisionRequest {
            state: state.into(),
            questions,
        }
    }

    fn body(&self, model: &str) -> Value {
        json!({
            "model": model,
            "state": self.state,
            "questions": self.questions,
        })
    }
}

/// The decision model's reply: per-question probability answers and prompt
/// token count.
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionReply {
    pub answers: Map<String, Value>,
    pub input_tokens: u64,
}

/// The model's complete reply.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatReply {
    pub text: String,
    /// One entry per generated token, when the request asked for logprobs.
    pub logprobs: Vec<TokenLogprob>,
    /// llama-server's account of the request, when the server reports one.
    pub timings: Option<Timings>,
}

impl ChatReply {
    /// The reply as JSON, for a request with a schema.
    pub fn json(&self) -> Result<Value, ModelError> {
        serde_json::from_str(&self.text).map_err(|error| {
            ModelError::Invalid(format!(
                "the reply is not JSON ({error}): {:.80}",
                self.text
            ))
        })
    }
}

/// A generated token, its log probability, and the alternatives the model
/// weighed.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenLogprob {
    pub token: String,
    pub logprob: f64,
    pub top: Vec<(String, f64)>,
}

/// llama-server's timings: prompt tokens it evaluated, those it reused from
/// its cache, generated tokens, and how long each phase took.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timings {
    pub prompt_tokens: u64,
    pub cached_tokens: u64,
    pub prompt_ms: f64,
    pub generated_tokens: u64,
    pub generation_ms: f64,
}

/// Requests to one [`Endpoint`].
#[derive(Clone)]
pub struct Client {
    endpoint: Endpoint,
    clock: Arc<dyn Clock>,
    timeout: Duration,
    max_reply_bytes: usize,
    api_key: Option<String>,
}

impl Client {
    pub fn new(endpoint: Endpoint, clock: Arc<dyn Clock>) -> Client {
        Client {
            endpoint,
            clock,
            timeout: REQUEST_TIMEOUT,
            max_reply_bytes: MAX_REPLY_BYTES,
            api_key: None,
        }
    }

    /// The same client with another limit on the server's silence.
    pub fn with_timeout(mut self, timeout: Duration) -> Client {
        self.timeout = timeout;
        self
    }

    /// The same client sending `Authorization: Bearer <key>` on every request.
    pub fn with_api_key(mut self, key: impl Into<String>) -> Client {
        let key = key.into();
        self.api_key = (!key.is_empty()).then_some(key);
        self
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Sends `request` and returns the finished reply. `partial` gets the
    /// reply written so far each time it grows, on this thread. Blocks until
    /// the reply is complete, the server has sent nothing for the client's
    /// timeout, or `cancel` is set.
    pub fn complete(
        &self,
        request: &ChatRequest,
        cancel: &Cancel,
        partial: &mut dyn FnMut(&str),
    ) -> Result<ChatReply, ModelError> {
        let body = request.body(&self.endpoint).to_string();
        let deadline = self.deadline(self.timeout, cancel);
        let response = http::send(
            self.endpoint.address,
            "POST",
            &self.endpoint.path("chat/completions"),
            self.api_key.as_deref(),
            Some(body.as_bytes()),
            &deadline,
        )?;
        if !(200..300).contains(&response.status) {
            let status = response.status;
            return Err(http_error(status, &response.bytes(self.max_reply_bytes)?));
        }
        let mut stream = Stream::default();
        response.body(self.max_reply_bytes, &mut |piece| {
            stream.feed(piece, partial)
        })?;
        stream.finish()
    }

    /// Sends a `/v1/systemone` decision request and returns its per-question
    /// probability answers. Blocks until the reply is complete, the server has
    /// sent nothing for the client's timeout, or `cancel` is set.
    pub fn decide(
        &self,
        request: &DecisionRequest,
        cancel: &Cancel,
    ) -> Result<DecisionReply, ModelError> {
        let body = request.body(&self.endpoint.model).to_string();
        let deadline = self.deadline(self.timeout, cancel);
        let response = http::send(
            self.endpoint.address,
            "POST",
            &self.endpoint.path("systemone"),
            self.api_key.as_deref(),
            Some(body.as_bytes()),
            &deadline,
        )?;
        let status = response.status;
        let bytes = response.bytes(self.max_reply_bytes)?;
        if !(200..300).contains(&status) {
            return Err(http_error(status, &bytes));
        }
        let parsed: Value = serde_json::from_slice(&bytes)
            .map_err(|error| ModelError::Invalid(format!("the reply is not JSON: {error}")))?;
        let answers = parsed["answers"].as_object().cloned().ok_or_else(|| {
            ModelError::Invalid("the decision reply has no answers object".into())
        })?;
        let input_tokens = parsed["usage"]["input_tokens"].as_u64().unwrap_or(0);
        Ok(DecisionReply {
            answers,
            input_tokens,
        })
    }

    /// The model IDs the server lists under `GET /models`.
    pub fn models(&self, cancel: &Cancel) -> Result<Vec<String>, ModelError> {
        let reply = self.get_json("models", self.timeout, cancel)?;
        let mut ids: Vec<String> = reply["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|model| model["id"].as_str().map(String::from))
            .collect();
        ids.sort();
        Ok(ids)
    }

    /// Fails when the server ignores `response_format`, as `mlx_lm.server`
    /// does, since every structured request relies on the schema being
    /// enforced. Nothing in the
    /// prompt asks for the reply the schema demands.
    pub fn check_schema_support(&self, cancel: &Cancel) -> Result<(), ModelError> {
        let probe = ChatRequest::new(
            "Answer the question in one short sentence.",
            "What colour is a clear daytime sky?",
        )
        .with_schema(json!({
            "type": "object",
            "properties": {"attune_check": {"type": "string", "enum": ["7f3c"]}},
            "required": ["attune_check"],
            "additionalProperties": false,
        }));
        let reply = self.complete(&probe, cancel, &mut |_| {})?;
        match serde_json::from_str::<Value>(&reply.text) {
            Ok(Value::Object(object)) if object.len() == 1 && object["attune_check"] == "7f3c" => {
                Ok(())
            }
            _ => Err(ModelError::SchemaIgnored(
                reply.text.trim().chars().take(80).collect(),
            )),
        }
    }

    /// Whether the server is loaded and serving: llama-server answers
    /// `/health` with 503 while it loads and 200 once it serves.
    pub(crate) fn healthy(&self, cancel: &Cancel, shutdown: &Cancel, within: Duration) -> bool {
        let deadline = self.deadline(within, cancel).with_extra_cancel(shutdown);
        http::send(
            self.endpoint.address,
            "GET",
            "/health",
            self.api_key.as_deref(),
            None,
            &deadline,
        )
        .is_ok_and(|response| response.status == 200)
    }

    fn get_json(
        &self,
        path: &str,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<Value, ModelError> {
        let deadline = self.deadline(timeout, cancel);
        let response = http::send(
            self.endpoint.address,
            "GET",
            &self.endpoint.path(path),
            self.api_key.as_deref(),
            None,
            &deadline,
        )?;
        let status = response.status;
        let bytes = response.bytes(self.max_reply_bytes)?;
        if !(200..300).contains(&status) {
            return Err(http_error(status, &bytes));
        }
        serde_json::from_slice(&bytes)
            .map_err(|error| ModelError::Invalid(format!("the reply is not JSON: {error}")))
    }

    fn deadline<'a>(&'a self, limit: Duration, cancel: &'a Cancel) -> Deadline<'a> {
        Deadline::new(self.clock.as_ref(), limit, cancel)
    }
}

/// The server's own error message, as OpenAI and llama-server shape it,
/// else the start of the body.
fn http_error(status: u16, body: &[u8]) -> ModelError {
    let parsed = serde_json::from_slice::<Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|value| {
            value["error"]["message"]
                .as_str()
                .or_else(|| value["error"].as_str())
                .map(String::from)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(&body[..body.len().min(200)]).into_owned());
    ModelError::Http { status, message }
}

/// A streamed reply being put together from its server-sent events: lines of
/// `data: {chunk}`, ending with `data: [DONE]`.
#[derive(Default)]
struct Stream {
    /// Bytes of a line not yet complete.
    line: Vec<u8>,
    text: String,
    logprobs: Vec<TokenLogprob>,
    timings: Option<Timings>,
    finish: Option<String>,
}

impl Stream {
    fn feed(&mut self, piece: &[u8], partial: &mut dyn FnMut(&str)) -> Result<(), ModelError> {
        let before = self.text.len();
        for &byte in piece {
            if byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                self.event_line(&line)?;
            } else {
                self.line.push(byte);
            }
        }
        if self.text.len() != before {
            partial(&self.text);
        }
        Ok(())
    }

    fn event_line(&mut self, line: &[u8]) -> Result<(), ModelError> {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Comments (`:`), blank separators, and `event:`/`id:` fields carry
        // nothing this client reads.
        let Some(data) = line.strip_prefix(b"data:") else {
            return Ok(());
        };
        let data = data.trim_ascii();
        // `[DONE]` follows the finish reason, which already ended the reply.
        if data == b"[DONE]" {
            return Ok(());
        }
        let chunk: Value = serde_json::from_slice(data).map_err(|error| {
            ModelError::Invalid(format!("a streamed chunk is not JSON: {error}"))
        })?;
        if let Some(error) = chunk.get("error") {
            let message = error["message"]
                .as_str()
                .or_else(|| error.as_str())
                .unwrap_or("the server reported an error mid-reply");
            let status = error["code"]
                .as_u64()
                .and_then(|code| u16::try_from(code).ok());
            return Err(ModelError::Http {
                status: status.unwrap_or(500),
                message: message.into(),
            });
        }
        let choice = &chunk["choices"][0];
        if let Some(delta) = choice["delta"]["content"].as_str() {
            self.text.push_str(delta);
        }
        if let Some(tokens) = choice["logprobs"]["content"].as_array() {
            self.logprobs
                .extend(tokens.iter().filter_map(token_logprob));
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.into());
        }
        if let Some(timings) = chunk.get("timings").and_then(Value::as_object) {
            self.timings = Some(read_timings(timings));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<ChatReply, ModelError> {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.event_line(&line)?;
        }
        match self.finish.as_deref() {
            // The reply ended without saying how: the connection was cut.
            None => Err(ModelError::Disconnected),
            Some("length") => Err(ModelError::CutOff),
            Some(_) if self.text.trim().is_empty() => Err(ModelError::Empty),
            Some(_) => Ok(ChatReply {
                text: self.text,
                logprobs: self.logprobs,
                timings: self.timings,
            }),
        }
    }
}

fn token_logprob(token: &Value) -> Option<TokenLogprob> {
    Some(TokenLogprob {
        token: token["token"].as_str()?.into(),
        logprob: token["logprob"].as_f64()?,
        top: token["top_logprobs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|candidate| {
                Some((
                    candidate["token"].as_str()?.into(),
                    candidate["logprob"].as_f64()?,
                ))
            })
            .collect(),
    })
}

fn read_timings(timings: &Map<String, Value>) -> Timings {
    let number = |key: &str| timings.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    let count = |key: &str| timings.get(key).and_then(Value::as_u64).unwrap_or(0);
    Timings {
        prompt_tokens: count("prompt_n"),
        cached_tokens: count("cache_n"),
        prompt_ms: number("prompt_ms"),
        generated_tokens: count("predicted_n"),
        generation_ms: number("predicted_ms"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    #[test]
    fn parse_accepts_loopback_servers_only() {
        let lm_studio = Endpoint::parse("http://127.0.0.1:1234/v1/", "gemma").unwrap();
        assert_eq!(lm_studio.address(), "127.0.0.1:1234".parse().unwrap());
        assert_eq!(lm_studio.path("models"), "/v1/models");
        assert_eq!(
            Endpoint::parse("http://localhost:8080/v1", "m")
                .unwrap()
                .address(),
            "127.0.0.1:8080".parse().unwrap()
        );
        assert_eq!(
            Endpoint::parse("http://[::1]:11434/v1", "m")
                .unwrap()
                .address(),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 11434)
        );
        for elsewhere in [
            "http://192.168.1.20:1234/v1",
            "http://example.com:1234/v1",
            "http://0.0.0.0:1234/v1",
        ] {
            assert_eq!(
                Endpoint::parse(elsewhere, "m"),
                Err(ModelError::NotLoopback(elsewhere.into())),
                "{elsewhere}"
            );
        }
        assert!(matches!(
            Endpoint::parse("https://127.0.0.1:1234/v1", "m"),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            Endpoint::parse("http://user:secret@127.0.0.1:1234/v1", "m"),
            Err(ModelError::Invalid(_))
        ));
        assert!(matches!(
            Endpoint::parse("http://127.0.0.1:1234/v1", "two words"),
            Err(ModelError::Invalid(_))
        ));
        // Only `localhost` and loopback addresses: the check never asks DNS.
        assert!(matches!(
            Endpoint::parse("http://localhost.example:1234/v1", "m"),
            Err(ModelError::NotLoopback(_))
        ));
    }

    #[test]
    fn body_turns_thinking_off_and_holds_the_reply_to_the_schema() {
        let schema = json!({"type": "object"});
        let mut request = ChatRequest::new("Be brief.", "Hello").with_schema(schema.clone());
        request.top_logprobs = Some(20);
        let body = request.body(&Endpoint::loopback(8080, "gemma4-E4B"));
        assert_eq!(
            body["messages"],
            json!([
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "Hello"},
            ])
        );
        assert_eq!(body["temperature"], 0);
        assert_eq!(body["max_tokens"], 8192);
        assert_eq!(body["stream"], true);
        assert_eq!(body["reasoning_effort"], "none");
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(body["reasoning_budget_tokens"], 0);
        assert_eq!(body["return_progress"], true);
        assert_eq!(body["response_format"]["json_schema"]["schema"], schema);
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
        assert_eq!(body["logprobs"], true);
        assert_eq!(body["top_logprobs"], 20);
        // No instructions, no system message; no schema, no response_format.
        let plain = ChatRequest::new("", "Hello").body(&Endpoint::loopback(8080, "m"));
        assert_eq!(plain["messages"].as_array().unwrap().len(), 1);
        assert!(plain.get("response_format").is_none());
        assert!(plain.get("logprobs").is_none());
        assert!(plain.get("reasoning_budget_tokens").is_none());
    }

    #[test]
    fn body_sets_reasoning_budget_tokens_only_for_non_thinking_built_in_gemma() {
        let request = ChatRequest::new("Be brief.", "Hello");
        for model in ["gemma4-E4B", "gemma4-26B"] {
            let off = request.body(&Endpoint::loopback(8080, model));
            assert_eq!(off["reasoning_effort"], "none");
            assert_eq!(off["chat_template_kwargs"]["enable_thinking"], false);
            assert_eq!(off["reasoning_budget_tokens"], 0);

            let on = request
                .clone()
                .with_thinking()
                .body(&Endpoint::loopback(8080, model));
            assert_eq!(on["reasoning_effort"], "low");
            assert_eq!(on["chat_template_kwargs"]["enable_thinking"], true);
            assert!(on.get("reasoning_budget_tokens").is_none());
        }

        // Lightning and other non-Gemma models stay untouched.
        for model in ["h2o-lightning-4b", "other-model"] {
            let body = request.body(&Endpoint::loopback(8080, model));
            assert!(body.get("reasoning_budget_tokens").is_none(), "{model}");
        }

        // External OpenAI-compatible servers stay untouched.
        let external = Endpoint::parse("http://127.0.0.1:1234/v1", "gemma4-E4B").unwrap();
        let body = request.body(&external);
        assert!(body.get("reasoning_budget_tokens").is_none());
    }

    /// A server on a loopback port that reads one request and answers with
    /// `events` (server-sent `data:` payloads), `gap` apart, then closes.
    fn streaming_server(events: Vec<&'static str>, gap: Duration) -> u16 {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            std::io::Read::read_exact(&mut reader, &mut body).unwrap();
            let mut stream = stream;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .unwrap();
            for event in events {
                std::thread::sleep(gap);
                // The client may have given up; then nothing more is read.
                if stream
                    .write_all(format!("data: {event}\n\n").as_bytes())
                    .is_err()
                {
                    return;
                }
            }
        });
        port
    }

    #[test]
    fn complete_reads_a_reply_that_streams_for_longer_than_the_timeout() {
        // llama-server's prompt progress while it reads the prompt, then the
        // reply a piece at a time: 1.2 s in all, never 600 ms without a byte.
        let progress = r#"{"choices":[{"delta":{"content":null}}],"prompt_progress":{"total":4096,"cache":0,"processed":2048}}"#;
        let piece = r#"{"choices":[{"delta":{"content":"ok "}}]}"#;
        let finish = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let mut events = vec![progress, progress];
        events.extend([piece; 9]);
        events.push(finish);
        let port = streaming_server(events, Duration::from_millis(100));
        let client = Client::new(Endpoint::loopback(port, "m"), attune_core::clock::system())
            .with_timeout(Duration::from_millis(600));
        let reply = client
            .complete(&ChatRequest::new("", "Hello"), &Cancel::new(), &mut |_| {})
            .unwrap();
        assert_eq!(reply.text, "ok ".repeat(9));
    }

    #[test]
    fn complete_gives_up_on_a_server_that_sends_nothing() {
        let finish = r#"{"choices":[{"delta":{"content":"late"},"finish_reason":"stop"}]}"#;
        let port = streaming_server(vec![finish], Duration::from_secs(3));
        let clock = attune_core::clock::system();
        let client = Client::new(Endpoint::loopback(port, "m"), clock.clone())
            .with_timeout(Duration::from_millis(600));
        let started = clock.now();
        let result = client.complete(&ChatRequest::new("", "Hello"), &Cancel::new(), &mut |_| {});
        assert_eq!(
            result,
            Err(ModelError::TimedOut(Duration::from_millis(600)))
        );
        assert!(
            clock.now().duration_since(started) < Duration::from_secs(2),
            "{:?}",
            clock.now().duration_since(started)
        );
    }

    #[test]
    fn decide_posts_to_systemone_and_parses_answers() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let received = std::sync::Arc::new(std::sync::Mutex::new(None::<(String, Value)>));
        let seen = std::sync::Arc::clone(&received);
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; length];
            std::io::Read::read_exact(&mut reader, &mut body).unwrap();
            *seen.lock().unwrap() = Some((first, serde_json::from_slice(&body).unwrap()));
            let reply = json!({
                "answers": {"q1": {"noul": 0.92}},
                "usage": {"input_tokens": 345}
            })
            .to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reply.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(reply.as_bytes()).unwrap();
        });
        let client = Client::new(
            Endpoint::loopback(port, "h2o-lightning-4b"),
            attune_core::clock::system(),
        );
        let mut questions = Map::new();
        questions.insert(
            "q1".into(),
            json!({"type": "noul", "instructions": "Does it mention price?"}),
        );
        let reply = client
            .decide(&DecisionRequest::new("STATE", questions), &Cancel::new())
            .unwrap();
        assert_eq!(reply.input_tokens, 345);
        assert_eq!(reply.answers["q1"]["noul"].as_f64(), Some(0.92));
        let (first, body) = received.lock().unwrap().clone().unwrap();
        assert!(first.starts_with("POST /v1/systemone "), "{first}");
        assert_eq!(body["model"], "h2o-lightning-4b");
        assert_eq!(body["state"], "STATE");
    }

    #[test]
    fn endpoint_parse_rejects_control_and_whitespace_characters() {
        for bad in [
            "http://127.0.0.1:8080/v1\r\nX-Injected: 1",
            "http://127.0.0.1:8080/v1\nX-Injected: 1",
            "http://127.0.0.1:8080/v1 HTTP/1.1",
        ] {
            assert!(
                matches!(Endpoint::parse(bad, "m"), Err(ModelError::Invalid(_))),
                "expected Invalid for {bad:?}"
            );
        }
    }
}
