//! Windows Credential Manager as a read-only key store: what a key is
//! called there, and how its stored bytes are read.
//!
//! A key is a generic credential named `dev.opendive.app/<provider>`.
//! Users store one with
//! `cmdkey /generic:dev.opendive.app/gemini /user:gemini /pass`,
//! which asks for the key, so it stays out of shell history. opendive
//! only reads it (`CredReadW`), never writes, and wipes every copy.

use opendive_core::secret::Secret;
use zeroize::Zeroizing;

/// The credential's target name for a service and account.
pub fn target(service: &str, account: &str) -> String {
    format!("{service}/{account}")
}

/// A credential's bytes as a key. `cmdkey` and the Credential Manager
/// window store UTF-16LE; other tools store UTF-8. Keys are ASCII, which
/// in UTF-16LE has every odd byte zero, so that decides.
pub fn decode_blob(blob: &[u8]) -> Option<Secret> {
    let utf16 = !blob.is_empty()
        && blob.len().is_multiple_of(2)
        && blob.iter().skip(1).step_by(2).all(|b| *b == 0);
    let text: Zeroizing<String> = if utf16 {
        let units: Zeroizing<Vec<u16>> = Zeroizing::new(
            blob.as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes(*p))
                .collect(),
        );
        Zeroizing::new(String::from_utf16(&units).ok()?)
    } else {
        Zeroizing::new(std::str::from_utf8(blob).ok()?.to_string())
    };
    Secret::new(text.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_named_by_service_and_account() {
        assert_eq!(
            target("dev.opendive.app", "gemini"),
            "dev.opendive.app/gemini"
        );
    }

    #[test]
    fn keys_stored_as_utf16_or_utf8_read_the_same() {
        let key = "AIza-test-key_123";
        let utf16: Vec<u8> = key.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let a = decode_blob(&utf16).unwrap();
        let b = decode_blob(key.as_bytes()).unwrap();
        assert!(a == b);
        assert_eq!(a.expose(), key);
        // A pasted key's surrounding whitespace is dropped.
        let padded: Vec<u8> = " sk-1 \n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode_blob(&padded).unwrap().expose(), "sk-1");
    }

    #[test]
    fn nothing_or_garbage_is_no_key() {
        assert!(decode_blob(&[]).is_none());
        assert!(decode_blob(&[0xff, 0xfe, 0xfd]).is_none());
        assert!(decode_blob(" \n".as_bytes()).is_none());
    }
}
