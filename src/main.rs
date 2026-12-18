mod cli;
mod copy;
mod network;
mod paths;
mod root;
mod runner;
mod scope;
mod signals;
mod stage;

use anyhow::Result;
use std::process::{self, Command};

const GUEST_HOME: &str = "/root";
const TOOL_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
fn tool(name: &str) -> Command {
    let mut cmd = Command::new(name);
    cmd.env_clear().env("PATH", TOOL_PATH).env("LANG", "C");
    cmd
}

fn run() -> Result<i32> {
    runner::isolate_fds()?;
    let Some(config) = cli::Config::parse()? else {
        println!("{}", cli::HELP);
        return Ok(0);
    };
    config.limits.apply()?;
    let signals = signals::listen()?;
    let stage = stage::Stage::create(&config)?;
    let result = runner::run(&config, &stage, &signals);
    drop(stage);
    signals::check(&signals)?;
    result
}

fn main() {
    process::exit(match run() {
        Ok(code) => code,
        Err(err) => {
            if let Some(signal) = err.downcast_ref::<signals::Interrupted>() {
                128 + signal.0
            } else if err.is::<cli::Usage>() {
                eprintln!("{}", cli::HELP);
                2
            } else {
                eprintln!("box: {err:#}");
                1
            }
        }
    });
}
