//! Terminal user interface: a status box, the settings and the log.

use crate::art;
use crate::audio::{self, DeviceEntry};
use crate::console;
use crate::protocol::{self, Buttons};
use crate::settings::{OutputRoute, Settings, MAX_MIC_BOOST_DB};
use crate::shared::{Shared, Status};
use crate::tray;
use crate::update::{self, UpdateState};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tray_icon::menu::MenuEvent;
use tray_icon::{MouseButton, MouseButtonState, TrayIconEvent};

const ACCENT: Color = Color::Rgb(0x62, 0x7C, 0xFF);
const MUTED: Color = Color::Rgb(0x8A, 0x8F, 0x98);
const GOOD: Color = Color::Rgb(0x54, 0xD6, 0xA4);
const WARN: Color = Color::Rgb(0xF2, 0xB8, 0x4B);
const BAD: Color = Color::Rgb(0xF2, 0x6D, 0x6D);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Streaming,
    Source,
    Route,
    Volume,
    MicBoost,
    EchoCancellation,
    AutoUpdate,
}

const ROWS: [Row; 7] = [
    Row::Streaming, Row::Source, Row::Route, Row::Volume,
    Row::MicBoost, Row::EchoCancellation, Row::AutoUpdate,
];

impl Row {
    fn label(self) -> &'static str {
        match self {
            Row::Streaming => "Stream audio",
            Row::Source => "Play from",
            Row::Route => "Play on",
            Row::Volume => "Volume",
            Row::MicBoost => "Mic boost",
            Row::EchoCancellation => "Echo cancel",
            Row::AutoUpdate => "Auto update",
        }
    }

    fn help(self) -> &'static str {
        match self {
            Row::Streaming => "Send Windows audio to the controller whenever it is connected.",
            Row::Source => "Which Windows output is sent to the controller.",
            Row::Route => "Auto uses the headset jack when something is plugged in, the speaker otherwise.",
            Row::Volume => "Controller volume.",
            Row::MicBoost => "Raise mic level in 3 dB steps. Reduce boost if speech sounds distorted.",
            Row::EchoCancellation => "Reduce playback picked up by the mic while streaming to the controller.",
            Row::AutoUpdate => "Install new versions from GitHub automatically. U checks now (or restarts into a downloaded update).",
        }
    }
}

struct App {
    shared: Arc<Shared>,
    list: ListState,
    devices: Vec<DeviceEntry>,
    devices_refreshed: Instant,
    quit: bool,
    /// Direction held on the controller and when it repeats next.
    pad_repeat: Option<(Buttons, Instant)>,
    /// The last input came from the controller: show its button hints.
    pad_hints: bool,
}

const PAD_DIRECTIONS: [(Buttons, KeyCode); 4] = [
    (protocol::BTN_UP, KeyCode::Up),
    (protocol::BTN_DOWN, KeyCode::Down),
    (protocol::BTN_LEFT, KeyCode::Left),
    (protocol::BTN_RIGHT, KeyCode::Right),
];
const PAD_REPEAT_DELAY: Duration = Duration::from_millis(400);
const PAD_REPEAT_EVERY: Duration = Duration::from_millis(110);

pub fn run(shared: Arc<Shared>) -> anyhow::Result<()> {
    audio::com_init();
    let mut terminal = ratatui::init();
    let mut app = App {
        shared,
        list: ListState::default().with_selected(Some(0)),
        devices: Vec::new(),
        devices_refreshed: Instant::now(),
        quit: false,
        pad_repeat: None,
        pad_hints: false,
    };
    app.refresh_devices();

    let result = (|| -> anyhow::Result<()> {
        while !app.quit && !app.shared.quitting() {
            terminal.draw(|frame| app.draw(frame))?;
            // Short enough that controller presses feel immediate.
            if event::poll(Duration::from_millis(30))? {
                if let Event::Key(key) = event::read()? {
                    if key.kind == KeyEventKind::Press {
                        app.pad_hints = false;
                        app.on_key(key.code);
                    }
                }
            }
            app.on_pad();
            app.on_tray_events();
            // Minimizing the window sends it to the tray.
            if console::is_minimized() {
                console::hide();
            }
            if app.devices_refreshed.elapsed() > Duration::from_secs(2) {
                app.refresh_devices();
            }
        }
        Ok(())
    })();

    ratatui::restore();
    result
}

impl App {
    fn refresh_devices(&mut self) {
        self.devices_refreshed = Instant::now();
        if let Ok(devices) = audio::list_render_devices() {
            self.devices = devices;
        }
    }

    /// `U`: restart into a downloaded update, or check for one now.
    fn on_update_key(&mut self) {
        let state = self.shared.update.lock().clone();
        match state {
            UpdateState::Ready(_) => {
                update::RESTART.store(true, Ordering::Release);
                self.quit = true;
            }
            UpdateState::Checking | UpdateState::Downloading(_) => {}
            _ => self.shared.update_requested.store(true, Ordering::Release),
        }
    }

    /// Tray menu: install (or update) the bundled Xbox Game Bar widget.
    fn install_widget(&self) {
        match crate::widget::install(false) {
            Ok(()) => self.shared.log("Installing the Xbox Game Bar widget (confirm the administrator prompt)"),
            Err(err) => self.shared.log(format!("Could not install the Game Bar widget: {err}")),
        }
    }

    fn selected(&self) -> Row {
        ROWS[self.list.selected().unwrap_or(0).min(ROWS.len() - 1)]
    }

    fn on_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char('q') | KeyCode::Char('Q') => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => {
                let i = self.list.selected().unwrap_or(0);
                self.list.select(Some(if i == 0 { ROWS.len() - 1 } else { i - 1 }));
            }
            KeyCode::Down | KeyCode::Char('j') => {
                let i = self.list.selected().unwrap_or(0);
                self.list.select(Some((i + 1) % ROWS.len()));
            }
            KeyCode::Left | KeyCode::Char('h') => self.adjust(self.selected(), -1),
            KeyCode::Right | KeyCode::Enter | KeyCode::Char(' ') => self.adjust(self.selected(), 1),
            KeyCode::Char('s') | KeyCode::Char('S') => self.adjust(Row::Streaming, 1),
            KeyCode::Char('m') | KeyCode::Char('M') => crate::mic::toggle(&self.shared),
            KeyCode::Esc | KeyCode::Char('t') | KeyCode::Char('T') => console::hide(),
            KeyCode::Char('l') | KeyCode::Char('L') => self.shared.update_settings(|s| s.show_log = !s.show_log),
            KeyCode::Char('u') | KeyCode::Char('U') => self.on_update_key(),
            _ => {}
        }
    }

    /// Controller buttons drive the UI like the keyboard, but only while this window has
    /// the focus: the controller is also playing games in the background.
    fn on_pad(&mut self) {
        let mut presses: Vec<Buttons> = self.shared.pad_rx.try_iter().collect();
        // PS + Triangle toggles the game overlay, also while a game has the focus.
        let held = self.shared.pad_buttons.load(Ordering::Acquire);
        if held & protocol::BTN_PS != 0 {
            if presses.iter().any(|p| p & protocol::BTN_TRIANGLE != 0) {
                console::toggle_overlay();
            }
            presses.clear();
        }
        if !console::is_foreground() {
            self.pad_repeat = None;
            return;
        }
        for pressed in presses {
            self.pad_hints = true;
            for (bit, key) in PAD_DIRECTIONS {
                if pressed & bit != 0 {
                    self.on_key(key);
                    self.pad_repeat = Some((bit, Instant::now() + PAD_REPEAT_DELAY));
                }
            }
            if pressed & protocol::BTN_CROSS != 0 {
                self.on_key(KeyCode::Enter);
            }
            if pressed & protocol::BTN_TRIANGLE != 0 {
                self.on_key(KeyCode::Char('s'));
            }
            if pressed & protocol::BTN_CIRCLE != 0 {
                self.on_key(KeyCode::Esc);
            }
        }

        // Holding a direction repeats it, as a held arrow key does.
        let held = self.shared.pad_buttons.load(Ordering::Acquire);
        if let Some((bit, due)) = self.pad_repeat {
            if held & bit == 0 {
                self.pad_repeat = None;
            } else if Instant::now() >= due {
                if let Some((_, key)) = PAD_DIRECTIONS.iter().find(|(b, _)| *b == bit) {
                    self.on_key(*key);
                }
                self.pad_repeat = Some((bit, Instant::now() + PAD_REPEAT_EVERY));
            }
        }
    }

    fn on_tray_events(&mut self) {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.0.as_str() {
                tray::MENU_SHOW => console::toggle(),
                tray::MENU_STREAM => self.adjust(Row::Streaming, 1),
                tray::MENU_QUIT => self.quit = true,
                tray::MENU_UPDATE => self.on_update_key(),
                tray::MENU_WIDGET => self.install_widget(),
                tray::MENU_MIC => crate::mic::toggle(&self.shared),
                tray::MENU_MIC_SETUP => {
                    let shared = self.shared.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = crate::mic::install() {
                            shared.log(format!("Mic setup: {e}"));
                        }
                    });
                }
                _ => {}
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                console::toggle();
            }
        }
    }

    fn next_source(&self, current: &Option<String>, step: i32) -> Option<String> {
        let ids: Vec<Option<String>> = std::iter::once(None)
            .chain(self.devices.iter().map(|d| Some(d.id.clone())))
            .collect();
        let index = ids.iter().position(|id| id == current).unwrap_or(0) as i32;
        ids[(index + step.signum()).rem_euclid(ids.len() as i32) as usize].clone()
    }

    fn adjust(&mut self, row: Row, step: i32) {
        let source = self.next_source(&self.shared.settings().source_device_id, step);
        self.shared.update_settings(|s| match row {
            Row::Streaming => s.streaming_enabled = !s.streaming_enabled,
            Row::Source => s.source_device_id = source,
            Row::Route => s.route = cycle(&OutputRoute::ALL, s.route, step),
            Row::Volume => s.volume = (s.volume as i32 + step * 8).clamp(0, 127) as u8,
            Row::MicBoost => s.mic_boost_db = (s.mic_boost_db as i32 + step * 3)
                .clamp(0, MAX_MIC_BOOST_DB as i32) as u8,
            Row::EchoCancellation => s.echo_cancellation = !s.echo_cancellation,
            Row::AutoUpdate => s.auto_update = !s.auto_update,
        });
    }

    fn value(&self, row: Row, s: &Settings) -> String {
        let on_off = |b: bool| if b { "On" } else { "Off" }.to_string();
        match row {
            Row::Streaming => on_off(s.streaming_enabled),
            Row::Source => match &s.source_device_id {
                None => "Windows default output".into(),
                Some(id) => self
                    .devices
                    .iter()
                    .find(|d| &d.id == id)
                    .map(|d| d.name.clone())
                    .unwrap_or_else(|| "(device not available)".into()),
            },
            Row::Route => match s.route {
                OutputRoute::Auto => "Auto",
                OutputRoute::Speaker => "Speaker",
                OutputRoute::Headset => "Headset jack",
            }
            .into(),
            Row::Volume => format!("{} {}%", bar(s.volume as u32, 127), percent(s.volume, 127)),
            Row::MicBoost => format!("{} +{} dB", bar(s.mic_boost_db.into(), MAX_MIC_BOOST_DB.into()), s.mic_boost_db),
            Row::EchoCancellation => on_off(s.echo_cancellation),
            Row::AutoUpdate => on_off(s.auto_update),
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let settings = self.shared.settings();
        let status = self.shared.status.lock().clone();
        let area = frame.area();
        let fixed = 5 + ROWS.len() as u16 + 2 + 2 + 1 + 1;
        let log_height = if settings.show_log { 6 } else { 0 };
        let art_height = if area.height >= fixed + log_height + art::HEIGHT + 1 { art::HEIGHT + 1 } else { 0 };
        let [art_area, top, middle, help, log, keys, footer] = Layout::vertical([
            Constraint::Length(art_height),
            Constraint::Length(5),
            Constraint::Length(ROWS.len() as u16 + 2),
            Constraint::Length(2),
            Constraint::Min(log_height),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);

        if art_height > 0 {
            self.draw_art(frame, art_area, &status);
        }
        self.draw_status(frame, top, &status, &settings);
        self.draw_settings(frame, middle, &settings);

        frame.render_widget(
            Paragraph::new(format!(" {}", self.selected().help()))
                .style(Style::default().fg(MUTED))
                .wrap(Wrap { trim: true }),
            help,
        );

        if settings.show_log {
            let lines: Vec<Line> = self
                .shared
                .log_lines(log.height.saturating_sub(2) as usize)
                .into_iter()
                .map(|l| Line::styled(l, Style::default().fg(MUTED)))
                .collect();
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(block(" Log ")), log);
        }

        let pad_connected = status.controller.as_ref().is_some_and(|c| c.bluetooth);
        let hint = if self.pad_hints && pad_connected {
            Line::from(vec![
                key(" D-pad"), Span::raw(" select/change  "),
                key("Cross"), Span::raw(" change  "),
                key("Triangle"), Span::raw(" stream  "),
                key("Circle"), Span::raw(" tray  "),
                key("PS+Triangle"), Span::raw(" overlay"),
            ])
        } else {
            Line::from(vec![
                key(" ↑↓"), Span::raw(" select  "),
                key("←→"), Span::raw(" change  "),
                key("S"), Span::raw(" stream  "),
                key("L"), Span::raw(if settings.show_log { " hide log  " } else { " log  " }),
                key("U"), Span::raw(" update  "),
                key("Ctrl+Alt+D"), Span::raw(" overlay  "),
                key("Esc"), Span::raw(" tray  "),
                key("Q"), Span::raw(" quit"),
            ])
        }
        .style(Style::default().fg(MUTED));
        frame.render_widget(Paragraph::new(hint), keys);
        self.draw_footer(frame, footer);
    }

    fn draw_art(&self, frame: &mut Frame, area: Rect, status: &Status) {
        let controller = status.controller.as_ref().filter(|c| c.bluetooth);
        let view = art::View {
            connected: controller.is_some(),
            ds4: controller.is_some_and(|c| c.name.contains("DualShock")),
            buttons: self.shared.pad_buttons.load(Ordering::Acquire),
            speaker_active: status.streaming && !status.active_headset,
            headset_plugged: controller.is_some_and(|c| c.headphones_plugged),
        };
        frame.render_widget(Paragraph::new(art::lines(&view)).alignment(Alignment::Center), area);
    }

    fn draw_footer(&self, frame: &mut Frame, area: Rect) {
        let state = self.shared.update.lock().clone();
        let (text, color) = match state {
            UpdateState::Idle => (String::new(), MUTED),
            UpdateState::Checking => ("Checking for updates…".into(), MUTED),
            UpdateState::UpToDate => ("Up to date".into(), MUTED),
            UpdateState::Downloading(v) => (format!("Downloading v{v}…"), WARN),
            UpdateState::Ready(v) => (format!("v{v} installed - press U to restart "), GOOD),
            UpdateState::Failed(err) => (format!("Update check failed: {err}"), MUTED),
        };
        let left = Line::from(vec![
            Span::styled(" DualSound ", Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(format!("v{}", update::VERSION), Style::default().fg(MUTED)),
            Span::styled("  ·  by ", Style::default().fg(MUTED)),
            Span::styled("Northvector", Style::default().add_modifier(Modifier::BOLD)),
        ]);
        let room = area.width as usize >= left.width() + text.chars().count() + 3;
        frame.render_widget(Paragraph::new(left), area);
        if !room {
            return;
        }
        frame.render_widget(
            Paragraph::new(Line::styled(format!("{text} "), Style::default().fg(color))).alignment(Alignment::Right),
            area,
        );
    }

    fn draw_status(&self, frame: &mut Frame, area: Rect, status: &Status, settings: &Settings) {
        let dot = |color| Span::styled("● ", Style::default().fg(color));
        let controller = match &status.controller {
            None => Line::from(vec![dot(BAD), Span::raw("No controller - pair a DualSense or DualShock 4 over Bluetooth")]),
            Some(c) if !c.bluetooth => Line::from(vec![
                dot(WARN),
                Span::raw(format!("{} on USB - Windows handles its audio itself", c.name)),
            ]),
            Some(c) => Line::from(vec![
                dot(GOOD),
                Span::styled(c.name.clone(), Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(
                    if c.headphones_plugged { "  · headset plugged in" } else { "" },
                    Style::default().fg(MUTED),
                ),
            ]),
        };

        let output = if status.streaming {
            Line::from(vec![
                Span::styled("▶ ", Style::default().fg(GOOD)),
                Span::raw(status.source_name.clone().unwrap_or_default()),
                Span::styled("  →  ", Style::default().fg(MUTED)),
                Span::styled(
                    if status.active_headset { "headset jack" } else { "controller speaker" },
                    Style::default().fg(ACCENT),
                ),
            ])
        } else if settings.streaming_enabled {
            Line::styled("■ Audio: waiting for the controller", Style::default().fg(WARN))
        } else {
            Line::styled("■ Audio off", Style::default().fg(MUTED))
        };

        let error = match &status.last_error {
            _ if status.mic_available && (status.mic_enabled || status.last_error.is_none()) => {
                let message = if status.mic_message.is_empty() { "off" } else { &status.mic_message };
                Line::styled(format!("M · Mic {message}"), Style::default().fg(if status.mic_enabled { GOOD } else { MUTED }))
            }
            Some(err) => Line::styled(format!("! {err}"), Style::default().fg(BAD)),
            None => Line::default(),
        };

        frame.render_widget(
            Paragraph::new(vec![controller, output, error]).block(block(" DualSound ")),
            area,
        );
    }

    fn draw_settings(&mut self, frame: &mut Frame, area: Rect, settings: &Settings) {
        let items: Vec<ListItem> = ROWS
            .iter()
            .map(|&row| {
                let dim = matches!(row, Row::Source | Row::Route | Row::Volume) && !settings.streaming_enabled;
                let value_style = if dim { Style::default().fg(MUTED) } else { Style::default() };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{:<16}", row.label()), Style::default().fg(MUTED)),
                    Span::styled(self.value(row, settings), value_style),
                ]))
            })
            .collect();
        let list = List::new(items)
            .block(block(" Settings "))
            .highlight_style(Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
            .highlight_symbol("› ");
        frame.render_stateful_widget(list, area, &mut self.list);
    }
}

fn cycle<T: Copy + PartialEq>(all: &[T], current: T, step: i32) -> T {
    let index = all.iter().position(|v| *v == current).unwrap_or(0) as i32;
    all[(index + step.signum()).rem_euclid(all.len() as i32) as usize]
}

fn percent(value: u8, max: u8) -> u32 {
    (value as u32 * 100 + max as u32 / 2) / max as u32
}

fn bar(value: u32, max: u32) -> String {
    const WIDTH: usize = 12;
    let filled = ((value as usize * WIDTH + max as usize / 2) / max.max(1) as usize).min(WIDTH);
    format!("{}{}", "█".repeat(filled), "░".repeat(WIDTH - filled))
}

fn block(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::Rgb(0x3A, 0x3F, 0x4B)))
        .title(Span::styled(title, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)))
}

fn key(text: &str) -> Span<'_> {
    Span::styled(text, Style::default().fg(ACCENT).add_modifier(Modifier::BOLD))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::ControllerInfo;
    use ratatui::backend::TestBackend;

    fn render(width: u16, height: u16, show_log: bool) -> String {
        let shared = Arc::new(Shared::new(Settings { show_log, ..Settings::default() }));
        shared.status.lock().controller = Some(ControllerInfo {
            name: "DualSense".into(),
            bluetooth: true,
            headphones_plugged: true,
        });
        shared.pad_buttons.store(protocol::BTN_CROSS | protocol::BTN_L1, Ordering::Release);
        *shared.update.lock() = UpdateState::Ready("0.2.0".into());
        let mut app = App {
            shared,
            list: ListState::default().with_selected(Some(0)),
            devices: Vec::new(),
            devices_refreshed: Instant::now(),
            quit: false,
            pad_repeat: None,
            pad_hints: false,
        };
        let mut terminal = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn renders_at_common_sizes() {
        for (w, h, log) in [(120, 30, false), (120, 30, true), (80, 25, false), (40, 10, true)] {
            let screen = render(w, h, log);
            if std::env::var_os("SHOW_UI").is_some() {
                println!("--- {w}x{h} log={log}\n{screen}");
            }
            if w >= 80 {
                assert!(screen.contains("Northvector"));
            }
        }
    }
}
