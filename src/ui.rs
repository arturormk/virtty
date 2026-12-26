//! Drawing only.

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Row, Table, TableState, Wrap},
};

use crate::{
    app::{App, Connection, Dialog, Message, Pending, Rows},
    ip::Source,
    libvirt::{State, Vm},
};

/// Below this width the details pane is hidden.
const WIDE: u16 = 80;

/// Returns where the VMs are, so that clicks can find them.
pub fn draw(frame: &mut Frame, app: &App) -> Rows {
    let [header, body, message, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    draw_header(frame, app, header);
    let rows = if body.width >= WIDE {
        let [list, details] = Layout::horizontal([Constraint::Fill(1); 2]).areas(body);
        draw_details(frame, app, details);
        draw_list(frame, app, list)
    } else {
        draw_list(frame, app, body)
    };
    draw_message(frame, app, message);
    draw_keys(frame, app, keys);
    if app.help {
        draw_help(frame);
    }
    match &app.dialog {
        Some(Dialog::ForceOff(vm)) => draw_question(
            frame,
            &format!("Force off {}?", vm.name),
            "Like pulling the plug: unsaved work in the VM is lost.",
            "force off",
        ),
        Some(Dialog::Confirm(id, vm)) => {
            if let Some(action) = app.config.actions.get(id) {
                let title = format!("{} on {}?", action.label, vm.name);
                draw_question(frame, &title, &action.run.join(" "), "run it");
            }
        }
        Some(Dialog::Menu(index)) => draw_menu(frame, app, *index),
        None => {}
    }
    rows
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let right = format!("{}   {}/{} running ", app.uri, app.running(), app.total());
    let [left_area, right_area] =
        Layout::horizontal([Constraint::Length(8), Constraint::Fill(1)]).areas(area);
    frame.render_widget(" virtty".bold().cyan(), left_area);
    frame.render_widget(Line::from(right).right_aligned(), right_area);
}

fn state_label(app: &App, vm: &Vm) -> (&'static str, Color) {
    match app.pending(vm) {
        Some(Pending::Starting) => return ("◌ starting…", Color::Yellow),
        Some(Pending::Stopping { .. }) => return ("◌ stopping…", Color::Yellow),
        None => {}
    }
    match vm.state {
        State::Running => ("● running", Color::Green),
        State::Paused => ("◐ paused", Color::Yellow),
        State::ShuttingDown => ("◐ stopping", Color::Yellow),
        State::ShutOff => ("○ shut off", Color::DarkGray),
        State::Crashed => ("✗ crashed", Color::Red),
        State::Suspended => ("◐ suspended", Color::Yellow),
        State::Unknown => ("? unknown", Color::Yellow),
    }
}

fn is_stale(app: &App) -> bool {
    matches!(app.connection, Connection::Lost(_))
}

fn draw_list(frame: &mut Frame, app: &App, area: Rect) -> Rows {
    let title = if app.filter.is_empty() {
        " VMs ".to_string()
    } else {
        format!(" VMs matching \"{}\" ", app.filter)
    };
    let block = Block::bordered().title(title);
    let block_inner = block.inner(area);
    let visible = app.visible();
    if visible.is_empty() {
        let text = match app.connection {
            Connection::Connecting => "Connecting…",
            Connection::Lost(_) => "Not connected",
            Connection::Connected if app.total() == 0 => "No VMs defined",
            Connection::Connected => "No VM matches the filter",
        };
        frame.render_widget(Paragraph::new(text).dim().block(block), area);
        return Rows::default();
    }

    let rows = visible.iter().map(|vm| {
        let (label, color) = state_label(app, vm);
        let address = match app.address(vm) {
            Some(found) => found.addr.to_string(),
            None if app.is_finding_address(vm) => "finding…".into(),
            None => "-".into(),
        };
        Row::new([
            Span::raw(vm.name.as_str()),
            Span::styled(label, color),
            Span::raw(address),
        ])
    });
    let mut table = Table::new(
        rows,
        [
            Constraint::Fill(1),
            Constraint::Length(11),
            Constraint::Length(15),
        ],
    )
    .header(Row::new(["NAME", "STATE", "IP"]).dim())
    .highlight_symbol("▌ ")
    .row_highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED))
    .block(block);
    if is_stale(app) {
        table = table.dim();
    }
    // Everything inside the border, below the header.
    let mut inner = block_inner;
    inner.y += 1;
    inner.height = inner.height.saturating_sub(1);
    // Going on from the last offset keeps the list still when a visible VM is clicked.
    let mut state = TableState::new()
        .with_offset(app.rows.offset)
        .with_selected(app.selected_index());
    frame.render_stateful_widget(table, area, &mut state);
    Rows {
        area: inner,
        offset: state.offset(),
    }
}

fn draw_details(frame: &mut Frame, app: &App, area: Rect) {
    let Some(vm) = app.selected_vm() else {
        frame.render_widget(Block::bordered(), area);
        return;
    };
    let mut details = Paragraph::new(detail_lines(app, vm))
        .wrap(Wrap { trim: false })
        .block(Block::bordered().title(format!(" {} ", vm.name)));
    if is_stale(app) {
        details = details.dim();
    }
    frame.render_widget(details, area);
}

fn detail_lines(app: &App, vm: &Vm) -> Vec<Line<'static>> {
    let field = |name: &str, value: Span<'static>| {
        Line::from(vec![Span::from(format!("{name:<10}")).dim(), value])
    };
    let (label, color) = state_label(app, vm);
    let mut lines = vec![
        field("State", Span::styled(label, color)),
        field(
            "IP",
            match app.address(vm) {
                Some(found) => {
                    let source = match found.source {
                        Source::Agent => "guest agent",
                        Source::Lease => "DHCP lease",
                        Source::Arp => "ARP",
                    };
                    format!("{} ({source})", found.addr).into()
                }
                None if app.is_finding_address(vm) => "finding…".into(),
                None => "-".into(),
            },
        ),
        field(
            "CPU/RAM",
            format!("{} vCPU / {}", vm.vcpus, memory(vm.memory_kib)).into(),
        ),
        field("Autostart", if vm.autostart { "yes" } else { "no" }.into()),
    ];
    for nic in &vm.hardware.nics {
        lines.push(field("Network", nic.network.clone().into()));
        lines.push(field("MAC", nic.mac.clone().into()));
    }
    for disk in &vm.hardware.disks {
        lines.push(field("Disk", disk.clone().into()));
    }
    if !app.config.actions.is_empty() {
        lines.push(Line::default());
        for (id, action) in &app.config.actions {
            let key = action.key.unwrap_or(' ');
            let is_default = app.config.default_action.as_ref() == Some(id);
            let enter = if is_default { "⏎" } else { " " };
            let line = Line::from(format!("{key} {enter} {}", action.label));
            lines.push(if app.obstacle(action).is_some() {
                line.dim()
            } else {
                line
            });
        }
    }
    lines
}

fn memory(kib: u64) -> String {
    let gib = kib as f64 / (1 << 20) as f64;
    if gib >= 1.0 {
        // One decimal, but "8 GiB" rather than "8.0 GiB".
        format!("{} GiB", (gib * 10.0).round() / 10.0)
    } else {
        format!("{} MiB", kib >> 10)
    }
}

fn draw_message(frame: &mut Frame, app: &App, area: Rect) {
    if let Connection::Lost(message) = &app.connection {
        let text = format!(" ✗ Not connected, retrying: {}", message.replace('\n', " "));
        frame.render_widget(text.red(), area);
        return;
    }
    if let Some(waiting) = &app.waiting {
        let what = match waiting.action.wait_port {
            Some(port) => format!("to accept connections on port {port}"),
            None => "to have an address".into(),
        };
        let text = format!(
            " ◌ {}: waiting for {} {what}…  Esc cancel",
            waiting.action.label, waiting.vm.name
        );
        frame.render_widget(text.yellow(), area);
        return;
    }
    match &app.message {
        Some(Message::Busy(text)) => frame.render_widget(format!(" ◌ {text}").yellow(), area),
        Some(Message::Info(text)) => frame.render_widget(format!(" ✓ {text}").green(), area),
        Some(Message::Error(text)) => {
            frame.render_widget(format!(" ✗ {}", text.replace('\n', " ")).red(), area);
        }
        None => {}
    }
}

fn draw_keys(frame: &mut Frame, app: &App, area: Rect) {
    let line = if app.filtering {
        Line::from(format!(" /{}▏   Enter keep   Esc clear", app.filter))
    } else {
        let mut keys: Vec<String> = [
            ('s', "start"),
            ('x', "stop"),
            ('r', "reboot"),
            ('v', "viewer"),
            ('c', "console"),
            ('a', "actions"),
        ]
        .into_iter()
        .filter(|(key, _)| app.can(*key))
        .map(|(key, does)| format!("{key} {does}  "))
        .collect();
        let always = "/ filter  ? help  q quit";
        // On a narrow screen, keep the way to the help and out.
        let room = usize::from(area.width).saturating_sub(1 + always.len());
        while keys.iter().map(String::len).sum::<usize>() > room {
            keys.pop();
        }
        Line::from(format!(" {}{always}", keys.concat())).dim()
    };
    frame.render_widget(line, area);
}

fn draw_question(frame: &mut Frame, title: &str, text: &str, yes: &str) {
    let text = format!("{text}\n\ny {yes}   any other key cancel");
    let area = frame
        .area()
        .centered(Constraint::Length(60), Constraint::Length(5));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(text).block(
            Block::bordered()
                .border_style(Color::Red)
                .title(format!(" {title} ")),
        ),
        area,
    );
}

fn draw_menu(frame: &mut Frame, app: &App, selected: usize) {
    let actions = &app.config.actions;
    let rows = actions.values().map(|action| {
        let row = Row::new([
            action.key.map(String::from).unwrap_or_default(),
            action.label.clone(),
            app.obstacle(action).unwrap_or_default().to_string(),
        ]);
        if app.obstacle(action).is_some() {
            row.dim()
        } else {
            row
        }
    });
    let name = app.selected_vm().map_or("", |vm| vm.name.as_str());
    let widths = [
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(18),
    ];
    let table = Table::new(rows, widths)
        .highlight_symbol("▌ ")
        .row_highlight_style(Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED))
        .block(Block::bordered().title(format!(" Actions for {name} ")));
    let height = u16::try_from(actions.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let area = frame
        .area()
        .centered(Constraint::Length(56), Constraint::Length(height));
    let mut state = TableState::new().with_selected(Some(selected));
    frame.render_widget(Clear, area);
    frame.render_stateful_widget(table, area, &mut state);
}

fn draw_help(frame: &mut Frame) {
    let text = "\
 ↑ ↓  j k    Move
 Home End    First / last VM
 s           Start and open the viewer
 x           Shut down
 r           Reboot
 X           Force off
 v           Viewer
 c           Console (leave: Ctrl-])
 a           Your actions
 Enter       Start, or your default action
 R           Scan the network for its IP
 Mouse       Click selects, double click = Enter
 /           Filter by name
 Esc         Clear the filter
 q  Ctrl-C   Quit

 Press any key to close";
    let area = frame
        .area()
        .centered(Constraint::Length(50), Constraint::Length(19));
    frame.render_widget(Clear, area);
    frame.render_widget(
        Paragraph::new(text).block(Block::bordered().title(" Help ")),
        area,
    );
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use super::*;
    use crate::{
        app::tests::{ACTIONS, app, app_with},
        libvirt::Update,
    };

    fn screen(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                draw(frame, app);
            })
            .unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn wide_screen_shows_list_and_details() {
        let screen = screen(&app(), 90, 14);
        for text in [
            "2/3 running",
            "● running",
            "○ shut off",
            "4 vCPU / 8 GiB",
            "bridge br0",
            "/vms/db/db.qcow2",
        ] {
            assert!(screen.contains(text), "missing {text:?} in\n{screen}");
        }
    }

    #[test]
    fn rows_are_where_the_vms_are_drawn() {
        let mut app = app();
        let mut terminal = Terminal::new(TestBackend::new(60, 7)).unwrap();
        let mut draw_rows = |app: &App| {
            let mut rows = Rows::default();
            terminal.draw(|frame| rows = draw(frame, app)).unwrap();
            let text = terminal.backend().to_string();
            (rows, text)
        };
        // Room for one VM only.
        let (rows, text) = draw_rows(&app);
        assert_eq!((rows.area.height, rows.offset), (1, 0));
        assert!(text.lines().nth(rows.area.y.into()).unwrap().contains("db"));
        app.on_key(ratatui::crossterm::event::KeyCode::End.into());
        let (rows, text) = draw_rows(&app);
        assert_eq!(rows.offset, 2);
        assert!(
            text.lines()
                .nth(rows.area.y.into())
                .unwrap()
                .contains("old")
        );
    }

    #[test]
    fn narrow_screen_hides_details() {
        let screen = screen(&app(), 60, 14);
        assert!(
            screen.contains("web") && !screen.contains("vCPU"),
            "{screen}"
        );
    }

    #[test]
    fn lost_connection_shows_the_reason_and_the_old_list() {
        let mut app = app();
        app.on_update(Update::Disconnected("socket is gone".into()));
        let screen = screen(&app, 90, 14);
        assert!(
            screen.contains("socket is gone") && screen.contains("web"),
            "{screen}"
        );
    }

    #[test]
    fn footer_shows_only_keys_that_work() {
        let mut app = app();
        let running = screen(&app, 90, 14);
        assert!(running.contains("x stop") && !running.contains("s start"));
        app.on_key(ratatui::crossterm::event::KeyCode::End.into());
        let narrow = screen(&app, 40, 14);
        assert!(narrow.contains("q quit"), "{narrow}");
        let off = screen(&app, 90, 14);
        assert!(off.contains("s start") && !off.contains("x stop"));
    }

    #[test]
    fn actions_are_listed_with_their_keys() {
        let mut app = app_with(ACTIONS);
        let details = screen(&app, 100, 20);
        assert!(details.contains("h ⏎ SSH"), "{details}");
        assert!(details.contains("a actions"), "{details}");
        app.on_key(ratatui::crossterm::event::KeyCode::Char('a').into());
        let menu = screen(&app, 60, 20);
        assert!(menu.contains("Actions for db"), "{menu}");
        assert!(menu.contains("needs a stopped VM"), "{menu}");
        screen(&app, 5, 3);
    }

    #[test]
    fn force_off_names_the_vm() {
        let mut app = app();
        app.on_key(ratatui::crossterm::event::KeyCode::Char('X').into());
        assert!(screen(&app, 90, 14).contains("Force off db?"));
    }

    #[test]
    fn tiny_screens_do_not_panic() {
        let mut app = app();
        app.help = true;
        for (width, height) in [(1, 1), (5, 3), (20, 4), (80, 2)] {
            screen(&app, width, height);
        }
    }

    #[test]
    fn formats_memory() {
        assert_eq!(memory(8 << 20), "8 GiB");
        assert_eq!(memory(3 << 19), "1.5 GiB");
        assert_eq!(memory(512 << 10), "512 MiB");
    }
}
