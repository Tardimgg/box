use crate::{
    cli::Config,
    paths::{ensure_dir, fd_path, open_dir, overlay_path},
};
use anyhow::{Context, Result, ensure};
use nix::{
    sys::{
        stat::Mode,
        statfs::{TMPFS_MAGIC, statfs},
    },
    unistd::{getuid, mkdtemp},
};
use std::{
    env,
    fs::{self, File, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub struct Stage {
    pub path: PathBuf,
    pub volumes: Vec<File>,
    pub excluded: Vec<PathBuf>,
}

impl Stage {
    pub fn create(config: &Config) -> Result<Self> {
        let base = fs::canonicalize("/var/tmp")?;
        overlay_path(&base)?;
        let kind = statfs(&base)?.filesystem_type();
        ensure!(
            kind != TMPFS_MAGIC && kind.0 != 0x858458f6,
            "/var/tmp must be disk-backed"
        );
        if let Some(image) = &config.rootfs {
            ensure!(
                !base.starts_with(&image.path),
                "--rootfs must not contain /var/tmp"
            );
        }
        let path = mkdtemp(&base.join("box.XXXXXX"))?;
        let mut stage = Self {
            excluded: vec![path.clone()],
            path,
            volumes: Vec::new(),
        };
        if !(config.copies.is_empty() && config.volumes.is_empty()) {
            stage.prepare_store(config)?;
        }
        Ok(stage)
    }

    fn prepare_store(&mut self, config: &Config) -> Result<()> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .map(fs::canonicalize)
            .transpose()?;
        let Some(home) = home else {
            ensure!(
                config.volumes.is_empty(),
                "--volume requires an accessible absolute HOME"
            );
            return Ok(());
        };
        let path = home.join(".local/share/docker.sh/volumes");
        if let Ok(physical) = fs::canonicalize(&path) {
            self.excluded.push(physical);
        }
        self.excluded.push(path);
        for copy in &config.copies {
            ensure!(
                !self
                    .excluded
                    .iter()
                    .any(|p| copy.source.path.starts_with(p)),
                "cannot copy from the volume store"
            );
        }
        if config.volumes.is_empty() {
            return Ok(());
        }
        let owned_dir = |parent: &File, name| -> Result<File> {
            let dir = ensure_dir(parent, name, Mode::S_IRWXU)
                .with_context(|| format!("volume directory {name:?}"))?;
            ensure!(
                dir.metadata()?.uid() == getuid().as_raw(),
                "volume directory {name:?} is not owned by caller"
            );
            Ok(dir)
        };
        let mut dir = File::open(home)?;
        for name in [".local", "share", "docker.sh", "volumes"] {
            dir = owned_dir(&dir, name.as_ref())?;
        }
        ensure!(
            dir.metadata()?.mode() & 0o7777 == 0o700,
            "volume store must have mode 0700"
        );
        for volume in &config.volumes {
            self.volumes.push(owned_dir(&dir, &volume.name)?);
        }
        Ok(())
    }
}

fn remove_stage(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => return Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => (),
        Err(err) => return Err(err.into()),
    }
    // Guest directories may have mode 000. Only chmod pinned directories, never links or files.
    let root = File::open(path)?;
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let mut dir = root.try_clone()?;
        for component in relative.iter() {
            dir = open_dir(&dir, component)?;
        }
        let mode = dir.metadata()?.mode();
        if mode & 0o700 != 0o700 {
            fs::set_permissions(fd_path(&dir), Permissions::from_mode(mode | 0o700))?;
        }
        for entry in fs::read_dir(fd_path(&dir))? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(relative.join(entry.file_name()));
            }
        }
    }
    Ok(fs::remove_dir_all(path)?)
}

impl Drop for Stage {
    fn drop(&mut self) {
        if let Err(err) = remove_stage(&self.path) {
            eprintln!("cleanup {}: {err:#}", self.path.display());
        }
    }
}
