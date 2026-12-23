//! The DNS questions that tell whether the tunnel works, and whether what is
//! behind it does.

/// Goes through the core to the configured resolver, mostly behind the server.
pub const A: u16 = 1;
/// The core's DNS outbound only looks up addresses: a TXT question it answers
/// by itself, at once and with no records, whatever the server does. An answer
/// proves the adapter, its routes and the core. A provider's config may have
/// the outbound drop or forward it: no answer proves nothing.
pub const TXT: u16 = 16;

/// One question for example.com.
pub fn query(id: [u8; 2], kind: u16) -> [u8; 29] {
    let mut query =
        *b"\x00\x00\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01";
    query[..2].copy_from_slice(&id);
    query[25..27].copy_from_slice(&kind.to_be_bytes());
    query
}

/// `reply` answers `query`, be it with an error or with nothing.
pub fn answers(query: &[u8], reply: &[u8]) -> bool {
    reply.len() >= query.len()
        && reply[..2] == query[..2]
        && reply[2] & 0xfa == 0x80 // Response, normal opcode, not truncated.
        && reply[4..6] == [0, 1]
        && reply[12..query.len()].eq_ignore_ascii_case(&query[12..])
}

/// `reply` answers `query` with records.
pub fn resolves(query: &[u8], reply: &[u8]) -> bool {
    answers(query, reply) && reply[3] & 0x0f == 0 && reply[6..8] != [0, 0]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolved_name_needs_a_matching_successful_response() {
        let query = query([0x12, 0x34], A);
        assert_eq!(&query, b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01");
        let mut answer = query.to_vec();
        answer[2..4].copy_from_slice(&[0x81, 0x80]);
        answer[7] = 1;
        answer.extend(b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04\xc0\x00\x02\x01");
        assert!(resolves(&query, &answer));
        assert!(!resolves(&query, &query));
        assert!(!resolves(&query, &answer[..20]));
        answer[3] = 0x82;
        assert!(!resolves(&query, &answer));
        assert!(answers(&query, &answer));
        answer[3] = 0x80;
        answer[0] ^= 1;
        assert!(!answers(&query, &answer));
    }

    #[test]
    fn the_cores_own_empty_answer_counts_as_an_answer_only() {
        let query = query([0x12, 0x34], TXT);
        // As Xray's DNS outbound replies to TXT.
        let mut reply = query;
        reply[2..4].copy_from_slice(&[0x85, 0x80]);
        assert!(answers(&query, &reply));
        assert!(!resolves(&query, &reply));
        // Of another question.
        assert!(!answers(&super::query([0x12, 0x34], A), &reply));
    }
}
