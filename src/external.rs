//! Running other programs: the viewer, the serial console and user-defined actions.

use std::{
    io::{self, Write},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::mpsc::Sender,
    thread,
};

use anyhow::{Context, Result, anyhow};
use ratatui::{
    DefaultTerminal,
    crossterm::{
        execute,
        terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
    },
};

use crate::{
    app::{Launch, Viewer},
    libvirt::{Target, Update},
    mouse, screen,
};

/// Opens virt-viewer, which outlives virtty. If a preparation fails, the viewer still opens.
pub fn open_viewer(uri: &str, viewer: Viewer, tx: Sender<Update>) {
    let uri = uri.to_string();
    thread::spawn(move || {
        let Viewer { vm, before, screen } = viewer;
        let failed = |error: String| {
            let _ = tx.send(Update::Failed(vm.clone(), error));
        };
        if let Some(mut before) = command_from(&before)
            && let Err(error) = run_unseen(&mut before)
        {
            failed(format!("before_viewer: {error}"));
        }

        let mut command = Command::new("virt-viewer");
        command.args(["--connect", &uri]);
        if let Some(screen) = screen {
            match screen::assign(&screen, &vm.uuid) {
                Ok(()) => {
                    command.arg("--full-screen");
                }
                Err(error) => failed(format!("viewer opened in a window: {error:#}")),
            }
        }
        command.args(["--uuid", "--", &vm.uuid]);
        if let Err(error) = run_unseen(&mut command) {
            failed(format!("viewer: {error}"));
        }
    });
}

pub fn run_in_background(launch: Launch, tx: Sender<Update>) {
    thread::spawn(move || {
        let Some(mut command) = command_from(&launch.command) else {
            return;
        };
        let Launch { label, vm, .. } = launch;
        let _ = tx.send(match run_unseen(&mut command) {
            Ok(()) => Update::Info(format!("{}: {label} finished", vm.name)),
            Err(error) => Update::Failed(vm, format!("{label}: {error}")),
        });
    });
}

fn command_from(command: &[String]) -> Option<Command> {
    let (program, args) = command.split_first()?;
    let mut command = Command::new(program);
    command.args(args);
    Some(command)
}

/// Runs a program to its end. On failure, returns the last thing it complained about.
fn run_unseen(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // Its own process group, so Ctrl-C in this terminal does not reach it.
        .process_group(0)
        .output()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    Err(last_line(&output.stderr).unwrap_or_else(|| format!("{program}: {}", output.status)))
}

fn last_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let line = text.lines().rfind(|line| !line.trim().is_empty())?;
    Some(line.trim().to_string())
}

/// Hands the terminal to `virsh console` until the user leaves it.
pub fn open_console(terminal: &mut DefaultTerminal, uri: &str, vm: &Target) -> Result<()> {
    let mut command = Command::new("virsh");
    command.args(["--connect", uri, "console", &vm.uuid]);
    let intro = format!(
        "Serial console of {}\n\
         Leave with Ctrl-]. If nothing appears, press Enter; the guest may not use it.\n",
        vm.name
    );
    run_in_terminal(terminal, &intro, &mut command, None)
}

/// Hands the terminal to an action until it ends.
pub fn run_action(terminal: &mut DefaultTerminal, launch: &Launch) -> Result<()> {
    let Some(mut command) = command_from(&launch.command) else {
        return Ok(());
    };
    let intro = format!("{} · {}", launch.vm.name, launch.label);
    run_in_terminal(terminal, &intro, &mut command, launch.pause)
        .with_context(|| launch.label.clone())
}

/// `pause`: wait for Enter afterwards; if `None`, only when the program failed.
fn run_in_terminal(
    terminal: &mut DefaultTerminal,
    intro: &str,
    command: &mut Command,
    pause: Option<bool>,
) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    disable_raw_mode()?;
    mouse::off()?;
    execute!(io::stdout(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    println!("{intro}");

    let result = match command.status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(anyhow!("{status}")),
        Err(error) => Err(anyhow!("cannot run {program}: {error}")),
    };
    if pause.unwrap_or(result.is_err()) {
        if let Err(error) = &result {
            print!("\n{error}.");
        }
        print!("\nPress Enter to go back to virtty. ");
        io::stdout().flush()?;
        io::stdin().read_line(&mut String::new())?;
    }

    enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen)?;
    mouse::on()?;
    terminal.clear()?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_last_message() {
        assert_eq!(last_line(b"a\n b \n\n").as_deref(), Some("b"));
        assert_eq!(last_line(b"\n"), None);
    }

    #[test]
    fn reports_why_a_program_failed() {
        let run = |args: &[&str]| {
            let args: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            run_unseen(&mut command_from(&args).unwrap())
        };
        assert_eq!(run(&["true"]), Ok(()));
        assert_eq!(
            run(&["sh", "-c", "echo oops >&2; exit 3"]),
            Err("oops".into())
        );
        assert!(run(&["false"]).unwrap_err().contains("exit status: 1"));
        assert!(
            run(&["/no/such/program"])
                .unwrap_err()
                .contains("cannot run")
        );
    }
}
