use anyhow::{Context, Result, ensure};
use nix::{
    errno::Errno,
    fcntl::{AT_FDCWD, OFlag, OpenHow, ResolveFlag, openat, openat2},
    sys::stat::{Mode, mkdirat},
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

pub fn fd_path(file: &File) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

pub fn overlay_path(path: &Path) -> Result<()> {
    ensure!(
        !path
            .as_os_str()
            .as_bytes()
            .iter()
            .any(|byte| byte.is_ascii_control() || b",:\"'\\".contains(byte)),
        "unsupported OverlayFS path: {}",
        path.display()
    );
    Ok(())
}

pub fn mount_source(inherited: &File) -> Result<File> {
    let name = fs::read_link(fd_path(inherited))?;
    let local = Source::open(name.as_os_str())?.file;
    let expected = inherited.metadata()?;
    let actual = local.metadata()?;
    ensure!(
        (expected.dev(), expected.ino()) == (actual.dev(), actual.ino()),
        "mount source changed: {}",
        name.display()
    );
    Ok(local)
}

pub struct Source {
    pub path: PathBuf,
    pub file: File,
}
impl Source {
    pub fn open(path: &OsStr) -> Result<Self> {
        let how = OpenHow::new()
            .flags(OFlag::O_PATH | OFlag::O_CLOEXEC)
            .resolve(ResolveFlag::RESOLVE_NO_SYMLINKS);
        let file = File::from(
            openat2(AT_FDCWD, path, how)
                .with_context(|| format!("open {path:?} without symlinks"))?,
        );
        let path = fs::read_link(fd_path(&file))?;
        let meta = file.metadata()?;
        ensure!(
            path.file_name().is_some() && (meta.is_file() || meta.is_dir()),
            "source must be a regular file or directory other than /"
        );
        Ok(Self { path, file })
    }
}

pub fn open_dir(parent: &File, name: &OsStr) -> nix::Result<File> {
    openat(
        parent,
        name,
        OFlag::O_PATH | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::empty(),
    )
    .map(File::from)
}

pub fn ensure_dir(parent: &File, name: &OsStr, mode: Mode) -> Result<File> {
    match open_dir(parent, name) {
        Err(Errno::ENOENT) => {
            let created = match mkdirat(parent, name, mode) {
                Ok(()) => true,
                Err(Errno::EEXIST) => false,
                Err(err) => return Err(err.into()),
            };
            let dir = open_dir(parent, name)?;
            if created {
                fs::set_permissions(fd_path(&dir), fs::Permissions::from_mode(mode.bits()))?;
            }
            Ok(dir)
        }
        other => Ok(other?),
    }
}

pub fn guest_dir(root: &File, path: &Path) -> Result<File> {
    let mut dir = root.try_clone()?;
    for component in path.components() {
        match component {
            Component::RootDir => (),
            Component::Normal(name) => {
                dir = ensure_dir(&dir, name, Mode::from_bits_truncate(0o755))
                    .with_context(|| format!("guest directory {}", path.display()))?
            }
            _ => anyhow::bail!("invalid guest path: {}", path.display()),
        }
    }
    Ok(dir)
}

pub fn new_file(parent: &File, name: &OsStr) -> Result<File> {
    Ok(openat(
        parent,
        name,
        OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC | OFlag::O_WRONLY | OFlag::O_NOFOLLOW,
        Mode::from_bits_truncate(0o644),
    )?
    .into())
}
