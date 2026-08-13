//! HackPanel simulator.
//!
//! Runs a simulated HackPanel and exports it over USB/IP so a driver can bind
//! it as though it were plugged in. The panel is drawn as a real pixel buffer;
//! the configuration and debugging surfaces are egui windows on top of it.

mod app;
mod config;
mod gui;
mod hostsetup;
mod logbuf;
mod selftest;
mod sim;

use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

use crate::config::{Cli, Config};
use crate::hostsetup::{display_addr, HostOs};
use crate::logbuf::Category;
use crate::sim::Sim;

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let cli = Cli::parse();

    if cli.print_udev_rule {
        print!("{}", hostsetup::udev_rule(cli.vid, cli.pid));
        return ExitCode::SUCCESS;
    }
    if cli.install_udev_rule {
        return match hostsetup::install_udev_rule(cli.vid, cli.pid) {
            Ok(note) => {
                println!("{note}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }

    let mut sim = Sim::new(Config::from(&cli));
    if !cli.no_listen {
        if let Err(e) = sim.start_server() {
            eprintln!("{e}");
            // Losing the port is fatal for --selftest and headless mode, but the
            // window is still worth opening: you can pick another port in the UI.
            if cli.selftest || cli.headless {
                return ExitCode::FAILURE;
            }
        }
    }

    if cli.selftest {
        return if selftest::run(&sim) { ExitCode::SUCCESS } else { ExitCode::FAILURE };
    }

    if cli.headless {
        run_headless(sim);
        return ExitCode::SUCCESS;
    }

    match app::run(sim) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hackpanel-sim: {e}");
            eprintln!("If there is no display available, run with --headless.");
            ExitCode::FAILURE
        }
    }
}

/// No window: print the log as it happens and wait for Ctrl-C.
fn run_headless(sim: Sim) {
    let addr = sim.config.listen;
    println!("HackPanel simulator (headless)");
    println!(
        "  {}x{} px, {} regions, exported as busid {}",
        sim.config.width,
        sim.config.height,
        (sim.config.width / 8) * (sim.config.height / 8),
        sim.config.busid
    );
    println!("  listening on {addr} (attach to {})", display_addr(addr));
    for step in hostsetup::attach_steps(&sim.config, HostOs::detect()) {
        match step {
            hostsetup::Step::Command(command) => println!("    $ {command}"),
            hostsetup::Step::Note(note) => println!("    {note}"),
        }
    }
    println!("  self test: hackpanel-sim --selftest");
    println!("  press Ctrl-C to stop\n");

    let mut printed = 0u64;
    loop {
        std::thread::sleep(Duration::from_millis(150));
        let entries = sim.logs.snapshot(|entry| entry.seq >= printed);
        for entry in entries {
            printed = entry.seq + 1;
            let marker = if entry.category == Category::Error { "!" } else { " " };
            println!(
                "{marker} [{:>9.3}] {:<7} {}",
                entry.at.as_secs_f64(),
                entry.category.label(),
                entry.text
            );
        }
    }
}
