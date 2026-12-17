//! JSON-RPC 2.0 as MCP uses it: one message per line on stdio.
//!
//! Decoding follows the spec closely, because a misread id could answer the
//! wrong request:
//!
//! * `"jsonrpc": "2.0"` is required;
//! * request ids are strings or integers (never null, fractional or
//!   boolean);
//! * a response carries exactly one of `result` and `error`;
//! * params, when present, are an object (MCP never uses positional
//!   params);
//! * batches (arrays) are rejected, as MCP dropped batching in 2025-06-18.
//!
//! A decode failure carries the error object to send back and, whenever it
//! could be read, the offending request's id.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

#[derive(Clone, Debug, Error, PartialEq, Serialize, Deserialize)]
#[error("JSON-RPC error {code}: {message}")]
pub struct ErrorObject {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ErrorObject {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    Request {
        id: Id,
        method: String,
        params: Option<Map<String, Value>>,
    },
    Notification {
        method: String,
        params: Option<Map<String, Value>>,
    },
    Response {
        id: Id,
        result: Value,
    },
    /// `id` is `None` only when the failed request's id could not be read.
    Error {
        id: Option<Id>,
        error: ErrorObject,
    },
}

/// Why a line could not be decoded, with the reply to send.
#[derive(Clone, Debug, Error, PartialEq)]
#[error("{error}")]
pub struct DecodeError {
    pub id: Option<Id>,
    /// Boxed, so a `Result` carrying it stays small on the happy path.
    pub error: Box<ErrorObject>,
}

impl DecodeError {
    fn new(id: Option<Id>, code: i64, message: &str) -> Self {
        Self {
            id,
            error: Box::new(ErrorObject::new(code, message)),
        }
    }

    /// The error response to send back.
    pub fn reply(&self) -> Message {
        Message::Error {
            id: self.id.clone(),
            error: (*self.error).clone(),
        }
    }
}

fn read_id(v: Value) -> Option<Id> {
    match v {
        Value::String(s) => Some(Id::Str(s)),
        Value::Number(n) => n.as_i64().map(Id::Num),
        _ => None,
    }
}

pub fn decode(line: &str) -> Result<Message, DecodeError> {
    let v: Value = serde_json::from_str(line)
        .map_err(|_| DecodeError::new(None, PARSE_ERROR, "parse error"))?;
    let mut m = match v {
        Value::Object(m) => m,
        Value::Array(_) => {
            return Err(DecodeError::new(
                None,
                INVALID_REQUEST,
                "batches are not supported",
            ));
        }
        _ => {
            return Err(DecodeError::new(
                None,
                INVALID_REQUEST,
                "a message must be a JSON object",
            ));
        }
    };
    // Read the id first so later failures can still be answered.
    let raw_id = m.remove("id");
    let id = match &raw_id {
        None | Some(Value::Null) => None,
        Some(v) => Some(read_id(v.clone()).ok_or_else(|| {
            DecodeError::new(None, INVALID_REQUEST, "id must be a string or an integer")
        })?),
    };
    let invalid = |msg: &str| DecodeError::new(id.clone(), INVALID_REQUEST, msg);
    if m.remove("jsonrpc") != Some(Value::String("2.0".into())) {
        return Err(invalid("jsonrpc must be \"2.0\""));
    }
    if let Some(method) = m.remove("method") {
        let Value::String(method) = method else {
            return Err(invalid("method must be a string"));
        };
        if m.contains_key("result") || m.contains_key("error") {
            return Err(invalid("a request cannot carry result or error"));
        }
        let params = match m.remove("params") {
            None => None,
            Some(Value::Object(p)) => Some(p),
            Some(_) => return Err(invalid("params must be an object")),
        };
        return match (raw_id, id.clone()) {
            (None, _) => Ok(Message::Notification { method, params }),
            (Some(_), Some(id)) => Ok(Message::Request { id, method, params }),
            (Some(_), None) => Err(invalid("request id must not be null")),
        };
    }
    match (m.remove("result"), m.remove("error")) {
        (Some(result), None) => match id.clone() {
            Some(id) => Ok(Message::Response { id, result }),
            None => Err(invalid("a result needs a request id")),
        },
        (None, Some(error)) => {
            let error: ErrorObject =
                serde_json::from_value(error).map_err(|_| invalid("malformed error object"))?;
            Ok(Message::Error {
                id: id.clone(),
                error,
            })
        }
        (Some(_), Some(_)) => Err(invalid("a response cannot carry both result and error")),
        (None, None) => Err(invalid("neither a request nor a response")),
    }
}

/// One line of JSON (no trailing newline).
pub fn encode(msg: &Message) -> String {
    let v = match msg {
        Message::Request { id, method, params } => {
            let mut v = json!({"jsonrpc": "2.0", "id": id, "method": method});
            if let Some(p) = params {
                v["params"] = Value::Object(p.clone());
            }
            v
        }
        Message::Notification { method, params } => {
            let mut v = json!({"jsonrpc": "2.0", "method": method});
            if let Some(p) = params {
                v["params"] = Value::Object(p.clone());
            }
            v
        }
        Message::Response { id, result } => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Message::Error { id, error } => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    };
    v.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(v: Value) -> Option<Map<String, Value>> {
        match v {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }

    #[test]
    fn decodes_each_message_kind() {
        assert_eq!(
            decode(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"observe"}}"#),
            Ok(Message::Request {
                id: Id::Num(1),
                method: "tools/call".into(),
                params: params(json!({"name":"observe"}))
            })
        );
        assert_eq!(
            decode(r#"{"jsonrpc":"2.0","id":"a-1","method":"ping"}"#),
            Ok(Message::Request {
                id: Id::Str("a-1".into()),
                method: "ping".into(),
                params: None
            })
        );
        assert_eq!(
            decode(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            Ok(Message::Notification {
                method: "notifications/initialized".into(),
                params: None
            })
        );
        assert_eq!(
            decode(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#),
            Ok(Message::Response {
                id: Id::Num(2),
                result: json!({})
            })
        );
        assert_eq!(
            decode(
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#
            ),
            Ok(Message::Error {
                id: None,
                error: ErrorObject::new(PARSE_ERROR, "parse error")
            })
        );
    }

    #[test]
    fn rejects_what_the_spec_forbids_and_keeps_the_id_when_it_can() {
        let cases: &[(&str, Option<Id>, i64)] = &[
            ("{", None, PARSE_ERROR),
            ("[]", None, INVALID_REQUEST),
            (
                r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,
                None,
                INVALID_REQUEST,
            ),
            ("7", None, INVALID_REQUEST),
            (
                r#"{"id":1,"method":"ping"}"#,
                Some(Id::Num(1)),
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#,
                Some(Id::Num(1)),
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
                None,
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
                None,
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,
                None,
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":"x","method":3}"#,
                Some(Id::Str("x".into())),
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":2,"method":"m","params":[1,2]}"#,
                Some(Id::Num(2)),
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":3,"method":"m","result":{}}"#,
                Some(Id::Num(3)),
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":4,"result":{},"error":{"code":1,"message":"x"}}"#,
                Some(Id::Num(4)),
                INVALID_REQUEST,
            ),
            (r#"{"jsonrpc":"2.0","result":{}}"#, None, INVALID_REQUEST),
            (
                r#"{"jsonrpc":"2.0","id":5,"error":{"message":"no code"}}"#,
                Some(Id::Num(5)),
                INVALID_REQUEST,
            ),
            (
                r#"{"jsonrpc":"2.0","id":6}"#,
                Some(Id::Num(6)),
                INVALID_REQUEST,
            ),
        ];
        for (line, id, code) in cases {
            let e = decode(line).expect_err(line);
            assert_eq!((&e.id, e.error.code), (id, *code), "{line}");
            let reply = encode(&e.reply());
            assert!(
                matches!(decode(&reply), Ok(Message::Error { .. })),
                "replies decode: {reply}"
            );
        }
    }

    #[test]
    fn encode_round_trips() {
        for msg in [
            Message::Request {
                id: Id::Num(9),
                method: "tools/list".into(),
                params: None,
            },
            Message::Request {
                id: Id::Str("r".into()),
                method: "tools/call".into(),
                params: params(json!({"name":"x","arguments":{}})),
            },
            Message::Notification {
                method: "notifications/cancelled".into(),
                params: params(json!({"requestId": 9})),
            },
            Message::Response {
                id: Id::Num(9),
                result: json!({"tools": []}),
            },
            Message::Error {
                id: Some(Id::Num(9)),
                error: ErrorObject::new(METHOD_NOT_FOUND, "nope"),
            },
            Message::Error {
                id: None,
                error: ErrorObject {
                    code: INTERNAL_ERROR,
                    message: "x".into(),
                    data: Some(json!({"k": 1})),
                },
            },
        ] {
            let line = encode(&msg);
            assert!(!line.contains('\n'));
            assert_eq!(decode(&line), Ok(msg), "{line}");
        }
    }
}
