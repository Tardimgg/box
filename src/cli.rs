use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    paths::{Source, overlay_path},
    scope::Limits,
};

pub const HELP: &str = "Usage: box [options] [--] command [args...]\n\
Run a trusted command as PID 1 in an ephemeral rootless Linux container.\n\
  --memory 128M            Memory limit in MiB (user systemd scope)\n\
  --cpus 1                 CPU quota in whole CPUs\n\
  --pids 64                Maximum tasks (processes and threads)\n\
  --network none|slirp     Loopback only (default), or NAT with DNS\n\
  --publish HOST:GUEST[/tcp]  Forward TCP from 127.0.0.1 (slirp only; repeatable)\n\
  --rootfs DIR             Overlay an image containing /bin/sh instead of host system dirs\n\
  --copy SRC[:/DEST]       Copy to a free path (default /root/basename; repeatable)\n\
  --volume NAME:/DEST      Bind a persistent ~/.local/share/docker.sh/volumes/NAME\n\
Commands start in /root (HOME). The host working directory is not copied. Layers live in /var/tmp.";

#[derive(Debug)]
pub struct Usage;
impl fmt::Display for Usage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid arguments (see --help)")
    }
}
impl std::error::Error for Usage {}

#[derive(Default, PartialEq)]
pub enum Network {
    #[default]
    None,
    Slirp,
}

pub struct Publish {
    pub host: u16,
    pub guest: u16,
}
pub struct CopySpec {
    pub source: Source,
    pub target: PathBuf,
}
pub struct Volume {
    pub name: OsString,
    pub target: PathBuf,
}

#[derive(Default)]
pub struct Config {
    pub limits: Limits,
    pub network: Network,
    pub ports: Vec<Publish>,
    pub rootfs: Option<Source>,
    pub copies: Vec<CopySpec>,
    pub volumes: Vec<Volume>,
    pub command: Vec<OsString>,
}

fn number(bytes: &[u8], digits: usize) -> Result<u64> {
    ensure!(
        !bytes.is_empty()
            && bytes.len() <= digits
            && bytes[0] != b'0'
            && bytes.iter().all(u8::is_ascii_digit),
        Usage
    );
    Ok(std::str::from_utf8(bytes)?.parse()?)
}

fn port(bytes: &[u8]) -> Result<u16> {
    let start = bytes.iter().position(|&b| b != b'0').ok_or(Usage)?;
    u16::try_from(number(&bytes[start..], 5)?).context(Usage)
}

fn target(path: &OsStr) -> Result<PathBuf> {
    let parts = path.as_bytes().strip_prefix(b"/").ok_or(Usage)?;
    let path = Path::new(path);
    ensure!(
        parts
            .split(|&b| b == b'/')
            .all(|part| !matches!(part, b"" | b"." | b".."))
            && !path.starts_with("/proc")
            && !path.starts_with("/dev"),
        Usage
    );
    Ok(path.to_owned())
}

impl Config {
    pub fn parse() -> Result<Option<Self>> {
        let mut config = Self::default();
        let mut args = env::args_os().skip(1);
        while let Some(arg) = args.next() {
            if arg == "--help" {
                return Ok(None);
            }
            if arg == "--" {
                break;
            }
            if !arg.as_bytes().starts_with(b"-") {
                config.command.push(arg);
                break;
            }
            let value = args.next().ok_or(Usage)?;
            let bytes = value.as_bytes();
            match arg.as_bytes() {
                b"--memory" => {
                    config.limits.memory_mib =
                        Some(number(bytes.strip_suffix(b"M").ok_or(Usage)?, 9)?)
                }
                b"--cpus" => config.limits.cpus = Some(number(bytes, 4)?),
                b"--pids" => config.limits.pids = Some(number(bytes, 9)?),
                b"--network" => {
                    config.network = match bytes {
                        b"none" => Network::None,
                        b"slirp" => Network::Slirp,
                        _ => bail!(Usage),
                    }
                }
                b"--publish" => {
                    ensure!(!bytes.ends_with(b"/udp"), "--publish supports TCP only");
                    let mut parts = bytes
                        .strip_suffix(b"/tcp")
                        .unwrap_or(bytes)
                        .splitn(2, |&b| b == b':');
                    let host = port(parts.next().ok_or(Usage)?)?;
                    let guest = port(parts.next().ok_or(Usage)?)?;
                    ensure!(
                        config.ports.iter().all(|p| p.host != host),
                        "duplicate host port: {host}"
                    );
                    config.ports.push(Publish { host, guest });
                }
                b"--rootfs" => {
                    ensure!(config.rootfs.is_none() && !bytes.is_empty(), Usage);
                    let source = Source::open(&value)?;
                    overlay_path(&source.path)?;
                    ensure!(
                        source.file.metadata()?.is_dir(),
                        "--rootfs requires a directory"
                    );
                    config.rootfs = Some(source);
                }
                b"--copy" => {
                    ensure!(!bytes.is_empty(), Usage);
                    let split = bytes.windows(2).position(|w| w == b":/");
                    let source =
                        Source::open(OsStr::from_bytes(&bytes[..split.unwrap_or(bytes.len())]))?;
                    let dest = match split {
                        Some(i) => target(OsStr::from_bytes(&bytes[i + 1..]))?,
                        None => target(
                            Path::new(crate::GUEST_HOME)
                                .join(source.path.file_name().ok_or(Usage)?)
                                .as_os_str(),
                        )?,
                    };
                    ensure!(
                        dest != Path::new(crate::GUEST_HOME) && dest != Path::new("/tmp"),
                        Usage
                    );
                    config.copies.push(CopySpec {
                        source,
                        target: dest,
                    });
                }
                b"--volume" => {
                    let colon = bytes.iter().position(|&b| b == b':').ok_or(Usage)?;
                    let name = &bytes[..colon];
                    ensure!(
                        name.first().is_some_and(u8::is_ascii_alphanumeric)
                            && name
                                .iter()
                                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(b)),
                        Usage
                    );
                    config.volumes.push(Volume {
                        name: OsStr::from_bytes(name).to_owned(),
                        target: target(OsStr::from_bytes(&bytes[colon + 1..]))?,
                    });
                }
                _ => bail!(Usage),
            }
        }
        config.command.extend(args);
        ensure!(!config.command.is_empty(), Usage);
        ensure!(
            config.ports.is_empty() || config.network == Network::Slirp,
            "--publish requires --network slirp"
        );
        let mut occupied: Vec<&Path> = Vec::new();
        let overlaps = |path: &Path, others: &[&Path]| {
            others
                .iter()
                .any(|other| other.starts_with(path) || path.starts_with(other))
        };
        for volume in &config.volumes {
            ensure!(!overlaps(&volume.target, &occupied), Usage);
            occupied.push(&volume.target);
        }
        if config.network == Network::Slirp {
            occupied.push(Path::new("/etc/resolv.conf"));
        }
        for path in config.copies.iter().map(|copy| &copy.target) {
            ensure!(
                !overlaps(path, &occupied),
                "overlapping destination: {}",
                path.display()
            );
            occupied.push(path);
        }
        Ok(Some(config))
    }
}
