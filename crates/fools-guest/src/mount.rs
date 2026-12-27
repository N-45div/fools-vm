//! Puts the filesystem at its path with mount(2) itself: a machine has no
//! `fusermount`. Init shares its mounts, and the machine's command and every
//! `vx machine exec` run in slaves of them, so a mount made here shows there.

use crate::config::Config;
use crate::files::Files;
use anyhow::{Context, Result};
use fuser::{BackgroundSession, MountOption, Session, SessionACL};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Mounts and serves until the session is dropped or unmounted.
pub fn mount(files: Files, config: &Config) -> Result<BackgroundSession> {
    let path = &config.path;
    if left_behind(path) {
        println!("fools-guest: {} still has the mount of a daemon that ended", path.display());
        detach(path).with_context(|| format!("cannot take the dead mount off {}", path.display()))?;
    }
    std::fs::create_dir_all(path).with_context(|| format!("cannot make {}", path.display()))?;
    let mut options = fuser::Config::default();
    options.mount_options = vec![MountOption::FSName("foolscap".into()), MountOption::Subtype("fools".into()), MountOption::DefaultPermissions];
    options.acl = if config.everyone { SessionACL::All } else { SessionACL::Owner };
    options.n_threads = Some(config.threads);
    let session = Session::new(files, path, &options).with_context(|| format!("cannot mount at {}", path.display()))?;
    session.spawn().context("cannot serve the mount")
}

/// Whether a daemon that ended left its mount at `path`.
fn left_behind(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|error| error.raw_os_error() == Some(libc::ENOTCONN))
}

/// Takes the mount off `path` now; what is still open on it goes when closed.
pub fn detach(path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: umount2 takes a C string and flags.
    match unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
