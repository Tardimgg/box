use crate::{
    TOOL_PATH,
    cli::{Config, Network},
    copy,
    paths::{ensure_dir, fd_path, guest_dir, mount_source, new_file, open_dir},
    stage::Stage,
    tool,
};
use anyhow::{Context, Result, ensure};
use nix::{
    errno::Errno,
    mount::{MntFlags, MsFlags as M, mount, umount2},
    sys::{
        prctl,
        stat::Mode,
        statvfs::{FsFlags, statvfs},
    },
    unistd::{UnlinkatFlags, chdir, fchdir, pivot_root, sethostname, unlinkat},
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::Write,
    os::unix::{fs::symlink, process::CommandExt},
    path::Path,
    process::Command,
};

fn bind(source: &Path, dest: &Path) -> Result<()> {
    Ok(mount(
        Some(source),
        dest,
        None::<&str>,
        M::MS_BIND,
        None::<&str>,
    )?)
}

fn remount(dest: &Path) -> Result<()> {
    let inherited = statvfs(dest)?.flags();
    let mut flags = M::MS_BIND | M::MS_REMOUNT | M::MS_NOSUID | M::MS_NODEV;
    flags.set(M::MS_NOEXEC, inherited.contains(FsFlags::ST_NOEXEC));
    flags.set(M::MS_RDONLY, inherited.contains(FsFlags::ST_RDONLY));
    Ok(mount(
        None::<&str>,
        dest,
        None::<&str>,
        flags,
        None::<&str>,
    )?)
}

fn overlay(lower: &Path, tree: &Path, dest: &Path) -> Result<()> {
    let upper = tree.join("upper");
    let work = tree.join("work");
    fs::create_dir(tree)?;
    fs::create_dir(&upper)?;
    fs::create_dir(&work)?;
    // All interpolated paths are either runner-generated or /proc/self/fd/N.
    let options = format!(
        "userxattr,lowerdir={},upperdir={},workdir={}",
        lower.display(),
        upper.display(),
        work.display()
    );
    mount(
        Some("overlay"),
        dest,
        Some("overlay"),
        M::MS_NOSUID | M::MS_NODEV,
        Some(options.as_str()),
    )
    .context("mount rootless overlayfs")?;
    Ok(())
}

fn base_root(config: &Config, stage: &Stage) -> Result<File> {
    let root = stage.path.join("root");
    fs::create_dir(&root)?;
    if let Some(image) = &config.rootfs {
        let lower = mount_source(&image.file)?;
        overlay(&fd_path(&lower), &stage.path.join("image"), &root)?;
    } else {
        bind(&root, &root)?;
        remount(&root)?;
        for name in [
            "etc", "usr", "bin", "sbin", "lib", "lib32", "lib64", "libx32",
        ] {
            let lower = Path::new("/").join(name);
            let dest = root.join(name);
            match fs::symlink_metadata(&lower) {
                Ok(meta) if meta.is_symlink() => symlink(fs::read_link(lower)?, dest)?,
                Ok(meta) if meta.is_dir() => {
                    fs::create_dir(&dest)?;
                    overlay(&lower, &stage.path.join(name), &dest)?;
                }
                Ok(_) => (),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
                Err(err) => return Err(err.into()),
            }
        }
    }
    Ok(File::open(root)?)
}

pub fn execute(config: &Config, stage: &Stage) -> Result<i32> {
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        M::MS_REC | M::MS_PRIVATE,
        None::<&str>,
    )
    .context("make mount propagation private")?;
    sethostname("docker")?;
    ensure!(
        tool("ip")
            .args(["link", "set", "lo", "up"])
            .status()
            .context("bring up loopback with ip")?
            .success(),
        "loopback setup failed"
    );
    let root = base_root(config, stage)?;
    guest_dir(&root, Path::new(crate::GUEST_HOME))?;
    ensure_dir(&root, "tmp".as_ref(), Mode::from_bits_truncate(0o1777))?;

    if config.network == Network::Slirp {
        let etc = guest_dir(&root, Path::new("/etc"))?;
        let name = OsStr::new("resolv.conf");
        match unlinkat(&etc, name, UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(Errno::ENOENT) => (),
            Err(err) => return Err(err.into()),
        }
        new_file(&etc, name)?.write_all(b"nameserver 10.0.2.3\n")?;
    }
    for spec in &config.copies {
        copy::install(spec, &root, &stage.excluded)
            .with_context(|| format!("copy to {}", spec.target.display()))?;
    }
    for (spec, volume) in config.volumes.iter().zip(&stage.volumes) {
        let source = mount_source(volume)?;
        bind(
            &fd_path(&source),
            &fd_path(&guest_dir(&root, &spec.target)?),
        )
        .context("bind volume")?;
        remount(&fd_path(&guest_dir(&root, &spec.target)?))?;
    }
    let proc = guest_dir(&root, Path::new("/proc"))?;
    mount(
        Some("proc"),
        &fd_path(&proc),
        Some("proc"),
        M::MS_NOSUID | M::MS_NODEV | M::MS_NOEXEC,
        None::<&str>,
    )?;
    let dev = guest_dir(&root, Path::new("/dev"))?;
    let empty = stage.path.join("devices");
    fs::create_dir(&empty)?;
    bind(&empty, &fd_path(&dev))?;
    let dev = open_dir(&root, "dev".as_ref())?;
    for name in ["null", "zero", "random", "urandom"] {
        let target = new_file(&dev, name.as_ref())?;
        bind(&Path::new("/dev").join(name), &fd_path(&target))?;
    }

    fchdir(&root)?;
    pivot_root(".", ".").context("pivot to guest root")?;
    umount2(".", MntFlags::MNT_DETACH)?;
    chdir(crate::GUEST_HOME)?;
    prctl::set_no_new_privs()?;
    let err = Command::new("/bin/sh")
        .env_clear()
        .env("PATH", TOOL_PATH)
        .env("HOME", crate::GUEST_HOME)
        .env("LANG", "C")
        .args(["-c", "exec \"$@\"", "sh"])
        .args(&config.command)
        .exec();
    eprintln!("execute /bin/sh: {err}");
    Ok(if err.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    })
}
