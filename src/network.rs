use crate::{cli::Publish, signals, tool};
use anyhow::{Context, Result, ensure};
use nix::{
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    poll::{PollFd, PollFlags, PollTimeout, poll},
    sys::signalfd::SignalFd,
    unistd::{Pid, pipe2},
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{Read, Write},
    net::Shutdown,
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    path::Path,
    process::{Child, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub struct Slirp(Child);
impl Slirp {
    pub fn start(pid: Pid, socket: &Path, api: bool) -> Result<(Self, File)> {
        let (reader, writer) = pipe2(OFlag::O_CLOEXEC)?;
        let mut cmd = tool("slirp4netns");
        cmd.args(["--configure", "--disable-host-loopback", "--exit-fd=0"])
            .arg(format!("--ready-fd={}", writer.as_raw_fd()));
        if api {
            cmd.arg("--api-socket").arg(socket);
        }
        fcntl(&writer, FcntlArg::F_SETFD(FdFlag::empty()))?;
        let child = cmd
            .arg(pid.to_string())
            .arg("tap0")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .context("start slirp4netns")?;
        Ok((Self(child), reader.into()))
    }

    pub fn try_wait(&mut self) -> Result<Option<ExitStatus>> {
        self.0.try_wait().context("wait for slirp4netns")
    }
}

impl Drop for Slirp {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        if let Err(err) = self.0.kill().and_then(|()| self.0.wait()) {
            eprintln!("reap slirp4netns: {err}");
        }
    }
}

pub fn ready(mut reader: File, signals: &SignalFd) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        signals::check(signals)?;
        let mut fds = [
            PollFd::new(reader.as_fd(), PollFlags::POLLIN),
            PollFd::new(signals.as_fd(), PollFlags::POLLIN),
        ];
        let timeout = PollTimeout::try_from(deadline.saturating_duration_since(Instant::now()))?;
        ensure!(
            poll(&mut fds, timeout)? != 0,
            "slirp4netns readiness timed out"
        );
        if fds[0].any().unwrap_or(false) {
            let mut byte = [0];
            reader
                .read_exact(&mut byte)
                .context("slirp4netns closed readiness pipe")?;
            ensure!(&byte == b"1", "invalid slirp4netns readiness byte");
            return Ok(());
        }
    }
}

pub fn publish(socket: &Path, port: &Publish) -> Result<()> {
    let mut stream = UnixStream::connect(socket).context("connect to slirp API")?;
    let timeout = Some(Duration::from_secs(5));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    let request = json!({"execute":"add_hostfwd","arguments":{"proto":"tcp","host_addr":"127.0.0.1","host_port":port.host,"guest_port":port.guest}});
    stream.write_all(&serde_json::to_vec(&request)?)?;
    stream.shutdown(Shutdown::Write)?;
    let mut bytes = Vec::new();
    stream.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "oversized slirp API response");
    let reply: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        reply.get("error").is_none() && reply["return"]["id"].is_u64(),
        "slirp rejected host port {}: {reply}",
        port.host
    );
    Ok(())
}
