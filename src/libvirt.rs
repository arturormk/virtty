//! Everything that talks to libvirt. Runs on its own thread.

use std::{collections::HashMap, net::IpAddr, sync::mpsc::Sender, thread, time::Duration};

use anyhow::{Context, Result};
use virt::{connect::Connect, domain::Domain, error::Error, sys};

use crate::ip::Found;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Paused,
    ShuttingDown,
    ShutOff,
    Crashed,
    Suspended,
    Unknown,
}

impl State {
    fn from_raw(raw: sys::virDomainState) -> Self {
        match raw {
            sys::VIR_DOMAIN_RUNNING | sys::VIR_DOMAIN_BLOCKED => Self::Running,
            sys::VIR_DOMAIN_PAUSED => Self::Paused,
            sys::VIR_DOMAIN_SHUTDOWN => Self::ShuttingDown,
            sys::VIR_DOMAIN_SHUTOFF => Self::ShutOff,
            sys::VIR_DOMAIN_CRASHED => Self::Crashed,
            sys::VIR_DOMAIN_PMSUSPENDED => Self::Suspended,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vm {
    pub uuid: String,
    pub name: String,
    pub state: State,
    pub vcpus: u32,
    pub memory_kib: u64,
    pub autostart: bool,
    pub hardware: Hardware,
}

/// The parts of the domain XML that virtty shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hardware {
    pub nics: Vec<Nic>,
    pub disks: Vec<String>,
    pub agent_connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nic {
    pub mac: String,
    /// For example "bridge br0" or "network default".
    pub network: String,
    /// The bridge or other device on the host that the VM is attached to.
    pub host_device: Option<String>,
}

/// Enough to find a VM again and to talk about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub uuid: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Start,
    /// Asks the guest to shut down; it may ignore this.
    Shutdown,
    /// Asks the guest to reboot; it may ignore this.
    Reboot,
    ForceOff,
}

pub enum Update {
    Vms(Vec<Vm>),
    Disconnected(String),
    Done(Operation, Target),
    Failed(Target, String),
    /// Something worth telling the user.
    Info(String),
    /// Addresses by UUID. VMs without a known address are missing.
    Addresses(HashMap<String, Found>),
    /// The outcome of `ip::wait`, with the number given to it.
    Waited(u64, Result<IpAddr, String>),
    Scanned(Target, Result<Option<Found>, String>),
}

/// Polls libvirt until the receiver goes away, reconnecting when needed.
pub fn spawn(uri: String, tx: Sender<Update>) {
    // Otherwise libvirt prints errors straight onto the screen.
    virt::error::clear_error_callback();
    thread::spawn(move || {
        loop {
            let Err(error) = watch(&uri, &tx) else { return };
            if tx.send(Update::Disconnected(describe(&error))).is_err() {
                return;
            }
            thread::sleep(RETRY_INTERVAL);
        }
    });
}

/// Runs one operation on its own thread and connection, so that a slow one holds up
/// neither the screen nor the list.
pub fn operate(uri: String, operation: Operation, vm: Target, tx: Sender<Update>) {
    thread::spawn(move || {
        let result = Connect::open(Some(&uri))
            .map_err(anyhow::Error::from)
            .and_then(|conn| {
                apply(&conn, operation, &vm.uuid)?;
                list(&conn)
            });
        match result {
            Ok(vms) => {
                // The new state first, so the list never shows the old one again.
                let _ = tx.send(Update::Vms(vms));
                let _ = tx.send(Update::Done(operation, vm));
            }
            Err(error) => {
                let _ = tx.send(Update::Failed(vm, describe(&error)));
            }
        }
    });
}

fn apply(conn: &Connect, operation: Operation, uuid: &str) -> Result<()> {
    let domain = conn.lookup_domain_by_uuid_string(uuid)?;
    match operation {
        Operation::Start => domain.create()?,
        Operation::Shutdown => domain.shutdown()?,
        Operation::Reboot => domain.reboot(0)?,
        // Despite the name, this only cuts the power; the VM and its disks stay.
        Operation::ForceOff => domain.destroy()?,
    }
    Ok(())
}

/// Returns `Ok` when the receiver is gone, `Err` when libvirt fails.
fn watch(uri: &str, tx: &Sender<Update>) -> Result<()> {
    let conn = Connect::open_read_only(Some(uri))?;
    loop {
        if tx.send(Update::Vms(list(&conn)?)).is_err() {
            return Ok(());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

fn list(conn: &Connect) -> Result<Vec<Vm>> {
    let mut vms = Vec::new();
    for domain in conn.list_all_domains(0)? {
        match read_vm(&domain) {
            Ok(vm) => vms.push(vm),
            // A VM can disappear between being listed and being read.
            Err(error) if is_missing(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(vms)
}

fn read_vm(domain: &Domain) -> Result<Vm> {
    let name = domain.name()?;
    let info = domain.info()?;
    let hardware =
        parse_hardware(&domain.xml_desc(0)?).with_context(|| format!("reading XML of {name}"))?;
    Ok(Vm {
        uuid: domain.uuid_string()?,
        state: State::from_raw(info.state.to_raw()),
        vcpus: info.nr_virt_cpu,
        memory_kib: info.max_mem,
        // Transient VMs have no autostart setting.
        autostart: domain.autostart().unwrap_or(false),
        hardware,
        name,
    })
}

fn is_missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<Error>()
        .is_some_and(|e| e.code().to_raw() == sys::VIR_ERR_NO_DOMAIN)
}

/// libvirt's own message, without the numeric codes.
pub fn describe(error: &anyhow::Error) -> String {
    match error.downcast_ref::<Error>() {
        Some(e) => e.message().to_string(),
        None => format!("{error:#}"),
    }
}

pub fn parse_hardware(xml: &str) -> Result<Hardware> {
    let doc = roxmltree::Document::parse(xml)?;
    let mut hardware = Hardware::default();
    let Some(devices) = doc
        .root_element()
        .children()
        .find(|n| n.has_tag_name("devices"))
    else {
        return Ok(hardware);
    };
    for device in devices.children() {
        let child = |tag: &str| device.children().find(|n| n.has_tag_name(tag));
        match device.tag_name().name() {
            "interface" => {
                let kind = device.attribute("type").unwrap_or("unknown");
                let source = child("source")
                    .and_then(|s| s.attribute(kind).or_else(|| s.attribute("dev")))
                    .unwrap_or_default();
                hardware.nics.push(Nic {
                    mac: child("mac")
                        .and_then(|m| m.attribute("address"))
                        .unwrap_or("-")
                        .to_string(),
                    network: format!("{kind} {source}").trim_end().to_string(),
                    host_device: child("source")
                        .and_then(|s| s.attribute("bridge").or_else(|| s.attribute("dev")))
                        .map(str::to_string),
                });
            }
            "disk" if matches!(device.attribute("device"), None | Some("disk")) => {
                let source = child("source").and_then(|s| {
                    ["file", "dev", "volume", "name", "dir"]
                        .iter()
                        .find_map(|a| s.attribute(*a))
                });
                hardware.disks.push(source.unwrap_or("-").to_string());
            }
            "channel" => {
                hardware.agent_connected |= child("target").is_some_and(|t| {
                    t.attribute("name") == Some("org.qemu.guest_agent.0")
                        && t.attribute("state") == Some("connected")
                });
            }
            _ => {}
        }
    }
    Ok(hardware)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nics_and_disks() {
        let hardware = parse_hardware(
            r#"<domain><devices>
                <disk type='file' device='disk'><source file='/vms/a/a.qcow2'/></disk>
                <disk type='file' device='cdrom'><source file='/iso/x.iso'/></disk>
                <disk type='block'><source dev='/dev/vg/b'/></disk>
                <interface type='bridge'><mac address='52:54:00:00:00:01'/><source bridge='br0'/></interface>
                <interface type='network'><mac address='52:54:00:00:00:02'/>
                    <source network='default' bridge='virbr0'/></interface>
                <interface type='user'><mac address='52:54:00:00:00:03'/></interface>
                <channel type='unix'><target name='org.qemu.guest_agent.0' state='connected'/></channel>
            </devices></domain>"#,
        )
        .unwrap();
        assert_eq!(hardware.disks, ["/vms/a/a.qcow2", "/dev/vg/b"]);
        let networks: Vec<_> = hardware.nics.iter().map(|n| n.network.as_str()).collect();
        assert_eq!(networks, ["bridge br0", "network default", "user"]);
        assert_eq!(hardware.nics[0].mac, "52:54:00:00:00:01");
        let devices: Vec<_> = hardware
            .nics
            .iter()
            .map(|n| n.host_device.as_deref())
            .collect();
        assert_eq!(devices, [Some("br0"), Some("virbr0"), None]);
        assert!(hardware.agent_connected);
    }

    /// Uses libvirt's built-in fake hypervisor, never a real one.
    #[test]
    fn lists_the_fake_vm() {
        let conn = Connect::open_read_only(Some("test:///default")).unwrap();
        let vms = list(&conn).unwrap();
        assert_eq!(vms.len(), 1);
        assert_eq!(vms[0].name, "test");
        assert_eq!(vms[0].state, State::Running);
    }

    #[test]
    fn reports_a_failed_connection() {
        let (tx, rx) = std::sync::mpsc::channel();
        spawn("test:///does/not/exist.xml".into(), tx);
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            Update::Disconnected(message) => assert!(!message.is_empty()),
            _ => panic!("should not connect"),
        }
    }

    #[test]
    fn operations_change_the_fake_vm() {
        // A file of its own gives this test a private hypervisor.
        let uri = concat!(
            "test://",
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fake-host.xml"
        );
        let conn = Connect::open(Some(uri)).unwrap();
        let vm = |conn| list(conn).unwrap().remove(0);
        let uuid = vm(&conn).uuid;
        for (operation, expected) in [
            (Operation::ForceOff, State::ShutOff),
            (Operation::Start, State::Running),
            (Operation::Reboot, State::Running),
            (Operation::Shutdown, State::ShutOff),
        ] {
            apply(&conn, operation, &uuid).unwrap();
            assert_eq!(vm(&conn).state, expected, "after {operation:?}");
        }
        let error = apply(&conn, Operation::Shutdown, &uuid).unwrap_err();
        assert!(describe(&error).contains("not running"), "{error}");
    }
}
