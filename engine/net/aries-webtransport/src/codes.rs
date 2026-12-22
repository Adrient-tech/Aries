//! Mapping between WebTransport stream error codes (0..=255, what scripts see)
//! and the HTTP/3 error code space used on the wire (draft-ietf-webtrans-http3,
//! "Error codes"). The wire range skips every value that is 0x1e modulo 0x1f,
//! because those are reserved for HTTP/3 grease.

const FIRST: u64 = 0x52e4_a40f_a8db;
const LAST: u64 = 0x52e4_a40f_a9e2;

/// Wire code for a script-visible stream error code.
pub fn app_to_wire(code: u8) -> u64 {
    let n = u64::from(code);
    FIRST + n + n / 0x1e
}

/// Script-visible code for a wire code, or `None` when the wire code is not
/// a WebTransport application error code (the script then sees `null`).
pub fn wire_to_app(code: u64) -> Option<u8> {
    if !(FIRST..=LAST).contains(&code) {
        return None;
    }
    let shifted = code - FIRST;
    if shifted % 0x1f == 0x1e {
        return None;
    }
    u8::try_from(shifted - shifted / 0x1f).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_application_code_round_trips() {
        for code in 0..=255_u8 {
            let wire = app_to_wire(code);
            assert!((FIRST..=LAST).contains(&wire));
            assert_eq!(wire_to_app(wire), Some(code), "code {code}");
        }
    }

    #[test]
    fn reserved_and_foreign_wire_codes_are_not_application_codes() {
        assert_eq!(app_to_wire(0), 0x52e4_a40f_a8db);
        assert_eq!(app_to_wire(255), 0x52e4_a40f_a9e2);
        // 0x1e after FIRST is a reserved value.
        assert_eq!(wire_to_app(FIRST + 0x1e), None);
        assert_eq!(wire_to_app(0), None);
        assert_eq!(wire_to_app(LAST + 1), None);
    }
}
