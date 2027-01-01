//! fools: read a volume's log, or a recorded run, with no cluster and no service.
//! A run is a `.tar.xz` that holds `volume.log`. The tools are those of `fools-host`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const USAGE: &str = "fools reads a volume's log, or a recorded run (.tar.xz with volume.log in it).
It needs no cluster. A world is BRANCH, or BRANCH@VERSION.

  fools check  LOG|RUN
  fools tree   LOG|RUN
  fools diff   LOG|RUN  WORLD WORLD
  fools bisect LOG|RUN  VERSION WORLD  COMMAND...
  fools export LOG|RUN  WORLD DIR
  fools try                 the recorded runs in docs/runs/raw, asked again

check leaves with 1 if the log is not sound. diff leaves with 1 if a path was changed
by both worlds and not alike. bisect leaves with 1 if it found no such version.";

fn main() {
    if let Err(error) = go() {
        eprintln!("fools: {error:#}");
        std::process::exit(2);
    }
}

fn go() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["help" | "-h" | "--help"] => {
            println!("{USAGE}");
            Ok(())
        }
        ["try"] => try_recorded(),
        ["check", log] => {
            let (path, _kept) = log_of(log)?;
            let sound = fools_host::check::run(&path)?;
            std::process::exit(i32::from(!sound));
        }
        ["tree", log] => {
            let (path, _kept) = log_of(log)?;
            fools_host::tree::run(&path)
        }
        ["diff", log, a, b] => {
            let (path, _kept) = log_of(log)?;
            let apart = !fools_host::worlds::diff(&path, a, b)?;
            std::process::exit(i32::from(apart));
        }
        ["bisect", log, from, to, _, ..] => {
            let (path, _kept) = log_of(log)?;
            let found = fools_host::worlds::bisect(&path, from, to, &arguments[4..])?;
            std::process::exit(i32::from(!found));
        }
        ["export", log, world, dir] => {
            let (path, _kept) = log_of(log)?;
            fools_host::worlds::export_to(&path, world, Path::new(dir))
        }
        [word, ..] if matches!(*word, "check" | "tree" | "diff" | "bisect" | "export" | "try") => {
            anyhow::bail!("that is not how {word} is asked.\n{USAGE}")
        }
        [word, ..] => anyhow::bail!("{word:?} is not a command of fools.\n{USAGE}"),
    }
}

/// The log itself, or the one inside a recorded run. The second value keeps the unpacked copy until the tool is done.
fn log_of(given: &str) -> anyhow::Result<(PathBuf, Option<Kept>)> {
    let path = Path::new(given);
    anyhow::ensure!(path.is_file(), "there is no file at {given}");
    if given.ends_with(".tar.xz") || given.ends_with(".tar") {
        let kept = Kept::unpack(path)?;
        let log = kept.0.join("volume.log");
        anyhow::ensure!(log.is_file(), "{given} has no volume.log");
        return Ok((log, Some(kept)));
    }
    Ok((path.to_path_buf(), None))
}

struct Kept(PathBuf);

impl Kept {
    fn unpack(archive: &Path) -> anyhow::Result<Self> {
        let dir = std::env::temp_dir().join(format!("fools-run-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos()));
        std::fs::create_dir(&dir)?;
        let kept = Kept(dir);
        let flag = if archive.extension().is_some_and(|ext| ext == "xz") { "-xJf" } else { "-xf" };
        let status = Command::new("tar").args([flag]).arg(archive).arg("-C").arg(&kept.0).stdin(Stdio::null()).status();
        let status = status.map_err(|error| anyhow::anyhow!("cannot run tar, which a recorded run needs: {error}"))?;
        anyhow::ensure!(status.success(), "tar could not unpack {}", archive.display());
        Ok(kept)
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The two questions `scripts/worlds` asks, from this one command.
fn try_recorded() -> anyhow::Result<()> {
    let raw = Path::new("docs/runs/raw");
    anyhow::ensure!(raw.is_dir(), "run this from the repository: docs/runs/raw is not here");
    let twelve = raw.join("2026-12-31-twelve-copies.tar.xz");
    let plain = raw.join("2026-12-31-no-branches.tar.xz");
    println!("== Two of the twelve teams that were started from one point");
    let (log, _kept) = log_of(twelve.to_str().unwrap())?;
    fools_host::worlds::diff(&log, "2", "6")?;
    println!("\n== On a share that does not branch: which write handed a task on a second time?");
    let (log, kept) = log_of(plain.to_str().unwrap())?;
    // The same question as scripts/worlds. A line that says a task is done is counted apart.
    let question = r#"! cat */*/out-* 2>/dev/null | awk '{ print $1, $2, $4 == "00" }' | sort | uniq -d | grep -q ."#;
    let found = fools_host::worlds::bisect(&log, "0", "0", &["sh".into(), "-c".into(), question.into()])?;
    drop(kept);
    anyhow::ensure!(found, "the search found no such write");
    Ok(())
}
