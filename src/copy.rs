use crate::{
    cli::CopySpec,
    paths::{fd_path, guest_dir, new_file, open_dir},
    tool,
};
use anyhow::{Context, Result, ensure};
use nix::sys::stat::{Mode, mkdirat};
use std::{
    ffi::OsString,
    fs::{File, FileTimes},
    io,
    path::PathBuf,
    process::Stdio,
};

pub fn install(copy: &CopySpec, root: &File, excluded: &[PathBuf]) -> Result<()> {
    let parent = guest_dir(root, copy.target.parent().context("missing copy parent")?)?;
    let name = copy.target.file_name().context("missing copy name")?;
    let meta = copy.source.file.metadata()?;
    if meta.is_file() {
        let mut dest = new_file(&parent, name)?;
        io::copy(&mut File::open(fd_path(&copy.source.file))?, &mut dest)?;
        dest.set_permissions(meta.permissions())?;
        dest.set_times(
            FileTimes::new()
                .set_modified(meta.modified()?)
                .set_accessed(meta.accessed()?),
        )?;
        return Ok(());
    }

    // GNU tar preserves nested links, hard links and modes. Extract only into a new,
    // empty directory; neither process resolves its working directory via guest names.
    mkdirat(&parent, name, Mode::S_IRWXU)?;
    let dest = open_dir(&parent, name)?;
    let mut pack = tool("tar");
    pack.current_dir(fd_path(&copy.source.file)).args([
        "--one-file-system",
        "--anchored",
        "--no-wildcards",
    ]);
    for path in excluded {
        if let Ok(relative) = path.strip_prefix(&copy.source.path) {
            let mut arg = OsString::from("--exclude=./");
            arg.push(relative);
            pack.arg(arg);
        }
    }
    let mut writer = pack
        .args(["-cf", "-", "."])
        .stdout(Stdio::piped())
        .spawn()
        .context("start tar writer")?;
    let pipe = writer.stdout.take().context("missing tar pipe")?;
    let unpack = tool("tar")
        .current_dir(fd_path(&dest))
        .args(["--no-same-owner", "-xpf", "-"])
        .stdin(pipe)
        .status();
    let packed = writer.wait()?;
    ensure!(
        unpack.context("start tar reader")?.success() && packed.success(),
        "tar copy failed"
    );
    Ok(())
}
