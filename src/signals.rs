use anyhow::{Result, bail};
use nix::sys::{
    signal::{self, SigHandler, SigSet, Signal},
    signalfd::{SfdFlags, SignalFd},
};
use std::fmt;

#[derive(Debug)]
pub struct Interrupted(pub i32);
impl fmt::Display for Interrupted {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "interrupted by signal {}", self.0)
    }
}
impl std::error::Error for Interrupted {}

pub fn listen() -> Result<SignalFd> {
    let mut mask = SigSet::empty();
    for sig in [
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
        Signal::SIGTERM,
        Signal::SIGCHLD,
    ] {
        mask.add(sig);
    }
    mask.thread_block()?;
    for sig in mask.iter() {
        // SAFETY: restore the kernel's default disposition, not a Rust signal handler.
        unsafe {
            signal::signal(sig, SigHandler::SigDfl)?;
        }
    }
    Ok(SignalFd::with_flags(
        &mask,
        SfdFlags::SFD_CLOEXEC | SfdFlags::SFD_NONBLOCK,
    )?)
}

pub fn check(signals: &SignalFd) -> Result<()> {
    while let Some(info) = signals.read_signal()? {
        let sig = i32::try_from(info.ssi_signo)?;
        if sig != nix::libc::SIGCHLD {
            bail!(Interrupted(sig));
        }
    }
    Ok(())
}
