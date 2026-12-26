//! Opening virt-viewer on a particular screen.
//!
//! virt-viewer wants the number of a screen, and only reads it from its settings file.
//! Numbers change when screens are plugged in or out, so virtty looks up the name each time.

use std::{env, fs, io, path::Path, process::Command};

use anyhow::{Context, Result, ensure};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    protocol::{wl_output, wl_registry},
};

use crate::config::config_dir;

/// Makes virt-viewer use this screen for this VM when it opens in full screen.
pub fn assign(screen: &str, uuid: &str) -> Result<()> {
    let names = connected()?;
    let position = names.iter().position(|name| name == screen);
    let number = 1 + position.with_context(|| {
        format!(
            "screen {screen} is not connected (found: {})",
            names.join(", ")
        )
    })?;
    let path = config_dir()
        .context("no home directory")?
        .join("virt-viewer/settings");
    save(&path, uuid, number).with_context(|| format!("cannot update {}", path.display()))
}

fn save(path: &Path, uuid: &str, number: usize) -> io::Result<()> {
    let old = match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        other => other?,
    };
    let new = with_mapping(&old, uuid, number);
    if new == old {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, new)
}

/// Sets `monitor-mapping` in the VM's section and leaves everything else as it is.
fn with_mapping(settings: &str, uuid: &str, number: usize) -> String {
    let mapping = format!("monitor-mapping=1:{number}");
    let header = format!("[{uuid}]");
    let mut lines: Vec<&str> = settings.lines().collect();
    if let Some(start) = lines.iter().position(|line| line.trim() == header) {
        let body = start + 1;
        let end = lines[body..]
            .iter()
            .position(|line| line.trim_start().starts_with('['))
            .map_or(lines.len(), |offset| body + offset);
        let existing = (body..end).find(|i| {
            lines[*i]
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == "monitor-mapping")
        });
        match existing {
            Some(i) => lines[i] = &mapping,
            None => lines.insert(body, &mapping),
        }
    } else {
        if !lines.is_empty() {
            lines.push("");
        }
        lines.extend([header.as_str(), &mapping]);
    }
    lines.join("\n") + "\n"
}

/// The names of the connected screens, in the order virt-viewer numbers them.
fn connected() -> Result<Vec<String>> {
    let names = if env::var_os("WAYLAND_DISPLAY").is_some() {
        wayland_screens()?
    } else {
        let output = Command::new("xrandr")
            .arg("--listmonitors")
            .output()
            .context("cannot run xrandr")?;
        parse_xrandr(&String::from_utf8_lossy(&output.stdout))
    };
    ensure!(!names.is_empty(), "no screens found");
    Ok(names)
}

/// Lines look like ` 0: +*DP-2 2560/670x1080/280+0+1080  DP-2`.
fn parse_xrandr(text: &str) -> Vec<String> {
    text.lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().last())
        .map(str::to_string)
        .collect()
}

/// Asks the compositor. GTK numbers the screens in the order they are announced here.
fn wayland_screens() -> Result<Vec<String>> {
    let connection = Connection::connect_to_env()?;
    let mut queue = connection.new_event_queue();
    connection.display().get_registry(&queue.handle(), ());
    let mut screens = Screens::default();
    // The first round trip lists the screens, the second brings their names.
    queue.roundtrip(&mut screens)?;
    queue.roundtrip(&mut screens)?;
    Ok(screens.0)
}

#[derive(Default)]
struct Screens(Vec<String>);

impl Dispatch<wl_registry::WlRegistry, ()> for Screens {
    fn event(
        screens: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_output"
        {
            let index = screens.0.len();
            // Stays "?" if the compositor is too old to tell names (before version 4).
            screens.0.push("?".into());
            registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), queue, index);
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Screens {
    fn event(
        screens: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            screens.0[*index] = name;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_a_section_and_keeps_the_rest() {
        let old = "[virt-viewer]\nask-quit=true\n";
        let new = with_mapping(old, "id-1", 2);
        assert_eq!(
            new,
            "[virt-viewer]\nask-quit=true\n\n[id-1]\nmonitor-mapping=1:2\n"
        );
        assert_eq!(with_mapping(&new, "id-1", 2), new);
        assert_eq!(with_mapping("", "id-1", 1), "[id-1]\nmonitor-mapping=1:1\n");
    }

    #[test]
    fn changes_only_this_vm() {
        let old = "[a]\nmonitor-mapping=1:1\n[b]\nx=1\nmonitor-mapping = 1:1;2:2\n[c]\ny=1\n";
        assert_eq!(
            with_mapping(old, "b", 3),
            "[a]\nmonitor-mapping=1:1\n[b]\nx=1\nmonitor-mapping=1:3\n[c]\ny=1\n"
        );
        assert_eq!(
            with_mapping(old, "c", 3),
            "[a]\nmonitor-mapping=1:1\n[b]\nx=1\nmonitor-mapping = 1:1;2:2\n[c]\nmonitor-mapping=1:3\ny=1\n"
        );
    }

    #[test]
    fn reads_xrandr() {
        let text = "Monitors: 2\n 0: +*DP-2 2560/670x1080/280+0+1080  DP-2\n 1: +eDP-1 1920/340x1080/190+284+0  eDP-1\n";
        assert_eq!(parse_xrandr(text), ["DP-2", "eDP-1"]);
    }
}
