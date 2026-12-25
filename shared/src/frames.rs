//! Large socket frames, compressed for clients that ask for it.
//!
//! A frame is the same JSON either way: a text message carries it as is, a binary
//! message carries it as raw DEFLATE. Every frame is compressed on its own.

/// Socket query opt-in: this client also reads binary frames. Older servers ignore
/// the query and send text; older clients never send it.
pub const COMPRESSED_QUERY: &str = "compressed=1";
/// Shorter frames stay text: they fit one network packet anyway.
pub const COMPRESS_FROM: usize = 1200;
/// The largest frame a client expands, far above any page the server sends.
const MAX_EXPANDED: usize = 16 * 1024 * 1024;

pub fn compress(json: &str) -> Vec<u8> {
    // The fast levels already shrink lists of names and ids five to eight times.
    miniz_oxide::deflate::compress_to_vec(json.as_bytes(), 4)
}
pub fn expand(frame: &[u8]) -> Option<String> {
    let json = miniz_oxide::inflate::decompress_to_vec_with_limit(frame, MAX_EXPANDED).ok()?;
    String::from_utf8(json).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_survive_compression_and_damage_is_refused() {
        let json = format!(
            "[{}]",
            (0..500)
                .map(|i| format!(r#"{{"account_id":"{i:032x}","name":"Üye {i}","online":true}}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        let frame = compress(&json);
        assert!(frame.len() * 4 < json.len(), "{} bytes", frame.len());
        assert_eq!(expand(&frame).as_deref(), Some(json.as_str()));
        assert_eq!(expand(&frame[..frame.len() / 2]), None);
        assert_eq!(expand(b"{\"version\":1}"), None);
        // Not JSON text.
        assert_eq!(
            expand(&miniz_oxide::deflate::compress_to_vec(&[0xff, 0xfe], 1)),
            None
        );
    }
}
