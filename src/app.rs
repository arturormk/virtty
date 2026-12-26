//! Application state and key handling. No I/O.

use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    layout::{Position, Rect},
};

use crate::{
    action,
    config::{Action, Config, Mode, When},
    ip::Found,
    libvirt::{Operation, State, Target, Update, Vm},
};

/// How long a guest gets to shut down before virtty suggests force off.
const SHUTDOWN_PATIENCE: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    Connected,
    Lost(String),
}

/// How long after a VM starts virtty says "finding…" rather than "-".
const ADDRESS_PATIENCE: Duration = Duration::from_secs(60);

/// When to scan for a running VM that still has no address, counted from its start. A VM
/// that was already running gets the first one right after virtty opens.
const SCAN_TIMES: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(20),
    Duration::from_secs(50),
];

/// The longest time between the two clicks of a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Where the VMs were last drawn, to know what a click is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub area: Rect,
    /// How many VMs are scrolled out above the area.
    pub offset: usize,
}

/// Something for the main loop to carry out.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    Operate(Operation, Target),
    Viewer(Viewer),
    Console(Target),
    Run(Launch),
    /// Wait for the VM's address and perhaps a port, then report with this id.
    Wait {
        id: u64,
        vm: Target,
        port: Option<u16>,
        /// Scan the network if the address is not known.
        scan: bool,
    },
    /// Look for VMs on these bridges without telling the user.
    Sweep(Vec<String>),
    Scan(Target),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewer {
    pub vm: Target,
    /// The command to run first, if any.
    pub before: Vec<String>,
    /// Fill this screen instead of opening a window.
    pub screen: Option<String>,
}

/// An action with everything filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub label: String,
    pub vm: Target,
    pub command: Vec<String>,
    pub mode: Mode,
    pub pause: Option<bool>,
}

/// A question or menu on top of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    ForceOff(Target),
    /// Run the action with this id?
    Confirm(String, Target),
    /// The action menu, with the selected line.
    Menu(usize),
}

/// Since when a VM has been running, and how often virtty has scanned for it.
#[derive(Clone, Copy, Debug)]
struct Running {
    since: Instant,
    scans: usize,
}

/// An action that is waiting for its VM.
#[derive(Debug)]
pub struct Waiting {
    pub action: Action,
    pub vm: Target,
    id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    Starting,
    Stopping { since: Instant },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Something is still going on.
    Busy(String),
    Info(String),
    Error(String),
}

pub struct App {
    pub uri: String,
    pub config: Config,
    pub connection: Connection,
    pub filter: String,
    /// The filter is being typed.
    pub filtering: bool,
    pub help: bool,
    pub quit: bool,
    pub message: Option<Message>,
    pub dialog: Option<Dialog>,
    pub waiting: Option<Waiting>,
    last_wait_id: u64,
    addresses: HashMap<String, Found>,
    running: HashMap<String, Running>,
    now: Instant,
    pub rows: Rows,
    /// The VM that was clicked last, and when.
    last_click: Option<(String, Instant)>,
    pending: HashMap<String, Pending>,
    vms: Vec<Vm>,
    /// UUID, so that the selection follows a VM when the list is re-sorted.
    selected: Option<String>,
}

impl App {
    pub fn new(uri: String, config: Config) -> Self {
        Self {
            uri,
            config,
            connection: Connection::Connecting,
            filter: String::new(),
            filtering: false,
            help: false,
            quit: false,
            message: None,
            dialog: None,
            waiting: None,
            last_wait_id: 0,
            addresses: HashMap::new(),
            running: HashMap::new(),
            now: Instant::now(),
            rows: Rows::default(),
            last_click: None,
            pending: HashMap::new(),
            vms: Vec::new(),
            selected: None,
        }
    }

    pub fn on_update(&mut self, update: Update) -> Option<Effect> {
        match update {
            Update::Vms(mut vms) => {
                let old_index = self.selected_index();
                vms.sort_by_cached_key(|vm| (vm.state == State::ShutOff, vm.name.to_lowercase()));
                self.vms = vms;
                self.connection = Connection::Connected;
                self.keep_selection(old_index);
                self.finish_stopping();
                self.track_running();
            }
            // Keep the last known list; it is drawn greyed out.
            Update::Disconnected(message) => self.connection = Connection::Lost(message),
            Update::Done(Operation::Start, vm) => {
                self.pending.remove(&vm.uuid);
                self.message = Some(Message::Info(format!("{} started", vm.name)));
                return self.viewer(vm);
            }
            Update::Done(Operation::Reboot, vm) => {
                self.message = Some(Message::Info(format!("{} asked to reboot", vm.name)));
            }
            Update::Done(Operation::ForceOff, vm) => {
                self.pending.remove(&vm.uuid);
                self.message = Some(Message::Info(format!("{} forced off", vm.name)));
            }
            // The row says "stopping" until the guest is really off.
            Update::Done(Operation::Shutdown, _) => {}
            Update::Failed(vm, error) => {
                self.pending.remove(&vm.uuid);
                self.error(&vm, &error);
            }
            Update::Info(text) => self.message = Some(Message::Info(text)),
            // An address can drop out of the ARP table while the VM still has it, so keep
            // the last one until the VM stops or a new one turns up.
            Update::Addresses(addresses) => self.addresses.extend(addresses),
            Update::Scanned(vm, Ok(Some(found))) => {
                self.message = Some(Message::Info(format!("{} is at {}", vm.name, found.addr)));
                self.addresses.insert(vm.uuid, found);
            }
            Update::Scanned(vm, Ok(None)) => self.error(&vm, "nothing on its network has its MAC"),
            Update::Scanned(vm, Err(error)) => self.error(&vm, &error),
            Update::Waited(id, result) => {
                // Anything else was cancelled or replaced in the meantime.
                let waiting = self.waiting.take_if(|waiting| waiting.id == id)?;
                match result {
                    Ok(addr) => return self.launch(&waiting.action, waiting.vm, Some(addr)),
                    Err(error) => self.error(&waiting.vm, &error),
                }
            }
        }
        None
    }

    fn error(&mut self, vm: &Target, error: &str) {
        self.message = Some(Message::Error(format!("{}: {error}", vm.name)));
    }

    fn track_running(&mut self) {
        let now = Instant::now();
        let mut before = std::mem::take(&mut self.running);
        self.running = self
            .vms
            .iter()
            .filter(|vm| vm.state == State::Running)
            .map(|vm| {
                let running = before.remove(&vm.uuid).unwrap_or(Running {
                    since: now,
                    scans: 0,
                });
                (vm.uuid.clone(), running)
            })
            .collect();
        self.addresses
            .retain(|uuid, _| self.vms.iter().any(|vm| &vm.uuid == uuid && !is_off(vm)));
    }

    /// The bridges of all VMs for which a scan is due. One scan serves them all.
    fn due_scans(&mut self) -> Option<Effect> {
        if !self.config.auto_scan() || self.connection != Connection::Connected {
            return None;
        }
        let mut bridges = Vec::new();
        for vm in &self.vms {
            let Some(running) = self.running.get_mut(&vm.uuid) else {
                continue;
            };
            let age = self.now.saturating_duration_since(running.since);
            let due = SCAN_TIMES.iter().filter(|time| age >= **time).count();
            if self.addresses.contains_key(&vm.uuid) || due <= running.scans {
                continue;
            }
            running.scans = due;
            for nic in &vm.hardware.nics {
                bridges.extend(nic.host_device.clone());
            }
        }
        bridges.sort();
        bridges.dedup();
        (!bridges.is_empty()).then_some(Effect::Sweep(bridges))
    }

    pub fn address(&self, vm: &Vm) -> Option<Found> {
        if is_off(vm) {
            return None;
        }
        self.addresses.get(&vm.uuid).copied()
    }

    /// The VM started recently, so its address may still turn up.
    pub fn is_finding_address(&self, vm: &Vm) -> bool {
        self.address(vm).is_none()
            && self.running.get(&vm.uuid).is_some_and(|running| {
                self.now.saturating_duration_since(running.since) < ADDRESS_PATIENCE
            })
    }

    fn finish_stopping(&mut self) {
        for vm in &self.vms {
            if vm.state == State::ShutOff
                && matches!(self.pending.get(&vm.uuid), Some(Pending::Stopping { .. }))
            {
                self.pending.remove(&vm.uuid);
                self.message = Some(Message::Info(format!("{} shut down", vm.name)));
            }
        }
    }

    /// Gives up waiting for guests that ignore a shutdown request, and starts scans.
    pub fn on_tick(&mut self, now: Instant) -> Option<Effect> {
        self.now = now;
        for vm in &self.vms {
            if let Some(Pending::Stopping { since }) = self.pending.get(&vm.uuid)
                && now.saturating_duration_since(*since) >= SHUTDOWN_PATIENCE
            {
                self.pending.remove(&vm.uuid);
                self.message = Some(Message::Error(format!(
                    "{} is still running; x asks again, X forces it off",
                    vm.name
                )));
            }
        }
        self.due_scans()
    }

    pub fn pending(&self, vm: &Vm) -> Option<Pending> {
        self.pending.get(&vm.uuid).copied()
    }

    /// Whether this key does something for the selected VM right now.
    pub fn can(&self, key: char) -> bool {
        let Some(vm) = self.selected_vm() else {
            return false;
        };
        if self.connection != Connection::Connected {
            return false;
        }
        let off = is_off(vm);
        match key {
            's' => off && self.pending(vm).is_none(),
            'x' | 'r' => vm.state == State::Running,
            'X' | 'v' | 'c' => !off,
            'R' => vm.state == State::Running,
            'a' => !self.config.actions.is_empty(),
            _ => false,
        }
    }

    fn vm_key(&mut self, key: char) -> Option<Effect> {
        if !self.can(key) {
            return None;
        }
        let target = self.selected_target()?;
        let operation = match key {
            'v' => return self.viewer(target),
            'c' => return Some(Effect::Console(target)),
            'X' => {
                self.dialog = Some(Dialog::ForceOff(target));
                return None;
            }
            'a' => {
                self.dialog = Some(Dialog::Menu(0));
                return None;
            }
            'R' => {
                self.message = Some(Message::Busy(format!("scanning for {}…", target.name)));
                return Some(Effect::Scan(target));
            }
            's' => {
                self.pending.insert(target.uuid.clone(), Pending::Starting);
                Operation::Start
            }
            'x' => {
                let since = Instant::now();
                self.pending
                    .insert(target.uuid.clone(), Pending::Stopping { since });
                Operation::Shutdown
            }
            _ => Operation::Reboot,
        };
        Some(Effect::Operate(operation, target))
    }

    fn selected_target(&self) -> Option<Target> {
        self.selected_vm().map(|vm| Target {
            uuid: vm.uuid.clone(),
            name: vm.name.clone(),
        })
    }

    /// Why this action cannot run on the selected VM right now.
    pub fn obstacle(&self, action: &Action) -> Option<&'static str> {
        let Some(vm) = self.selected_vm() else {
            return Some("no VM selected");
        };
        if self.connection != Connection::Connected {
            return Some("not connected");
        }
        match action.when() {
            When::Running if vm.state != State::Running => Some("needs a running VM"),
            When::Stopped if !is_off(vm) => Some("needs a stopped VM"),
            _ => None,
        }
    }

    /// Starts a VM that is shut off, runs the default action on one that is running, and
    /// does nothing in any other state.
    fn enter(&mut self) -> Option<Effect> {
        let vm = self.selected_vm()?;
        match vm.state {
            State::ShutOff => self.vm_key('s'),
            State::Running if self.pending(vm).is_none() => {
                let id = self.config.default_action.clone()?;
                self.choose(&id)
            }
            _ => None,
        }
    }

    /// Runs an action on the selected VM, asking or waiting first if needed.
    fn choose(&mut self, id: &str) -> Option<Effect> {
        let target = self.selected_target()?;
        let action = self.config.actions.get(id)?;
        if let Some(obstacle) = self.obstacle(action) {
            let text = format!("{} {obstacle}", action.label);
            self.error(&target, &text);
            return None;
        }
        if action.confirm {
            self.dialog = Some(Dialog::Confirm(id.to_string(), target));
            return None;
        }
        self.begin(id, target)
    }

    fn begin(&mut self, id: &str, vm: Target) -> Option<Effect> {
        let action = self.config.actions.get(id)?.clone();
        if !action.needs_ip() {
            return self.launch(&action, vm, None);
        }
        self.last_wait_id += 1;
        let effect = Effect::Wait {
            id: self.last_wait_id,
            vm: vm.clone(),
            port: action.wait_port,
            scan: self.config.auto_scan(),
        };
        self.waiting = Some(Waiting {
            action,
            vm,
            id: self.last_wait_id,
        });
        Some(effect)
    }

    fn launch(&mut self, action: &Action, vm: Target, addr: Option<IpAddr>) -> Option<Effect> {
        let command = self.fill_in(&action.run, &vm, addr)?;
        Some(Effect::Run(Launch {
            label: action.label.clone(),
            vm,
            command,
            mode: action.mode,
            pause: action.pause,
        }))
    }

    fn viewer(&mut self, vm: Target) -> Option<Effect> {
        let before = self.config.before_viewer.clone();
        // The viewer matters more than what comes before it.
        let before = self.fill_in(&before, &vm, None).unwrap_or_default();
        let screen = self.config.viewer_screen_for(&vm.name).map(str::to_string);
        Some(Effect::Viewer(Viewer { vm, before, screen }))
    }

    /// Replaces placeholders, or shows which one has no value.
    fn fill_in(
        &mut self,
        command: &[String],
        vm: &Target,
        addr: Option<IpAddr>,
    ) -> Option<Vec<String>> {
        let vars = self.config.vars_for(&vm.name);
        let mac = self
            .vms
            .iter()
            .find(|candidate| candidate.uuid == vm.uuid)
            .and_then(|candidate| candidate.hardware.nics.first())
            .map(|nic| nic.mac.clone());
        let result = action::expand(command, |name| match name {
            "name" => Some(vm.name.clone()),
            "uuid" => Some(vm.uuid.clone()),
            "uri" => Some(self.uri.clone()),
            "mac" => mac.clone(),
            "ip" => addr.map(|addr| addr.to_string()),
            _ => vars.get(name).cloned(),
        });
        match result {
            Ok(command) => Some(command),
            Err(name) => {
                self.error(vm, &format!("no value for {{{name}}}"));
                None
            }
        }
    }

    fn dialog_key(&mut self, dialog: Dialog, key: KeyCode) -> Option<Effect> {
        match dialog {
            // Anything but a clear yes is a no.
            Dialog::ForceOff(vm) => {
                (key == KeyCode::Char('y')).then_some(Effect::Operate(Operation::ForceOff, vm))
            }
            Dialog::Confirm(id, vm) if key == KeyCode::Char('y') => self.begin(&id, vm),
            Dialog::Confirm(..) => None,
            Dialog::Menu(index) => {
                let last = self.config.actions.len().saturating_sub(1);
                let index = match key {
                    KeyCode::Up | KeyCode::Char('k') => index.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => (index + 1).min(last),
                    KeyCode::Enter => {
                        let id = self.config.actions.get_index(index)?.0.clone();
                        return self.choose(&id);
                    }
                    KeyCode::Char(c) => return self.action_key(c),
                    _ => return None,
                };
                self.dialog = Some(Dialog::Menu(index));
                None
            }
        }
    }

    fn action_key(&mut self, key: char) -> Option<Effect> {
        let (id, _) = self
            .config
            .actions
            .iter()
            .find(|(_, action)| action.key == Some(key))?;
        self.choose(&id.clone())
    }

    /// A click selects a VM, a double click is like Enter, and the wheel moves.
    pub fn on_mouse(&mut self, mouse: MouseEvent, now: Instant) -> Option<Effect> {
        // Questions are answered on purpose, with the keyboard.
        if self.help || self.dialog.is_some() {
            return None;
        }
        match mouse.kind {
            MouseEventKind::ScrollUp => self.move_selection(-1),
            MouseEventKind::ScrollDown => self.move_selection(1),
            MouseEventKind::Down(MouseButton::Left) => {
                let last = self.last_click.take();
                let position = Position::new(mouse.column, mouse.row);
                if !self.rows.area.contains(position) {
                    return None;
                }
                let index = self.rows.offset + usize::from(mouse.row - self.rows.area.y);
                let uuid = self.visible().get(index)?.uuid.clone();
                self.message = None;
                self.selected = Some(uuid.clone());
                // Both clicks must hit the same VM, even if the list changed in between.
                if last.is_some_and(|(vm, time)| {
                    vm == uuid && now.saturating_duration_since(time) <= DOUBLE_CLICK
                }) {
                    self.filtering = false;
                    return self.enter();
                }
                self.last_click = Some((uuid, now));
            }
            _ => {}
        }
        None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Effect> {
        self.message = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('c') {
                self.quit = true;
            }
            return None;
        }
        if self.help {
            self.help = false;
            return None;
        }
        if let Some(dialog) = self.dialog.take() {
            return self.dialog_key(dialog, key.code);
        }
        if key.code == KeyCode::Esc && self.waiting.take().is_some() {
            return None;
        }
        match key.code {
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Home => self.move_selection(isize::MIN),
            KeyCode::End => self.move_selection(isize::MAX),
            KeyCode::Esc => {
                self.filtering = false;
                self.set_filter(String::new());
            }
            _ if self.filtering => match key.code {
                KeyCode::Enter => self.filtering = false,
                KeyCode::Backspace => {
                    let mut filter = self.filter.clone();
                    filter.pop();
                    self.set_filter(filter);
                }
                KeyCode::Char(c) => self.set_filter(format!("{}{c}", self.filter)),
                _ => {}
            },
            KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Enter => return self.enter(),
            KeyCode::Char(c) => return self.vm_key(c).or_else(|| self.action_key(c)),
            _ => {}
        }
        None
    }

    pub fn visible(&self) -> Vec<&Vm> {
        let filter = self.filter.to_lowercase();
        self.vms
            .iter()
            .filter(|vm| vm.name.to_lowercase().contains(&filter))
            .collect()
    }

    pub fn selected_index(&self) -> Option<usize> {
        let uuid = self.selected.as_ref()?;
        self.visible().iter().position(|vm| &vm.uuid == uuid)
    }

    pub fn selected_vm(&self) -> Option<&Vm> {
        self.selected_index().map(|i| self.visible()[i])
    }

    pub fn total(&self) -> usize {
        self.vms.len()
    }

    pub fn running(&self) -> usize {
        self.vms
            .iter()
            .filter(|vm| vm.state == State::Running)
            .count()
    }

    fn set_filter(&mut self, filter: String) {
        let old_index = self.selected_index();
        self.filter = filter;
        self.keep_selection(old_index);
    }

    fn move_selection(&mut self, delta: isize) {
        let current = self.selected_index().unwrap_or(0);
        self.select(current.saturating_add_signed(delta));
    }

    /// If the selected VM is gone, select whatever took its place.
    fn keep_selection(&mut self, old_index: Option<usize>) {
        if self.selected_index().is_none() {
            self.select(old_index.unwrap_or(0));
        }
    }

    fn select(&mut self, index: usize) {
        let visible = self.visible();
        self.selected = visible
            .get(index.min(visible.len().saturating_sub(1)))
            .map(|vm| vm.uuid.clone());
    }
}

fn is_off(vm: &Vm) -> bool {
    matches!(vm.state, State::ShutOff | State::Crashed)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::{
        ip::Source,
        libvirt::{Hardware, Nic},
    };

    pub fn vm(name: &str, state: State) -> Vm {
        Vm {
            uuid: format!("uuid-{name}"),
            name: name.into(),
            state,
            vcpus: 4,
            memory_kib: 8 << 20,
            autostart: false,
            hardware: Hardware {
                nics: vec![Nic {
                    mac: "52:54:00:12:34:56".into(),
                    network: "bridge br0".into(),
                    host_device: Some("br0".into()),
                }],
                disks: vec![format!("/vms/{name}/{name}.qcow2")],
                agent_connected: false,
            },
        }
    }

    pub fn app() -> App {
        app_with("")
    }

    pub const ACTIONS: &str = r#"
        default_action = "ssh"
        [vars]
        user = "alice"
        [actions.ssh]
        label = "SSH"
        key = "h"
        run = ["ssh", "{user}@{ip}"]
        wait_port = 22
        [actions.export]
        label = "Export"
        run = ["export", "{name}", "{mac}", "{uri}"]
        when = "stopped"
        confirm = true
        pause = true
        [actions.odd]
        label = "Odd"
        key = "o"
        run = ["echo", "{special}"]
        [[vm]]
        match = "web"
        vars = { user = "bob", special = "yes" }
    "#;

    pub fn app_with(config: &str) -> App {
        let config = Config::parse(config).unwrap();
        let mut app = App::new("test:///default".into(), config);
        app.on_update(Update::Vms(vec![
            vm("old", State::ShutOff),
            vm("web", State::Running),
            vm("db", State::Running),
        ]));
        app
    }

    fn press(app: &mut App, keys: &str) -> Option<Effect> {
        keys.chars()
            .filter_map(|c| app.on_key(KeyCode::Char(c).into()))
            .last()
    }

    fn target(name: &str) -> Target {
        Target {
            uuid: format!("uuid-{name}"),
            name: name.into(),
        }
    }

    fn viewer(name: &str, before: &[&str], screen: Option<&str>) -> Effect {
        Effect::Viewer(Viewer {
            vm: target(name),
            before: before.iter().map(|arg| arg.to_string()).collect(),
            screen: screen.map(str::to_string),
        })
    }

    #[test]
    fn enter_starts_a_vm_that_is_off_and_nothing_else_odd() {
        let mut app = app_with(ACTIONS);
        let mut enter_on = |state| {
            app.on_update(Update::Vms(vec![vm("a", state)]));
            app.on_key(KeyCode::Enter.into())
        };
        for state in [
            State::Paused,
            State::ShuttingDown,
            State::Crashed,
            State::Suspended,
            State::Unknown,
        ] {
            assert_eq!(enter_on(state), None, "{state:?}");
        }
        assert!(matches!(
            enter_on(State::Running),
            Some(Effect::Wait { .. })
        ));
        let start = Effect::Operate(Operation::Start, target("a"));
        assert_eq!(enter_on(State::ShutOff), Some(start));
        assert_eq!(enter_on(State::ShutOff), None, "already starting");
    }

    #[test]
    fn enter_does_nothing_while_a_vm_is_stopping() {
        let mut app = app_with(ACTIONS);
        press(&mut app, "x");
        assert_eq!(app.on_key(KeyCode::Enter.into()), None);
    }

    #[test]
    fn the_viewer_knows_its_screen() {
        let mut app = app_with("viewer_screen = 'DP-1'");
        assert_eq!(press(&mut app, "v"), Some(viewer("db", &[], Some("DP-1"))));
    }

    fn info(app: &App) -> &str {
        match &app.message {
            Some(Message::Info(text)) => text,
            other => panic!("expected an info message, got {other:?}"),
        }
    }

    #[test]
    fn starting_opens_the_viewer_only_once_started() {
        let mut app = app();
        app.on_key(KeyCode::End.into());
        let start = Effect::Operate(Operation::Start, target("old"));
        assert_eq!(press(&mut app, "s"), Some(start));
        assert_eq!(press(&mut app, "s"), None, "already starting");
        let effect = app.on_update(Update::Done(Operation::Start, target("old")));
        assert_eq!(effect, Some(viewer("old", &[], None)));
        assert_eq!(info(&app), "old started");
    }

    #[test]
    fn a_failed_start_can_be_retried_and_opens_no_viewer() {
        let mut app = app();
        app.on_key(KeyCode::End.into());
        press(&mut app, "s");
        let effect = app.on_update(Update::Failed(target("old"), "no disk".into()));
        assert_eq!(effect, None);
        assert_eq!(app.message, Some(Message::Error("old: no disk".into())));
        assert!(press(&mut app, "s").is_some());
    }

    #[test]
    fn stopping_lasts_until_the_vm_is_off() {
        let mut app = app();
        let stop = Effect::Operate(Operation::Shutdown, target("db"));
        assert_eq!(press(&mut app, "x"), Some(stop));
        app.on_update(Update::Done(Operation::Shutdown, target("db")));
        app.on_update(Update::Vms(vec![vm("db", State::Running)]));
        assert!(app.pending(&vm("db", State::Running)).is_some());
        app.on_update(Update::Vms(vec![vm("db", State::ShutOff)]));
        assert!(app.pending(&vm("db", State::ShutOff)).is_none());
        assert_eq!(info(&app), "db shut down");
    }

    #[test]
    fn an_ignored_shutdown_suggests_force_off_but_never_does_it() {
        let mut app = app();
        press(&mut app, "x");
        app.on_tick(Instant::now() + Duration::from_secs(30));
        assert_eq!(app.message, None);
        app.on_tick(Instant::now() + Duration::from_secs(61));
        assert!(matches!(&app.message, Some(Message::Error(m)) if m.contains("forces it off")));
        assert!(app.pending(&vm("db", State::Running)).is_none());
    }

    #[test]
    fn force_off_needs_a_yes() {
        let force = Effect::Operate(Operation::ForceOff, target("db"));
        let mut app = app();
        assert_eq!(press(&mut app, "X"), None);
        assert_eq!(press(&mut app, "n"), None);
        assert_eq!(press(&mut app, "y"), None, "the question is gone");
        assert_eq!(press(&mut app, "XX"), None, "X does not confirm itself");
        assert_eq!(press(&mut app, "Xy"), Some(force));
    }

    #[test]
    fn force_off_hits_the_vm_that_was_asked_about() {
        let mut app = app();
        press(&mut app, "X");
        app.on_update(Update::Vms(vec![vm("web", State::Running)]));
        let force = Effect::Operate(Operation::ForceOff, target("db"));
        assert_eq!(press(&mut app, "y"), Some(force));
    }

    #[test]
    fn keys_that_make_no_sense_do_nothing() {
        let mut app = app();
        assert_eq!(press(&mut app, "s"), None, "running");
        app.on_key(KeyCode::End.into());
        assert_eq!(press(&mut app, "xrXvc"), None, "shut off");
        assert!(app.dialog.is_none());
        app.on_update(Update::Disconnected("gone".into()));
        assert_eq!(press(&mut app, "s"), None, "not connected");
    }

    fn names(app: &App) -> Vec<&str> {
        app.visible().iter().map(|vm| vm.name.as_str()).collect()
    }

    fn selected(app: &App) -> &str {
        &app.selected_vm().unwrap().name
    }

    #[test]
    fn running_vms_come_first() {
        assert_eq!(names(&app()), ["db", "web", "old"]);
    }

    #[test]
    fn selection_stops_at_both_ends() {
        let mut app = app();
        press(&mut app, "k");
        assert_eq!(selected(&app), "db");
        press(&mut app, "jjjjj");
        assert_eq!(selected(&app), "old");
        app.on_key(KeyCode::Home.into());
        assert_eq!(selected(&app), "db");
        app.on_key(KeyCode::End.into());
        assert_eq!(selected(&app), "old");
    }

    #[test]
    fn selection_follows_the_vm_and_survives_its_removal() {
        let mut app = app();
        press(&mut app, "j");
        app.on_update(Update::Vms(vec![
            vm("web", State::ShutOff),
            vm("db", State::Running),
            vm("old", State::ShutOff),
        ]));
        assert_eq!(selected(&app), "web");
        app.on_update(Update::Vms(vec![vm("db", State::Running)]));
        assert_eq!(selected(&app), "db");
        app.on_update(Update::Vms(vec![]));
        assert!(app.selected_vm().is_none());
    }

    #[test]
    fn filter_takes_letters_that_are_otherwise_shortcuts() {
        let mut app = app();
        press(&mut app, "/q");
        assert!(!app.quit);
        assert!(app.visible().is_empty() && app.selected_vm().is_none());
        app.on_key(KeyCode::Backspace.into());
        press(&mut app, "WE");
        assert_eq!(names(&app), ["web"]);
        assert_eq!(selected(&app), "web");
        app.on_key(KeyCode::Esc.into());
        assert_eq!(names(&app).len(), 3);
        press(&mut app, "q");
        assert!(app.quit);
    }

    #[test]
    fn enter_does_nothing_without_a_default_action() {
        let mut app = app();
        assert_eq!(app.on_key(KeyCode::Enter.into()), None);
        assert_eq!(selected(&app), "db");
        assert!(!app.quit && !app.help && !app.filtering);
    }

    fn addr() -> IpAddr {
        "10.0.0.7".parse().unwrap()
    }

    fn command(effect: Option<Effect>) -> Vec<String> {
        match effect {
            Some(Effect::Run(launch)) => launch.command,
            other => panic!("expected a command, got {other:?}"),
        }
    }

    #[test]
    fn enter_waits_for_the_address_then_runs_the_default_action() {
        let mut app = app_with(ACTIONS);
        let wait = Effect::Wait {
            id: 1,
            vm: target("db"),
            port: Some(22),
            scan: true,
        };
        assert_eq!(app.on_key(KeyCode::Enter.into()), Some(wait));
        // Moving on does not change which VM it is for.
        press(&mut app, "j");
        let run = app.on_update(Update::Waited(1, Ok(addr())));
        assert_eq!(command(run), ["ssh", "alice@10.0.0.7"]);
        assert!(app.waiting.is_none());
    }

    #[test]
    fn vm_rules_change_the_values() {
        let mut app = app_with(ACTIONS);
        press(&mut app, "jh");
        let run = app.on_update(Update::Waited(1, Ok(addr())));
        assert_eq!(command(run), ["ssh", "bob@10.0.0.7"]);
        assert_eq!(command(press(&mut app, "o")), ["echo", "yes"]);
        press(&mut app, "k");
        assert_eq!(press(&mut app, "o"), None);
        assert_eq!(
            app.message,
            Some(Message::Error("db: no value for {special}".into()))
        );
    }

    #[test]
    fn a_cancelled_or_replaced_wait_runs_nothing() {
        let mut app = app_with(ACTIONS);
        press(&mut app, "h");
        app.on_key(KeyCode::Esc.into());
        assert_eq!(app.on_update(Update::Waited(1, Ok(addr()))), None);
        press(&mut app, "hh");
        assert_eq!(app.on_update(Update::Waited(2, Ok(addr()))), None);
        assert!(app.on_update(Update::Waited(3, Ok(addr()))).is_some());
    }

    #[test]
    fn a_failed_wait_says_why() {
        let mut app = app_with(ACTIONS);
        press(&mut app, "h");
        assert_eq!(
            app.on_update(Update::Waited(1, Err("no address".into()))),
            None
        );
        assert_eq!(app.message, Some(Message::Error("db: no address".into())));
        assert!(app.waiting.is_none());
    }

    #[test]
    fn actions_respect_when_and_confirm() {
        let mut app = app_with(ACTIONS);
        app.on_key(KeyCode::End.into());
        assert_eq!(press(&mut app, "h"), None);
        let expected = Message::Error("old: SSH needs a running VM".into());
        assert_eq!(app.message, Some(expected));

        press(&mut app, "aj");
        assert_eq!(app.on_key(KeyCode::Enter.into()), None, "asks first");
        let run = press(&mut app, "y");
        assert_eq!(
            command(run),
            ["export", "old", "52:54:00:12:34:56", "test:///default"]
        );
        press(&mut app, "aj");
        app.on_key(KeyCode::Enter.into());
        assert_eq!(press(&mut app, "n"), None);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn before_viewer_is_filled_in() {
        let mut app = app_with("before_viewer = ['grant', '{name}']");
        assert_eq!(
            press(&mut app, "v"),
            Some(viewer("db", &["grant", "db"], None))
        );
    }

    #[test]
    fn addresses_are_shown_only_for_vms_that_are_on() {
        let mut app = app();
        let (on, off) = (vm("db", State::Running), vm("old", State::ShutOff));
        assert!(app.is_finding_address(&on) && !app.is_finding_address(&off));
        app.on_tick(Instant::now() + Duration::from_secs(61));
        assert!(!app.is_finding_address(&on));
        let found = Found {
            addr: addr(),
            source: Source::Arp,
        };
        app.on_update(Update::Addresses(
            [&on, &off].map(|vm| (vm.uuid.clone(), found)).into(),
        ));
        assert_eq!(app.address(&on), Some(found));
        assert_eq!(app.address(&off), None);
    }

    fn found(uuids: &[&str]) -> Update {
        let found = Found {
            addr: addr(),
            source: Source::Arp,
        };
        Update::Addresses(uuids.iter().map(|uuid| (uuid.to_string(), found)).collect())
    }

    fn after(seconds: u64) -> Instant {
        Instant::now() + Duration::from_secs(seconds)
    }

    #[test]
    fn scans_a_few_times_for_vms_without_an_address() {
        let mut app = app();
        let sweep = Some(Effect::Sweep(vec!["br0".into()]));
        assert_eq!(app.on_tick(after(1)), None, "the normal lookup comes first");
        assert_eq!(app.on_tick(after(6)), sweep, "one scan for both VMs");
        assert_eq!(app.on_tick(after(7)), None);
        app.on_update(found(&["uuid-db"]));
        assert_eq!(app.on_tick(after(21)), sweep, "web is still missing");
        app.on_update(found(&["uuid-web"]));
        assert_eq!(app.on_tick(after(51)), None, "all are known");
    }

    #[test]
    fn scanning_stops_and_starts_again_with_the_vm() {
        let mut app = app();
        assert!(app.on_tick(after(1000)).is_some());
        assert_eq!(app.on_tick(after(2000)), None, "gave up");
        let vms = |state| Update::Vms(vec![vm("db", state)]);
        app.on_update(vms(State::ShutOff));
        assert_eq!(app.on_tick(after(2001)), None, "off");
        app.on_update(vms(State::Running));
        assert!(app.on_tick(after(6)).is_some());
    }

    #[test]
    fn scanning_can_be_turned_off() {
        let mut app = app_with(&format!("auto_scan = false\n{ACTIONS}"));
        assert_eq!(app.on_tick(after(6)), None);
        let wait = press(&mut app, "h");
        assert!(matches!(wait, Some(Effect::Wait { scan: false, .. })));
    }

    #[test]
    fn an_address_lasts_until_the_vm_stops() {
        let mut app = app();
        let db = vm("db", State::Running);
        app.on_update(found(&["uuid-db"]));
        app.on_update(found(&[]));
        assert!(app.address(&db).is_some());
        app.on_update(Update::Vms(vec![vm("db", State::ShutOff)]));
        app.on_update(Update::Vms(vec![db.clone()]));
        assert_eq!(app.address(&db), None);
    }

    /// An app whose list starts at row 3, with `offset` VMs scrolled out.
    fn clickable(offset: usize) -> App {
        let mut app = app_with(ACTIONS);
        app.rows = Rows {
            area: Rect::new(1, 3, 40, 5),
            offset,
        };
        app
    }

    fn mouse(app: &mut App, kind: MouseEventKind, row: u16, now: Instant) -> Option<Effect> {
        let event = MouseEvent {
            kind,
            column: 5,
            row,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(event, now)
    }

    fn click(app: &mut App, row: u16, now: Instant) -> Option<Effect> {
        mouse(app, MouseEventKind::Down(MouseButton::Left), row, now)
    }

    #[test]
    fn a_click_selects() {
        let mut app = clickable(0);
        let now = Instant::now();
        assert_eq!(click(&mut app, 5, now), None);
        assert_eq!(selected(&app), "old");
        // The header, and below the last VM.
        assert_eq!(click(&mut app, 2, now), None);
        assert_eq!(click(&mut app, 6, now), None);
        assert_eq!(selected(&app), "old");

        let mut scrolled = clickable(1);
        click(&mut scrolled, 3, now);
        assert_eq!(selected(&scrolled), "web");
    }

    #[test]
    fn a_double_click_is_like_enter() {
        let mut app = clickable(0);
        let now = Instant::now();
        let soon = now + Duration::from_millis(200);
        click(&mut app, 5, now);
        let start = Effect::Operate(Operation::Start, target("old"));
        assert_eq!(click(&mut app, 5, soon), Some(start));
        assert_eq!(click(&mut app, 5, soon), None, "a third click starts over");

        click(&mut app, 3, now);
        assert!(matches!(
            click(&mut app, 3, soon),
            Some(Effect::Wait { .. })
        ));
    }

    #[test]
    fn slow_clicks_and_clicks_on_two_vms_are_no_double_click() {
        let mut app = clickable(0);
        let now = Instant::now();
        click(&mut app, 5, now);
        assert_eq!(click(&mut app, 5, now + Duration::from_secs(1)), None);
        assert_eq!(click(&mut app, 3, now + Duration::from_secs(1)), None);
        // The list was re-sorted, so another VM is under the pointer now.
        app.on_update(Update::Vms(vec![vm("aa", State::Running)]));
        assert_eq!(click(&mut app, 3, now + Duration::from_secs(1)), None);
    }

    #[test]
    fn the_wheel_moves_and_dialogs_ignore_the_mouse() {
        let mut app = clickable(0);
        let now = Instant::now();
        mouse(&mut app, MouseEventKind::ScrollDown, 3, now);
        assert_eq!(selected(&app), "web");
        press(&mut app, "X");
        click(&mut app, 3, now);
        assert_eq!(click(&mut app, 3, now), None);
        assert_eq!(selected(&app), "web");
        assert!(app.dialog.is_some());
    }

    #[test]
    fn a_lost_connection_keeps_the_list() {
        let mut app = app();
        app.on_update(Update::Disconnected("gone".into()));
        assert_eq!(app.connection, Connection::Lost("gone".into()));
        assert_eq!(app.total(), 3);
        app.on_update(Update::Vms(vec![]));
        assert_eq!(app.connection, Connection::Connected);
    }
}
