//! Drawing byte buffers.

use std::fmt::Write;

use helix_core::Position;
use helix_view::{
    document::Mode,
    graphics::{CursorKind, Rect, Style},
    hex::{Column, HexBuffer},
    Editor, Theme, ViewId,
};
use tui::buffer::Buffer as Surface;

/// What a byte is drawn as in the text column, and the scope of its colour.
fn glyph(byte: u8) -> (char, usize) {
    match byte {
        0 => ('·', 0),
        0x21..=0x7e => (byte as char, 1),
        b' ' => (' ', 1),
        b'\t' | b'\n' | b'\r' => ('↵', 2),
        0x01..=0x1f | 0x7f => ('•', 3),
        0x80.. => ('×', 4),
    }
}

const SCOPES: [&str; 5] = [
    "comment",
    "string",
    "constant.character.escape",
    "keyword",
    "constant.numeric",
];

#[allow(clippy::too_many_arguments)]
pub fn render(
    editor: &Editor,
    hex: &HexBuffer,
    id: ViewId,
    area: Rect,
    surface: &mut Surface,
    theme: &Theme,
    is_focused: bool,
    terminal_focused: bool,
) {
    let layout = hex.layout(id, area);
    let state = hex.view(id);
    let colors = SCOPES.map(|scope| theme.get(scope));
    let offset_style = theme.get("ui.linenr");
    let offset_selected = theme.get("ui.linenr.selected");
    let selection = theme.get("ui.selection");
    let selection_primary = theme.try_get("ui.selection.primary").unwrap_or(selection);
    let cursor = theme.get("ui.cursor");
    let cursor_primary = theme.try_get("ui.cursor.primary").unwrap_or(cursor);

    let mode = editor.mode();
    let shape = editor.config().cursor_shape.from_mode(mode);
    // Other shapes are the terminal's to draw.
    let draws_primary = shape == CursorKind::Block && terminal_focused || !is_focused;
    let typing = is_focused && mode == Mode::Insert;
    let primary = state.primary();
    let area = layout.area;
    let mut offset = String::new();
    let put = |surface: &mut Surface, x: usize, y: u16, ch: char, style: Style| {
        if x < area.width as usize {
            let mut buf = [0; 4];
            surface[(area.x + x as u16, y)]
                .set_symbol(ch.encode_utf8(&mut buf))
                .set_style(style);
        }
    };

    for row in 0..area.height {
        let y = area.y + row;
        let start = (layout.top + row as usize) * layout.per_row;
        if start > hex.len() {
            break;
        }
        offset.clear();
        let _ = write!(offset, "{start:0width$x}", width = layout.offset_digits);
        let on_row = start / layout.per_row == primary.head / layout.per_row;
        let style = if on_row {
            offset_selected
        } else {
            offset_style
        };
        for (i, ch) in offset.chars().enumerate() {
            put(surface, 1 + i, y, ch, style);
        }

        let bytes = &hex.bytes()[start..(start + layout.per_row).min(hex.len())];
        for (i, &byte) in bytes.iter().enumerate() {
            let (ch, class) = glyph(byte);
            let x = layout.hex_column(i);
            for (digit, x) in [(byte >> 4, x), (byte & 15, x + 1)] {
                let digit = char::from_digit(digit as u32, 16).unwrap();
                put(surface, x, y, digit, colors[class]);
            }
            put(surface, layout.text_column(i), y, ch, colors[class]);
        }

        for &selected in state.selections_in(start..start + layout.per_row) {
            let is_primary = selected == primary;
            let style = if is_primary {
                selection_primary
            } else {
                selection
            };
            let from = selected.start().max(start) - start;
            let to = selected.last().min(start + layout.per_row - 1) - start;
            let mut fill = |x: usize, width: usize, style: Style| {
                let width = width.min((area.width as usize).saturating_sub(x));
                let rect = Rect::new(area.x + x as u16, y, width as u16, 1);
                surface.set_style(rect, style);
            };
            let x = layout.hex_column(from);
            fill(x, layout.hex_column(to) + 2 - x, style);
            let x = layout.text_column(from);
            fill(x, to + 1 - from, style);

            if !(from + start..=to + start).contains(&selected.head) {
                continue;
            }
            let i = selected.head - start;
            let style = if is_primary { cursor_primary } else { cursor };
            let (hex_x, hex_width) = match (typing, state.half_typed) {
                (false, _) => (layout.hex_column(i), 2),
                (true, half) => (layout.hex_column(i) + half as usize, 1),
            };
            if !is_primary || draws_primary {
                match state.column {
                    Column::Hex => fill(hex_x, hex_width, style),
                    Column::Text => fill(layout.text_column(i), 1, style),
                }
            }
        }
    }

    if let Some(line) = layout.inspector {
        inspect(hex, primary.head, line, surface, theme);
    }
}

/// Shows the bytes from `at` on as the numbers they could be, little endian.
fn inspect(hex: &HexBuffer, at: usize, line: Rect, surface: &mut Surface, theme: &Theme) {
    let label = theme.get("ui.linenr");
    let value = theme.get("ui.text");
    let rest = hex.bytes().get(at..).unwrap_or_default();
    let mut x = line.x + 1;
    let mut show = |name: &str, text: String| {
        let width = (name.len() + 1 + text.len()) as u16;
        if x + width <= line.right() {
            surface.set_string(x, line.y, name, label);
            surface.set_string(x + name.len() as u16 + 1, line.y, &text, value);
            x += width + 2;
        }
    };
    macro_rules! integers {
        ($($unsigned:ty, $signed:ty);*) => {$(
            if let Some(bytes) = rest.first_chunk() {
                let number = <$unsigned>::from_le_bytes(*bytes);
                let signed = number as $signed;
                let text = if signed < 0 {
                    format!("{number} ({signed})")
                } else {
                    number.to_string()
                };
                show(stringify!($unsigned), text);
            }
        )*};
    }
    integers!(u8, i8; u16, i16; u32, i32; u64, i64);
    if let Some(bytes) = rest.first_chunk() {
        show("f32", format!("{:.6e}", f32::from_le_bytes(*bytes)));
    }
    if let Some(bytes) = rest.first_chunk() {
        show("f64", format!("{:.6e}", f64::from_le_bytes(*bytes)));
    }
}

/// Where the terminal's cursor belongs.
pub fn cursor(editor: &Editor) -> Option<(Option<Position>, CursorKind)> {
    let (view, doc) = current_ref!(editor);
    let hex = doc.hex()?;
    let state = hex.view(view.id);
    let layout = hex.layout(view.id, view.area.clip_bottom(1));
    let head = state.primary().head;
    let i = head % layout.per_row;
    let col = match state.column {
        Column::Hex => layout.hex_column(i) + state.half_typed as usize,
        Column::Text => layout.text_column(i),
    };
    let row = head / layout.per_row - layout.top;
    let position = Position::new(layout.area.y as usize + row, layout.area.x as usize + col);
    let kind = editor.config().cursor_shape.from_mode(editor.mode());
    Some((Some(position), kind))
}

/// The byte buffer drawn at a cell of the screen, and what is there.
pub fn hit(editor: &Editor, x: u16, y: u16) -> Option<(helix_view::ViewId, usize, Column)> {
    editor.tree.views().find_map(|(view, _)| {
        let hex = editor.documents[&view.doc].hex()?;
        let layout = hex.layout(view.id, view.area.clip_bottom(1));
        let (at, column) = layout.hit(x, y, hex.len().saturating_sub(1))?;
        Some((view.id, at, column))
    })
}
