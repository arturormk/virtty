//! Finding the address of a VM.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    process::Command,
    sync::mpsc::Sender,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use virt::{connect::Connect, domain::Domain, sys};

use crate::libvirt::{Hardware, Target, Update, describe, parse_hardware};

const LOOKUP_INTERVAL: Duration = Duration::from_secs(3);
/// How long an action waits for a VM's address or port.
const WAIT_LIMIT: Duration = Duration::from_secs(60);
/// How often an action that waits for an address scans for it.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);
/// The kernel's table holds 1024 entries by default; a /23 has 510 addresses.
const LARGEST_SCAN: u8 = 23;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Agent,
    Lease,
    Arp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub addr: IpAddr,
    pub source: Source,
}

/// One entry of the kernel's neighbour table, as printed by `ip -j -s neigh`.
#[derive(Debug, Deserialize)]
struct Neighbour {
    dst: IpAddr,
    dev: String,
    lladdr: Option<String>,
    #[serde(default)]
    state: Vec<String>,
    /// Seconds since the address was last known to work.
    #[serde(default)]
    confirmed: u64,
}

/// Keeps looking up the addresses of all running VMs.
pub fn spawn(uri: String, tx: Sender<Update>) {
    thread::spawn(move || {
        let mut conn = None;
        loop {
            // Problems with libvirt itself are reported by the thread that lists VMs.
            if conn.is_none() {
                conn = Connect::open(Some(&uri)).ok();
            }
            if let Some(c) = &conn {
                match find_all(c) {
                    Ok(found) => {
                        if tx.send(Update::Addresses(found)).is_err() {
                            return;
                        }
                    }
                    Err(_) => conn = None,
                }
            }
            thread::sleep(LOOKUP_INTERVAL);
        }
    });
}

fn find_all(conn: &Connect) -> Result<HashMap<String, Found>> {
    let neighbours = neighbours().unwrap_or_default();
    let mut found = HashMap::new();
    for domain in conn.list_all_domains(sys::VIR_CONNECT_LIST_DOMAINS_ACTIVE)? {
        // One odd VM must not hide the addresses of the others.
        if let Ok(uuid) = domain.uuid_string()
            && let Ok(Some(address)) = find(&domain, &neighbours)
        {
            found.insert(uuid, address);
        }
    }
    Ok(found)
}

fn find(domain: &Domain, neighbours: &[Neighbour]) -> Result<Option<Found>> {
    let hardware = parse_hardware(&domain.xml_desc(0)?)?;
    // Asking an agent that is not connected would only cost time.
    if hardware.agent_connected
        && let Some(addr) = reported(
            domain,
            &hardware,
            sys::VIR_DOMAIN_INTERFACE_ADDRESSES_SRC_AGENT,
        )
    {
        return Ok(Some(Found {
            addr,
            source: Source::Agent,
        }));
    }
    if let Some(addr) = reported(
        domain,
        &hardware,
        sys::VIR_DOMAIN_INTERFACE_ADDRESSES_SRC_LEASE,
    ) {
        return Ok(Some(Found {
            addr,
            source: Source::Lease,
        }));
    }
    Ok(pick_neighbour(&hardware, neighbours).map(|addr| Found {
        addr,
        source: Source::Arp,
    }))
}

/// Asks libvirt, ignoring interfaces that exist only inside the guest, such as
/// loopback and container bridges.
fn reported(
    domain: &Domain,
    hardware: &Hardware,
    source: sys::virDomainInterfaceAddressesSource,
) -> Option<IpAddr> {
    domain
        .interface_addresses(source, 0)
        .ok()?
        .iter()
        .filter(|interface| {
            let mac = interface.hwaddr.as_deref().unwrap_or_default();
            hardware
                .nics
                .iter()
                .any(|nic| nic.mac.eq_ignore_ascii_case(mac))
        })
        .flat_map(|interface| &interface.addrs)
        .filter_map(|address| address.addr.parse().ok())
        .filter(is_usable)
        .min_by_key(IpAddr::is_ipv6)
}

fn is_usable(addr: &IpAddr) -> bool {
    let link_local = match addr {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    };
    !(link_local || addr.is_loopback() || addr.is_multicast() || addr.is_unspecified())
}

fn pick_neighbour(hardware: &Hardware, neighbours: &[Neighbour]) -> Option<IpAddr> {
    let rank = |n: &Neighbour| match n.state.first().map(String::as_str) {
        Some("REACHABLE" | "PERMANENT") => Some(0),
        Some("DELAY" | "PROBE") => Some(1),
        Some("STALE") => Some(2),
        // FAILED and INCOMPLETE: nobody answers there.
        _ => None,
    };
    neighbours
        .iter()
        .filter(|n| is_usable(&n.dst))
        .filter(|n| {
            hardware.nics.iter().any(|nic| {
                nic.host_device.as_deref() == Some(n.dev.as_str())
                    && n.lladdr
                        .as_deref()
                        .is_some_and(|mac| mac.eq_ignore_ascii_case(&nic.mac))
            })
        })
        .filter_map(|n| Some(((n.dst.is_ipv6(), rank(n)?, n.confirmed), n.dst)))
        .min_by_key(|(key, _)| *key)
        .map(|(_, addr)| addr)
}

fn neighbours() -> Result<Vec<Neighbour>> {
    ip_command(&["-s", "neigh", "show"])
}

fn ip_command<T: for<'a> Deserialize<'a>>(args: &[&str]) -> Result<T> {
    let output = Command::new("ip")
        .arg("-j")
        .args(args)
        .output()
        .context("cannot run ip")?;
    ensure!(
        output.status.success(),
        "ip: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Waits for the VM's address and, if given, for a port to accept connections.
/// With `scan`, looks for the VM on its network if its address is not known.
pub fn wait(uri: String, vm: Target, port: Option<u16>, scan: bool, id: u64, tx: Sender<Update>) {
    thread::spawn(move || {
        let result = wait_for(&uri, &vm, port, scan).map_err(|error| describe(&error));
        let _ = tx.send(Update::Waited(id, result));
    });
}

fn wait_for(uri: &str, vm: &Target, port: Option<u16>, scan: bool) -> Result<IpAddr> {
    let conn = Connect::open(Some(uri))?;
    let domain = conn.lookup_domain_by_uuid_string(&vm.uuid)?;
    let deadline = Instant::now() + WAIT_LIMIT;
    let mut last_sweep: Option<Instant> = None;
    loop {
        ensure!(domain.is_active()?, "is not running");
        let found = find(&domain, &neighbours()?)?;
        if found.is_none()
            && scan
            && is_local(uri)
            && last_sweep.is_none_or(|time| time.elapsed() >= SWEEP_INTERVAL)
        {
            last_sweep = Some(Instant::now());
            for device in host_devices(&domain)? {
                // If this fails, the address may still turn up in another way.
                let _ = sweep(&device);
            }
        }
        match (found, port) {
            (Some(found), None) => return Ok(found.addr),
            (Some(found), Some(port)) if accepts(found.addr, port) => return Ok(found.addr),
            _ => {}
        }
        if Instant::now() >= deadline {
            match (found, port) {
                (Some(found), Some(port)) => {
                    bail!("{} does not accept connections on port {port}", found.addr)
                }
                _ => bail!("no address found; R scans the network for it"),
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}

fn accepts(addr: IpAddr, port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::new(addr, port), Duration::from_secs(1)).is_ok()
}

/// Contacts every address on the VM's network, so that the kernel learns who is there.
/// Finds the same as `sudo arp-scan`, without needing root.
pub fn scan(uri: String, vm: Target, tx: Sender<Update>) {
    thread::spawn(move || {
        let result = scan_for(&uri, &vm).map_err(|error| describe(&error));
        let _ = tx.send(Update::Scanned(vm, result));
    });
}

fn scan_for(uri: &str, vm: &Target) -> Result<Option<Found>> {
    let conn = Connect::open(Some(uri))?;
    let domain = conn.lookup_domain_by_uuid_string(&vm.uuid)?;
    ensure!(is_local(uri), "can only be scanned for on its own host");
    let devices = host_devices(&domain)?;
    ensure!(
        !devices.is_empty(),
        "is not on a network this host can scan"
    );
    for device in devices {
        sweep(&device)?;
    }
    for _ in 0..6 {
        thread::sleep(Duration::from_millis(500));
        if let Some(found) = find(&domain, &neighbours()?)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Scans without reporting anything; `spawn` notices what turns up.
pub fn sweep_unseen(uri: &str, devices: Vec<String>) {
    if is_local(uri) {
        thread::spawn(move || {
            for device in devices {
                let _ = sweep(&device);
            }
        });
    }
}

/// Whether the hypervisor runs on this machine: `qemu:///system`, but not
/// `qemu+ssh://host/system`. Another host's bridges cannot be scanned from here.
fn is_local(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(_, rest)| rest.starts_with('/'))
}

/// The bridges or other devices on this host that a VM is attached to.
fn host_devices(domain: &Domain) -> Result<Vec<String>> {
    let hardware = parse_hardware(&domain.xml_desc(0)?)?;
    Ok(hardware
        .nics
        .into_iter()
        .filter_map(|nic| nic.host_device)
        .collect())
}

fn sweep(device: &str) -> Result<()> {
    #[derive(Deserialize)]
    struct Link {
        #[serde(default)]
        addr_info: Vec<Address>,
    }
    #[derive(Deserialize)]
    struct Address {
        local: Option<IpAddr>,
        prefixlen: u8,
    }

    let links: Vec<Link> = ip_command(&["addr", "show", "dev", device])?;
    let networks: Vec<_> = links
        .iter()
        .flat_map(|link| &link.addr_info)
        .filter_map(|address| match address.local {
            Some(IpAddr::V4(local)) => Some((local, address.prefixlen)),
            _ => None,
        })
        .collect();
    ensure!(
        !networks.is_empty(),
        "this host has no IPv4 address on {device}"
    );
    for (local, prefix) in networks {
        ensure!(
            prefix >= LARGEST_SCAN,
            "the network on {device} is too large to scan (/{prefix})"
        );
        let hosts: Vec<_> = hosts(local, prefix).collect();
        // Packets wait in the socket's buffer until the kernel has an answer, and a full
        // buffer would hold up the rest. So each batch gets a socket of its own.
        for batch in hosts.chunks(64) {
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
            socket.set_nonblocking(true)?;
            for addr in batch {
                // Port 9 is "discard". Only the kernel's question "who has this address?"
                // matters, not whether the packet arrives.
                let _ = socket.send_to(&[], (*addr, 9));
            }
        }
    }
    Ok(())
}

/// The other hosts in a network, without its network and broadcast addresses.
fn hosts(local: Ipv4Addr, prefix: u8) -> impl Iterator<Item = Ipv4Addr> {
    let size = 1u32 << (32 - u32::from(prefix.clamp(1, 32)));
    let network = u32::from(local) & !(size - 1);
    (1..size.saturating_sub(1))
        .map(move |i| Ipv4Addr::from(network + i))
        .filter(move |addr| *addr != local)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::libvirt::Nic;

    const MAC: &str = "52:54:00:00:00:01";

    fn pick(json: &str) -> Option<String> {
        let hardware = Hardware {
            nics: vec![Nic {
                mac: MAC.into(),
                network: "bridge br0".into(),
                host_device: Some("br0".into()),
            }],
            ..Hardware::default()
        };
        let neighbours: Vec<Neighbour> = serde_json::from_str(json).unwrap();
        pick_neighbour(&hardware, &neighbours).map(|addr| addr.to_string())
    }

    fn entry(dst: &str, dev: &str, mac: &str, state: &str, confirmed: u32) -> String {
        format!(
            r#"{{"dst":"{dst}","dev":"{dev}","lladdr":"{mac}","used":1,"confirmed":{confirmed},"updated":1,"probes":1,"state":["{state}"]}}"#
        )
    }

    #[test]
    fn prefers_ipv4_then_reachable_then_recent() {
        let entries = [
            entry("2001:db8::1", "br0", MAC, "REACHABLE", 1),
            entry("10.0.0.3", "br0", MAC, "STALE", 90),
            entry("10.0.0.2", "br0", MAC, "STALE", 20),
            entry("10.0.0.1", "br0", MAC, "REACHABLE", 50),
        ];
        let pick_from = |n: usize| pick(&format!("[{}]", entries[..n].join(",")));
        assert_eq!(pick_from(1).unwrap(), "2001:db8::1");
        assert_eq!(pick_from(2).unwrap(), "10.0.0.3");
        assert_eq!(pick_from(3).unwrap(), "10.0.0.2");
        assert_eq!(pick_from(4).unwrap(), "10.0.0.1");
    }

    #[test]
    fn ignores_what_cannot_be_the_vm() {
        let entries = [
            entry("10.0.0.1", "br0", MAC, "FAILED", 1),
            entry("10.0.0.2", "eth0", MAC, "REACHABLE", 1),
            entry("10.0.0.3", "br0", "52:54:00:00:00:02", "REACHABLE", 1),
            entry("fe80::1", "br0", MAC, "REACHABLE", 1),
            // Entries without an answer have no lladdr.
            r#"{"dst":"10.0.0.4","dev":"br0","state":["INCOMPLETE"]}"#.into(),
        ];
        assert_eq!(pick(&format!("[{}]", entries.join(","))), None);
        assert_eq!(pick("[]"), None);
    }

    #[test]
    fn mac_case_does_not_matter() {
        let entry = entry("10.0.0.1", "br0", &MAC.to_uppercase(), "STALE", 1);
        assert!(pick(&format!("[{entry}]")).is_some());
    }

    #[test]
    fn only_local_hypervisors_are_scanned() {
        assert!(is_local("qemu:///system") && is_local("qemu:///session"));
        assert!(!is_local("qemu+ssh://me@host/system") && !is_local("qemu://host/system"));
    }

    #[test]
    fn hosts_of_a_network() {
        let all: Vec<_> = hosts(Ipv4Addr::new(192, 168, 1, 6), 29).collect();
        assert_eq!(all.len(), 5);
        assert_eq!(all[0], Ipv4Addr::new(192, 168, 1, 1));
        assert_eq!(hosts(Ipv4Addr::new(10, 0, 0, 1), 24).count(), 253);
        assert_eq!(hosts(Ipv4Addr::new(10, 0, 0, 1), 32).count(), 0);
        assert_eq!(hosts(Ipv4Addr::new(10, 0, 0, 1), 31).count(), 0);
    }
}
