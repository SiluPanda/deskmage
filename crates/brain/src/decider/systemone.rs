//! The System One API: TypeSafe's Jev models, and llama.cpp's
//! `/v1/systemone` for native decision models.

use std::time::{Duration, Instant};

use opendive_core::decide::{DecideError, DecideFuture, Decider, Decision, Question};
use opendive_core::privacy::MaskedFrame;
use opendive_core::secret::Secret;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{SENT, by_name, failed, jpeg};
use crate::live::b64;
use crate::wire::JsonPost;

/// The one question's name in a request.
const ID: &str = "q";

/// Whose System One server it is: they take images differently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemOneFlavor {
    /// TypeSafe: an image is an asset whose placeholder the state names,
    /// and the request says `TypeSafe-Danger-Zone-Images: true`.
    TypeSafe,
    /// llama.cpp's `llama-server`: images are data URLs in `files`.
    LlamaCpp,
}

#[derive(Clone, Debug)]
pub struct SystemOneConfig {
    /// The API root, such as `https://api.typesafe.ai/v1` or
    /// `http://127.0.0.1:8080/v1`.
    pub url: String,
    pub model: String,
    pub flavor: SystemOneFlavor,
    pub key: Option<Secret>,
    pub allow_remote: bool,
    /// The model takes images: it is shown the (masked) screen.
    pub vision: bool,
    pub max_side: u32,
    pub jpeg_quality: u8,
    pub timeout: Duration,
}

impl SystemOneConfig {
    pub fn new(url: impl Into<String>, model: impl Into<String>, flavor: SystemOneFlavor) -> Self {
        SystemOneConfig {
            url: url.into(),
            model: model.into(),
            flavor,
            key: None,
            allow_remote: false,
            vision: false,
            max_side: 1024,
            jpeg_quality: 80,
            timeout: Duration::from_secs(20),
        }
    }
}

pub struct SystemOneDecider {
    cfg: SystemOneConfig,
    post: JsonPost,
}

impl SystemOneDecider {
    pub fn new(cfg: SystemOneConfig) -> Result<Self, DecideError> {
        let post = JsonPost::new(
            &cfg.url,
            "systemone",
            cfg.key.as_ref(),
            cfg.allow_remote,
            cfg.timeout,
            SENT,
        )
        .map_err(DecideError::Unavailable)?;
        Ok(SystemOneDecider { cfg, post })
    }

    /// The request, and whether it carries an image.
    pub fn body(&self, q: &Question, image: Option<&[u8]>) -> Value {
        let criteria: Map<String, Value> = q
            .choices
            .iter()
            .map(|c| {
                let d = c.description.trim();
                (
                    c.id.clone(),
                    if d.is_empty() { Value::Null } else { json!(d) },
                )
            })
            .collect();
        let mut body = json!({
            "model": self.cfg.model,
            "state": q.context,
            "questions": {
                ID: { "type": "choice", "instructions": q.instructions, "criteria": criteria }
            }
        });
        match (image, self.cfg.flavor) {
            (Some(img), SystemOneFlavor::TypeSafe) => {
                // A placeholder no text could hold by chance.
                let hash = Sha256::digest(img);
                let ph: String = hash[..12].iter().map(|b| format!("{b:02x}")).collect();
                let ph = format!("screen-{ph}");
                body["state"] = json!(format!("{ph}\n\n{}", q.context));
                body["assets"] = json!({
                    ph: { "type": "image", "format": "jpeg", "data_base64": b64(img) }
                });
            }
            (Some(img), SystemOneFlavor::LlamaCpp) => {
                body["files"] = json!([format!("data:image/jpeg;base64,{}", b64(img))]);
            }
            (None, _) => {}
        }
        body
    }

    async fn ask(
        &self,
        q: &Question,
        frame: Option<&MaskedFrame>,
    ) -> Result<Decision, DecideError> {
        let started = Instant::now();
        let image = match frame.filter(|_| self.cfg.vision) {
            Some(f) => Some(jpeg(f, self.cfg.max_side, self.cfg.jpeg_quality)?),
            None => None,
        };
        let headers: &[(&str, &str)] = match (&image, self.cfg.flavor) {
            (Some(_), SystemOneFlavor::TypeSafe) => &[("typesafe-danger-zone-images", "true")],
            _ => &[],
        };
        let v = self
            .post
            .post(&self.body(q, image.as_deref()), headers)
            .await
            .map_err(failed)?;
        let a = &v["answers"][ID];
        if a["type"].as_str() != Some("choice") {
            return Err(DecideError::BadAnswer(
                "the reply has no answer to the question".into(),
            ));
        }
        let given = a["probabilities"]
            .as_object()
            .ok_or_else(|| DecideError::BadAnswer("the answer has no probabilities".into()))?;
        let probs = by_name(&q.choices, |id| given.get(id).and_then(Value::as_f64), true)?;
        Ok(Decision {
            probs,
            coverage: None,
            model: v["model"]
                .as_str()
                .filter(|m| !m.is_empty())
                .unwrap_or(&self.cfg.model)
                .to_string(),
            elapsed: started.elapsed(),
            calibrated: false,
        })
    }
}

impl Decider for SystemOneDecider {
    fn model(&self) -> &str {
        &self.cfg.model
    }

    fn sees(&self) -> bool {
        self.cfg.vision
    }

    fn decide<'a>(&'a self, q: &'a Question, frame: Option<&'a MaskedFrame>) -> DecideFuture<'a> {
        Box::pin(self.ask(q, frame))
    }
}
