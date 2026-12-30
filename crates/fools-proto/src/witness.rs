//! What a witness writes, and what the history check reads.
//!
//! A witness is a program in a machine (`fools-guest witness`). It appends numbered
//! lines to a file of the volume and reads another machine's file, and it keeps a
//! journal of what each call returned on the machine's own disk, which is copied
//! with the machine when it is forked. `fools-host history` then holds every
//! journal to the volume's log.
//!
//! A **line** is [`LINE`] bytes: the count in ten digits, a space, a tag in sixteen
//! hex digits, a newline. The tag is drawn anew whenever the machine's memory is
//! carried on, so the lines a copy writes can be told from those of the machine it
//! is a copy of, and from its sibling's.
//!
//! The **journal** has one entry on a line:
//!
//! | Entry | Written |
//! |---|---|
//! | `tag TAG` | when a tag is drawn: at the start, and when the memory was carried on |
//! | `w N` | after the append of line N returned without an error |
//! | `e N ERRNO` | after it returned an error; N is not used again |
//! | `r END N TAG HASH` | after the other file was read to its end at END without an error: its last line was N TAG, and HASH is of all its bytes up to END |
//! | `end N LENGTH HASH` | when it stops: its own file read whole through the mount |

/// Bytes of one line of a witness's file.
pub const LINE: usize = 28;

/// The line with the count `n` and the tag `tag`.
pub fn line(n: u64, tag: u64) -> [u8; LINE] {
    let text = format!("{n:010} {tag:016x}\n");
    let mut bytes = [b'\n'; LINE];
    // A count of more than ten digits does not fit, and is cut: no run comes near it.
    bytes.copy_from_slice(&text.as_bytes()[text.len() - LINE..]);
    bytes
}

/// The count and the tag of a line, if it is one.
pub fn read(bytes: &[u8]) -> Option<(u64, u64)> {
    let text = std::str::from_utf8(bytes).ok()?;
    if bytes.len() != LINE || bytes[10] != b' ' || bytes[LINE - 1] != b'\n' || !text[..10].bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some((text[..10].parse().ok()?, u64::from_str_radix(&text[11..LINE - 1], 16).ok()?))
}

/// FNV-1a of `bytes`, 64 bits: what `end` says of a file.
pub fn hash(bytes: &[u8]) -> u64 {
    hash_on(HASH_OF_NOTHING, bytes)
}

/// The hash of no bytes.
pub const HASH_OF_NOTHING: u64 = 0xcbf2_9ce4_8422_2325;

/// The hash of some bytes followed by `bytes`, from the hash `before` of the first.
pub fn hash_on(before: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(before, |hash, &byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

/// One entry of a journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Tag(u64),
    Wrote(u64),
    Failed(u64, i32),
    /// Where the other file ended, the count and tag of its last line, and the hash of it all.
    Read(u64, u64, u64, u64),
    End {
        n: u64,
        length: u64,
        hash: u64,
    },
}

impl Entry {
    /// The entry as its line in the journal, with the newline.
    pub fn text(&self) -> String {
        match *self {
            Self::Tag(tag) => format!("tag {tag:016x}\n"),
            Self::Wrote(n) => format!("w {n}\n"),
            Self::Failed(n, errno) => format!("e {n} {errno}\n"),
            Self::Read(end, n, tag, hash) => format!("r {end} {n} {tag:016x} {hash:016x}\n"),
            Self::End { n, length, hash } => format!("end {n} {length} {hash:016x}\n"),
        }
    }

    /// The entry a line of a journal is, without its newline.
    pub fn of(line: &str) -> Option<Self> {
        let words: Vec<&str> = line.split(' ').collect();
        let hex = |word: &str| u64::from_str_radix(word, 16).ok().filter(|_| word.len() == 16);
        Some(match words[..] {
            ["tag", tag] => Self::Tag(hex(tag)?),
            ["w", n] => Self::Wrote(n.parse().ok()?),
            ["e", n, errno] => Self::Failed(n.parse().ok()?, errno.parse().ok()?),
            ["r", end, n, tag, hash] => Self::Read(end.parse().ok()?, n.parse().ok()?, hex(tag)?, hex(hash)?),
            ["end", n, length, hash] => Self::End { n: n.parse().ok()?, length: length.parse().ok()?, hash: hex(hash)? },
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_and_an_entry_read_back_as_what_was_written() {
        for (n, tag) in [(1, 0), (42, 0xdead_beef), (9_999_999_999, u64::MAX)] {
            let bytes = line(n, tag);
            assert_eq!(bytes.len(), LINE);
            assert_eq!(read(&bytes), Some((n, tag)));
        }
        let entries =
            [Entry::Tag(7), Entry::Wrote(3), Entry::Failed(4, 5), Entry::Read(56, 2, u64::MAX, 9), Entry::End { n: 9, length: 252, hash: 1 }];
        for entry in entries {
            let text = entry.text();
            assert_eq!(Entry::of(text.trim_end_matches('\n')), Some(entry), "{text}");
        }
    }

    #[test]
    fn what_is_no_line_and_no_entry_is_read_as_none() {
        let good = line(5, 6);
        for at in [0, 9, 10, 11, 27] {
            let mut bad = good;
            bad[at] = b'x';
            assert_eq!(read(&bad), None, "byte {at}");
        }
        assert_eq!(read(&good[..27]), None);
        assert_eq!(hash_on(hash(b"ab"), b"cd"), hash(b"abcd"));
        for text in ["", "w", "w x", "w 1 2", "tag 7", "r 1 2 3", "r 1 2 0000000000000003", "end 1 2", "x 1"] {
            assert_eq!(Entry::of(text), None, "{text:?}");
        }
    }
}
