# virtty blueprint

Status: agreed 2026-12-26. Licence: MIT.

virtty (*virt* + *tty*, pronounced "virty") is a terminal UI for everyday work with
libvirt VMs: see what is running, start it, stop it, get into it, and run your own
actions on it. It replaces a set of Bash scripts (section 7), which are not
in this repository.

It is deliberately smaller than virt-manager. **It never edits VM hardware or
creates VMs**; `virsh edit`, `virt-install` and virt-manager already do that.

**It never deletes anything.** virtty has no way to delete a VM, undefine it, or remove
its disks or directory, and none will be added. `clippy.toml` bans libvirt's undefine and
delete functions, so calling one fails the lint. (User-defined actions run whatever command the user writes, so
this rule covers virtty itself, not those commands.)

## 1. Scope

**Version 1**

- A live list of VMs with state and IP address, running VMs first
- A details pane for the selected VM
- Start (which also opens the viewer), graceful shutdown, reboot, and force off
- Open the graphical viewer (`virt-viewer`)
- Open the serial console (`virsh console`)
- User-defined actions, such as "SSH in as this user" or "SSH in and run `bin/update`"

**Later, if wanted**

- Screenshot, freeze/thaw and export/import as built-ins (section 7)
- CPU and memory graphs
- Hypervisors on other machines (`qemu+ssh://`)
- Running an action on several VMs at once

**Out of scope:** deleting or undefining VMs, creating VMs, editing hardware, managing
networks or storage pools, migration, and drawing the VM's graphical display inside the
terminal.

## 2. What it looks like

```
 virtty                                              qemu:///system   2/4 running
┌ VMs ─────────────────────────────────────┐┌ web01 ─────────────────────────────┐
│   NAME        STATE        IP            ││ State     running                  │
│ ▌ web01       ● running    192.168.1.41  ││ IP        192.168.1.41  (ARP)      │
│   db01        ● running    finding…      ││ MAC       52:54:00:12:34:56        │
│   build01     ○ shut off   -             ││ Network   bridge br0               │
│   old-web     ○ shut off   -             ││ CPU/RAM   4 vCPU / 8 GiB           │
│                                          ││ Disk      /vms/web01/web01.qcow2   │
│                                          ││ Autostart no                       │
│                                          ││                                    │
│                                          ││ Actions                            │
│                                          ││  h  SSH                            │
│                                          ││  u  Update                         │
└──────────────────────────────────────────┘└────────────────────────────────────┘
 ✓ web01 started
 s start  x stop  v viewer  c console  a actions  / filter  ? help  q quit
```

| Key | Does |
|---|---|
| `↑` `↓` / `j` `k` | Move |
| `Enter` | On a VM that is shut off: start it. On a running one: run your default action, if you set one (section 3). In any other state: nothing |
| `s` / `x` / `r` | Start and open the viewer / graceful shutdown / reboot |
| `X` | Force off, always with a confirmation |
| `v` / `c` | Viewer / serial console |
| `a` | Menu of all actions for this VM |
| `R` | Look up the IP again |
| `/` `?` `q` | Filter / help / quit |

A click selects a VM, a double click does the same as Enter, and the wheel moves. Dialogs
ignore the mouse, so a stray click cannot force off a VM. While another program has the
terminal, virtty lets go of the mouse.

Interface rules:

- Nothing blocks the screen. Starting a VM or finding an IP shows progress in its row.
- The footer shows only keys that work for the selected VM.
- State is shown by symbol and word as well as colour, and `NO_COLOR` is respected.
- Below about 80 columns the details pane is hidden and the list takes the full width.
- Errors show libvirt's own message, not just "failed".

## 3. User-defined actions

Actions live in `~/.config/virtty/config.toml`:

```toml
uri = "qemu:///system"
default_action = "ssh"          # optional: what Enter runs on a running VM
viewer_screen = "DP-1"          # optional: full screen, on this screen

[vars]
user = "alice"

[actions.ssh]
label = "SSH"
key = "h"
run = ["ssh", "-o", "HostKeyAlias={name}", "{user}@{ip}"]
wait_port = 22                  # wait until the VM accepts SSH

[actions.update]
label = "Update"
key = "u"
run = ["ssh", "-t", "-o", "HostKeyAlias={name}", "{user}@{ip}", "bin/update"]
wait_port = 22
pause = true                    # keep the output up until Enter is pressed

[actions.export]
label = "Export to backups"
run = ["/path/to/vm-export", "--outdir", "/mnt/backups", "{name}"]
when = "stopped"
confirm = true
pause = true

# Different values for particular VMs; the pattern is matched against the VM name.
[[vm]]
match = "db*"
vars = { user = "postgres" }
```

| Field | Meaning | Default |
|---|---|---|
| `label` | Name shown in the UI | required |
| `run` | Program and arguments | required |
| `key` | Single-key shortcut | none; use the `a` menu |
| `when` | `running`, `stopped` or `any` | `running` if `{ip}` is used, otherwise `any` |
| `mode` | `terminal` takes over the screen; `background` leaves the UI up | `terminal` |
| `confirm` | Ask first | `false` |
| `pause` | Wait for Enter before returning to the UI | waits only on failure; `false` never waits |
| `wait_port` | First wait (up to 60 s) until the VM accepts connections on this port | none |

Placeholders are `{name}`, `{uuid}`, `{ip}`, `{mac}`, `{uri}` and anything in `vars`.

`default_action` is the id of one of these actions, the part after `actions.`. On a running
VM, Enter then behaves exactly like choosing that action, including its `confirm` setting.

`viewer_screen = "DP-1"` opens the viewer in full screen on that screen; `[[vm]]` rules can
set it too. virt-viewer only accepts a screen's number, and only from its own settings file,
so each time virtty looks up the number (it changes as screens come and go) and writes
`monitor-mapping` to the VM's section in `~/.config/virt-viewer/settings`. If the screen is
not connected, the viewer opens in a window and a message says why.

Design decisions:

- **`run` is a list, not a shell string.** Each item stays one argument whatever a
  value contains, so there are no local quoting bugs. Anyone who needs pipes can write
  `["bash", "-c", "...", "virtty", "{name}"]` and use `"$1"`. SSH still passes the
  remote command through the guest's shell.
- **`{ip}` is looked up when the action runs**, and the action waits for it. With
  `wait_port = 22` it also waits for the guest's SSH server, so SSH works right after
  starting a VM. Esc cancels the wait.
- **`{{word}}` means a literal `{word}`.** Braces around anything but a single word, as in
  `awk '{print $1}'`, need no escaping.
- **`HostKeyAlias={name}`** makes SSH remember the host key by VM name. A new DHCP
  address then causes no new prompt, and an address reused by another VM causes no
  false "host key changed" alarm.
- **`-t`** gives the remote command a terminal, so a `sudo` prompt inside `bin/update` works.
- **Mistakes are reported at startup:** unknown fields, unknown placeholders, duplicate
  keys, a key that is already built in, or a `default_action` that does not exist.

## 4. Finding the IP address

Sources are tried in order, and the details pane says which one answered:

1. **QEMU guest agent**, if the VM has its channel and the agent is responding.
2. **libvirt DHCP leases**, for VMs on a libvirt-managed network.
3. **The host's ARP table** (`ip -j neigh`), matched by MAC address.
4. **A scan of the VM's network.** virtty sends every address there a tiny packet, which
   makes the kernel ask who has it; step 3 then finds the answer. This does the job of
   `sudo arp-scan` without root. It needs the host to have an address on that bridge, and a
   network of /23 or smaller. It happens by itself 5, 20 and 50 seconds after a VM without
   an address starts (one scan serves all VMs on a bridge), when an action waits for an
   address, and on `R`. `auto_scan = false` leaves only `R`. Remote hosts are never scanned.

On the machine this was designed on, all three VMs use a host bridge and none has a
guest agent channel, so step 3 does the real work and has to be good:

- Compare the exact MAC, and only accept entries on that VM's bridge.
- Skip `FAILED` and `INCOMPLETE` entries, and prefer `REACHABLE` over `STALE`.
- Prefer IPv4; ignore loopback and link-local addresses.
- Look again every 3 seconds. Show "finding…" for the first minute, then `-`.

## 5. Tech stack

**Decision: Rust, with ratatui for the UI and libvirt's official `virt` crate.**

| | Rust + ratatui | Go + Bubble Tea | Python + Textual |
|---|---|---|---|
| libvirt access | `virt`, from the libvirt project | `go-libvirt`, pure Go, says its API is not stable | `libvirt-python`, official |
| Checked here | Built; listed the VMs | Built; listed the VMs and subscribed to events | Not tried |
| To build | Needs `libvirt-dev` | Nothing extra | Nothing to build |
| To install | One binary, uses the system's libvirt | One static binary | Python environment |
| Full-screen SSH from the UI | Small amount of our own code | Built in (`ExecProcess`) | Built in (`suspend`) |
| Main gap | No safe wrapper for domain events | Console stream only carries output | Slower start, heavier install |

Go is a close second, and its easy static build is a real advantage. Rust wins because:

- **It fits the maintainer.** Existing projects here already use Rust 2024 and ratatui,
  and this is a tool that has to be maintained for years.
- **The bindings come from the libvirt project itself.**
- **Its gap does not matter here.** Listing the VMs took under 1 ms in the test, so
  virtty can simply ask libvirt for the current state once a second. Events can be added
  later without changing the UI.

The cost is `libvirt-dev` and `pkg-config` on the build machine. The finished binary
needs only the libvirt client library, which any machine with `virsh` already has.

| Crate | For | Version checked |
|---|---|---|
| `ratatui` (with its crossterm backend) | UI | 0.30 |
| `virt` | libvirt | 0.5 |
| `clap` | Command line | 4 |
| `serde`, `toml` | Config | 1, 1 |
| `serde_json` | Output of `ip -j` | 1 |
| `indexmap` | Keep actions in the order they were written | 2 |
| `roxmltree` | MAC, disks and network from the domain XML | latest at start |
| `wayland-client` | Names and order of the screens | 0.31 |
| `anyhow` | Errors | 1 |
| `signal-hook` | Survive Ctrl-C while another program has the terminal | 0.3 |

No async runtime: a few threads and a channel are enough.

SSH, the viewer and the serial console are the normal programs (`ssh`, `virt-viewer`,
`virsh console`). Your SSH config, keys and agent keep working, and virtty does not
have to emulate a terminal.

## 6. How it is built

```
keyboard ───────┐
libvirt thread ─┼──> events ──> App state ──> draw
IP thread ──────┘                   │
       ^                            │
       └───────── commands ─────────┘
```

One loop owns all state. Worker threads do anything slow and send results back, so
the UI never waits on libvirt.

```
src/
  main.rs       command line, terminal setup and cleanup
  app.rs        state and event handling, no I/O
  ui.rs         drawing only
  config.rs     load and validate the config
  libvirt.rs    everything that talks to libvirt
  ip.rs         address lookup
  mouse.rs      asking the terminal for clicks
  screen.rs     which screen the viewer opens on
  external.rs   running the viewer, the console and other programs
  action.rs     user-defined actions and their placeholders
```

Details that need care:

- **Handing over the terminal.** Stop reading keys, leave the full-screen view, run the
  program, then restore and redraw. Ctrl-C must reach the program without killing virtty,
  and the terminal must also be restored after a panic.
- **Shutdown is a request.** The guest can ignore it. The row shows "stopping…", and
  after 60 seconds virtty offers force off but never does it by itself.
- **Lost connection.** If libvirt restarts, show a banner, keep the last list greyed out,
  and reconnect.
- **The guest agent can hang**, so its lookups need a timeout and must not hold up the list.

**Tests**

- Config, placeholder and ARP parsing: plain unit tests with sample input.
- App logic: feed in events, check the state.
- Screens: ratatui's `TestBackend`.
- libvirt code: libvirt's built-in `test:///default` driver, which provides a fake VM.
  No test ever touches `qemu:///system`.

## 7. What happens to the existing scripts

| Script | In virtty |
|---|---|
| `vm`, `vm-list` | Main screen |
| `vm-start` | `s`. Always opens the viewer; to start without it, use `virsh start` |
| `vm-stop` | `x` |
| `vm-ssh` | Actions |
| `vm-scan` | Step 4 of the IP lookup |
| `vm-screenshot`, `vm-freeze`, `vm-export` | Work as actions from day one |
| `vm-delete` | Deliberately has no equivalent |
| `vm-thaw`, `vm-import` | Stay on the command line: they apply to VMs that are not in the list yet |

`vm-start` also grants virt-viewer permission to capture shortcuts in GNOME, through
`busctl`. That is specific to one desktop, so it becomes an optional
`before_viewer = [...]` command in the config.

Problems found while reading the scripts:

- **`vm-delete` can delete other VMs' disks.** It removes the whole directory holding the
  VM's first disk. That is safe while every VM has its own directory, as they do today.
  With a disk in a shared directory such as `/var/lib/libvirt/images`, it would erase
  everything there. virtty avoids this by not deleting at all.
- **`vm-list` can show `127.0.0.1`.** It takes the first address the guest agent
  reports, which is normally loopback.
- **`vm-ssh` can build a broken address** when a VM has several network cards, or the ARP
  table has both IPv4 and IPv6 entries for it, because it keeps every match.

## 8. Milestones

Each one ends with something usable.

1. **See** (done): live list, details pane, filter, reconnecting.
2. **Control** (done): start, stop, reboot, force off, viewer, console.
3. **Get in** (done): IP lookup, config file, user-defined actions. *Replaces the `vm` script.*
4. **Release** (done): help screen, narrow terminals, `virtty --check-config`, README, CI, 0.1.0.
5. **Later:** pick from section 1 based on what is missed in real use.
