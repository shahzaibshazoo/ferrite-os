//! Building DNS questions and reading answers (RFC 1035, RFC 6762).
//!
//! An answer comes from the network and is treated as hostile: every offset is
//! checked, compression pointers must go strictly backwards so that they cannot
//! loop, and the numbers of names, records and addresses are bounded.

use alloc::vec::Vec;

use core::net::Ipv4Addr;

const TYPE_A: u16 = 1;
const TYPE_CNAME: u16 = 5;
const CLASS_IN: u16 = 1;
/// In a question: answer directly to the sender. In a record: forget what was
/// cached. Both only in multicast DNS.
const TOP_BIT: u16 = 0x8000;
/// The longest name in its wire form.
const NAME_WIRE_MAX: usize = 255;
/// How many aliases are followed.
const ALIAS_MAX: usize = 8;
/// More addresses than this are not useful and are dropped.
const ADDRESS_MAX: usize = 32;

/// A name in wire form: length prefixed labels in lower case, ending in the
/// empty label. Comparing these cannot confuse a dot inside a label with a
/// separator.
pub(super) type Name = Vec<u8>;

/// The wire form of a host name, `None` if it is not one.
pub(super) fn encode_name(name: &str) -> Option<Name> {
    let name = name.strip_suffix('.').unwrap_or(name);
    let mut out = Vec::with_capacity(name.len() + 2);
    for label in name.split('.') {
        if !(1..=63).contains(&label.len()) || !label.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        out.push(label.len() as u8);
        out.extend(label.bytes().map(|b| b.to_ascii_lowercase()));
    }
    out.push(0);
    (out.len() <= NAME_WIRE_MAX).then_some(out)
}

/// A query for the IPv4 addresses of `name`.
pub(super) fn query(id: u16, name: &[u8], multicast: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + name.len());
    // Ask a DNS server to do the whole lookup. mDNS has no such flag.
    let flags: u16 = if multicast { 0 } else { 0x0100 };
    for word in [id, flags, 1, 0, 0, 0] {
        out.extend_from_slice(&word.to_be_bytes());
    }
    out.extend_from_slice(name);
    let class = if multicast {
        CLASS_IN | TOP_BIT
    } else {
        CLASS_IN
    };
    out.extend_from_slice(&TYPE_A.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out
}

fn word(msg: &[u8], at: usize) -> Option<u16> {
    let bytes = msg.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Read a name that starts at `at`. Returns it and the position behind it.
fn read_name(msg: &[u8], at: usize) -> Option<(Name, usize)> {
    let mut name = Vec::new();
    let mut at = at;
    // Where the name ends in the message: behind the first pointer, if any.
    let mut end = None;
    // A pointer must lead before every part read so far. This number only
    // shrinks, so the loop ends.
    let mut lowest = at;
    loop {
        let length = *msg.get(at)?;
        match length & 0xC0 {
            0x00 if length == 0 => {
                name.push(0);
                return Some((name, end.unwrap_or(at + 1)));
            }
            0x00 => {
                let next = at + 1 + usize::from(length);
                let label = msg.get(at + 1..next)?;
                // Room for this label and the final empty one.
                if name.len() + label.len() + 2 > NAME_WIRE_MAX {
                    return None;
                }
                name.push(length);
                name.extend(label.iter().map(u8::to_ascii_lowercase));
                at = next;
            }
            0xC0 => {
                let target = usize::from(word(msg, at)? & 0x3FFF);
                if target >= lowest {
                    return None;
                }
                end.get_or_insert(at + 2);
                lowest = target;
                at = target;
            }
            // The other two kinds of label were never defined.
            _ => return None,
        }
    }
}

/// What an answer says.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    /// The addresses, possibly none.
    Found(Vec<Ipv4Addr>),
    /// There is no such name.
    NoSuchName,
    /// The server could not or would not answer.
    Refused,
    /// The answer did not fit. Holds the addresses that did.
    Truncated(Vec<Ipv4Addr>),
}

enum Record {
    Address(Name, Ipv4Addr),
    Alias(Name, Name),
}

/// One record at `at`: what it holds, if it interests us, and what follows.
fn read_record(msg: &[u8], at: usize) -> Option<(Option<Record>, usize)> {
    let (owner, at) = read_name(msg, at)?;
    let kind = word(msg, at)?;
    let class = word(msg, at + 2)? & !TOP_BIT;
    // Four bytes of lifetime follow, which we do not use.
    let length = usize::from(word(msg, at + 8)?);
    let data = at + 10;
    let next = data.checked_add(length)?;
    let bytes = msg.get(data..next)?;
    let record = match (class, kind) {
        (CLASS_IN, TYPE_A) => {
            let octets: [u8; 4] = bytes.try_into().ok()?;
            Some(Record::Address(owner, Ipv4Addr::from(octets)))
        }
        (CLASS_IN, TYPE_CNAME) => {
            let (target, end) = read_name(msg, data)?;
            if end != next {
                return None;
            }
            Some(Record::Alias(owner, target))
        }
        _ => None,
    };
    Some((record, next))
}

/// Read the answer to the query `id` for `name`. `None` means the message is
/// not that answer or makes no sense, and should be ignored.
pub(super) fn parse(msg: &[u8], id: u16, name: &[u8], multicast: bool) -> Option<Answer> {
    if msg.len() > usize::from(u16::MAX) || word(msg, 0)? != id {
        return None;
    }
    let flags = word(msg, 2)?;
    // It must be a response to a standard query.
    if flags & 0x8000 == 0 || flags & 0x7800 != 0 {
        return None;
    }
    let questions = word(msg, 4)?;
    let answers = word(msg, 6)?;
    // A DNS server repeats the question. A multicast responder may leave it out.
    if questions > 1 || (questions == 0 && !multicast) {
        return None;
    }
    let mut at = 12;
    if questions == 1 {
        let (asked, next) = read_name(msg, at)?;
        if asked != name
            || word(msg, next)? != TYPE_A
            || word(msg, next + 2)? & !TOP_BIT != CLASS_IN
        {
            return None;
        }
        at = next + 4;
    }
    match flags & 0x000F {
        0 => {}
        3 if !multicast => return Some(Answer::NoSuchName),
        _ if !multicast => return Some(Answer::Refused),
        _ => return None,
    }
    let truncated = flags & 0x0200 != 0;

    let mut records = Vec::new();
    // The count is a claim of the sender. Every record takes at least eleven
    // bytes, so the message itself bounds the loop.
    for _ in 0..answers {
        match read_record(msg, at) {
            Some((record, next)) => {
                records.extend(record);
                at = next;
            }
            // A cut off message ends in the middle of a record.
            None if truncated => break,
            None => return None,
        }
    }

    let mut wanted: Name = name.to_vec();
    let mut found = Vec::new();
    for _ in 0..=ALIAS_MAX {
        found.extend(
            records
                .iter()
                .filter_map(|r| match r {
                    Record::Address(owner, ip) if *owner == wanted => Some(*ip),
                    _ => None,
                })
                .take(ADDRESS_MAX),
        );
        if !found.is_empty() {
            break;
        }
        let alias = records.iter().find_map(|r| match r {
            Record::Alias(owner, target) if *owner == wanted => Some(target),
            _ => None,
        });
        match alias {
            Some(target) => wanted = target.clone(),
            None => break,
        }
    }
    Some(if truncated {
        Answer::Truncated(found)
    } else {
        Answer::Found(found)
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use alloc::vec;

    /// Build a response. Records are (owner, type, data), names already in
    /// wire form or as pointers.
    pub(crate) fn response(
        id: u16,
        flags: u16,
        question: Option<&[u8]>,
        records: &[(&[u8], u16, &[u8])],
    ) -> Vec<u8> {
        let mut m = Vec::new();
        for w in [
            id,
            flags,
            u16::from(question.is_some()),
            records.len() as u16,
            0,
            0,
        ] {
            m.extend_from_slice(&w.to_be_bytes());
        }
        if let Some(q) = question {
            m.extend_from_slice(q);
            m.extend_from_slice(&[0, 1, 0, 1]);
        }
        for (owner, kind, data) in records {
            m.extend_from_slice(owner);
            m.extend_from_slice(&kind.to_be_bytes());
            m.extend_from_slice(&[0, 1, 0, 0, 0, 60]);
            m.extend_from_slice(&(data.len() as u16).to_be_bytes());
            m.extend_from_slice(data);
        }
        m
    }

    /// A pointer to the question name.
    const POINTER: &[u8] = &[0xC0, 12];

    fn name(n: &str) -> Name {
        encode_name(n).unwrap()
    }

    fn ip(n: u8) -> Ipv4Addr {
        Ipv4Addr::new(10, 0, 0, n)
    }

    #[test]
    fn names_are_checked_and_folded() {
        assert_eq!(name("Ab.c."), b"\x02ab\x01c\x00");
        for bad in ["", ".", "a..b", "a b", "é.com", &"x".repeat(64)] {
            assert_eq!(encode_name(bad), None, "{bad:?}");
        }
        let long = vec!["a".repeat(63); 4].join(".");
        assert_eq!(encode_name(&long), None);
    }

    #[test]
    fn query_has_the_right_shape() {
        let q = query(0x1234, &name("a.b"), false);
        assert_eq!(
            q,
            [
                0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, b'a', 1, b'b', 0, 0, 1, 0, 1
            ]
        );
        let m = query(1, &name("a.local"), true);
        assert_eq!(m[2..4], [0, 0]);
        assert_eq!(m[m.len() - 2..], [0x80, 1]);
    }

    #[test]
    fn reads_addresses_through_aliases() {
        let q = name("www.example.org");
        let target = name("Host.Example.org");
        let other = name("other.org");
        let msg = response(
            7,
            0x8180,
            Some(&q),
            &[
                (&other, TYPE_A, &[9, 9, 9, 9]),
                (&target, TYPE_A, &[10, 0, 0, 1]),
                (POINTER, TYPE_CNAME, &target),
                (&target, TYPE_A, &[10, 0, 0, 2]),
                (&target, 28, &[0; 16]),
            ],
        );
        assert_eq!(
            parse(&msg, 7, &q, false),
            Some(Answer::Found(vec![ip(1), ip(2)]))
        );
        assert_eq!(parse(&msg, 8, &q, false), None, "wrong id");
        assert_eq!(parse(&msg, 7, &other, false), None, "wrong question");
    }

    #[test]
    fn reports_the_server_verdicts() {
        let q = name("x.org");
        let with = |flags| parse(&response(1, flags, Some(&q), &[]), 1, &q, false);
        assert_eq!(with(0x8183), Some(Answer::NoSuchName));
        assert_eq!(with(0x8182), Some(Answer::Refused));
        assert_eq!(with(0x8180), Some(Answer::Found(Vec::new())));
        assert_eq!(with(0x8380), Some(Answer::Truncated(Vec::new())));
        assert_eq!(with(0x0100), None, "a query, not a response");
        assert_eq!(with(0xA800), None, "another operation");
        let no_question = response(1, 0x8400, None, &[(&q, TYPE_A, &[10, 0, 0, 3])]);
        assert_eq!(parse(&no_question, 1, &q, false), None);
        assert_eq!(
            parse(&no_question, 1, &q, true),
            Some(Answer::Found(vec![ip(3)]))
        );
    }

    #[test]
    fn every_truncation_is_handled() {
        let q = name("host.example.org");
        let msg = response(
            3,
            0x8180,
            Some(&q),
            &[
                (POINTER, TYPE_A, &[10, 0, 0, 1]),
                (POINTER, TYPE_A, &[10, 0, 0, 2]),
            ],
        );
        for cut in 0..msg.len() {
            assert_eq!(parse(&msg[..cut], 3, &q, false), None, "cut at {cut}");
        }
        // The same cut with the flag that says so keeps the whole records.
        let mut flagged = msg.clone();
        flagged[2] |= 0x02;
        assert_eq!(
            parse(&flagged[..flagged.len() - 3], 3, &q, false),
            Some(Answer::Truncated(vec![ip(1)]))
        );
    }

    #[test]
    fn pointer_loops_and_wild_pointers_are_rejected() {
        let q = name("a.org");
        let own = 12 + q.len() + 4;
        let pointer = |to: usize| [0xC0 | (to >> 8) as u8, to as u8];
        // To itself, forwards, past the end.
        for target in [own, own + 2, 0x3FFF] {
            let msg = response(
                1,
                0x8180,
                Some(&q),
                &[(&pointer(target), TYPE_A, &[1, 2, 3, 4])],
            );
            assert_eq!(parse(&msg, 1, &q, false), None, "target {target}");
        }
        // Two pointers that point at each other, and a label followed by a
        // pointer back to that label.
        assert_eq!(read_name(&[0xC0, 2, 0xC0, 0], 2), None);
        assert_eq!(read_name(&[1, b'a', 0xC0, 0], 0), None);
        assert_eq!(read_name(&[1, b'a', 0xC0, 0], 2), None);
        // A pointer to a pointer further back is fine.
        assert_eq!(
            read_name(&[1, b'x', 0, 0xC0, 0, 0xC0, 3], 5),
            Some((vec![1, b'x', 0], 7))
        );
        // Undefined label kinds.
        assert_eq!(read_name(&[0x40, 0], 0), None);
        assert_eq!(read_name(&[0x80, 0], 0), None);
    }

    #[test]
    fn overlong_names_and_wrong_lengths_are_rejected() {
        let mut long = Vec::new();
        for _ in 0..5 {
            long.push(63);
            long.extend_from_slice(&[b'a'; 63]);
        }
        long.push(0);
        assert_eq!(read_name(&long, 0), None);

        let q = name("a.org");
        let short = response(1, 0x8180, Some(&q), &[(POINTER, TYPE_A, &[1, 2, 3])]);
        assert_eq!(parse(&short, 1, &q, false), None);
        // An alias whose name does not fill its data.
        let padded = response(1, 0x8180, Some(&q), &[(POINTER, TYPE_CNAME, b"\x01b\x00x")]);
        assert_eq!(parse(&padded, 1, &q, false), None);
        // A claimed record count far beyond the message.
        let mut many = response(1, 0x8180, Some(&q), &[]);
        many[6] = 0xFF;
        many[7] = 0xFF;
        assert_eq!(parse(&many, 1, &q, false), None);
    }

    #[test]
    fn alias_loops_end() {
        let q = name("a.org");
        let b = name("b.org");
        let msg = response(
            1,
            0x8180,
            Some(&q),
            &[(&q, TYPE_CNAME, &b), (&b, TYPE_CNAME, &q)],
        );
        assert_eq!(parse(&msg, 1, &q, false), Some(Answer::Found(Vec::new())));
    }

    #[test]
    fn random_bytes_never_panic() {
        let q = name("a.org");
        let base = response(
            5,
            0x8180,
            Some(&q),
            &[(POINTER, TYPE_CNAME, b"\x01b\xC0\x0E")],
        );
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..20_000 {
            let mut msg = base.clone();
            for _ in 0..4 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let at = 2 + state as usize % (msg.len() - 2);
                msg[at] = (state >> 32) as u8;
            }
            let _ = parse(&msg, 5, &q, false);
            let _ = parse(&msg, 5, &q, true);
        }
    }
}
