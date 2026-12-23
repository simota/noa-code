use super::*;

#[test]
fn base64_decodes_exact_bytes_with_canonical_padding() {
    let bytes: Vec<u8> = (0..=u8::MAX).collect();
    for len in [0, 1, 2, 3, 4, 5, bytes.len()] {
        assert_eq!(
            decode_base64(&encode_base64(&bytes[..len])).unwrap(),
            bytes[..len]
        );
    }
    for invalid in ["a", "AAA", "A===", "AA=A", "AA-_", "AB==", "AAB="] {
        assert!(decode_base64(invalid).is_none(), "{invalid:?}");
    }
}
