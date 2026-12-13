//! Text drawing of the connected controller for the top of the UI. Buttons light up while
//! they are held, the speaker grille while audio plays on the speaker and the jack while a
//! headset is plugged in. A DualShock 4 gets its light bar above the touchpad and no mute
//! button.

use crate::protocol::{self, Buttons};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub const WIDTH: u16 = 46;
pub const HEIGHT: u16 = ART.len() as u16;

const ART: [&str; 10] = [
    "    ╭──L2──╮                      ╭──R2──╮    ",
    "  ╭─┴──L1──┴──────────────────────┴──R1──┴─╮  ",
    "  │     ▲      ▫ ╭────────────╮ ▫     △    │  ",
    "  │   ◀   ▶      │            │     □   ○  │  ",
    "  │     ▼        ╰────────────╯       ×    │  ",
    "  │          ◎     ··· ◉ ···     ◎         │  ",
    "  │                    ▬                   │  ",
    "  │        ╭───────────╨──────────╮        │  ",
    "   ╲      ╱                        ╲      ╱   ",
    "    ╰────╯                          ╰────╯    ",
];

const BODY: Color = Color::Rgb(0xC9, 0xCE, 0xDA);
const OFF: Color = Color::Rgb(0x4A, 0x4F, 0x5B);
const LIT: Color = Color::Rgb(0x62, 0x7C, 0xFF);
const ON: Color = Color::Rgb(0x54, 0xD6, 0xA4);
const LIGHT_BAR: Color = Color::Rgb(0x3D, 0x8B, 0xFF);

pub struct View {
    pub connected: bool,
    pub ds4: bool,
    pub buttons: Buttons,
    pub speaker_active: bool,
    pub headset_plugged: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Empty,
    Body,
    Button(Buttons, Color),
    Touchpad,
    LightBar,
    Speaker,
    Jack,
    Mute,
}

fn part(row: usize, col: usize, ch: char, touchpad: (usize, usize), seen_stick: &mut bool, seen_small: &mut bool) -> Part {
    let half_left = col < WIDTH as usize / 2;
    let in_pad = (2..=4).contains(&row) && (touchpad.0..=touchpad.1).contains(&col);
    match ch {
        ' ' if in_pad => Part::Touchpad,
        ' ' => Part::Empty,
        _ if in_pad && row == 2 => Part::LightBar,
        _ if in_pad => Part::Touchpad,
        '▲' => Part::Button(protocol::BTN_UP, BODY),
        '▼' => Part::Button(protocol::BTN_DOWN, BODY),
        '◀' => Part::Button(protocol::BTN_LEFT, BODY),
        '▶' => Part::Button(protocol::BTN_RIGHT, BODY),
        '△' => Part::Button(protocol::BTN_TRIANGLE, Color::Rgb(0x40, 0xE0, 0xB0)),
        '□' => Part::Button(protocol::BTN_SQUARE, Color::Rgb(0xF0, 0x8A, 0xD0)),
        '○' => Part::Button(protocol::BTN_CIRCLE, Color::Rgb(0xFF, 0x6A, 0x6A)),
        '×' => Part::Button(protocol::BTN_CROSS, Color::Rgb(0x7C, 0xA8, 0xFF)),
        '◉' => Part::Button(protocol::BTN_PS, BODY),
        '▬' => Part::Mute,
        '◎' => {
            let first = !*seen_stick;
            *seen_stick = true;
            Part::Button(if first { protocol::BTN_L3 } else { protocol::BTN_R3 }, BODY)
        }
        '▫' => {
            let first = !*seen_small;
            *seen_small = true;
            Part::Button(if first { protocol::BTN_CREATE } else { protocol::BTN_OPTIONS }, BODY)
        }
        '·' => Part::Speaker,
        '╨' => Part::Jack,
        'L' | 'R' | '1' | '2' => {
            let bit = match (row, half_left) {
                (0, true) => protocol::BTN_L2,
                (0, false) => protocol::BTN_R2,
                (_, true) => protocol::BTN_L1,
                (_, false) => protocol::BTN_R1,
            };
            Part::Button(bit, OFF)
        }
        _ => Part::Body,
    }
}

fn style(part: Part, view: &View) -> Style {
    let body = Style::default().fg(if view.connected { BODY } else { OFF });
    let pressed = Style::default().fg(Color::Black).bg(LIT).add_modifier(Modifier::BOLD);
    if !view.connected {
        return body;
    }
    match part {
        Part::Empty | Part::Body => body,
        Part::Button(bit, _) if view.buttons & bit != 0 => pressed,
        Part::Button(_, color) => Style::default().fg(if color == OFF { Color::Rgb(0x8A, 0x8F, 0x98) } else { color }),
        Part::Touchpad if view.buttons & protocol::BTN_TOUCHPAD != 0 => body.bg(Color::Rgb(0x2A, 0x33, 0x50)),
        Part::Touchpad => body,
        Part::LightBar if view.ds4 => Style::default().fg(LIGHT_BAR).add_modifier(Modifier::BOLD),
        Part::LightBar => body,
        Part::Speaker if view.speaker_active => Style::default().fg(ON).add_modifier(Modifier::BOLD),
        Part::Speaker => Style::default().fg(OFF),
        Part::Jack if view.headset_plugged => Style::default().fg(ON).add_modifier(Modifier::BOLD),
        Part::Jack => body,
        Part::Mute if view.buttons & protocol::BTN_MUTE != 0 => pressed,
        Part::Mute => Style::default().fg(Color::Rgb(0xFF, 0x8A, 0x5C)),
    }
}

pub fn lines(view: &View) -> Vec<Line<'static>> {
    let top: Vec<char> = ART[2].chars().collect();
    let touchpad = (
        top.iter().position(|&c| c == '╭').unwrap_or(0),
        top.iter().position(|&c| c == '╮').unwrap_or(0),
    );
    let (mut seen_stick, mut seen_small) = (false, false);
    ART.iter()
        .enumerate()
        .map(|(row, text)| {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut run = String::new();
            let mut run_style = Style::default();
            for (col, ch) in text.chars().enumerate() {
                let p = part(row, col, ch, touchpad, &mut seen_stick, &mut seen_small);
                let (ch, p) = match p {
                    Part::Mute if view.ds4 => (' ', Part::Empty),
                    Part::LightBar if view.ds4 && ch == '─' => ('━', p),
                    _ => (ch, p),
                };
                let s = style(p, view);
                if s != run_style && !run.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut run), run_style));
                }
                run_style = s;
                run.push(ch);
            }
            if !run.is_empty() {
                spans.push(Span::styled(run, run_style));
            }
            Line::from(spans)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_have_equal_width() {
        for (i, row) in ART.iter().enumerate() {
            assert_eq!(row.chars().count(), WIDTH as usize, "row {i}");
        }
    }

    #[test]
    fn every_button_is_drawn() {
        let view = View { connected: true, ds4: false, buttons: 0, speaker_active: false, headset_plugged: false };
        let _ = lines(&view);
        let top: Vec<char> = ART[2].chars().collect();
        let touchpad = (
            top.iter().position(|&c| c == '╭').unwrap(),
            top.iter().position(|&c| c == '╮').unwrap(),
        );
        let (mut a, mut b) = (false, false);
        let mut found: Buttons = 0;
        for (row, text) in ART.iter().enumerate() {
            for (col, ch) in text.chars().enumerate() {
                if let Part::Button(bit, _) = part(row, col, ch, touchpad, &mut a, &mut b) {
                    found |= bit;
                }
            }
        }
        let wanted = protocol::BTN_UP | protocol::BTN_DOWN | protocol::BTN_LEFT | protocol::BTN_RIGHT
            | protocol::BTN_TRIANGLE | protocol::BTN_SQUARE | protocol::BTN_CIRCLE | protocol::BTN_CROSS
            | protocol::BTN_L1 | protocol::BTN_L2 | protocol::BTN_R1 | protocol::BTN_R2
            | protocol::BTN_L3 | protocol::BTN_R3 | protocol::BTN_PS | protocol::BTN_CREATE | protocol::BTN_OPTIONS;
        assert_eq!(found, wanted);
    }
}
