//! Stable `zv_` + ULID identifiers of imported voices (contract §1).
//!
//! `voice_id` never changes after the import: renaming touches only
//! `display_name`. A ULID (48-bit millisecond timestamp + 80 random bits,
//! Crockford base32) gives time-ordered identifiers without adding a
//! dependency: [`rand`] supplies the random field. Lexicographic order of the
//! encoded form therefore matches the import order, which the store list
//! relies on.

use std::time::{SystemTime, UNIX_EPOCH};

/// Fixed prefix of every voice identifier.
pub(super) const PREFIX: &str = "zv_";
/// ULID payload length: 128 bits as 26 Crockford base32 characters.
pub(super) const ULID_LEN: usize = 26;
/// Full identifier length including the prefix.
pub(super) const VOICE_ID_LEN: usize = PREFIX.len() + ULID_LEN;

/// Crockford base32 alphabet (no `I`, `L`, `O`, `U`).
const ALPHABET: [u8; 32] = *b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Generate a fresh `zv_<ULID>` identifier.
pub(super) fn generate() -> String {
    // 48-bit Unix millisecond timestamp, then 80 random bits.
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
        & 0x0000_FFFF_FFFF_FFFF;
    let mut bytes = [0u8; 16];
    // u64 serializes as 8 bytes; the 48-bit ULID timestamp field keeps the
    // low six of them.
    bytes[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    let head = rand::random::<u64>().to_be_bytes();
    let tail = rand::random::<u64>().to_be_bytes();
    bytes[6..14].copy_from_slice(&head);
    bytes[14..16].copy_from_slice(&tail[..2]);
    encode(&bytes)
}

/// Whether `voice_id` is a canonical `zv_<ULID>` identifier.
///
/// Doubles as the path-safety gate of the store: the accepted alphabet has no
/// separators or dots, so a validated identifier can never traverse out of
/// the store directory.
pub(super) fn is_valid(voice_id: &str) -> bool {
    let Some(payload) = voice_id.strip_prefix(PREFIX) else {
        return false;
    };
    payload.len() == ULID_LEN && payload.bytes().all(|byte| ALPHABET.contains(&byte))
}

/// Encode 128 big-endian bits as `zv_` + 26 base32 characters.
///
/// 26 symbols carry 130 bits; the two leading bits of the first symbol are
/// zero padding, so symbol `k` reads payload bits `5k - 2 .. 5k + 2` (bit 0
/// = most significant of the big-endian byte array).
fn encode(bytes: &[u8; 16]) -> String {
    format!("{}{}", PREFIX, encode_payload(bytes))
}

/// The 26-character Crockford base32 payload of a 128-bit big-endian value.
fn encode_payload(bytes: &[u8; 16]) -> String {
    let mut payload = String::with_capacity(ULID_LEN);
    for symbol_index in 0..ULID_LEN {
        let mut symbol = 0u8;
        for bit in 0..5usize {
            let position = (symbol_index * 5 + bit) as i32 - 2;
            let payload_bit = if position < 0 {
                0u8 // leading zero padding of the 130-bit layout
            } else {
                let position = position as usize;
                (bytes[position / 8] >> (7 - (position % 8))) & 1
            };
            symbol = (symbol << 1) | payload_bit;
        }
        payload.push(ALPHABET[symbol as usize] as char);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Boundary vectors of the ULID layout: the 48-bit timestamp field is
    /// zero-extended into the first symbol's two high padding bits, so the
    /// all-ones timestamp is the well-known maximum ULID and zero input is
    /// the minimum one.
    #[test]
    fn payload_matches_the_ulid_boundary_vectors() {
        // All 128 bits set: the documented maximum ULID.
        let max = u128::MAX;
        assert_eq!(
            encode_payload(&max.to_be_bytes()),
            "7ZZZZZZZZZZZZZZZZZZZZZZZZZ"
        );

        let min = 0u128;
        assert_eq!(
            encode_payload(&min.to_be_bytes()),
            "00000000000000000000000000"
        );

        // Zero timestamp but a nonzero random field: only the tail changes,
        // and all-ones 5-bit groups encode to 'Z'.
        let random_only = u128::MAX >> 48;
        assert_eq!(
            encode_payload(&random_only.to_be_bytes()),
            "0000000000ZZZZZZZZZZZZZZZZ"
        );
    }

    /// Encode must round-trip: decoding the output reproduces the input.
    #[test]
    fn payload_round_trips_arbitrary_bit_patterns() {
        // Deterministic pseudo-random inputs covering edge patterns.
        let mut state = 0x1234_5678_9ABC_DEF0u64;
        for _ in 0..64 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let value = ((state as u128) << 64) | u128::from(state.rotate_left(17));
            let bytes = value.to_be_bytes();
            let payload = encode_payload(&bytes);

            // Decode: 26 symbols × 5 bits = 130 bits; the two leading zero
            // padding bits overflow the u128 accumulator and drop off, so
            // the accumulator must land exactly on the input value.
            assert!(
                ('0'..='7').contains(&payload.chars().next().unwrap()),
                "leading padding makes the first symbol 0..7: {payload}"
            );
            let mut decoded = 0u128;
            for ch in payload.chars() {
                let symbol = ALPHABET
                    .iter()
                    .position(|candidate| *candidate as char == ch)
                    .expect("encoder must emit alphabet characters");
                decoded = (decoded << 5) | u128::from(symbol as u32);
            }
            assert_eq!(decoded, value, "payload must round-trip");
        }
    }

    /// The first symbol of a real timestamped ID is in `0..7`: three
    /// timestamp bits after two zero padding bits.
    #[test]
    fn first_symbol_reflects_padding() {
        let id = generate();
        let first = id.chars().nth(3).unwrap();
        assert!(
            ('0'..='7').contains(&first),
            "first ULID character must be 0..7, got {first}"
        );
    }

    #[test]
    fn generated_ids_are_valid_unique_and_ordered_shape() {
        let mut ids = Vec::new();
        for _ in 0..256 {
            let id = generate();
            assert!(is_valid(&id), "generated id must pass validation: {id}");
            assert_eq!(id.len(), VOICE_ID_LEN);
            assert!(id.starts_with(PREFIX));
            ids.push(id);
        }
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "random ULIDs must not collide");
    }

    /// Different milliseconds must sort by time; equal-millisecond draws tie
    /// by the random field and may invert, so this test separates them.
    #[test]
    fn ids_from_different_milliseconds_sort_by_time() {
        let earlier = generate();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let later = generate();
        assert!(
            earlier < later,
            "ULIDs must be time-ordered: {earlier} !< {later}"
        );
    }

    #[test]
    fn validation_rejects_foreign_shapes() {
        let valid = generate();
        assert!(is_valid(&valid));
        let lowercased = valid.to_lowercase();
        for broken in [
            "",
            PREFIX,
            "zv_short",
            lowercased.as_str(),
            "ZV_0123456789ABCDEFGHJKMNPQRSTVW", // wrong prefix case
            "zv_0123456789IJKLMNOPQRSTUVWX",    // excluded letters
            "zv_0123456789abcdefghjkmnpqrst",   // lowercase payload
            "zv_0123456789ABCDEF GHJKMNPQRST",  // space
            "zv_0123456789ABCDEF/GHJKMNPQRS",   // separator
            "zv_0123456789ABCDEF\\GHJKMNPQRS",  // Windows separator
            "zv_0123456789ABCDEF.GHJKMNPQRS",   // dot
            "zv_0123456789ABCDEFGHIJKLMNOPQRSTUV", // 27 characters
            "vc_0123456789ABCDEFGHJKMNPQRSTVWX", // foreign prefix
        ] {
            assert!(!is_valid(broken), "must be rejected: {broken:?}");
        }
    }
}
