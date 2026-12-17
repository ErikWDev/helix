//! Editor commands on byte buffers.
//!
//! Commands are looked up by name after the keymap has resolved them, so the user's bindings,
//! counts, registers, macros and `.` work as they do on text.

use std::ops::Range as Span;

use helix_view::{
    document::Mode,
    editor::Editor,
    hex::{format_hex, parse_hex, Change, Column, HexBuffer, Layout, Selection},
    input::{KeyCode, KeyEvent},
    ViewId,
};

use super::Context;
use crate::ui::{self, PromptEvent};

/// More selections than this would cost more to keep than they could be useful.
const MAX_SELECTIONS: usize = 1_000_000;

/// Commands that don't look at the contents of the buffer.
const PASS: &[&str] = &[
    "no_op",
    "normal_mode",
    "exit_select_mode",
    "command_mode",
    "command_palette",
    "file_picker",
    "file_picker_in_current_buffer_directory",
    "file_picker_in_current_directory",
    "file_explorer",
    "file_explorer_in_current_buffer_directory",
    "file_explorer_in_current_directory",
    "buffer_picker",
    "jumplist_picker",
    "changed_file_picker",
    "workspace_symbol_picker",
    "syntax_workspace_symbol_picker",
    "lsp_or_syntax_workspace_symbol_picker",
    "workspace_diagnostics_picker",
    "last_picker",
    "global_search",
    "goto_last_accessed_file",
    "goto_last_modified_file",
    "goto_next_buffer",
    "goto_previous_buffer",
    "jump_backward",
    "jump_view_right",
    "jump_view_left",
    "jump_view_up",
    "jump_view_down",
    "swap_view_right",
    "swap_view_left",
    "swap_view_up",
    "swap_view_down",
    "transpose_view",
    "rotate_view",
    "rotate_view_reverse",
    "hsplit",
    "hsplit_new",
    "vsplit",
    "vsplit_new",
    "wclose",
    "wonly",
    "select_register",
    "copy_between_registers",
    "record_macro",
    "replay_macro",
    "suspend",
    "compile_and_run",
    "hex_toggle_insert",
];

/// Runs a command on the focused buffer if that holds bytes. Returns whether it did.
pub fn execute(name: &str, cx: &mut Context) -> bool {
    let (view, doc) = current!(cx.editor);
    let (id, area) = (view.id, view.area.clip_bottom(1));
    let margin = doc.config.load().scrolloff;
    let Some(hex) = doc.hex_mut() else {
        return false;
    };
    if PASS.contains(&name) {
        return false;
    }

    let mode = cx.editor.mode;
    let count = cx.count.map_or(1, |count| count.get());
    let layout = hex.layout(id, area);
    let per_row = layout.per_row;
    let height = layout.height();
    let len = hex.len();
    // The slot past the end is only for typing.
    let limit = if mode == Mode::Insert {
        len
    } else {
        len.saturating_sub(1)
    };
    let extend = name.starts_with("extend_") || mode == Mode::Select;
    let go = |hex: &mut HexBuffer, to: &dyn Fn(&[u8], usize) -> usize| {
        hex.map_selections(id, |bytes, s| {
            let head = to(bytes, s.head).min(limit);
            let anchor = if extend { s.anchor } else { head };
            Selection { anchor, head }
        });
    };
    let rows = |at: usize, rows: isize| {
        let to = at as isize + rows * per_row as isize;
        if to < 0 {
            at % per_row
        } else if to as usize <= limit {
            to as usize
        } else if limit / per_row > at / per_row {
            limit
        } else {
            at
        }
    };
    let count_rows = count as isize;
    let page = |hex: &mut HexBuffer, rows: isize| {
        let top = layout.top.saturating_add_signed(rows);
        hex.set_top(id, area, top);
    };

    match name {
        "move_char_left" | "extend_char_left" => go(hex, &|_, at| at.saturating_sub(count)),
        "move_char_right" | "extend_char_right" => go(hex, &|_, at| at.saturating_add(count)),
        "move_line_up" | "move_visual_line_up" | "extend_line_up" | "extend_visual_line_up" => {
            go(hex, &|_, at| rows(at, -count_rows))
        }
        "move_line_down"
        | "move_visual_line_down"
        | "extend_line_down"
        | "extend_visual_line_down" => go(hex, &|_, at| rows(at, count_rows)),
        "goto_line_start"
        | "goto_first_nonwhitespace"
        | "extend_to_line_start"
        | "extend_to_first_nonwhitespace" => go(hex, &|_, at| at - at % per_row),
        "goto_line_end"
        | "goto_line_end_newline"
        | "extend_to_line_end"
        | "extend_to_line_end_newline" => go(hex, &|_, at| at - at % per_row + per_row - 1),
        "goto_file_start" | "extend_to_file_start" | "goto_line" if cx.count.is_some() => {
            // The digits of the count are read as the offset column shows them.
            match usize::from_str_radix(&count.to_string(), 16) {
                Ok(to) => go(hex, &|_, _| to),
                Err(_) => go(hex, &|_, _| limit),
            }
        }
        "goto_file_start" | "extend_to_file_start" => go(hex, &|_, _| 0),
        "goto_file_end"
        | "extend_to_file_end"
        | "goto_last_line"
        | "extend_to_last_line"
        | "goto_line" => go(hex, &|_, _| limit),
        "goto_window_top" => go(hex, &|_, _| layout.top * per_row),
        "goto_window_center" => go(hex, &|_, _| (layout.top + height / 2) * per_row),
        "goto_window_bottom" => go(hex, &|_, _| (layout.top + height - 1) * per_row),
        "goto_next_paragraph" => go(hex, &|bytes, at| next_block(bytes, at, per_row)),
        "goto_prev_paragraph" => go(hex, &|bytes, at| prev_block(bytes, at, per_row)),

        "move_next_word_start"
        | "move_next_word_end"
        | "extend_next_word_start"
        | "extend_next_word_end" => next_word(hex, id, 4 * count, 4, extend),
        "move_next_long_word_start"
        | "move_next_long_word_end"
        | "extend_next_long_word_start"
        | "extend_next_long_word_end" => next_word(hex, id, 8 * count, 8, extend),
        "move_prev_word_start"
        | "move_prev_word_end"
        | "extend_prev_word_start"
        | "extend_prev_word_end" => prev_word(hex, id, 4 * count, 4, extend),
        "move_prev_long_word_start"
        | "move_prev_long_word_end"
        | "extend_prev_long_word_start"
        | "extend_prev_long_word_end" => prev_word(hex, id, 8 * count, 8, extend),

        "page_up"
        | "page_down"
        | "page_cursor_up"
        | "page_cursor_down"
        | "half_page_up"
        | "half_page_down"
        | "page_cursor_half_up"
        | "page_cursor_half_down" => {
            let step = if name.contains("half") {
                height / 2
            } else {
                height
            };
            let step = step.max(1) as isize * if name.ends_with("up") { -1 } else { 1 };
            page(hex, step);
            go(hex, &|_, at| rows(at, step));
        }
        "scroll_up" => scroll(hex, id, &layout, -count_rows, margin),
        "scroll_down" => scroll(hex, id, &layout, count_rows, margin),
        "align_view_top" | "align_view_center" | "align_view_middle" | "align_view_bottom" => {
            let row = hex.view(id).primary().head / per_row;
            let above = match name {
                "align_view_top" => 0,
                "align_view_bottom" => height - 1,
                _ => height / 2,
            };
            hex.set_top(id, area, row.saturating_sub(above));
        }

        "select_mode" => cx.editor.mode = Mode::Select,
        "select_all" => hex.set_selections(
            id,
            vec![Selection {
                anchor: 0,
                head: limit,
            }],
            0,
        ),
        "extend_line" | "extend_line_below" | "select_line_below" | "extend_to_line_bounds" => {
            let whole = |s: Selection| {
                let end = (s.last() - s.last() % per_row + per_row - 1).min(limit);
                s.start().is_multiple_of(per_row) && s.last() == end
            };
            hex.map_selections(id, |_, s| {
                let more = match name {
                    "extend_to_line_bounds" => 0,
                    _ if whole(s) => count,
                    _ => count - 1,
                };
                let last = s.last() - s.last() % per_row + (more + 1) * per_row - 1;
                Selection {
                    anchor: s.start() - s.start() % per_row,
                    head: last.min(limit),
                }
            })
        }
        "collapse_selection" => hex.map_selections(id, |_, s| Selection::point(s.head)),
        "flip_selections" => hex.map_selections(id, |_, s| Selection {
            anchor: s.head,
            head: s.anchor,
        }),
        "ensure_selections_forward" => hex.map_selections(id, |_, s| Selection {
            anchor: s.start(),
            head: s.last(),
        }),
        "copy_selection_on_next_line" => copy_selection(hex, id, per_row, count, true),
        "copy_selection_on_prev_line" => copy_selection(hex, id, per_row, count, false),
        "keep_primary_selection" => {
            let primary = hex.view(id).primary();
            hex.set_selections(id, vec![primary], 0);
        }
        "remove_primary_selection" => {
            let (mut selections, primary) = selections(hex, id);
            if selections.len() == 1 {
                cx.editor.set_error("no selections remaining");
                return true;
            }
            selections.remove(primary);
            hex.set_selections(id, selections, primary);
        }
        "rotate_selections_forward"
        | "rotate_selections_backward"
        | "rotate_selections_first"
        | "rotate_selections_last" => {
            let (selections, primary) = selections(hex, id);
            let n = selections.len();
            let primary = match name {
                "rotate_selections_forward" => (primary + count) % n,
                "rotate_selections_backward" => (primary + n - count % n) % n,
                "rotate_selections_first" => 0,
                _ => n - 1,
            };
            hex.set_selections(id, selections, primary);
        }
        "merge_selections" => {
            let (all, _) = selections(hex, id);
            let merged = Selection {
                anchor: all[0].start(),
                head: all[all.len() - 1].last(),
            };
            hex.set_selections(id, vec![merged], 0);
        }

        "search" => return prompt(cx, Query::Forward),
        "rsearch" => return prompt(cx, Query::Backward),
        "select_regex" => return prompt(cx, Query::Select),
        "search_next" | "extend_search_next" => return search_again(cx, true, extend),
        "search_prev" | "extend_search_prev" => return search_again(cx, false, extend),
        "search_selection" | "search_selection_detect_word_boundaries" => {
            let view = hex.view(id);
            let bytes = hex.bytes()[hex.span(view.primary())].to_vec();
            let shown = match view.column {
                Column::Text if std::str::from_utf8(&bytes).is_ok() => {
                    String::from_utf8(bytes.clone()).unwrap()
                }
                _ => format_hex(&bytes),
            };
            drop(view);
            hex.query = bytes;
            let _ = cx.editor.registers.push('/', shown.clone());
            cx.editor.set_status(format!("searching for {shown}"));
        }
        "find_next_char" | "extend_next_char" => return find_byte(cx, true, 0, extend),
        "find_till_char" | "extend_till_char" => return find_byte(cx, true, 1, extend),
        "find_prev_char" | "extend_prev_char" => return find_byte(cx, false, 0, extend),
        "till_prev_char" | "extend_till_prev_char" => return find_byte(cx, false, 1, extend),

        "jump_forward" | "smart_tab" | "insert_tab" => {
            let view = hex.view_mut(id);
            view.half_typed = false;
            view.column = match view.column {
                Column::Hex => Column::Text,
                Column::Text => Column::Hex,
            };
        }

        "insert_mode" | "insert_at_line_start" | "append_mode" | "insert_at_line_end" => {
            hex.map_selections(id, |_, s| {
                Selection::point(match name {
                    "insert_mode" => s.start(),
                    "append_mode" => s.last() + 1,
                    "insert_at_line_start" => s.head - s.head % per_row,
                    _ => s.head - s.head % per_row + per_row,
                })
            });
            hex.group();
            cx.editor.mode = Mode::Insert;
        }
        "change_selection" | "change_selection_noyank" => {
            if name == "change_selection" && !yank(cx, None) {
                return true;
            }
            let hex = focused(cx.editor).unwrap().1;
            hex.group();
            delete(hex, id);
            hex.restore_overtype = !hex.inserting;
            hex.inserting = true;
            cx.editor.mode = Mode::Insert;
        }
        "delete_selection" | "delete_selection_noyank" => {
            if name == "delete_selection" && !yank(cx, None) {
                return true;
            }
            let hex = focused(cx.editor).unwrap().1;
            delete(hex, id);
            let limit = hex.len().saturating_sub(1);
            hex.map_selections(id, |_, s| Selection::point(s.head.min(limit)));
            cx.editor.mode = Mode::Normal;
        }
        "delete_char_backward" => {
            let half = std::mem::take(&mut hex.view_mut(id).half_typed);
            if hex.inserting {
                rewrite(hex, id, Place::Start, |_, s, _| {
                    let at = s.head;
                    let start = if half { at } else { at.saturating_sub(1) };
                    (start..if half { at + 1 } else { at }, Vec::new())
                });
            } else if !half {
                go(hex, &|_, at| at.saturating_sub(1));
            }
        }
        "delete_char_forward" => rewrite(hex, id, Place::Start, |_, s, len| {
            (s.head..(s.head + 1).min(len), Vec::new())
        }),
        "commit_undo_checkpoint" => hex.checkpoint(),
        "increment" | "decrement" => {
            let by = if name == "increment" {
                count as u8
            } else {
                (count as u8).wrapping_neg()
            };
            map_bytes(hex, id, |_, byte| byte.wrapping_add(by));
        }
        "replace" => {
            read_bytes(cx, move |cx, with| {
                if let Some((id, hex)) = focused(cx.editor) {
                    map_bytes(hex, id, |i, _| with[i % with.len()]);
                    cx.editor.mode = Mode::Normal;
                }
            });
            return true;
        }
        "undo" | "redo" => {
            for _ in 0..count {
                let done = if name == "undo" {
                    hex.undo(id)
                } else {
                    hex.redo(id)
                };
                if !done {
                    let end = if name == "undo" { "oldest" } else { "newest" };
                    cx.editor.set_status(format!("Already at {end} change"));
                    break;
                }
            }
        }

        "yank" => drop(yank(cx, None)),
        "yank_to_clipboard" => drop(yank(cx, Some('+'))),
        "yank_to_primary_clipboard" => drop(yank(cx, Some('*'))),
        "yank_main_selection_to_clipboard" => {
            let (all, primary) = selections(hex, id);
            hex.set_selections(id, vec![all[primary]], 0);
            yank(cx, Some('+'));
            let hex = focused(cx.editor).unwrap().1;
            hex.set_selections(id, all, primary);
        }
        "paste_after" => paste(cx, None, Paste::After),
        "paste_before" => paste(cx, None, Paste::Before),
        "replace_with_yanked" => paste(cx, None, Paste::Over),
        "paste_clipboard_after" => paste(cx, Some('+'), Paste::After),
        "paste_clipboard_before" => paste(cx, Some('+'), Paste::Before),
        "replace_selections_with_clipboard" => paste(cx, Some('+'), Paste::Over),
        "paste_primary_clipboard_after" => paste(cx, Some('*'), Paste::After),
        "paste_primary_clipboard_before" => paste(cx, Some('*'), Paste::Before),

        _ => {
            let name = name.replace('_', " ");
            cx.editor.set_status(format!("no {name} for bytes"));
            return true;
        }
    }

    reveal(cx.editor);
    true
}

/// Types `ch` into a byte buffer. Returns whether the focused buffer is one.
pub fn insert_char(cx: &mut Context, ch: char) -> bool {
    let Some((id, hex)) = focused(cx.editor) else {
        return false;
    };
    let inserting = hex.inserting;
    let half = hex.view(id).half_typed;
    match hex.view(id).column {
        Column::Text => {
            let mut buf = [0; 4];
            let typed = ch.encode_utf8(&mut buf).as_bytes().to_vec();
            type_bytes(hex, id, |_| typed.clone());
        }
        Column::Hex if ch.is_whitespace() => {}
        Column::Hex => {
            let Some(digit) = ch.to_digit(16).map(|digit| digit as u8) else {
                cx.editor
                    .set_error("not a hex digit; tab switches to the text column");
                return true;
            };
            if half {
                let bytes = hex.bytes().to_owned_at(&selections(hex, id).0);
                rewrite(hex, id, Place::End, |i, s, _| {
                    (s.head..s.head + 1, vec![bytes[i] & 0xf0 | digit])
                });
            } else {
                let bytes = hex.bytes().to_owned_at(&selections(hex, id).0);
                rewrite(hex, id, Place::Start, |i, s, len| {
                    if inserting || s.head == len {
                        (s.head..s.head, vec![digit << 4])
                    } else {
                        (s.head..s.head + 1, vec![digit << 4 | bytes[i] & 0x0f])
                    }
                });
                hex.view_mut(id).half_typed = true;
            }
        }
    }
    reveal(cx.editor);
    true
}

/// Puts text pasted into the terminal into a byte buffer. Returns whether the focused one is.
pub fn paste_text(cx: &mut Context, text: &str) -> bool {
    let mode = cx.editor.mode;
    let Some((id, hex)) = focused(cx.editor) else {
        return false;
    };
    let bytes = read_text(text, hex.view(id).column);
    if mode == Mode::Insert {
        type_bytes(hex, id, |_| bytes.clone());
    } else {
        rewrite(hex, id, Place::Over, |_, s, _| {
            (s.start()..s.start(), bytes.clone())
        });
    }
    reveal(cx.editor);
    true
}

pub fn toggle_insert(cx: &mut Context) {
    if let Some((_, hex)) = focused(cx.editor) {
        hex.inserting = !hex.inserting;
        hex.restore_overtype = false;
        let typing = if hex.inserting {
            "typing inserts bytes"
        } else {
            "typing replaces bytes"
        };
        cx.editor.set_status(typing);
    }
}

/// Moves to an offset written in hex, or by one written with a sign.
pub fn goto_offset(editor: &mut Editor, to: &str) -> anyhow::Result<()> {
    let (sign, digits) = match to.as_bytes().first() {
        Some(b'+') => (1, &to[1..]),
        Some(b'-') => (-1, &to[1..]),
        _ => (0, to),
    };
    let digits = digits.strip_prefix("0x").unwrap_or(digits);
    let offset = usize::from_str_radix(digits, 16)
        .map_err(|_| anyhow::anyhow!("`{to}` is not a hex offset"))?;
    if let Some((id, hex)) = focused(editor) {
        let limit = hex.len().saturating_sub(1);
        let head = hex.view(id).primary().head;
        let at = match sign {
            1 => head.saturating_add(offset),
            -1 => head.saturating_sub(offset),
            _ => offset,
        };
        hex.set_selections(id, vec![Selection::point(at.min(limit))], 0);
        reveal(editor);
    }
    Ok(())
}

/// Scrolls the focused byte buffer, keeping the cursor on screen.
pub fn scroll_view(editor: &mut Editor, id: ViewId, rows: isize) {
    let view = editor.tree.get(id);
    let area = view.area.clip_bottom(1);
    let margin = editor.config().scrolloff;
    if let Some(hex) = doc_mut!(editor, &view.doc).hex_mut() {
        let layout = hex.layout(id, area);
        scroll(hex, id, &layout, rows, margin);
        hex.ensure_visible(id, area, margin);
    }
}

fn focused(editor: &mut Editor) -> Option<(ViewId, &mut HexBuffer)> {
    let (view, doc) = current!(editor);
    Some((view.id, doc.hex_mut()?))
}

fn reveal(editor: &mut Editor) {
    let margin = editor.config().scrolloff;
    let (view, doc) = current!(editor);
    if let Some(hex) = doc.hex_mut() {
        hex.ensure_visible(view.id, view.area.clip_bottom(1), margin);
    }
}

fn selections(hex: &HexBuffer, id: ViewId) -> (Vec<Selection>, usize) {
    let view = hex.view(id);
    (view.selections().to_vec(), view.primary_index())
}

trait BytesAt {
    fn to_owned_at(&self, selections: &[Selection]) -> Vec<u8>;
}

impl BytesAt for [u8] {
    /// The byte under each cursor, zero for one past the end.
    fn to_owned_at(&self, selections: &[Selection]) -> Vec<u8> {
        let at = |s: &Selection| self.get(s.head).copied().unwrap_or(0);
        selections.iter().map(at).collect()
    }
}

/// Where selections go after an edit, relative to the bytes that were put in.
#[derive(Clone, Copy)]
enum Place {
    Start,
    End,
    Over,
}

/// Replaces a span of bytes for every selection. `edit` gets the index of the selection, the
/// selection and the length of the buffer.
fn rewrite(
    hex: &mut HexBuffer,
    id: ViewId,
    place: Place,
    mut edit: impl FnMut(usize, Selection, usize) -> (Span<usize>, Vec<u8>),
) {
    let len = hex.len();
    let (all, _) = selections(hex, id);
    let mut changes: Vec<Change> = Vec::with_capacity(all.len());
    let mut after = Vec::with_capacity(all.len());
    let mut end = 0;
    let mut shift = 0isize;
    for (i, &selection) in all.iter().enumerate() {
        let (span, bytes) = edit(i, selection, len);
        let span = span.start.max(end)..span.end.max(end);
        end = span.end;
        let start = span.start.saturating_add_signed(shift);
        let last = start + bytes.len().saturating_sub(1);
        after.push(match place {
            Place::Start => Selection::point(start),
            Place::End => Selection::point(start + bytes.len()),
            Place::Over => Selection {
                anchor: start,
                head: last,
            },
        });
        shift += bytes.len() as isize - span.len() as isize;
        changes.push(Change { span, bytes });
    }
    if changes
        .iter()
        .any(|c| !c.span.is_empty() || !c.bytes.is_empty())
    {
        hex.edit(id, changes, after);
    }
}

fn type_bytes(hex: &mut HexBuffer, id: ViewId, bytes: impl Fn(usize) -> Vec<u8>) {
    let inserting = hex.inserting;
    let (all, _) = selections(hex, id);
    rewrite(hex, id, Place::End, |i, s, len| {
        let bytes = bytes(i);
        let next = all.get(i + 1).map_or(len, |next| next.head);
        let end = if inserting {
            s.head
        } else {
            (s.head + bytes.len()).min(next)
        };
        (s.head..end, bytes)
    });
}

fn map_bytes(hex: &mut HexBuffer, id: ViewId, map: impl Fn(usize, u8) -> u8) {
    let (all, primary) = selections(hex, id);
    let changes = all.iter().map(|&s| {
        let span = hex.span(s);
        let bytes = hex.bytes()[span.clone()].iter().enumerate();
        let bytes = bytes.map(|(i, &byte)| map(i, byte)).collect();
        Change { span, bytes }
    });
    let changes = changes.collect();
    hex.edit(id, changes, all.clone());
    hex.set_selections(id, all, primary);
}

fn delete(hex: &mut HexBuffer, id: ViewId) {
    rewrite(hex, id, Place::Start, |_, s, len| {
        (s.start().min(len)..(s.last() + 1).min(len), Vec::new())
    });
}

fn next_word(hex: &mut HexBuffer, id: ViewId, by: usize, size: usize, extend: bool) {
    let limit = hex.len().saturating_sub(1);
    hex.map_selections(id, |_, s| {
        let from = if (s.head + 1) % size == 0 {
            s.head + 1
        } else {
            s.head
        };
        Selection {
            anchor: if extend { s.anchor } else { from.min(limit) },
            head: (from - from % size + by - 1).min(limit),
        }
    });
}

fn prev_word(hex: &mut HexBuffer, id: ViewId, by: usize, size: usize, extend: bool) {
    hex.map_selections(id, |_, s| {
        let from = if s.head % size == 0 {
            s.head.saturating_sub(1)
        } else {
            s.head
        };
        Selection {
            anchor: if extend { s.anchor } else { from },
            head: (from - from % size + size).saturating_sub(by),
        }
    });
}

/// The start of the next run of rows that are not all zeros.
fn next_block(bytes: &[u8], at: usize, per_row: usize) -> usize {
    let zero = |row: &[u8]| row.iter().all(|&byte| byte == 0);
    let mut rows = bytes.chunks(per_row).enumerate().skip(at / per_row);
    let gap = rows.by_ref().find(|(_, row)| zero(row));
    let block = gap.and_then(|_| rows.find(|(_, row)| !zero(row)));
    block.map_or(bytes.len(), |(row, _)| row * per_row)
}

fn prev_block(bytes: &[u8], at: usize, per_row: usize) -> usize {
    let zero = |row: usize| {
        let start = row * per_row;
        let end = (start + per_row).min(bytes.len());
        bytes[start..end].iter().all(|&byte| byte == 0)
    };
    let mut row = at.saturating_sub(1) / per_row;
    while row > 0 && zero(row) {
        row -= 1;
    }
    while row > 0 && !zero(row - 1) {
        row -= 1;
    }
    row * per_row
}

fn scroll(hex: &mut HexBuffer, id: ViewId, layout: &Layout, rows: isize, margin: usize) {
    let last = hex.len() / layout.per_row;
    let top = layout.top.saturating_add_signed(rows).min(last);
    let height = layout.height();
    let margin = margin.min((height - 1) / 2);
    let (mut all, primary) = selections(hex, id);
    let head = all[primary].head;
    let row = head / layout.per_row;
    let first = if top == 0 { 0 } else { top + margin };
    let to = row.clamp(first, (top + height - 1 - margin).max(first));
    if to != row {
        let at = to * layout.per_row + head % layout.per_row;
        let limit = hex.len().saturating_sub(1);
        all[primary] = Selection::point(at.min(limit));
        hex.set_selections(id, all, primary);
    }
    let area = layout.area;
    hex.set_top(id, area, top);
}

fn copy_selection(hex: &mut HexBuffer, id: ViewId, per_row: usize, count: usize, down: bool) {
    let len = hex.len();
    let (mut all, mut primary) = selections(hex, id);
    for selection in all.clone() {
        let rows = selection.last() / per_row - selection.start() / per_row + 1;
        for i in 1..=count {
            let by = rows * per_row * i;
            let moved = if down {
                Selection {
                    anchor: selection.anchor + by,
                    head: selection.head + by,
                }
            } else if selection.start() >= by {
                Selection {
                    anchor: selection.anchor - by,
                    head: selection.head - by,
                }
            } else {
                break;
            };
            if moved.last() >= len {
                break;
            }
            primary = all.len();
            all.push(moved);
        }
    }
    hex.set_selections(id, all, primary);
}

/// Writes the selections to a register: as hex from the hex column, as text from the other.
fn yank(cx: &mut Context, register: Option<char>) -> bool {
    let default = cx.editor.config().default_yank_register;
    let register = register.or(cx.register).unwrap_or(default);
    let Some((id, hex)) = focused(cx.editor) else {
        return false;
    };
    let view = hex.view(id);
    let values: Option<Vec<String>> = view
        .selections()
        .iter()
        .map(|&s| {
            let bytes = &hex.bytes()[hex.span(s)];
            match view.column {
                Column::Hex => Some(format_hex(bytes)),
                Column::Text => std::str::from_utf8(bytes).ok().map(str::to_owned),
            }
        })
        .collect();
    let n = view.selections().len();
    drop(view);
    let Some(values) = values else {
        cx.editor
            .set_error("the selection is not text; tab switches to the hex column");
        return false;
    };
    match cx.editor.registers.write(register, values) {
        Ok(()) => {
            let s = if n == 1 { "" } else { "s" };
            cx.editor
                .set_status(format!("yanked {n} selection{s} to register {register}"));
            cx.editor.mode = Mode::Normal;
            true
        }
        Err(err) => {
            cx.editor.set_error(err.to_string());
            false
        }
    }
}

/// The bytes meant by some text: in the hex column, hex digits if it is made of them.
fn read_text(text: &str, column: Column) -> Vec<u8> {
    match column {
        Column::Hex => parse_hex(text.trim()).unwrap_or_else(|| text.as_bytes().to_vec()),
        Column::Text => text.as_bytes().to_vec(),
    }
}

#[derive(Clone, Copy)]
enum Paste {
    Before,
    After,
    Over,
}

fn paste(cx: &mut Context, register: Option<char>, how: Paste) {
    let default = cx.editor.config().default_yank_register;
    let register = register.or(cx.register).unwrap_or(default);
    let count = cx.count();
    let values: Vec<String> = match cx.editor.registers.read(register, cx.editor) {
        Some(values) => values.map(|value| value.into_owned()).collect(),
        None => return,
    };
    let Some((id, hex)) = focused(cx.editor) else {
        return;
    };
    let column = hex.view(id).column;
    let Some(last) = values.len().checked_sub(1) else {
        return;
    };
    rewrite(hex, id, Place::Over, |i, s, len| {
        let bytes = read_text(&values[i.min(last)], column).repeat(count);
        let after = (s.last() + 1).min(len);
        let span = match how {
            Paste::Before => s.start()..s.start(),
            Paste::After => after..after,
            Paste::Over => s.start()..after,
        };
        (span, bytes)
    });
    cx.editor.mode = Mode::Normal;
}

/// Reads a byte as two hex digits, or a character in the text column, and passes its bytes on.
fn read_bytes(cx: &mut Context, then: impl FnOnce(&mut Context, Vec<u8>) + 'static) {
    let Some((id, hex)) = focused(cx.editor) else {
        return;
    };
    let column = hex.view(id).column;
    let digit = |event: KeyEvent| event.char()?.to_digit(16).map(|digit| digit as u8);
    cx.on_next_key(move |cx, event| match column {
        Column::Text => {
            let ch = match event.code {
                KeyCode::Enter => Some('\n'),
                _ => event.char(),
            };
            if let Some(ch) = ch {
                then(cx, ch.to_string().into_bytes());
            }
        }
        Column::Hex => {
            let Some(high) = digit(event) else { return };
            cx.on_next_key(move |cx, event| {
                if let Some(low) = digit(event) {
                    then(cx, vec![high << 4 | low]);
                }
            });
        }
    });
}

fn find_byte(cx: &mut Context, forward: bool, short: usize, extend: bool) -> bool {
    let count = cx.count();
    read_bytes(cx, move |cx, needle| {
        let Some((id, hex)) = focused(cx.editor) else {
            return;
        };
        hex.map_selections(id, |bytes, s| {
            use helix_view::memmem;
            let mut at = s.head;
            for _ in 0..count {
                let found = if forward {
                    let from = (at + 1 + short).min(bytes.len());
                    memmem::find(&bytes[from..], &needle).map(|found| from + found - short)
                } else {
                    let to = at.saturating_sub(short);
                    memmem::rfind(&bytes[..to], &needle).map(|found| found + short)
                };
                match found {
                    Some(found) => at = found,
                    None => return s,
                }
            }
            Selection {
                anchor: if extend { s.anchor } else { s.head },
                head: at,
            }
        });
        reveal(cx.editor);
    });
    true
}

#[derive(Clone, Copy, PartialEq)]
enum Query {
    Forward,
    Backward,
    Select,
}

fn prompt(cx: &mut Context, query: Query) -> bool {
    let Some((id, hex)) = focused(cx.editor) else {
        return false;
    };
    let before = selections(hex, id);
    let column = hex.view(id).column;
    let label = match (query, column) {
        (Query::Select, Column::Hex) => "select hex or text:",
        (Query::Select, Column::Text) => "select text:",
        (_, Column::Hex) => "search hex or text:",
        (_, Column::Text) => "search text:",
    };
    let extend = cx.editor.mode == Mode::Select;
    ui::prompt(
        cx,
        label.into(),
        Some('/'),
        ui::completers::none,
        move |cx, input, event| {
            let Some((id, hex)) = focused(cx.editor) else {
                return;
            };
            hex.set_selections(id, before.0.clone(), before.1);
            let mut error = None;
            if event != PromptEvent::Abort && !input.is_empty() {
                let needle = read_text(input, column);
                let found = if query == Query::Select {
                    select_all_matches(hex, id, &needle)
                } else {
                    search(hex, id, &needle, query == Query::Forward, extend)
                };
                if let Err(message) = found {
                    error = Some(message);
                }
                if event == PromptEvent::Validate {
                    hex.query = needle;
                }
            }
            reveal(cx.editor);
            if let (Some(error), PromptEvent::Validate) = (error, event) {
                cx.editor.set_error(error);
            }
        },
    );
    true
}

fn search(
    hex: &mut HexBuffer,
    id: ViewId,
    needle: &[u8],
    forward: bool,
    extend: bool,
) -> Result<(), &'static str> {
    let (mut all, mut primary) = selections(hex, id);
    let current = all[primary];
    let from = if forward {
        current.last() + 1
    } else {
        current.start()
    };
    let start = hex.find(needle, from, forward).ok_or("not found")?;
    let found = Selection {
        anchor: start,
        head: start + needle.len() - 1,
    };
    if extend {
        primary = all.len();
        all.push(found);
    } else {
        all[primary] = found;
    }
    hex.set_selections(id, all, primary);
    Ok(())
}

fn select_all_matches(hex: &mut HexBuffer, id: ViewId, needle: &[u8]) -> Result<(), &'static str> {
    use helix_view::memmem;
    let finder = memmem::Finder::new(needle);
    let mut found = Vec::new();
    for &selection in hex.view(id).selections() {
        let span = hex.span(selection);
        for at in finder.find_iter(&hex.bytes()[span.clone()]) {
            if found.len() == MAX_SELECTIONS {
                return Err("too many matches");
            }
            found.push(Selection {
                anchor: span.start + at,
                head: span.start + at + needle.len() - 1,
            });
        }
    }
    if found.is_empty() {
        return Err("nothing selected");
    }
    hex.set_selections(id, found, 0);
    Ok(())
}

fn search_again(cx: &mut Context, forward: bool, extend: bool) -> bool {
    let count = cx.count();
    let last = cx.editor.registers.first('/', cx.editor);
    let last = last.map(|text| text.into_owned());
    let Some((id, hex)) = focused(cx.editor) else {
        return false;
    };
    if hex.query.is_empty() {
        let column = hex.view(id).column;
        hex.query = last
            .map(|text| read_text(&text, column))
            .unwrap_or_default();
    }
    let needle = hex.query.clone();
    let mut result = Ok(());
    for _ in 0..count {
        result = search(hex, id, &needle, forward, extend);
    }
    reveal(cx.editor);
    if let Err(error) = result {
        cx.editor.set_error(error);
    }
    true
}
