# virtty

[![CI](https://github.com/arturormk/virtty/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/arturormk/virtty/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Built with Claude Code](https://img.shields.io/badge/Built%20with-Claude%20Code-D97757?logo=claude&logoColor=white)](https://claude.com/claude-code)

A terminal UI for everyday work with libvirt VMs: see what is running, start it, stop
it, get into it, and run your own actions on it. The name is *virt* + *tty*.

```
 virtty                                                        qemu:///system   2/4 running
┌ VMs ───────────────────────────────────────┐┌ web01 ─────────────────────────────────────┐
│  NAME           STATE       IP             ││State     ● running                         │
│  db01           ● running   192.168.122.23 ││IP        192.168.122.3 (DHCP lease)        │
│▌ web01          ● running   192.168.122.3  ││CPU/RAM   4 vCPU / 8 GiB                    │
│  build01        ○ shut off  -              ││Autostart no                                │
│  old-web        ○ shut off  -              ││Network   network default                   │
│                                            ││MAC       52:54:00:12:34:51                 │
│                                            ││Disk      /vms/web01/web01.qcow2            │
│                                            ││                                            │
│                                            ││h ⏎ SSH                                     │
│                                            ││u   Update                                  │
└────────────────────────────────────────────┘└────────────────────────────────────────────┘

 x stop  r reboot  v viewer  c console  a actions  / filter  ? help  q quit
```

- **Live list** of your VMs with their state and IP address
- **One key** to start, shut down, reboot or force off a VM
- **Viewer and console**: opens `virt-viewer`, in full screen on a screen of your choice
  if you like, or the serial console right in your terminal
- **Your own actions**, such as "SSH in as this user" or "SSH in and run `bin/update`",
  each on its own key
- **SSH right after starting a VM**: virtty waits until the VM accepts the connection

virtty is deliberately smaller than virt-manager. It does not create or edit VMs, and it
**never deletes anything**: it has no way to delete or undefine a VM or to remove its disks.

## Install

virtty runs on Linux and manages VMs through [libvirt](https://libvirt.org).

**Packages.** Download the `.deb` or `.rpm` (x86-64) from the
[releases page](https://github.com/arturormk/virtty/releases), then:

```console
sudo apt install ./virtty_*.deb     # Debian 12, Ubuntu 24.04 or newer
sudo dnf install ./virtty-*.rpm     # Fedora
```

**From source.** You need [Rust](https://rustup.rs) 1.88 or newer, `pkg-config` and
libvirt's development files (`libvirt-dev` on Debian and Ubuntu, `libvirt-devel` on Fedora):

```console
git clone https://github.com/arturormk/virtty
cd virtty
./quickstart.sh
```

The script builds virtty and prints the path to the executable. It then offers to build
packages and to install the one that suits your system.

virtty uses these programs when you ask for what they do: `virt-viewer`, `virsh` (serial
console) and `ssh`. Your user must be allowed to manage VMs, which usually means being in
the `libvirt` group.

## Keys

| Key | Does |
|---|---|
| `↑` `↓` or `j` `k` | Move |
| `Enter` | Start a VM that is shut off; run your default action on a running one |
| `s` | Start and open the viewer |
| `x` / `r` | Ask the guest to shut down / reboot |
| `X` | Force off, after a confirmation |
| `v` / `c` | Viewer / serial console (leave the console with `Ctrl-]`) |
| `a` | Menu of your actions |
| `R` | Scan the VM's network for its IP address now |
| `/` | Filter by name |
| `?` / `q` | Help / quit |

With the mouse, a click selects a VM, a double click does the same as `Enter`, and the
wheel moves the selection. To select text in the terminal, hold `Shift` while dragging.

## Configuration

virtty works without a config file. To add your own actions, create
`~/.config/virtty/config.toml`, starting from [`config.example.toml`](config.example.toml):

```toml
default_action = "ssh"      # what Enter runs on a running VM
viewer_screen = "DP-1"      # viewer in full screen, on this screen

[vars]
user = "alice"

[actions.ssh]
label = "SSH"
key = "h"
run = ["ssh", "-o", "HostKeyAlias={name}", "{user}@{ip}"]
wait_port = 22              # wait until the VM accepts SSH

[actions.update]
label = "Update"
key = "u"
run = ["ssh", "-t", "-o", "HostKeyAlias={name}", "{user}@{ip}", "bin/update"]
wait_port = 22
pause = true                # keep the output on screen until Enter

[[vm]]                      # other values for some VMs
match = "db*"
vars = { user = "postgres" }
```

`virtty --check-config` reports mistakes such as unknown settings or keys used twice.

**Settings of an action**

| Setting | Meaning | Default |
|---|---|---|
| `label` | Name shown in virtty | required |
| `run` | Program and arguments, as a list | required |
| `key` | Key that runs it | only in the `a` menu |
| `when` | `"running"`, `"stopped"` or `"any"` | `"running"` if it needs the IP, else `"any"` |
| `wait_port` | First wait, up to a minute, until this port accepts connections | don't wait |
| `mode` | `"terminal"`, or `"background"` to keep virtty on screen | `"terminal"` |
| `confirm` | Ask first | `false` |
| `pause` | Wait for Enter afterwards | only if it failed |

**Placeholders** are `{name}`, `{uuid}`, `{ip}`, `{mac}`, `{uri}` and your own from
`[vars]`. Write `{{word}}` for a literal `{word}`. Commands do not go through a shell, so
values never need quoting; use `["sh", "-c", "..."]` if you want one.

**Screens.** `viewer_screen` takes a name as shown by `gdctl show` (GNOME) or
`xrandr --listmonitors`. virt-viewer only reads this choice from its own settings, so
virtty sets `monitor-mapping` for the VM in `~/.config/virt-viewer/settings`.
A `[[vm]]` rule can set `viewer_screen` too, and `""` there means a normal window:

```toml
[[vm]]
match = "db*"
viewer_screen = "DP-2"
```

**Before the viewer.** `before_viewer` is a command, written as a list like `run`, that
virtty runs each time before it opens the viewer. It can use every placeholder except
`{ip}`. The example config uses it to let virt-viewer capture keyboard shortcuts in GNOME
without asking. If the command fails, virtty says so and opens the viewer anyway.

**`HostKeyAlias={name}`** makes SSH remember each VM's host key by name. You are asked to
accept it once, and a new IP address causes no warnings later.

## Finding the IP address

virtty asks the QEMU guest agent, then libvirt's DHCP leases, then the host's ARP table,
and shows which of them answered.

A VM on a bridge can be missing from all three. virtty then scans for it: it contacts every
address on the VM's network, up to three times after the VM starts, and again when an action
needs the address. This does the job of `arp-scan` without root. Set `auto_scan = false` to
scan only when you press `R`. Networks larger than /23 are never scanned.

## Remote hosts

`virtty --connect qemu+ssh://user@host/system` can list and control VMs, but this is
untested, and IP addresses found through ARP only work for VMs on this machine.

## Development

```console
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests use libvirt's built-in fake hypervisor and never touch real VMs. Clippy also
fails if the code calls one of libvirt's delete functions (see [`clippy.toml`](clippy.toml)).
The design is described in [`docs/BLUEPRINT.md`](docs/BLUEPRINT.md).

To release: set the version in `Cargo.toml`, describe it in `CHANGELOG.md`, and push a tag
such as `v0.1.0`. GitHub Actions builds and tries the packages and prepares a draft release.

## License

[MIT](LICENSE)
