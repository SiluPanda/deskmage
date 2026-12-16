//! Snapshot-bound element tokens: `s<generation>:<index>`.
//!
//! A token names element `index` of the observation with monotonic
//! `generation`. The textual grammar is strict and canonical — exactly
//! `s(0|[1-9][0-9]*):(0|[1-9][0-9]*)` with ASCII digits — so a token has one
//! spelling and cannot be smuggled past string comparisons with leading zeros,
//! signs, whitespace or non-ASCII digits. Resolution and staleness rules live
//! in [`crate::snapshot::SnapshotRegistry`].

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ElementToken {
    pub generation: u64,
    pub index: u32,
}

impl ElementToken {
    pub const fn new(generation: u64, index: u32) -> Self {
        Self { generation, index }
    }
}

impl fmt::Display for ElementToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "s{}:{}", self.generation, self.index)
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TokenParseError {
    #[error("element token must look like s<gen>:<idx>, got {0:?}")]
    Malformed(String),
    #[error("element token component out of range in {0:?}")]
    Overflow(String),
}

/// Accept only non-empty ASCII digit strings without redundant leading zeros.
fn canonical_digits(s: &str) -> Option<&str> {
    let ok = !s.is_empty()
        && s.bytes().all(|b| b.is_ascii_digit())
        && !(s.len() > 1 && s.starts_with('0'));
    ok.then_some(s)
}

fn excerpt(s: &str) -> String {
    s.chars().take(48).collect()
}

impl FromStr for ElementToken {
    type Err = TokenParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let malformed = || TokenParseError::Malformed(excerpt(s));
        let overflow = || TokenParseError::Overflow(excerpt(s));
        let rest = s.strip_prefix('s').ok_or_else(malformed)?;
        let (g, i) = rest.split_once(':').ok_or_else(malformed)?;
        let generation = canonical_digits(g)
            .ok_or_else(malformed)?
            .parse::<u64>()
            .map_err(|_| overflow())?;
        let index = canonical_digits(i)
            .ok_or_else(malformed)?
            .parse::<u32>()
            .map_err(|_| overflow())?;
        Ok(Self { generation, index })
    }
}

impl Serialize for ElementToken {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ElementToken {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn canonical_round_trip() {
        let t: ElementToken = "s42:17".parse().unwrap();
        assert_eq!(t, ElementToken::new(42, 17));
        assert_eq!(t.to_string(), "s42:17");
        assert_eq!(
            "s0:0".parse::<ElementToken>().unwrap(),
            ElementToken::new(0, 0)
        );
        let max = format!("s{}:{}", u64::MAX, u32::MAX);
        assert_eq!(max.parse::<ElementToken>().unwrap().to_string(), max);
    }

    #[test]
    fn rejects_non_canonical_spellings() {
        for bad in [
            "", "s", "s1", "s1:", "s:1", "S1:2", " s1:2", "s1:2 ", "s01:2", "s1:02", "s-1:2",
            "s+1:2", "s1:+2", "s1:2:3", "s1::2", "x1:2", "s1.0:2", "s١:2", "s1:２", "s1 :2",
            "s0x1:2", "s1:2\n",
        ] {
            assert!(bad.parse::<ElementToken>().is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn rejects_overflow() {
        assert!(matches!(
            "s18446744073709551616:0".parse::<ElementToken>(),
            Err(TokenParseError::Overflow(_))
        ));
        assert!(matches!(
            "s1:4294967296".parse::<ElementToken>(),
            Err(TokenParseError::Overflow(_))
        ));
    }

    #[test]
    fn serde_uses_string_form() {
        let t = ElementToken::new(7, 3);
        assert_eq!(serde_json::to_string(&t).unwrap(), "\"s7:3\"");
        assert_eq!(serde_json::from_str::<ElementToken>("\"s7:3\"").unwrap(), t);
        assert!(serde_json::from_str::<ElementToken>("\"s07:3\"").is_err());
        assert!(serde_json::from_str::<ElementToken>("73").is_err());
    }

    proptest! {
        #[test]
        fn display_parse_round_trip(g in any::<u64>(), i in any::<u32>()) {
            let t = ElementToken::new(g, i);
            prop_assert_eq!(t.to_string().parse::<ElementToken>().unwrap(), t);
        }

        #[test]
        fn parse_never_panics_and_accepts_only_canonical(s in "\\PC{0,24}") {
            if let Ok(t) = s.parse::<ElementToken>() {
                // Anything accepted must be the canonical spelling of itself.
                prop_assert_eq!(t.to_string(), s);
            }
        }
    }
}
