//! The `fools` command on a log and on a recorded run. It must need no cluster.

use std::path::PathBuf;
use std::process::Command;

fn fools(arguments: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_fools")).args(arguments).output().unwrap();
    (out.status.code().unwrap(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn help_names_every_command_and_an_unknown_one_is_refused() {
    let (code, said) = fools(&[]);
    assert!(code == 0 && said.contains("fools try") && said.contains("no cluster"), "{said}");
    let (code, said) = fools(&["merge"]);
    assert!(code == 2 && said.contains("not a command"), "{said}");
}

#[test]
fn a_recorded_run_is_read_without_unpacking_it_by_hand() {
    let run = repo().join("docs/runs/raw/2026-12-31-twelve-copies.tar.xz");
    let (code, said) = fools(&["tree", run.to_str().unwrap()]);
    assert!(code == 0 && said.contains("fleet") && said.contains("branch 2"), "{said}");
    let (code, said) = fools(&["diff", run.to_str().unwrap(), "2", "6"]);
    assert!(code == 1 && said.contains("both come from branch 0") && said.contains("BOTH, APART"), "{said}");
    let (code, said) = fools(&["check", run.to_str().unwrap()]);
    assert!(code == 0 && said.contains("sound"), "{said}");
}
