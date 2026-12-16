//! CDP wire format: JSON commands out; responses and events in.
//!
//! Decoding is strict, because a message the client misreads could resolve
//! the wrong pending command. Each of these is rejected:
//!
//! * a message that is neither a response (`id`) nor an event (`method`);
//! * a response carrying both `result` and `error`, or neither;
//! * a non-integer `id`.

use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;

/// One command to the browser (or, with `session_id`, to an attached target).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Command {
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl Command {
    pub fn to_text(&self) -> String {
        serde_json::to_string(self).expect("a command always serializes")
    }
}

/// An error returned by the browser for one command.
#[derive(Clone, Debug, Error, PartialEq)]
#[error("CDP error {code}: {message}")]
pub struct CdpError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    Response {
        id: u64,
        session_id: Option<String>,
        result: Result<Value, CdpError>,
    },
    Event {
        method: String,
        params: Value,
        session_id: Option<String>,
    },
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum WireError {
    #[error("not JSON: {0}")]
    Json(String),
    #[error("not a JSON object")]
    NotObject,
    #[error("invalid message: {0}")]
    Invalid(&'static str),
}

pub fn decode(text: &str) -> Result<Incoming, WireError> {
    let v: Value = serde_json::from_str(text).map_err(|e| WireError::Json(e.to_string()))?;
    let Value::Object(mut m) = v else {
        return Err(WireError::NotObject);
    };
    let session_id = match m.remove("sessionId") {
        None => None,
        Some(Value::String(s)) => Some(s),
        Some(_) => return Err(WireError::Invalid("sessionId must be a string")),
    };
    if let Some(id) = m.remove("id") {
        let id = id
            .as_u64()
            .ok_or(WireError::Invalid("id must be a non-negative integer"))?;
        let result = match (m.remove("result"), m.remove("error")) {
            (Some(r), None) => Ok(r),
            (None, Some(e)) => Err(decode_error(e)?),
            (Some(_), Some(_)) => {
                return Err(WireError::Invalid("response has both result and error"));
            }
            (None, None) => {
                return Err(WireError::Invalid("response has neither result nor error"));
            }
        };
        return Ok(Incoming::Response {
            id,
            session_id,
            result,
        });
    }
    match m.remove("method") {
        Some(Value::String(method)) => {
            let params = m.remove("params").unwrap_or(Value::Object(Map::new()));
            if !params.is_object() {
                return Err(WireError::Invalid("event params must be an object"));
            }
            Ok(Incoming::Event {
                method,
                params,
                session_id,
            })
        }
        Some(_) => Err(WireError::Invalid("method must be a string")),
        None => Err(WireError::Invalid("neither a response nor an event")),
    }
}

fn decode_error(e: Value) -> Result<CdpError, WireError> {
    let Value::Object(mut e) = e else {
        return Err(WireError::Invalid("error must be an object"));
    };
    let code = e
        .remove("code")
        .and_then(|c| c.as_i64())
        .ok_or(WireError::Invalid("error.code must be an integer"))?;
    let message = match e.remove("message") {
        Some(Value::String(s)) => s,
        _ => return Err(WireError::Invalid("error.message must be a string")),
    };
    Ok(CdpError {
        code,
        message,
        data: e.remove("data"),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn commands_encode_like_devtools_expects() {
        let c = Command {
            id: 7,
            method: "Runtime.evaluate".into(),
            params: json!({"expression": "1+1"}),
            session_id: Some("S1".into()),
        };
        assert_eq!(
            c.to_text(),
            r#"{"id":7,"method":"Runtime.evaluate","params":{"expression":"1+1"},"sessionId":"S1"}"#
        );
        let bare = Command {
            id: 1,
            method: "Browser.getVersion".into(),
            params: Value::Null,
            session_id: None,
        };
        assert_eq!(bare.to_text(), r#"{"id":1,"method":"Browser.getVersion"}"#);
    }

    #[test]
    fn decodes_responses_errors_and_events() {
        assert_eq!(
            decode(r#"{"id":3,"result":{"product":"Chrome/143"}}"#),
            Ok(Incoming::Response {
                id: 3,
                session_id: None,
                result: Ok(json!({"product":"Chrome/143"}))
            })
        );
        assert_eq!(
            decode(
                r#"{"id":4,"sessionId":"S1","error":{"code":-32601,"message":"'Foo.bar' wasn't found"}}"#
            ),
            Ok(Incoming::Response {
                id: 4,
                session_id: Some("S1".into()),
                result: Err(CdpError {
                    code: -32601,
                    message: "'Foo.bar' wasn't found".into(),
                    data: None
                }),
            })
        );
        assert_eq!(
            decode(
                r#"{"method":"Page.loadEventFired","params":{"timestamp":1.5},"sessionId":"S2"}"#
            ),
            Ok(Incoming::Event {
                method: "Page.loadEventFired".into(),
                params: json!({"timestamp":1.5}),
                session_id: Some("S2".into())
            })
        );
        assert_eq!(
            decode(r#"{"method":"Inspector.detached"}"#),
            Ok(Incoming::Event {
                method: "Inspector.detached".into(),
                params: json!({}),
                session_id: None
            })
        );
    }

    #[test]
    fn rejects_ambiguous_or_malformed_messages() {
        for (text, want) in [
            ("[1]", WireError::NotObject),
            (
                r#"{"id":1,"result":{},"error":{"code":1,"message":"x"}}"#,
                WireError::Invalid("response has both result and error"),
            ),
            (
                r#"{"id":1}"#,
                WireError::Invalid("response has neither result nor error"),
            ),
            (
                r#"{"id":-1,"result":{}}"#,
                WireError::Invalid("id must be a non-negative integer"),
            ),
            (
                r#"{"id":"1","result":{}}"#,
                WireError::Invalid("id must be a non-negative integer"),
            ),
            (
                r#"{"id":1.5,"result":{}}"#,
                WireError::Invalid("id must be a non-negative integer"),
            ),
            (
                r#"{"id":1,"error":{"message":"x"}}"#,
                WireError::Invalid("error.code must be an integer"),
            ),
            (
                r#"{"id":1,"error":"boom"}"#,
                WireError::Invalid("error must be an object"),
            ),
            (
                r#"{"method":7}"#,
                WireError::Invalid("method must be a string"),
            ),
            (
                r#"{"method":"X.y","params":[1]}"#,
                WireError::Invalid("event params must be an object"),
            ),
            (
                r#"{"params":{}}"#,
                WireError::Invalid("neither a response nor an event"),
            ),
            (
                r#"{"id":1,"result":{},"sessionId":5}"#,
                WireError::Invalid("sessionId must be a string"),
            ),
        ] {
            assert_eq!(decode(text), Err(want), "{text}");
        }
        assert!(matches!(decode("{"), Err(WireError::Json(_))));
    }
}
