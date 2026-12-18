# box

A rootless Linux runner for **trusted commands and images**, not a sandbox for hostile code. Build and run from this directory; neither Docker nor `docker.sh` is needed.

```sh
cargo build --locked
target/debug/box sh -c 'echo "PID=$$ cwd=$PWD"; ls -A'
target/debug/box --copy Cargo.toml -- cat Cargo.toml
target/debug/box --help
```

The host supervisor creates private user, PID, mount, IPC, network and UTS namespaces. It maps your UID/GID to guest root, sets up any port forwards, then releases the child. The child mounts writable OverlayFS layers over selected host system directories (or `--rootfs DIR`), installs explicit copies and volumes, mounts private `/proc` and minimal `/dev`, detaches the old root and executes the command as PID 1 in `/root` with `HOME=/root`. An image must contain a working `/bin/sh`.

Without an explicit destination, `--copy SRC` places the file or directory at `/root/<basename>`.

The current directory is never copied implicitly. Copy destinations must be free. Copies and volume mount points cannot overlap, traverse symlinks, or target `/proc` or `/dev`. Links inside copied directories stay links. Volumes persist under `~/.local/share/docker.sh/volumes/`, shared with the Bash runner. Other writes are discarded. The supervisor returns the guest's exit status; HUP, INT and TERM tear down the guest and return 129, 130 and 143 respectively. Killing the supervisor with SIGKILL can leave its private `/var/tmp/box.*` directory on disk.

## Host requirements

- Linux with unprivileged user namespaces and rootless OverlayFS enabled, a disk-backed `/var/tmp` suitable for an overlay upper layer, and `ip` from iproute2. Directory copies also use GNU tar.
- Resource limits require a user systemd manager with the requested cgroup v2 controllers delegated. The runner checks `memory.max`, `cpu.max` and/or `pids.max` before creating the guest; it does not fall back to an unlimited run.
- The default network has loopback only. `--network slirp` requires `slirp4netns` and provides NAT and DNS. `--publish 8080:80/tcp` uses its local API to listen on **127.0.0.1:8080**; it never binds all host interfaces. The guest service must listen on its network interface, not just guest loopback.
