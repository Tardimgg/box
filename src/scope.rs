use anyhow::{Context, Result, ensure};
use std::{env, fs, os::unix::process::CommandExt, path::Path};

#[derive(Default)]
pub struct Limits {
    pub memory_mib: Option<u64>,
    pub cpus: Option<u64>,
    pub pids: Option<u64>,
}

impl Limits {
    pub fn apply(&self) -> Result<()> {
        const MARKER: &str = "BOX_VERIFY_SCOPE";
        if self.memory_mib.is_none() && self.cpus.is_none() && self.pids.is_none() {
            return Ok(());
        }
        if env::var_os(MARKER).is_none() {
            let mut cmd = crate::tool("systemd-run");
            for key in ["HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
                if let Some(value) = env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            cmd.env(MARKER, "1").args(["--user", "--scope", "--quiet"]);
            if let Some(mib) = self.memory_mib {
                cmd.arg("-p").arg(format!("MemoryMax={mib}M"));
            }
            if let Some(cpus) = self.cpus {
                cmd.arg("-p").arg(format!("CPUQuota={}%", cpus * 100));
            }
            if let Some(pids) = self.pids {
                cmd.arg("-p").arg(format!("TasksMax={pids}"));
            }
            return Err(cmd
                .arg("--")
                .arg(env::current_exe()?)
                .args(env::args_os().skip(1))
                .exec())
            .context("systemd-run --user --scope");
        }
        let cgroup = fs::read_to_string("/proc/self/cgroup")?;
        let group = cgroup
            .lines()
            .find_map(|line| line.strip_prefix("0::/"))
            .context("cgroup v2 required")?;
        let group = Path::new("/sys/fs/cgroup").join(group);
        ensure!(
            group.extension().is_some_and(|s| s == "scope"),
            "not in a systemd scope"
        );
        let read = |key| fs::read_to_string(group.join(key)).with_context(|| format!("read {key}"));
        for (limit, key) in [
            (self.memory_mib.map(|mib| mib * 1048576), "memory.max"),
            (self.pids, "pids.max"),
        ] {
            if let Some(expected) = limit {
                ensure!(
                    read(key)?.trim() == expected.to_string(),
                    "{key} limit not applied"
                );
            }
        }
        if let Some(cpus) = self.cpus {
            let value = read("cpu.max")?;
            let (quota, period) = value.trim().split_once(' ').context("invalid cpu.max")?;
            ensure!(
                period.parse::<u64>()?.checked_mul(cpus)
                    == Some(quota.parse::<u64>().context("CPU quota not applied")?),
                "cpu.max limit not applied"
            );
        }
        Ok(())
    }
}
