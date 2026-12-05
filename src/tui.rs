//! Phase 9: full-screen menu (ratatui).
//!
//! The menu only picks a VM and an action. Every action leaves the full
//! screen and calls the same function as the CLI, so it has the same
//! checks and "type yes" questions. Then the menu comes back.

use crate::virsh::Virsh;
use crate::vm::gib;
use crate::{Uri, backup, config::Config, control, create, guest, manage, snap, vm};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::io::{BufRead, Write};

struct Vm {
    name: String,
    state: String,
    cpus: String,
    mem: String,
}

struct App {
    v: Virsh,
    uri: Uri,
    vms: Vec<Vm>,
    table: TableState,
    /// (VM name, state) the detail lines belong to
    detail_key: (String, String),
    detail: Vec<String>,
    msg: String,
    /// Settings from config.toml (waits, backup folder, zstd)
    cfg: Config,
}

const HELP: [&str; 15] = [
    "↑↓ move",
    "s start",
    "t stop",
    "p pause/resume",
    "f force-off",
    "o console",
    "e ssh",
    "c snapshot",
    "v revert",
    "b backup",
    "i info",
    "n new",
    "x delete",
    "r refresh",
    "q quit",
];

/// Pack the key hints into lines of at most `width` chars; a hint is never split.
fn help_lines(width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for item in HELP {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 2 + item.chars().count() <= width => {
                l.push_str("  ");
                l.push_str(item);
            }
            _ => lines.push(item.to_string()),
        }
    }
    lines
}

pub fn run(uri: Uri, cfg: &Config) -> i32 {
    let mut app = App {
        v: Virsh::new(uri),
        uri,
        vms: Vec::new(),
        table: TableState::default(),
        detail_key: (String::new(), String::new()),
        detail: Vec::new(),
        msg: String::new(),
        cfg: cfg.clone(),
    };
    app.reload();
    loop {
        let mut term = ratatui::init();
        let picked = app.ui_loop(&mut term);
        ratatui::restore();
        match picked {
            Ok(None) => return 0,
            Ok(Some(key)) => {
                app.act(key);
                wait_enter();
                app.reload();
            }
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
    }
}

fn wait_enter() {
    print!("\nPress Enter to go back to the menu ");
    let _ = std::io::stdout().flush();
    let _ = std::io::stdin().lock().read_line(&mut String::new());
}

/// One line of text from the user; empty means "cancel".
fn prompt(q: &str) -> Option<String> {
    print!("{q}: ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    std::io::stdin().lock().read_line(&mut s).ok()?;
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

impl App {
    fn reload(&mut self) {
        let keep = self.selected().map(|v| v.name.clone());
        self.vms.clear();
        match self.v.list_names() {
            Ok(names) => {
                for n in names {
                    let (state, cpus, mem) = match self.v.dominfo(&n) {
                        Ok(d) => (
                            d.state,
                            d.vcpus,
                            d.max_mem_kib.map(|k| gib(k * 1024)).unwrap_or("?".into()),
                        ),
                        Err(_) => ("?".into(), "?".into(), "?".into()),
                    };
                    self.vms.push(Vm {
                        name: n,
                        state,
                        cpus,
                        mem,
                    });
                }
                self.msg = format!("{} VMs on {}", self.vms.len(), self.uri.as_str());
            }
            Err(e) => self.msg = format!("error: {e}"),
        }
        let idx = keep
            .and_then(|k| self.vms.iter().position(|v| v.name == k))
            .unwrap_or(0);
        self.table
            .select(if self.vms.is_empty() { None } else { Some(idx) });
        self.detail_key = (String::new(), String::new());
    }

    fn selected(&self) -> Option<&Vm> {
        self.table.selected().and_then(|i| self.vms.get(i))
    }

    fn load_detail(&mut self) {
        let Some(sel) = self.selected() else {
            self.detail = vec!["No VM selected".into()];
            return;
        };
        let key = (sel.name.clone(), sel.state.clone());
        if key == self.detail_key {
            return;
        }
        let (name, state) = (key.0.clone(), key.1.clone());
        let mut d = vec![format!("State:  {state}")];
        if state == "running" {
            let ip = guest::first_ipv4(&self.v.addresses(&name).unwrap_or_default())
                .map(|i| i.to_string())
                .unwrap_or_else(|| "none yet".into());
            d.push(format!("IP:     {ip}"));
        }
        if let Some(u) = self.v.guest_user(&name) {
            d.push(format!("User:   {u}"));
        }
        d.push("Disks:".into());
        for k in self.v.disks(&name).unwrap_or_default() {
            d.push(format!("  {:<5} {:<6} {}", k.target, k.device, k.source));
        }
        let snaps = self.v.snapshots(&name).unwrap_or_default();
        d.push(format!(
            "Snapshots: {}",
            if snaps.is_empty() {
                "none".into()
            } else {
                snaps.join(", ")
            }
        ));
        self.detail = d;
        self.detail_key = key;
    }

    fn ui_loop(&mut self, term: &mut DefaultTerminal) -> std::io::Result<Option<char>> {
        loop {
            self.load_detail();
            term.draw(|f| self.draw(f))?;
            let Event::Key(k) = event::read()? else {
                continue;
            };
            if k.kind != KeyEventKind::Press {
                continue;
            }
            let n = self.vms.len();
            match k.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
                KeyCode::Down | KeyCode::Char('j') if n > 0 => {
                    let i = self.table.selected().map_or(0, |i| (i + 1) % n);
                    self.table.select(Some(i));
                }
                KeyCode::Up | KeyCode::Char('k') if n > 0 => {
                    let i = self.table.selected().map_or(0, |i| (i + n - 1) % n);
                    self.table.select(Some(i));
                }
                KeyCode::Char('r') => self.reload(),
                KeyCode::Char('n') => return Ok(Some('n')),
                KeyCode::Char(c) if "stpfoecvbix".contains(c) => {
                    if self.selected().is_some() {
                        return Ok(Some(c));
                    }
                    self.msg = "No VM selected".into();
                }
                _ => {}
            }
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        let help_text = help_lines(usize::from(f.area().width));
        let help_h = u16::try_from(help_text.len()).unwrap_or(u16::MAX);
        let [top, mid, bottom, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(10),
            Constraint::Length(help_h),
        ])
        .areas(f.area());
        f.render_widget(
            Paragraph::new(format!(" vmyard  {}", self.msg))
                .style(Style::default().add_modifier(Modifier::BOLD)),
            top,
        );
        let rows = self.vms.iter().map(|v| {
            let color = match v.state.as_str() {
                "running" => Color::Green,
                "paused" => Color::Yellow,
                "shut off" => Color::DarkGray,
                _ => Color::Red,
            };
            Row::new(vec![
                v.name.clone(),
                v.state.clone(),
                v.cpus.clone(),
                v.mem.clone(),
            ])
            .style(Style::default().fg(color))
        });
        let table = Table::new(
            rows,
            [
                Constraint::Min(20),
                Constraint::Length(10),
                Constraint::Length(4),
                Constraint::Length(10),
            ],
        )
        .header(
            Row::new(vec!["NAME", "STATE", "CPU", "MEMORY"])
                .style(Style::default().add_modifier(Modifier::BOLD)),
        )
        .block(Block::default().borders(Borders::ALL).title(" VMs "))
        .row_highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
        f.render_stateful_widget(table, mid, &mut self.table);
        let title = self
            .selected()
            .map(|v| format!(" {} ", v.name))
            .unwrap_or_default();
        let lines: Vec<Line> = self.detail.iter().map(|l| Line::from(l.as_str())).collect();
        f.render_widget(
            Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).title(title))
                .wrap(Wrap { trim: false }),
            bottom,
        );
        f.render_widget(
            Paragraph::new(help_text.into_iter().map(Line::from).collect::<Vec<_>>())
                .style(Style::default().fg(Color::Cyan)),
            help,
        );
    }

    /// Run one action in the normal terminal.
    fn act(&self, key: char) {
        let v = &self.v;
        if key == 'n' {
            let _ = crate::preset::cmd_list();
            if let (Some(name), Some(p)) =
                (prompt("New VM name (empty = cancel)"), prompt("Preset"))
            {
                create::create(v, &name, &p, false);
            }
            return;
        }
        let Some(sel) = self.selected() else { return };
        let name = sel.name.as_str();
        println!("== {name} ==");
        match key {
            's' => {
                control::start(v, name);
            }
            't' => {
                control::stop(v, name, self.cfg.stop_wait);
            }
            'p' => {
                if sel.state == "paused" {
                    control::resume(v, name);
                } else {
                    control::pause(v, name);
                }
            }
            'f' => {
                control::force_off(v, name, false);
            }
            'o' => {
                control::console(v, name);
            }
            'e' => {
                guest::ssh(v, name, None, self.cfg.guest_wait);
            }
            'c' => {
                if let Some(s) = prompt("Snapshot name (empty = cancel)") {
                    snap::create(v, name, &s, None);
                }
            }
            'v' => {
                snap::list(v, name);
                if let Some(s) = prompt("Revert to snapshot (empty = cancel)") {
                    snap::revert(v, name, &s, false);
                }
            }
            'b' => {
                backup::create(
                    v,
                    name,
                    self.cfg.backup_dir.as_deref(),
                    self.cfg.backup_zstd,
                    false,
                );
            }
            'i' => {
                vm::info(self.uri, name);
            }
            'x' => {
                manage::delete(
                    v,
                    name,
                    &manage::DeleteOpts {
                        keep_disks: false,
                        backup: false,
                        dir: None,
                        zstd: false,
                    },
                    false,
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_never_splits_a_hint() {
        for w in [20, 40, 80, 110, 130, 400] {
            let lines = help_lines(w);
            assert!(lines.iter().all(|l| l.chars().count() <= w), "width {w}");
            let joined = lines.join("  ");
            assert_eq!(joined, HELP.join("  "), "width {w}");
        }
        assert_eq!(help_lines(400).len(), 1);
    }
}
