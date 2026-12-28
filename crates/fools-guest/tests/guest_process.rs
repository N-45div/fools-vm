//! The `fools-guest` binary as a child process, spoken to as init speaks to it,
//! with a real mount and a host service in this process. Two daemons are two
//! machines: each is told by its config to call from an address of its own.
//!
//! The mounting needs `/dev/fuse` and, for a user other than root, `fusermount3`.
//!
//! There is no virtax here and so no comeback page. Each daemon is given a file
//! of the page's layout to read in its place, and a test writes another sequence
//! into it for a machine that was carried on from a point.

mod common;

use common::{address, Host, Scratch};
use fools_proto::daemon::daemon_client::DaemonClient;
use fools_proto::daemon::TextRequest;
use fools_proto::init::guest_client::GuestClient;
use fools_proto::init::{ConfigureRequest, Hook, HookRequest, Why};
use fools_store::ROOT_INO;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::runtime::Runtime;
use tonic::transport::{Channel, Endpoint, Uri};

/// A daemon and the directory it works in; dropped, both go.
struct Daemon {
    child: Child,
    dir: Scratch,
    init: Channel,
    runtime: Runtime,
}

/// What virtax's comeback page holds in a machine that was carried on `sequence` times.
fn page(sequence: u64) -> Vec<u8> {
    let mut page = vec![0; 4096];
    page[..8].copy_from_slice(b"virtaxcb");
    page[8..12].copy_from_slice(&1u32.to_le_bytes());
    page[12..16].copy_from_slice(&u32::from(sequence > 0).to_le_bytes());
    page[16..24].copy_from_slice(&sequence.to_le_bytes());
    page
}

impl Daemon {
    fn start(tag: &str) -> Self {
        Self::start_with(tag, true)
    }

    /// With a stand-in for the comeback page, or as anywhere that is not a virtax machine.
    fn start_with(tag: &str, paged: bool) -> Self {
        let dir = Scratch::new(tag);
        let socket = dir.0.join("sock");
        let mut command = Command::new(env!("CARGO_BIN_EXE_fools-guest"));
        command.arg("serve").arg(&socket).env_remove("FOOLS_PAGE");
        if paged {
            fs::write(dir.0.join("page"), page(0)).unwrap();
            command.env("FOOLS_PAGE", dir.0.join("page"));
        }
        let child = command.spawn().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let init = runtime.block_on(async {
            for _ in 0..200 {
                let socket = socket.clone();
                let connect = tower::service_fn(move |_: Uri| {
                    let socket = socket.clone();
                    async move { UnixStream::connect(socket).await.map(TokioIo::new) }
                });
                if let Ok(channel) = Endpoint::from_static("http://guest").connect_with_connector(connect).await {
                    return channel;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            panic!("the daemon never listened");
        });
        Self { child, dir, init, runtime }
    }

    /// Mounted, as machine `n` of `host`.
    fn mounted(tag: &str, host: &Host, n: u8) -> Self {
        let daemon = Self::start(tag);
        let config = format!(r#"{{"path":{:?},"everyone":false,"host":"{}","local":"{}"}}"#, daemon.volume(), host.at, address(n));
        daemon.configure(config).unwrap();
        daemon
    }

    fn volume(&self) -> PathBuf {
        self.dir.0.join("volume")
    }

    /// The machine was captured and this is its memory, carried on: the page says so before anything runs.
    fn carried_on(&self, sequence: u64) {
        let page = OpenOptions::new().write(true).open(self.dir.0.join("page")).unwrap();
        page.write_all_at(&sequence.to_le_bytes(), 16).unwrap();
    }

    fn configure(&self, config: String) -> Result<(), tonic::Status> {
        let request = ConfigureRequest { config, machine: "mch_of_init".into(), why: Why::Started.into() };
        self.runtime.block_on(GuestClient::new(self.init.clone()).configure(request)).map(drop)
    }

    fn hook(&self, moment: Hook) {
        self.runtime.block_on(GuestClient::new(self.init.clone()).hook(HookRequest { moment: moment.into() })).unwrap();
    }

    fn status(&self) -> Value {
        let text = self.runtime.block_on(DaemonClient::new(self.init.clone()).status(TextRequest {})).unwrap().into_inner().text;
        serde_json::from_str(&text).unwrap()
    }

    fn events(&self) -> String {
        self.runtime.block_on(DaemonClient::new(self.init.clone()).events(TextRequest {})).unwrap().into_inner().text
    }

    /// What a shell in the volume prints; it must succeed.
    fn sh(&self, script: &str) -> String {
        let out = Command::new("sh").arg("-ec").arg(script).current_dir(self.volume()).output().unwrap();
        assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }

    /// What it complains of; it must fail.
    fn sh_fails(&self, script: &str) -> String {
        let out = Command::new("sh").arg("-ec").arg(script).env("LC_ALL", "C").current_dir(self.volume()).output().unwrap();
        assert!(!out.status.success(), "{script} worked");
        String::from_utf8(out.stderr).unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = Command::new("fusermount3").arg("-uzq").arg(self.volume()).status();
    }
}

/// Whether mounts can be made here; says so if not.
fn fuse() -> bool {
    let there = Path::new("/dev/fuse").exists();
    if !there {
        eprintln!("SKIPPED: no /dev/fuse here");
    }
    there
}

fn errno<T: std::fmt::Debug>(result: std::io::Result<T>) -> i32 {
    result.unwrap_err().raw_os_error().unwrap()
}

#[test]
fn two_mounts_are_one_volume_to_a_shell() {
    if !fuse() {
        return;
    }
    let host = Host::start("fuse-host");
    let (a, b) = (Daemon::mounted("fuse-a", &host, 2), Daemon::mounted("fuse-b", &host, 3));

    a.sh("echo from a > note");
    assert_eq!(b.sh("cat note"), "from a\n");
    b.sh("echo and b >> note");
    a.sh("echo and a >> note");
    assert_eq!(b.sh("cat note; stat -c %s note"), "from a\nand b\nand a\n19\n");
    b.sh("echo short > note");
    assert_eq!(a.sh("cat note"), "short\n");
    a.sh("truncate -s 3 note");
    assert_eq!(b.sh("cat note"), "sho");

    a.sh("mkdir -p deep/er/still; touch deep/er/still/x; chmod 750 deep/er");
    assert_eq!(b.sh("find deep | sort; stat -c %a deep/er"), "deep\ndeep/er\ndeep/er/still\ndeep/er/still/x\n750\n");
    b.sh("mv deep/er/still/x moved; mv note deep/note; mv deep/er deeper");
    assert_eq!(a.sh("ls; ls deep deeper"), "deep\ndeeper\nmoved\ndeep:\nnote\n\ndeeper:\nstill\n");
    assert!(b.sh_fails("rmdir deep").contains("not empty"));
    assert!(a.sh_fails("mkdir deep").contains("File exists"));
    a.sh("rm -r deep deeper; rm moved");
    assert_eq!(b.sh("ls -A"), "");
    assert!(b.sh_fails("cat moved").contains("No such file"));

    // Larger than one message, one write and one page of anything.
    a.sh("dd if=/dev/urandom of=big bs=3000000 count=4 2>/dev/null");
    let sum = a.sh("md5sum big");
    assert_eq!(b.sh("md5sum big"), sum);
    assert_eq!(b.sh("cp big copy; stat -c %s copy; md5sum < copy").lines().next(), Some("12000000"));
    assert_eq!(a.sh("cmp big copy && echo same"), "same\n");
    b.sh("seq 1 600 | sed 's/^/a-file-with-a-longish-name-/' | xargs touch");
    assert_eq!(a.sh("ls | wc -l").trim(), "602");
}

#[test]
fn a_mount_does_what_a_filesystem_does_and_says_what_it_cannot() {
    if !fuse() {
        return;
    }
    let host = Host::start("posix-host");
    let (a, b) = (Daemon::mounted("posix-a", &host, 2), Daemon::mounted("posix-b", &host, 3));
    let (at_a, at_b) = (a.volume(), b.volume());

    // A file removed on the other machine is still there for who has it open.
    fs::write(at_a.join("open"), "still here").unwrap();
    let mut held = OpenOptions::new().read(true).write(true).open(at_a.join("open")).unwrap();
    fs::remove_file(at_b.join("open")).unwrap();
    assert_eq!(errno(fs::metadata(at_a.join("open"))), libc::ENOENT);
    held.write_all_at(b"STILL", 0).unwrap();
    let mut text = String::new();
    held.read_to_string(&mut text).unwrap();
    assert_eq!((text.as_str(), held.metadata().unwrap().nlink()), ("STILL here", 0));
    // And one removed here.
    let mut own = File::create_new(at_a.join("own")).unwrap();
    fs::remove_file(at_a.join("own")).unwrap();
    own.write_all(b"gone").unwrap();
    own.sync_all().unwrap();
    assert_eq!(own.metadata().unwrap().len(), 4);

    // A hole reads as zeros, a seek past the end is one.
    let mut holed = File::create(at_a.join("holed")).unwrap();
    holed.seek(SeekFrom::Start(5000)).unwrap();
    holed.write_all(b"x").unwrap();
    assert_eq!(fs::read(at_b.join("holed")).unwrap(), [vec![0; 5000], b"x".to_vec()].concat());

    // A directory being read keeps what it had when that began.
    for n in 0..500 {
        fs::write(at_a.join(format!("{n:03}")), "").unwrap();
    }
    let mut listing = fs::read_dir(&at_a).unwrap();
    listing.next().unwrap().unwrap();
    b.sh("rm ???");
    assert_eq!(listing.count(), 500, "499 numbered ones and `holed`");
    assert_eq!(fs::read_dir(&at_a).unwrap().count(), 1);

    // Times and modes.
    let holed = at_b.join("holed");
    let past = std::time::UNIX_EPOCH + Duration::new(1_000_000_000, 123_456_789);
    File::options().write(true).open(&holed).unwrap().set_modified(past).unwrap();
    fs::set_permissions(&holed, fs::Permissions::from_mode(0o4751)).unwrap();
    let there = fs::metadata(at_a.join("holed")).unwrap();
    assert_eq!((there.modified().unwrap(), there.mode() & 0o7777, there.uid()), (past, 0o4751, fs::metadata("/proc/self").unwrap().uid()));

    // What the volume does not have.
    assert_eq!(errno(std::os::unix::fs::symlink("x", at_a.join("link"))), libc::EPERM);
    assert_eq!(errno(fs::hard_link(at_a.join("holed"), at_a.join("link"))), libc::EPERM);
    assert_eq!(errno(std::os::unix::fs::chown(at_a.join("holed"), Some(there.uid() + 1), None)), libc::EPERM);
    std::os::unix::fs::chown(at_a.join("holed"), Some(there.uid()), Some(there.gid())).unwrap();
    let locked = File::open(at_a.join("holed")).unwrap();
    assert!(matches!(locked.try_lock(), Err(fs::TryLockError::Error(error)) if error.raw_os_error() == Some(libc::ENOLCK)));
    assert!(a.sh_fails("mkfifo pipe").contains("not permitted"));
    assert_eq!(errno(fs::write(at_a.join("n".repeat(256)), "")), libc::ENAMETOOLONG);
    assert_eq!(errno(fs::rename(at_a.join("nosuch"), at_a.join("x"))), libc::ENOENT);
    a.sh("df . | tail -1 | grep -q foolscap");
}

/// Both machines open the same new names at once, neither insisting on being the first.
#[test]
fn a_race_to_make_a_file_fails_for_neither_machine() {
    if !fuse() {
        return;
    }
    let host = Host::start("race-host");
    let (a, b) = (Daemon::mounted("race-a", &host, 2), Daemon::mounted("race-b", &host, 3));
    let (start, failed) = (std::sync::Barrier::new(2), AtomicBool::new(false));
    let makers = [&a, &b].map(|daemon| daemon.volume());
    // Failures are counted, not unwrapped: a thread that ended early would leave the other at the barrier.
    // After one, the calls are left out: each could wait for as long as the daemon's patience.
    let done: Vec<(usize, usize)> = std::thread::scope(|scope| {
        let both = makers.each_ref().map(|volume| {
            scope.spawn(|| {
                let (mut opened, mut first) = (0, 0);
                for n in 0..300 {
                    start.wait();
                    if !failed.load(Ordering::SeqCst) {
                        let made = OpenOptions::new().append(true).create(true).open(volume.join(format!("shared-{n}")));
                        failed.fetch_or(made.is_err(), Ordering::SeqCst);
                        opened += usize::from(made.is_ok());
                    }
                    start.wait();
                    if !failed.load(Ordering::SeqCst) {
                        let made = File::create_new(volume.join(format!("only-{n}")));
                        failed.fetch_or(made.as_ref().is_err_and(|error| error.kind() != ErrorKind::AlreadyExists), Ordering::SeqCst);
                        first += usize::from(made.is_ok());
                    }
                }
                (opened, first)
            })
        });
        both.into_iter().map(|one| one.join().unwrap()).collect()
    });
    assert_eq!((done[0].0, done[1].0), (300, 300), "nobody insisted on being the first");
    assert_eq!(done[0].1 + done[1].1, 300, "each exclusive file has one maker");
    assert_eq!(fs::read_dir(&makers[0]).unwrap().count(), 600);
}

#[test]
fn the_daemon_answers_init_and_tells_who_it_is() {
    if !fuse() {
        return;
    }
    let mut host = Host::start("init-host");
    let mut daemon = Daemon::mounted("init", &host, 2);
    let volume = daemon.volume();
    assert_eq!(daemon.status()["volume"]["machine"], Value::Null, "nobody has asked the host yet");
    fs::write(volume.join("x"), "x").unwrap();
    let status = daemon.status();
    assert_eq!((&status["machine"], &status["volume"]["machine"]), (&"mch_of_init".into(), &"mch_2".into()));
    assert_eq!((&status["volume"]["branch"], &status["volume"]["refused"]), (&0.into(), &Value::Null));
    assert_eq!(status["volume"]["seen"], 2, "a create and a write");
    let session = status["volume"]["session"].clone();
    assert_eq!((session.as_str().unwrap().len(), status["volume"]["id"].as_str().unwrap().len()), (32, 32));

    // The hook asks the host itself: `from` is told only until the machine runs.
    // Before a capture it asks for the volume's present, for forks are cut at what it has seen.
    let other = host.client(3);
    let late = other.create(ROOT_INO, b"late", 0o644).unwrap();
    assert_eq!((other.seen(), &daemon.status()["volume"]["seen"]), (3, &2.into()));
    daemon.hook(Hook::BeforeCapture);
    assert_eq!(daemon.status()["volume"]["seen"], 3);
    assert!(!daemon.events().contains("who-in-hook"));
    daemon.carried_on(1);
    host.machines.place(address(2), "mch_2", Some("pnt_1"));
    daemon.hook(Hook::AfterWake);
    let events = daemon.events();
    assert!(events.contains("configure machine=mch_of_init why=WHY_STARTED"), "{events}");
    assert!(events.contains("hook HOOK_BEFORE_CAPTURE"), "{events}");
    assert!(events.contains(r#"who-in-hook mch_2 "name-of-mch_2" from=Some("pnt_1") branch=0 after"#), "{events}");

    // A wake is the same machine in a session of its own; a memory can be woken twice.
    let awake = daemon.status()["volume"]["session"].clone();
    assert!(awake.is_string() && awake != session, "{awake} after {session}");

    // A fork: the same memory in another machine, and from here on a branch of its own.
    daemon.carried_on(2);
    host.machines.place(address(2), "mch_fork", Some("pnt_2"));
    // Until the host has told it, it does not pass what its parent was told for its own.
    let status = daemon.status();
    assert_eq!((&status["volume"]["machine"], &status["volume"]["session"], &status["volume"]["seen"]), (&Value::Null, &Value::Null, &3.into()));
    daemon.hook(Hook::AfterStartFromPoint);
    other.unlink(ROOT_INO, b"late").unwrap();
    let events = daemon.events();
    assert!(events.contains(r#"who-in-hook mch_fork "name-of-mch_fork" from=Some("pnt_2") branch=2 cut from branch 0 at 3 after"#), "{events}");
    let status = daemon.status();
    assert_eq!((&status["volume"]["machine"], &status["volume"]["branch"]), (&"mch_fork".into(), &2.into()));
    assert_eq!(status["volume"]["origin"], serde_json::json!({ "branch": 0, "version": 3 }));
    assert!(status["volume"]["session"].is_string() && status["volume"]["session"] != awake && status["volume"]["session"] != session);
    assert_eq!(fs::metadata(volume.join("late")).unwrap().ino(), late.ino);

    // The host restarts under an open file.
    let mut open = OpenOptions::new().append(true).open(volume.join("x")).unwrap();
    host.stop();
    let writing = std::thread::spawn(move || open.write_all(b"yz"));
    std::thread::sleep(Duration::from_millis(300));
    host.resume();
    writing.join().unwrap().unwrap();
    assert_eq!(fs::read_to_string(volume.join("x")).unwrap(), "xyz");

    // What `mount::mount` looks for when it follows a daemon that crashed.
    assert!(daemon.runtime.block_on(DaemonClient::new(daemon.init.clone()).crash(TextRequest {})).is_err());
    daemon.child.wait().unwrap();
    assert_eq!(errno(fs::metadata(&volume)), libc::ENOTCONN);
}

/// Without the page nothing would tell a fork that it is one. So there is no volume, and it says why.
#[test]
fn it_does_not_mount_where_there_is_no_comeback_page() {
    let host = Host::start("no-page-host");
    let daemon = Daemon::start_with("no-page", false);
    let config = format!(r#"{{"path":{:?},"everyone":false,"host":"{}","local":"{}"}}"#, daemon.volume(), host.at, address(2));
    let refused = daemon.configure(config).unwrap_err();
    assert!(refused.message().contains("no comeback page"), "{refused:?}");
    let events = daemon.events();
    // Each line is two clocks, what happened, and the rest.
    let happened = |what| events.lines().any(|line| line.split(' ').nth(2) == Some(what));
    assert!(happened("page-unavailable") && happened("mount-failed") && !happened("mounted"), "{events}");
    assert_eq!(daemon.status()["volume"], Value::Null);
    assert!(!daemon.volume().exists() || fs::read_dir(daemon.volume()).unwrap().next().is_none());
}

#[test]
fn it_refuses_a_config_it_does_not_know() {
    let refused = Daemon::start("config").configure(r#"{"nope":1}"#.into()).unwrap_err();
    assert_eq!(refused.code(), tonic::Code::InvalidArgument);
}

/// The kernel believes that a file ends where it last heard it did, and an open one is not looked up again.
#[test]
fn logs_that_both_machines_keep_open_lose_nothing() {
    if !fuse() {
        return;
    }
    let host = Host::start("append-host");
    let (a, b) = (Daemon::mounted("append-a", &host, 2), Daemon::mounted("append-b", &host, 3));
    let open = |daemon: &Daemon| OpenOptions::new().append(true).create(true).open(daemon.volume().join("log")).unwrap();
    let (mut one, mut two) = (open(&a), open(&b));
    for n in 0..3 {
        one.write_all(format!("a{n}\n").as_bytes()).unwrap();
        two.write_all(format!("b{n}\n").as_bytes()).unwrap();
    }
    assert_eq!(a.sh("cat log"), "a0\nb0\na1\nb1\na2\nb2\n");
    // And at the same time.
    std::thread::scope(|scope| {
        for file in [&mut one, &mut two] {
            scope.spawn(|| (0..200).for_each(|n| file.write_all(format!("line {n:03}\n").as_bytes()).unwrap()));
        }
    });
    assert_eq!(b.sh("sort log | uniq -c | grep -c '^ *2 line ...$'").trim(), "200");
}
