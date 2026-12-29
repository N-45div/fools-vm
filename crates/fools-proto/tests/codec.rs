//! The wire format: every message comes back as it was sent, and nothing that
//! arrives, whole, cut, changed or made up, does worse than an error.

use fools_proto::codec::{length, WireError, PREFIX};
use fools_proto::wire::{Answer, Ask, Attached, Cut, Fill, Question, Refusal, Reply, Was, Who, MAX_DATA, MAX_FRAME, MAX_TEXT, VERSION};
use fools_store::{Attr, BranchId, Bytes, DirEntry, FileKind, Op, OpResult, Version, MAX_NAME};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;

/// Any bytes at all: the codec carries names, the store judges them.
fn name() -> impl Strategy<Value = Bytes> {
    vec(any::<u8>(), 0..=MAX_NAME).prop_map(Bytes::from)
}

fn text() -> impl Strategy<Value = String> {
    vec(any::<char>(), 0..=MAX_TEXT / 4).prop_map(String::from_iter)
}

fn data() -> impl Strategy<Value = Bytes> {
    vec(any::<u8>(), 0..9000).prop_map(Bytes::from)
}

fn kind() -> impl Strategy<Value = FileKind> {
    prop_oneof![Just(FileKind::File), Just(FileKind::Dir)]
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (any::<u64>(), name(), any::<u32>()).prop_map(|(parent, name, mode)| Op::Create { parent, name, mode }),
        (any::<u64>(), name(), any::<u32>()).prop_map(|(parent, name, mode)| Op::Mkdir { parent, name, mode }),
        (any::<u64>(), any::<u64>(), data()).prop_map(|(ino, offset, data)| Op::Write { ino, offset, data }),
        (any::<u64>(), any::<u64>()).prop_map(|(ino, size)| Op::Truncate { ino, size }),
        (any::<u64>(), name()).prop_map(|(parent, name)| Op::Unlink { parent, name }),
        (any::<u64>(), name()).prop_map(|(parent, name)| Op::Rmdir { parent, name }),
        (any::<u64>(), name(), any::<u64>(), name()).prop_map(|(parent, name, new_parent, new_name)| Op::Rename {
            parent,
            name,
            new_parent,
            new_name
        }),
        (any::<u64>(), option::of(any::<u32>()), option::of(any::<i64>()), option::of(any::<i64>()))
            .prop_map(|(ino, mode, atime_ns, mtime_ns)| Op::SetAttr { ino, mode, atime_ns, mtime_ns }),
        Just(Op::Noop),
    ]
}

fn was() -> impl Strategy<Value = Was> {
    (any::<u128>(), text(), any::<u64>(), any::<u64>()).prop_map(|(volume, machine, branch, mark)| Was {
        volume,
        machine,
        branch: BranchId(branch),
        mark,
    })
}

fn cut() -> impl Strategy<Value = Cut> {
    (any::<u128>(), any::<u64>()).prop_map(|(token, at)| Cut { token, at })
}

fn ask() -> impl Strategy<Value = Ask> {
    let body = prop_oneof![
        Just(Question::Knock),
        (any::<u128>(), option::of(any::<u128>()), any::<u64>(), option::of(was()), option::of(cut()))
            .prop_map(|(word, session, seen, was, held)| Question::Hello { word, session, seen, was, held }),
        (any::<u128>(), vec(text(), 0..5), any::<u32>()).prop_map(|(word, machines, for_ms)| Question::Hold { word, machines, for_ms }),
        Just(Question::Release),
        (any::<u64>(), name()).prop_map(|(parent, name)| Question::Lookup { parent, name }),
        any::<u64>().prop_map(|ino| Question::Getattr { ino }),
        (any::<u64>(), option::of((any::<u64>(), name()))).prop_map(|(ino, after)| Question::Readdir { ino, after }),
        (any::<u64>(), any::<u64>(), any::<u32>()).prop_map(|(ino, offset, size)| Question::Read { ino, offset, size }),
        (any::<u64>(), op(), any::<[bool; 3]>()).prop_map(|(counter, op, [atime, mtime, end])| Question::Commit {
            counter,
            op,
            fill: Fill { atime, mtime, end }
        }),
    ];
    (any::<u64>(), any::<u64>(), body).prop_map(|(n, mark, body)| Ask { n, mark, body })
}

fn attr() -> impl Strategy<Value = Attr> {
    (any::<u64>(), kind(), any::<u32>(), any::<u64>(), any::<u32>(), any::<[i64; 3]>()).prop_map(|(ino, kind, mode, size, nlink, times)| Attr {
        ino,
        kind,
        mode,
        size,
        nlink,
        atime_ns: times[0],
        mtime_ns: times[1],
        ctime_ns: times[2],
    })
}

fn who() -> impl Strategy<Value = Who> {
    (text(), text(), option::of(text())).prop_map(|(id, name, from)| Who { id, name, from })
}

fn origin() -> impl Strategy<Value = Version> {
    (any::<u64>(), any::<u64>()).prop_map(|(branch, seq)| Version { branch: BranchId(branch), seq })
}

fn answer() -> impl Strategy<Value = Answer> {
    let entry = (name(), any::<u64>(), kind()).prop_map(|(name, ino, kind)| DirEntry { name, ino, kind });
    let result = prop_oneof![any::<u64>().prop_map(OpResult::Created), any::<u64>().prop_map(OpResult::Written), Just(OpResult::Done)];
    let body = prop_oneof![
        any::<u128>().prop_map(|word| Ok(Reply::Word(word))),
        (who(), any::<u128>(), any::<u128>(), any::<u64>(), option::of(origin()), option::of(cut())).prop_map(
            |(who, volume, session, branch, origin, held)| Ok(Reply::Hello(Attached {
                who,
                volume,
                session,
                branch: BranchId(branch),
                origin,
                held
            }))
        ),
        (any::<u128>(), any::<u64>()).prop_map(|(token, branch)| Ok(Reply::Held { token, branch: BranchId(branch) })),
        (any::<bool>(), vec(text(), 0..5)).prop_map(|(intact, told)| Ok(Reply::Released { intact, told })),
        Just(Err(Refusal::Held)),
        attr().prop_map(|attr| Ok(Reply::Attr(attr))),
        (vec(entry, 0..40), any::<bool>()).prop_map(|(entries, more)| Ok(Reply::Entries { entries, more })),
        data().prop_map(|data| Ok(Reply::Data(data))),
        (result, any::<bool>(), option::of(attr())).prop_map(|(result, duplicate, attr)| Ok(Reply::Committed { result, duplicate, attr })),
        (any::<i32>(), text()).prop_map(|(errno, why)| Err(Refusal::Volume { errno, why })),
        Just(Err(Refusal::Fenced)),
        Just(Err(Refusal::MarkChanged)),
        Just(Err(Refusal::Collision)),
        text().prop_map(|why| Err(Refusal::Stranded(why))),
        text().prop_map(|why| Err(Refusal::Unplaced(why))),
        text().prop_map(|why| Err(Refusal::Protocol(why))),
    ];
    (any::<u64>(), any::<u64>(), body).prop_map(|(n, seq, body)| Answer { n, seq, body })
}

/// The payload of a frame, whose prefix must tell its length.
fn payload(frame: Vec<u8>) -> Bytes {
    let told = length(frame[..PREFIX].try_into().unwrap()).unwrap();
    assert_eq!(told, frame.len() - PREFIX);
    Bytes::from(frame).slice(PREFIX..)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1000, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn a_question_comes_back_and_no_part_of_it_passes_for_one(ask in ask(), cut in any::<prop::sample::Index>()) {
        let payload = payload(ask.encode().unwrap());
        let cut = payload.slice(..cut.index(payload.len()));
        prop_assert!(Ask::decode(cut).is_err());
        let longer = Bytes::from([&payload[..], b"x"].concat());
        prop_assert_eq!(Ask::decode(longer), Err(WireError::Trailing));
        prop_assert_eq!(Ask::decode(payload), Ok(ask));
    }

    #[test]
    fn an_answer_comes_back_and_no_part_of_it_passes_for_one(answer in answer(), cut in any::<prop::sample::Index>()) {
        let payload = payload(answer.encode().unwrap());
        let cut = payload.slice(..cut.index(payload.len()));
        prop_assert!(Answer::decode(cut).is_err());
        let longer = Bytes::from([&payload[..], b"x"].concat());
        prop_assert_eq!(Answer::decode(longer), Err(WireError::Trailing));
        prop_assert_eq!(Answer::decode(payload), Ok(answer));
    }

    /// What decodes at all is a message, so it encodes to the same bytes again.
    #[test]
    fn garbage_is_an_error_or_a_message(bytes in vec(any::<u8>(), 0..300)) {
        let bytes = Bytes::from(bytes);
        if let Ok(ask) = Ask::decode(bytes.clone()) {
            prop_assert_eq!(payload(ask.encode().unwrap()), bytes.clone());
        }
        if let Ok(answer) = Answer::decode(bytes.clone()) {
            prop_assert_eq!(payload(answer.encode().unwrap()), bytes);
        }
    }

    /// Garbage that gets past the first choice more often: a real message with one byte changed.
    #[test]
    fn a_changed_byte_is_an_error_or_a_message(ask in ask(), answer in answer(), at in any::<prop::sample::Index>(), to in any::<u8>()) {
        let change = |payload: Bytes| {
            let mut bytes = payload.to_vec();
            let at = at.index(bytes.len());
            bytes[at] = to;
            Bytes::from(bytes)
        };
        let bytes = change(payload(ask.encode().unwrap()));
        if let Ok(ask) = Ask::decode(bytes.clone()) {
            prop_assert_eq!(payload(ask.encode().unwrap()), bytes);
        }
        let bytes = change(payload(answer.encode().unwrap()));
        if let Ok(answer) = Answer::decode(bytes.clone()) {
            prop_assert_eq!(payload(answer.encode().unwrap()), bytes);
        }
    }
}

fn write(size: usize) -> Ask {
    let op = Op::Write { ino: 2, offset: 0, data: vec![7; size].into() };
    Ask { n: 1, mark: 0, body: Question::Commit { counter: 1, op, fill: Fill::default() } }
}

#[test]
fn the_most_data_fits_and_one_byte_more_is_refused() {
    assert_eq!(Ask::decode(payload(write(MAX_DATA).encode().unwrap())), Ok(write(MAX_DATA)));
    assert_eq!(write(MAX_DATA + 1).encode(), Err(WireError::TooLong));
    let name = Bytes::from(vec![b'n'; MAX_NAME + 1]);
    assert_eq!(Ask { n: 1, mark: 0, body: Question::Lookup { parent: 1, name } }.encode(), Err(WireError::TooLong));
    let why = "y".repeat(MAX_TEXT + 1);
    assert_eq!(Answer { n: 1, seq: 0, body: Err(Refusal::Unplaced(why.clone())) }.encode(), Err(WireError::TooLong));
    assert_eq!(Answer { n: 1, seq: 0, body: Err(Refusal::Stranded(why)) }.encode(), Err(WireError::TooLong));

    let hello = |length| {
        let was = Some(Was { volume: 7, machine: "m".repeat(length), branch: BranchId(3), mark: 0 });
        Ask { n: 1, mark: 1, body: Question::Hello { word: 3, session: Some(5), seen: 9, was, held: None } }
    };
    assert_eq!(Ask::decode(payload(hello(MAX_TEXT).encode().unwrap())), Ok(hello(MAX_TEXT)));
    assert_eq!(hello(MAX_TEXT + 1).encode(), Err(WireError::TooLong));
}

#[test]
fn a_length_over_the_limit_is_refused_before_anything_is_read() {
    assert_eq!(length((MAX_FRAME as u32).to_le_bytes()), Ok(MAX_FRAME));
    assert_eq!(length((MAX_FRAME as u32 + 1).to_le_bytes()), Err(WireError::TooLong));
    assert_eq!(length([0xff; PREFIX]), Err(WireError::TooLong));
}

/// A length or a count inside a message that claims far more than is there.
#[test]
fn a_claim_inside_a_message_is_not_believed() {
    let mut data = payload(write(4).encode().unwrap()).to_vec();
    let at = data.len() - 8;
    data[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(Ask::decode(data.clone().into()), Err(WireError::TooLong));
    data[at..at + 4].copy_from_slice(&5u32.to_le_bytes());
    assert_eq!(Ask::decode(data.into()), Err(WireError::Short));

    let none = Answer { n: 1, seq: 1, body: Ok(Reply::Entries { entries: Vec::new(), more: false }) };
    let mut entries = payload(none.encode().unwrap()).to_vec();
    let at = entries.len() - 4;
    entries[at..].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(Answer::decode(entries.into()), Err(WireError::Short));
}

#[test]
fn a_knock_of_a_stranger_or_of_another_version_says_so() {
    let knock = payload(Ask { n: 1, mark: 0, body: Question::Knock }.encode().unwrap()).to_vec();
    let mut stranger = knock.clone();
    stranger[17] = b'x';
    assert_eq!(Ask::decode(stranger.into()), Err(WireError::Stranger));
    let mut newer = knock;
    newer[25..27].copy_from_slice(&(VERSION + 1).to_le_bytes());
    assert_eq!(Ask::decode(newer.into()), Err(WireError::Version(VERSION + 1)));
}

/// Would catch: a version below this one taken for a knock. A daemon of the version before says
/// hello where a knock is now, and its version is where a knock has it: it must be told that, not
/// that its message goes on after its end, and an older knock must not pass for one of this version.
#[test]
fn a_knock_of_an_older_version_says_so() {
    let mut older = payload(Ask { n: 1, mark: 0, body: Question::Knock }.encode().unwrap()).to_vec();
    older[25..27].copy_from_slice(&(VERSION - 1).to_le_bytes());
    assert_eq!(Ask::decode(older.clone().into()), Err(WireError::Version(VERSION - 1)));
    // Its hello as it went on: no session, seen 0, no `was`.
    older.extend_from_slice(&[0; 10]);
    assert_eq!(Ask::decode(older.into()), Err(WireError::Version(VERSION - 1)));
    // The version before holds and cuts, by its number: a daemon of it would not say a cut it was told.
    let mut four = payload(Ask { n: 1, mark: 0, body: Question::Knock }.encode().unwrap()).to_vec();
    four[25..27].copy_from_slice(&4u16.to_le_bytes());
    assert_eq!(Ask::decode(four.into()), Err(WireError::Version(4)));
}
