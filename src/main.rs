mod action;
mod app;
mod config;
mod external;
mod ip;
mod libvirt;
mod mouse;
mod screen;
mod ui;

use std::{
    env,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use clap::Parser;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

use app::{App, Effect};
use config::{Config, Mode};
use libvirt::Update;
use mouse::Mouse;

/// A terminal UI for everyday work with libvirt VMs.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Hypervisor to connect to [default: from the config file, then
    /// $LIBVIRT_DEFAULT_URI, then qemu:///system]
    #[arg(short, long, value_name = "URI")]
    connect: Option<String>,

    /// Config file [default: ~/.config/virtty/config.toml]
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Check the config file for mistakes and exit
    #[arg(long)]
    check_config: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let config = Config::load(args.config)?;
    if args.check_config {
        println!(
            "The configuration is fine ({} actions).",
            config.actions.len()
        );
        return Ok(());
    }
    let uri = args
        .connect
        .or_else(|| config.uri.clone())
        .or_else(|| env::var("LIBVIRT_DEFAULT_URI").ok())
        .filter(|uri| !uri.is_empty())
        .unwrap_or_else(|| "qemu:///system".into());

    let (tx, rx) = mpsc::channel();
    libvirt::spawn(uri.clone(), tx.clone());
    ip::spawn(uri.clone(), tx.clone());

    // In the console, Ctrl-C is for the guest. Without this handler it could also
    // kill virtty in the moments before virsh takes over the terminal.
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, interrupted.clone())?;

    // `ratatui::run` restores the terminal on return and on panic.
    ratatui::run(|terminal| {
        let _mouse = Mouse::capture()?;
        let mut app = App::new(uri, config);
        while !app.quit && !interrupted.load(Ordering::Relaxed) {
            let mut effects = Vec::new();
            for update in rx.try_iter() {
                effects.extend(app.on_update(update));
            }
            effects.extend(app.on_tick(Instant::now()));
            let mut rows = app.rows;
            terminal.draw(|frame| rows = ui::draw(frame, &app))?;
            app.rows = rows;
            let mut waiting = event::poll(Duration::from_millis(100))?;
            // Take all that is there: redrawing for every turn of the wheel would lag behind.
            while waiting && effects.is_empty() {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        effects.extend(app.on_key(key));
                    }
                    Event::Mouse(mouse) => effects.extend(app.on_mouse(mouse, Instant::now())),
                    _ => {}
                }
                waiting = event::poll(Duration::ZERO)?;
            }
            for effect in effects {
                match effect {
                    Effect::Operate(operation, vm) => {
                        libvirt::operate(app.uri.clone(), operation, vm, tx.clone());
                    }
                    Effect::Viewer(viewer) => {
                        external::open_viewer(&app.uri, viewer, tx.clone());
                    }
                    Effect::Wait { id, vm, port, scan } => {
                        ip::wait(app.uri.clone(), vm, port, scan, id, tx.clone());
                    }
                    Effect::Sweep(bridges) => ip::sweep_unseen(&app.uri, bridges),
                    Effect::Scan(vm) => ip::scan(app.uri.clone(), vm, tx.clone()),
                    Effect::Run(launch) if launch.mode == Mode::Background => {
                        external::run_in_background(launch, tx.clone());
                    }
                    Effect::Run(launch) => {
                        if let Err(error) = external::run_action(terminal, &launch) {
                            let _ = tx.send(Update::Failed(launch.vm, format!("{error:#}")));
                        }
                        interrupted.store(false, Ordering::Relaxed);
                    }
                    Effect::Console(vm) => {
                        if let Err(error) = external::open_console(terminal, &app.uri, &vm) {
                            let _ = tx.send(Update::Failed(vm, format!("{error:#}")));
                        }
                        interrupted.store(false, Ordering::Relaxed);
                    }
                }
            }
        }
        Ok(())
    })
}
