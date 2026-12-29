//! What the volume's record says of fleets: the keys of two kinds of branch.
//!
//! A fleet is a set of machines captured while their branch was held still (see
//! `Question::Hold`), and a universe is one new branch that the copies of those
//! machines go on together. All the record has are branches and their keys, so:
//!
//! * a universe is a branch cut from the fleet's branch at the version it was
//!   held at, with the key `fleet:TOKEN:N`. TOKEN is the hold's, in 32 hex
//!   digits. A point can be started many times, and each start of the whole
//!   fleet is a universe of its own, numbered N from 0;
//! * that a machine is in a universe is an empty branch, cut from the branch that
//!   holds the volume's name at its beginning, with the key
//!   `member:TOKEN:N:LENGTH:PARENTMACHINE`. PARENT is the machine whose memory the
//!   member has, LENGTH how many bytes its id has, and MACHINE the member. A
//!   universe has one copy of each parent at most: two copies of one memory would
//!   send the one operation that was under way at the capture under one number,
//!   and the second would be told what the first one's did.
//!
//! No machine's id begins with `fleet:` or `member:`: the service refuses one that does.

use std::fmt::Write;

/// What the key of a universe's branch begins with.
pub const FLEET: &str = "fleet:";

/// What the key of a member's mark begins with.
pub const MEMBER: &str = "member:";

/// One start of a fleet: the copies that go on together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Universe {
    /// Of the hold the fleet was captured under.
    pub token: u128,
    /// Which start of the fleet this is, from 0.
    pub n: u32,
}

/// That `machine`, a copy of `parent`'s memory, is in `universe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub universe: Universe,
    pub parent: String,
    pub machine: String,
}

/// A number as `Display` writes it and nothing else: no sign, no zero before it.
fn number<T: std::str::FromStr + ToString>(digits: &str) -> Option<T> {
    digits.parse::<T>().ok().filter(|number| number.to_string() == digits)
}

/// `TOKEN:N` at the beginning of `text`, and what follows it.
fn universe_in(text: &str) -> Option<(Universe, &str)> {
    let (token, rest) = (text.get(..32)?, text.get(32..)?);
    let hex = token.bytes().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'));
    let token = u128::from_str_radix(token, 16).ok().filter(|_| hex)?;
    let rest = rest.strip_prefix(':')?;
    let end = rest.find(':').unwrap_or(rest.len());
    Some((Universe { token, n: number(&rest[..end])? }, &rest[end..]))
}

impl Universe {
    pub fn key(&self) -> String {
        format!("{FLEET}{:032x}:{}", self.token, self.n)
    }

    /// The universe a key names, if it is a universe's key.
    pub fn of(key: &str) -> Option<Self> {
        universe_in(key.strip_prefix(FLEET)?).filter(|(_, rest)| rest.is_empty()).map(|(universe, _)| universe)
    }
}

impl Member {
    pub fn key(&self) -> String {
        let mut key = format!("{MEMBER}{:032x}:{}:{}:", self.universe.token, self.universe.n, self.parent.len());
        let _ = write!(key, "{}{}", self.parent, self.machine);
        key
    }

    /// What a key says, if it is a member's mark.
    pub fn of(key: &str) -> Option<Self> {
        let (universe, rest) = universe_in(key.strip_prefix(MEMBER)?)?;
        let (length, ids) = rest.strip_prefix(':')?.split_once(':')?;
        let length: usize = number(length)?;
        let (parent, machine) = (ids.get(..length)?, ids.get(length..)?);
        (!parent.is_empty() && !machine.is_empty()).then(|| Self { universe, parent: parent.into(), machine: machine.into() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_says_what_it_was_made_of() {
        let universe = Universe { token: 0xabc, n: 12 };
        assert_eq!(universe.key(), "fleet:00000000000000000000000000000abc:12");
        assert_eq!(Universe::of(&universe.key()), Some(universe));
        // Ids with the marks of the key itself in them.
        for (parent, machine) in [("mch_1", "mch_2"), ("a:b", ":c:"), ("7:", "9"), ("é", "ü")] {
            let member = Member { universe, parent: parent.into(), machine: machine.into() };
            assert_eq!(Member::of(&member.key()), Some(member.clone()), "{}", member.key());
        }
        let member = Member { universe, parent: "mch_1".into(), machine: "mch_2".into() };
        assert_eq!(member.key(), "member:00000000000000000000000000000abc:12:5:mch_1mch_2");
    }

    #[test]
    fn only_a_key_written_so_is_read() {
        let token = "00000000000000000000000000000abc";
        for key in [
            format!("fleet:{token}"),
            format!("fleet:{token}:"),
            format!("fleet:{token}:01"),
            format!("fleet:{token}:+1"),
            format!("fleet:{token}:1:"),
            format!("fleet:{token}:4294967296"),
            format!("fleet:{}:1", token.to_uppercase()),
            format!("fleet:{}:1", &token[1..]),
            format!("fleet:+{}:1", &token[1..]),
            format!("flee:{token}:1"),
            "fleet:".into(),
        ] {
            assert_eq!(Universe::of(&key), None, "{key}");
        }
        for key in [
            format!("member:{token}:1"),
            format!("member:{token}:1:5:mch_1"),
            format!("member:{token}:1:0:mch_2"),
            format!("member:{token}:1:10:mch_1mch_2"),
            format!("member:{token}:1:11:mch_1mch_2"),
            format!("member:{token}:1:05:mch_1mch_2"),
            format!("member:{token}:1:x:mch_1mch_2"),
            format!("member:{token}:1:1:émch_2"),
            format!("member:{token}::5:mch_1mch_2"),
            format!("fleet:{token}:1:5:mch_1mch_2"),
        ] {
            assert_eq!(Member::of(&key), None, "{key}");
        }
        assert_eq!(Member::of(&format!("fleet:{token}:1")), None);
        assert_eq!(Universe::of(&format!("member:{token}:1:5:mch_1mch_2")), None);
    }
}
