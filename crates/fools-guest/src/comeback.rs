//! Virtax's comeback page: a page at guest physical 0xd0000 (x86-64) the VMM
//! writes before it lets a machine started from a point run, and the guest
//! module's word of it, `/sys/kernel/virtax/restored`. The layout is that of
//! virtax 0.1.21; it is no published interface, so a page without its magic and
//! version is refused.
//!
//! The daemon does not mount without the page: it is all that tells a memory
//! that it was carried on from a point. Outside virtax there is none, so tests
//! name a file of the page's layout in `FOOLS_PAGE` to stand in for it.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::ptr::NonNull;

const AT: libc::off_t = 0xd_0000;
const LENGTH: usize = 4096;
const MAGIC: [u8; 8] = *b"virtaxcb";
const VERSION: u32 = 1;
const RESTORED: &str = "/sys/kernel/virtax/restored";
/// Names a file to read in the page's place. For tests: nothing on virtax sets it.
pub const STAND_IN: &str = "FOOLS_PAGE";

/// What the page says, without its random bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Told {
    /// 0 booted, 1 carried on from a point.
    pub why: u32,
    /// How many times this memory was carried on from a point.
    pub sequence: u64,
    /// The host's wall clock as it was last carried on.
    pub time: u64,
    /// How many times the machine was resumed after a pause.
    pub resumes: u64,
    pub resumed: u64,
}

impl Told {
    fn parse(bytes: &[u8; 120]) -> Option<Self> {
        let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
        (bytes[..8] == MAGIC && u32_at(8) == VERSION).then(|| Self {
            why: u32_at(12),
            sequence: u64_at(16),
            time: u64_at(24),
            resumes: u64_at(104),
            resumed: u64_at(112),
        })
    }
}

/// The page mapped through `/dev/mem`, read-only. A look at it costs a memory
/// load, not a system call.
pub struct Page(NonNull<u8>);

// SAFETY: the mapping is only ever read, with volatile loads, and lives until the value is dropped.
unsafe impl Send for Page {}
// SAFETY: as above.
unsafe impl Sync for Page {}

impl Page {
    pub fn open() -> io::Result<Self> {
        match std::env::var_os(STAND_IN) {
            Some(file) => Self::map(&File::open(file)?, 0),
            None => Self::map(&File::open("/dev/mem")?, AT),
        }
    }

    fn map(memory: &File, offset: libc::off_t) -> io::Result<Self> {
        // SAFETY: a new read-only shared mapping at an address the kernel picks.
        let at = unsafe { libc::mmap(std::ptr::null_mut(), LENGTH, libc::PROT_READ, libc::MAP_SHARED, memory.as_raw_fd(), offset) };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let page = Self(NonNull::new(at.cast()).ok_or_else(|| io::Error::other("mapped at 0"))?);
        match page.told() {
            Some(_) => Ok(page),
            None => Err(io::Error::other(format!("no comeback page of version {VERSION} at {AT:#x}"))),
        }
    }

    pub fn told(&self) -> Option<Told> {
        let mut bytes = [0u8; 120];
        for (at, eight) in bytes.as_chunks_mut::<8>().0.iter_mut().enumerate() {
            // SAFETY: 120 bytes, aligned to eight, of a mapped page.
            let value = unsafe { self.0.as_ptr().cast::<u64>().add(at).read_volatile() };
            *eight = value.to_le_bytes();
        }
        Told::parse(&bytes)
    }

    /// How many times this memory was carried on: one load, for a check on every request.
    pub fn sequence(&self) -> u64 {
        // SAFETY: the sequence is an aligned u64 at offset 16 of a mapped page.
        unsafe { self.0.as_ptr().add(16).cast::<u64>().read_volatile() }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `open`, which nothing uses any more.
        unsafe { libc::munmap(self.0.as_ptr().cast(), LENGTH) };
    }
}

/// `/sys/kernel/virtax/restored`, kept open.
pub struct Restored(File);

impl Restored {
    pub fn open() -> io::Result<Self> {
        File::open(RESTORED).map(Self)
    }

    pub fn read(&self) -> String {
        let mut bytes = [0; 64];
        match self.0.read_at(&mut bytes, 0) {
            Ok(got) => String::from_utf8_lossy(&bytes[..got]).trim().to_owned(),
            Err(error) => format!("unreadable: {error}"),
        }
    }
}

/// For a program in a machine that has to know whether its memory was carried on: what it was
/// told last. It asks the page, which says so before the memory runs again. Where a program may
/// not map that, it asks the guest module, whose word came 10 to 76 ms later when we measured it.
#[derive(Default)]
pub struct Memory {
    page: Option<Page>,
    module: Option<Restored>,
    told: Option<String>,
}

impl Memory {
    pub fn open() -> Self {
        let page = Page::open().ok();
        Self::of(page, Restored::open().ok())
    }

    fn of(page: Option<Page>, module: Option<Restored>) -> Self {
        let mut memory = Self { page, module, told: None };
        memory.told = memory.word();
        memory
    }

    /// `None` where nothing tells, or the one that does could not be read this time.
    fn word(&self) -> Option<String> {
        match (&self.page, &self.module) {
            (Some(page), _) => page.told().map(|told| format!("{} {}", told.sequence, told.time)),
            (None, Some(module)) => Some(module.read()).filter(|word| !word.starts_with("unreadable")),
            (None, None) => None,
        }
    }

    /// Whether it was carried on since it was last asked.
    pub fn was_carried_on(&mut self) -> bool {
        let word = self.word();
        let carried = word.is_some() && word != self.told;
        if carried {
            self.told = word;
        }
        carried
    }

    /// What it was told last, for a tag that no copy of this memory draws too.
    pub fn told(&self) -> &str {
        self.told.as_deref().unwrap_or("")
    }

    /// Who tells it, for whoever reads what the program says.
    pub fn who(&self) -> &'static str {
        match (&self.page, &self.module) {
            (Some(_), _) => "the comeback page",
            (None, Some(_)) => "the guest module",
            (None, None) => "nobody",
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A memory told by a file with the page's layout.
    pub(crate) fn told_by(file: &File) -> Memory {
        Memory::of(Some(Page::map(file, 0).expect("the file has a page's layout")), None)
    }

    /// Writes a page that says the memory was carried on `sequence` times.
    pub(crate) fn tell(file: &File, sequence: u8) {
        let mut bytes = [0; LENGTH];
        bytes[..120].copy_from_slice(&page());
        bytes[16] = sequence;
        file.write_all_at(&bytes, 0).unwrap();
    }

    #[test]
    fn a_memory_is_told_once_each_time_it_is_carried_on() {
        let path = std::env::temp_dir().join(format!("fools-page-{}", std::process::id()));
        let file = File::options().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        tell(&file, 3);
        let mut memory = told_by(&file);
        assert!(!memory.was_carried_on());
        tell(&file, 4);
        assert!(memory.was_carried_on());
        assert!(!memory.was_carried_on());
        assert!(memory.told().starts_with("4 "), "{}", memory.told());
        assert!(!Memory::default().was_carried_on(), "where nothing tells, nothing is told");
        std::fs::remove_file(path).unwrap();
    }

    fn page() -> [u8; 120] {
        let mut bytes = [0; 120];
        bytes[..8].copy_from_slice(&MAGIC);
        bytes[8] = 1;
        bytes[12] = 1;
        bytes[16] = 3;
        bytes[104] = 9;
        bytes
    }

    #[test]
    fn reads_the_fields_where_virtax_puts_them() {
        assert_eq!(Told::parse(&page()), Some(Told { why: 1, sequence: 3, time: 0, resumes: 9, resumed: 0 }));
    }

    #[test]
    fn refuses_another_layout() {
        let mut other = page();
        other[8] = 2;
        assert_eq!(Told::parse(&other), None);
        assert_eq!(Told::parse(&[0; 120]), None);
    }
}
