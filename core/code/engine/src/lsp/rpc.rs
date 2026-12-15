//! JSON-RPC 2.0 over LSP's base protocol (`Content-Length: n\r\n\r\n<n bytes of JSON>`),
//! written for Senko. The reader is fed bytes as they arrive (`Reader::push`), from whatever
//! carries them (a host's pipe pump, an SSH channel, a test), and never blocks.
//!
//! Everything here comes from a server and is untrusted: the header is bounded
//! (`MAX_HEADER_BYTES`), a body over `MAX_MESSAGE_BYTES` is refused from its header alone (it is
//! never buffered), and a message that is not a JSON-RPC object is a protocol error.

use super::{MAX_HEADER_BYTES, MAX_MESSAGE_BYTES};
use serde_json::{Map, Value, json};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
/// LSP: the request was cancelled (`$/cancelRequest`).
pub const REQUEST_CANCELLED: i64 = -32800;
/// LSP: the document changed under the request.
pub const CONTENT_MODIFIED: i64 = -32801;

/// Longest method name or string id taken from a server.
pub const MAX_METHOD_BYTES: usize = 256;
pub const MAX_ID_BYTES: usize = 256;
/// Longest error message kept from a server's response.
pub const MAX_ERROR_MESSAGE_BYTES: usize = 1 << 10;

/// A request id. The client's own ids are numbers; a server's may be either.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RpcId {
    Number(i64),
    String(String),
}

impl RpcId {
    pub fn to_value(&self) -> Value {
        match self {
            RpcId::Number(n) => Value::from(*n),
            RpcId::String(s) => Value::from(s.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResponseError {
    pub code: i64,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Request {
        id: RpcId,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// `id` is `None` for an error answering a message the server could not read.
    Response {
        id: Option<RpcId>,
        outcome: Result<Value, ResponseError>,
    },
}

/// Why reading stopped. Either one stops the client.
#[derive(Debug, Clone, PartialEq)]
pub enum ReadError {
    /// A header or body that is not LSP's base protocol / JSON-RPC.
    Protocol(String),
    /// A message larger than `MAX_MESSAGE_BYTES`.
    Flood,
}

/// `text` cut to at most `max` bytes, at a character boundary.
pub fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

pub fn frame(message: &Value) -> Vec<u8> {
    let body = message.to_string();
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

pub fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

pub fn response(id: &RpcId, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id.to_value(), "result": result})
}

pub fn error_response(id: &RpcId, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id.to_value(), "error": {"code": code, "message": message}})
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Header,
    Body(usize),
}

/// Splits fed bytes into message bodies. Holds at most one header (`MAX_HEADER_BYTES`) or one
/// body (`MAX_MESSAGE_BYTES`) plus the last feed.
#[derive(Debug)]
pub struct Reader {
    buf: Vec<u8>,
    /// Bytes of `buf` already consumed (compacted once per `push`).
    start: usize,
    state: State,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Reader {
            buf: Vec::new(),
            start: 0,
            state: State::Header,
        }
    }

    /// Bytes held between messages.
    pub fn buffered(&self) -> usize {
        self.buf.capacity()
    }

    pub fn reset(&mut self) {
        *self = Reader::new();
    }

    /// Adds `bytes` and appends each complete body to `out`. After an error the reader is
    /// spent: the caller stops the client.
    pub fn push(&mut self, bytes: &[u8], out: &mut Vec<Vec<u8>>) -> Result<(), ReadError> {
        self.buf.extend_from_slice(bytes);
        let result = self.split(out);
        if result.is_err() {
            self.buf = Vec::new();
            self.start = 0;
        } else if self.start > 0 {
            self.buf.drain(..self.start);
            self.start = 0;
            if self.buf.is_empty() && self.buf.capacity() > (64 << 10) {
                self.buf = Vec::new();
            }
        }
        result
    }

    fn split(&mut self, out: &mut Vec<Vec<u8>>) -> Result<(), ReadError> {
        loop {
            let pending = &self.buf[self.start..];
            match self.state {
                State::Header => {
                    let window = &pending[..pending.len().min(MAX_HEADER_BYTES + 4)];
                    match window.windows(4).position(|w| w == b"\r\n\r\n") {
                        Some(end) => {
                            let length = parse_header(&pending[..end])?;
                            if length > MAX_MESSAGE_BYTES {
                                return Err(ReadError::Flood);
                            }
                            self.start += end + 4;
                            self.state = State::Body(length);
                        }
                        None if pending.len() > MAX_HEADER_BYTES + 3 => {
                            return Err(ReadError::Protocol("header too long".into()));
                        }
                        None => {
                            // A header is printable ASCII; say so now rather than after 4 KiB.
                            if let Some(&b) = pending.iter().find(|&&b| {
                                !(b == b'\r' || b == b'\n' || (0x20..0x7f).contains(&b))
                            }) {
                                return Err(ReadError::Protocol(format!(
                                    "byte 0x{b:02x} in a header"
                                )));
                            }
                            return Ok(());
                        }
                    }
                }
                State::Body(length) => {
                    if pending.len() < length {
                        return Ok(());
                    }
                    out.push(pending[..length].to_vec());
                    self.start += length;
                    self.state = State::Header;
                }
            }
        }
    }
}

/// The `Content-Length` of a header block (without its final blank line). Header names are
/// case-insensitive; `Content-Type` and other well-formed fields are ignored.
fn parse_header(block: &[u8]) -> Result<usize, ReadError> {
    let bad = |why: &str| ReadError::Protocol(why.to_string());
    let text = std::str::from_utf8(block).map_err(|_| bad("header is not ASCII"))?;
    let mut length = None;
    for line in text.split("\r\n") {
        if !line
            .bytes()
            .all(|b| (0x20..0x7f).contains(&b) || b == b'\t')
        {
            return Err(bad("control character in a header"));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| bad("header line without a colon"))?;
        let token = |b: u8| b.is_ascii_alphanumeric() || b"-_!#$%&'*+.^`|~".contains(&b);
        if name.is_empty() || !name.bytes().all(token) {
            return Err(bad("malformed header name"));
        }
        if name.eq_ignore_ascii_case("content-length") {
            let value = value.trim_matches([' ', '\t']);
            if value.is_empty() || value.len() > 10 || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad("Content-Length is not a number"));
            }
            if length.is_some() {
                return Err(bad("two Content-Length fields"));
            }
            length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| bad("Content-Length is not a number"))?,
            );
        }
    }
    length.ok_or_else(|| bad("no Content-Length"))
}

fn id_of(value: &Value) -> Result<Option<RpcId>, ReadError> {
    match value {
        Value::Null => Ok(None),
        Value::Number(n) => n
            .as_i64()
            .map(|n| Some(RpcId::Number(n)))
            .ok_or_else(|| ReadError::Protocol("id is not an integer".into())),
        Value::String(s) if s.len() <= MAX_ID_BYTES => Ok(Some(RpcId::String(s.clone()))),
        Value::String(_) => Err(ReadError::Protocol("id too long".into())),
        _ => Err(ReadError::Protocol("id is not a number or string".into())),
    }
}

/// Reads one body as a JSON-RPC message.
pub fn parse(body: &[u8]) -> Result<Message, ReadError> {
    let bad = |why: &str| ReadError::Protocol(why.to_string());
    let value: Value = serde_json::from_slice(body).map_err(|_| bad("body is not JSON"))?;
    let Value::Object(mut object) = value else {
        return Err(bad("message is not an object"));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(bad("not JSON-RPC 2.0"));
    }
    let id = match object.get("id") {
        Some(v) => id_of(v)?,
        None => None,
    };
    let has_id = object.contains_key("id");
    let params = object.remove("params").unwrap_or(Value::Null);
    match object.remove("method") {
        Some(Value::String(method)) => {
            if method.is_empty() || method.len() > MAX_METHOD_BYTES {
                return Err(bad("method name length"));
            }
            match id {
                Some(id) => Ok(Message::Request { id, method, params }),
                None if has_id => Err(bad("request with a null id")),
                None => Ok(Message::Notification { method, params }),
            }
        }
        Some(_) => Err(bad("method is not a string")),
        None => {
            if !has_id {
                return Err(bad("neither a request, a notification nor a response"));
            }
            let outcome = match (object.remove("result"), object.remove("error")) {
                (Some(result), None) => Ok(result),
                (None, Some(Value::Object(error))) => Err(response_error(&error)?),
                _ => return Err(bad("response needs exactly one of result and error")),
            };
            Ok(Message::Response { id, outcome })
        }
    }
}

fn response_error(error: &Map<String, Value>) -> Result<ResponseError, ReadError> {
    let code = error
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| ReadError::Protocol("error without an integer code".into()))?;
    let message = error.get("message").and_then(Value::as_str).unwrap_or("");
    Ok(ResponseError {
        code,
        message: cut(message, MAX_ERROR_MESSAGE_BYTES),
    })
}
