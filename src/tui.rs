//! TUI basique (ratatui) : client du démon via IPC.
//!
//! Affiche l'état du maître et des tunnels ; `a` ajoute, `d` supprime,
//! `space` active/désactive, `q` quitte.

use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::execute;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};
use ratatui::Frame;

use crate::config::{Tunnel, TunnelKind};
use crate::ipc::{self, Request};
use crate::manager::Status;

/// Une ligne de tunnel pour l'affichage.
struct Row {
    id: String,
    kind: String,
    ports: String,
    state: String,
}

enum Mode {
    Normal,
    /// Formulaire d'ajout: kind, port, cible.
    Adding { kind: TunnelKind, port: String, target: String, field: u8 },
}

pub struct App {
    status: Option<Status>,
    error: Option<String>,
    selected: usize,
    mode: Mode,
    should_quit: bool,
}

impl App {
    fn new() -> Self {
        Self { status: None, error: None, selected: 0, mode: Mode::Normal, should_quit: false }
    }

    async fn refresh(&mut self) {
        match ipc::request(&crate::config::Config::socket_path(), &Request::Status).await {
            Ok(resp) if resp.ok => {
                let data = resp.data.unwrap_or_default();
                // Re-dérive un Status léger depuis le JSON.
                let s = Status {
                    master_up: data["master_up"].as_bool().unwrap_or(false),
                    host: data["host"].as_str().unwrap_or("?").to_string(),
                    tunnels: data["tunnels"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .map(|t| crate::manager::TunnelStatus {
                                    id: t["id"].as_str().unwrap_or("?").to_string(),
                                    kind: t["kind"].as_str().unwrap_or("?").to_string(),
                                    ports: t["ports"].as_str().unwrap_or("?").to_string(),
                                    state: match t["state"].as_str().unwrap_or("down") {
                                        "up" => crate::manager::TunnelState::Up,
                                        "connecting" => crate::manager::TunnelState::Connecting,
                                        "error" => crate::manager::TunnelState::Error(String::new()),
                                        _ => crate::manager::TunnelState::Down,
                                    },
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                };
                self.status = Some(s);
                self.error = None;
            }
            Ok(resp) => self.error = resp.error,
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn rows(&self) -> Vec<Row> {
        self.status
            .as_ref()
            .map(|s| {
                s.tunnels
                    .iter()
                    .map(|t| Row {
                        id: t.id.clone(),
                        kind: t.kind.clone(),
                        ports: t.ports.clone(),
                        state: t.state.label().to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn handle_key(&mut self, key: KeyEvent) {
        match &mut self.mode {
            Mode::Adding { .. } => self.handle_form_key(key),
            Mode::Normal => match key.code {
                KeyCode::Char('q') => self.should_quit = true,
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.should_quit = true
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let n = self.rows().len();
                    if n > 0 {
                        self.selected = (self.selected + 1).min(n - 1);
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.selected = self.selected.saturating_sub(1);
                }
                KeyCode::Char('a') => {
                    self.mode = Mode::Adding {
                        kind: TunnelKind::Remote,
                        port: String::new(),
                        target: String::new(),
                        field: 0,
                    };
                }
                KeyCode::Char('d') => {
                    if let Some(row) = self.rows().get(self.selected) {
                        let id = row.id.clone();
                        tokio::spawn(async move {
                            let _ = ipc::request(
                                &crate::config::Config::socket_path(),
                                &Request::Remove { id },
                            )
                            .await;
                        });
                    }
                }
                KeyCode::Char(' ') => {
                    if let Some(row) = self.rows().get(self.selected) {
                        let id = row.id.clone();
                        tokio::spawn(async move {
                            let _ = ipc::request(
                                &crate::config::Config::socket_path(),
                                &Request::Toggle { id },
                            )
                            .await;
                        });
                    }
                }
                _ => {}
            },
        }
    }

    fn handle_form_key(&mut self, key: KeyEvent) {
        let Mode::Adding { kind, port, target, field } = &mut self.mode else { return };
        match key.code {
            KeyCode::Esc => self.mode = Mode::Normal,
            KeyCode::Tab => *field = (*field + 1) % 3,
            KeyCode::BackTab => *field = (*field + 2) % 3,
            KeyCode::Enter => {
                let (kind, port, target) = (*kind, port.clone(), target.clone());
                let p: u16 = match port.parse() {
                    Ok(p) => p,
                    Err(_) => {
                        self.error = Some("port invalide".into());
                        return;
                    }
                };
                let t = Tunnel {
                    id: format!("t{}", rand_id()),
                    kind,
                    remote_port: if kind == TunnelKind::Remote { p } else { 0 },
                    local_port: if kind == TunnelKind::Remote { 0 } else { p },
                    target,
                    enabled: true,
                };
                self.mode = Mode::Normal;
                tokio::spawn(async move {
                    let _ =
                        ipc::request(&crate::config::Config::socket_path(), &Request::Add { tunnel: t })
                            .await;
                });
            }
            KeyCode::Char('r') if *field == 0 => *kind = TunnelKind::Remote,
            KeyCode::Char('l') if *field == 0 => *kind = TunnelKind::Local,
            KeyCode::Char('d') if *field == 0 => *kind = TunnelKind::Dynamic,
            KeyCode::Char(c) => match *field {
                0 => {}
                1 if c.is_ascii_digit() => port.push(c),
                _ => target.push(c),
            },
            KeyCode::Backspace => match *field {
                1 => { port.pop(); }
                _ => { target.pop(); }
            },
            _ => {}
        }
    }

    fn render(&mut self, f: &mut Frame) {
        let area = f.area();
        let [header, body, help_area] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(0),
            Constraint::Length(3),
        ])
        .areas(area);

        // En-tête : état du maître.
        let (master, host) = match &self.status {
            Some(s) if s.master_up => ("CONNECTÉ", s.host.as_str()),
            Some(s) => ("HORS LIGNE", s.host.as_str()),
            None => ("?", "?"),
        };
        let master_style = if master == "CONNECTÉ" {
            Style::default().fg(ratatui::style::Color::Green).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(ratatui::style::Color::Red).add_modifier(Modifier::BOLD)
        };
        let header_text = Paragraph::new(Line::from(vec![
            Span::raw("STUF — maître "),
            Span::styled(master, master_style),
            Span::raw(" ("),
            Span::raw(host.to_string()),
            Span::raw(")"),
        ]))
        .block(Block::default().borders(Borders::ALL).title(" stuf "));
        f.render_widget(header_text, header);

        // Corps : liste des tunnels.
        let rows = self.rows();
        let items: Vec<ListItem> = rows
            .iter()
            .map(|r| {
                let color = match r.state.as_str() {
                    "up" => ratatui::style::Color::Green,
                    "connecting" => ratatui::style::Color::Yellow,
                    "error" => ratatui::style::Color::Red,
                    _ => ratatui::style::Color::DarkGray,
                };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{:<2} ", r.kind), Style::default().fg(color)),
                    Span::raw(format!("{:<16} ", r.ports)),
                    Span::styled(r.state.clone(), Style::default().fg(color)),
                    Span::raw(format!("  {}", r.id)),
                ]))
            })
            .collect();
        let list = List::new(items).block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" tunnels ({}) ", rows.len())),
        );
        let mut state = ListState::default();
        if !rows.is_empty() {
            state.select(Some(self.selected.min(rows.len() - 1)));
        }
        f.render_stateful_widget(list, body, &mut state);

        // Barre d'aide / erreurs.
        let help_text = match &self.error {
            Some(e) => format!("erreur: {}  |  q: quitter", e),
            None => match &self.mode {
                Mode::Normal => "a: ajouter  d: supprimer  espace: activer/désactiver  q: quitter".to_string(),
                Mode::Adding { field, .. } => format!(
                    "ajout — TAB: champ {}  Entrée: valider  Échap: annuler",
                    ["type", "port", "cible"][*field as usize]
                ),
            },
        };
        let help = Paragraph::new(help_text)
            .block(Block::default().borders(Borders::ALL))
            .style(Style::default().fg(ratatui::style::Color::DarkGray));
        f.render_widget(help, help_area);

        // Formulaire d'ajout (popup).
        if let Mode::Adding { kind, port, target, field } = &self.mode {
            let popup = centered_rect(50, 40, area);
            f.render_widget(Clear, popup);
            let label = |i: u8| {
                if *field == i {
                    Span::styled("▸ ", Style::default().fg(ratatui::style::Color::Cyan))
                } else {
                    Span::raw("  ")
                }
            };
            let kind_label = match kind {
                TunnelKind::Remote => "R (distant)",
                TunnelKind::Local => "L (local)",
                TunnelKind::Dynamic => "D (dynamic)",
            };
            let form = Paragraph::new(vec![
                Line::from(vec![label(0), Span::raw(format!("type : {}", kind_label))]),
                Line::from(vec![label(1), Span::raw(format!("port : {}", port))]),
                Line::from(vec![label(2), Span::raw(format!("cible : {}", target))]),
            ])
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" ajouter un tunnel "),
            );
            f.render_widget(form, popup);
        }
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let v = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(r);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(v[1])[1]
}

fn rand_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{:x}", n)
}

/// Boucle principale de la TUI.
pub async fn run() -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new();
    app.refresh().await;

    let tick = Duration::from_secs(2);
    let mut last_refresh = Instant::now();

    let result = loop {
        if app.should_quit {
            break Ok(());
        }
        terminal.draw(|f| app.render(f))?;

        // Rafraîchit périodiquement.
        if last_refresh.elapsed() >= tick {
            app.refresh().await;
            last_refresh = Instant::now();
        }

        // Attend une touche ou le tick.
        let timeout = tick.saturating_sub(last_refresh.elapsed());
        if event::poll(timeout)? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    app.handle_key(key);
                }
            }
        }
    };

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    result
}