use crate::{
    cli::{Config, Network},
    network::{self, Slirp},
    root, signals,
    stage::Stage,
};
use anyhow::{Context, Result, ensure};
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sched::{CloneFlags as Ns, clone},
    sys::{
        prctl,
        signal::{SigSet, Signal, kill},
        signalfd::SignalFd,
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::{Pid, getgid, getuid},
};
use std::{
    fs,
    io::{Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    path::PathBuf,
};

struct Guest {
    pid: Pid,
    reaped: bool,
}
impl Drop for Guest {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        match kill(self.pid, Signal::SIGKILL) {
            Ok(()) | Err(Errno::ESRCH) => (),
            Err(err) => eprintln!("kill PID 1: {err}"),
        }
        loop {
            match waitpid(self.pid, None) {
                Err(Errno::EINTR) => continue,
                Err(err) => eprintln!("reap PID 1: {err}"),
                Ok(_) => (),
            };
            break;
        }
    }
}

fn spawn(config: &Config, stage: &Stage) -> Result<(Guest, UnixStream)> {
    let (mut gate, controller) = UnixStream::pair()?;
    let mut release = Some(controller);
    let mut child = || -> Result<i32> {
        drop(release.take());
        prctl::set_pdeathsig(Signal::SIGKILL)?;
        gate.write_all(b"R")?;
        gate.read_exact(&mut [0])
            .context("supervisor closed launch pipe")?;
        SigSet::empty().thread_set_mask()?;
        root::execute(config, stage)
    };
    let callback = Box::new(move || match child() {
        Ok(code) => isize::try_from(code).unwrap_or(1),
        Err(err) => {
            eprintln!("box: {err:#}");
            1
        }
    });
    let flags = Ns::CLONE_NEWUSER
        | Ns::CLONE_NEWNS
        | Ns::CLONE_NEWPID
        | Ns::CLONE_NEWNET
        | Ns::CLONE_NEWIPC
        | Ns::CLONE_NEWUTS;
    let mut stack = vec![0u8; 2 * 1024 * 1024];
    // SAFETY: single-threaded, fork-like (no shared VM, files or handlers). Setup has
    // bounded call depth; recursive filesystem work runs in separate tar processes.
    let pid = unsafe { clone(callback, &mut stack, flags, Some(nix::libc::SIGCHLD)) }
        .context("create rootless Linux namespaces")?;
    let guest = Guest { pid, reaped: false };
    drop(gate);
    let mut release = release.context("missing launch socket")?;
    release
        .read_exact(&mut [0])
        .context("wait for parent-death signal registration")?;
    let proc = PathBuf::from(format!("/proc/{pid}"));
    fs::write(proc.join("setgroups"), "deny")?;
    fs::write(proc.join("uid_map"), format!("0 {} 1", getuid()))?;
    fs::write(proc.join("gid_map"), format!("0 {} 1", getgid()))?;
    Ok((guest, release))
}

pub fn run(config: &Config, stage: &Stage, signals: &SignalFd) -> Result<i32> {
    signals::check(signals)?;
    let (mut guest, mut gate) = spawn(config, stage)?;
    let mut helper = match config.network {
        Network::None => None,
        Network::Slirp => {
            let socket = stage.path.join("slirp.sock");
            let (helper, ready) = Slirp::start(guest.pid, &socket, !config.ports.is_empty())?;
            network::ready(ready, signals)?;
            for port in &config.ports {
                signals::check(signals)?;
                network::publish(&socket, port)?;
            }
            Some(helper)
        }
    };
    signals::check(signals)?;
    gate.write_all(b"1")?;
    drop(gate);
    loop {
        signals::check(signals)?;
        let code = match waitpid(guest.pid, Some(WaitPidFlag::WNOHANG))? {
            WaitStatus::Exited(_, code) => Some(code),
            WaitStatus::Signaled(_, sig, _) => Some(128 + sig as i32),
            _ => None,
        };
        if let Some(code) = code {
            guest.reaped = true;
            return Ok(code);
        }
        if let Some(slirp) = &mut helper
            && let Some(status) = slirp.try_wait()?
        {
            helper = None;
            eprintln!(
                "box: warning: slirp4netns exited ({status}); external networking and published ports are no longer available"
            );
        }
        poll(
            &mut [PollFd::new(signals.as_fd(), PollFlags::POLLIN)],
            PollTimeout::NONE,
        )?;
    }
}

pub fn isolate_fds() -> Result<()> {
    // SAFETY: integer-only Linux syscall; CLOEXEC marks inherited fds, without
    // invalidating any owned Rust descriptor in this process.
    let result = unsafe {
        nix::libc::syscall(
            nix::libc::SYS_close_range,
            3u32,
            u32::MAX,
            nix::libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    Errno::result(result).context("mark inherited fds close-on-exec")?;
    ensure!(
        getuid() == nix::unistd::geteuid() && getgid() == nix::unistd::getegid(),
        "set-id invocation is not supported"
    );
    Ok(())
}
