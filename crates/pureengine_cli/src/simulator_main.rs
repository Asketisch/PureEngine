//! `pure-simulator` — standalone Cocos-style simulator launcher for PureEngine.
//!
//! Compile once per platform using `scripts/build-simulator.sh` (macOS / Linux) or
//! `scripts/build-simulator.ps1` (Windows), then open any Lua / JS / TS project directory
//! without recompiling Rust.

use clap::Parser;

mod attach;
mod sim_runner;

#[derive(Parser)]
#[command(
    name = "pure-simulator",
    version,
    about = "PureEngine standalone simulator — preview Lua/JS/TS projects without recompiling Rust"
)]
struct SimulatorCli {
    #[command(flatten)]
    args: sim_runner::SimArgs,
}

fn main() {
    let cli = SimulatorCli::parse();
    std::process::exit(sim_runner::run(None, cli.args, false));
}
