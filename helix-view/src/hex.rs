//! Byte buffers: what a file that is not text opens as.
//!
//! The bytes are the buffer. Offsets and the two columns exist only while a frame is drawn, for
//! the rows on screen, so opening costs one read of the file whatever its size.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read as _},
    ops::Range as Span,
};

#[cfg(unix)]
use std::ptr::NonNull;

use crate::{graphics::Rect, ViewId};

/// Where the bytes of a buffer live.
///
/// Files are mapped private and writable: reading touches only the pages that get drawn, and
/// writing copies only the pages that get written, so neither costs anything like the size of the
/// file. Changed bytes reach the file only when it is saved. Bytes that change length are copied
/// into a `Vec`, once.
#[derive(Debug)]
pub enum Bytes {
    Owned(Vec<u8>),
    #[cfg(unix)]
    Mapped(Mapping),
}

impl Default for Bytes {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Owned(bytes)
    }
}

impl Bytes {
    /// Maps a file, or reads it when it cannot be mapped.
    pub fn map(mut file: File) -> io::Result<Self> {
        #[cfg(unix)]
        if let Ok(mapping) = Mapping::new(&file, file.metadata()?.len() as usize) {
            return Ok(Self::Mapped(mapping));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Self::Owned(bytes))
    }

    fn slice(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            #[cfg(unix)]
            Self::Mapped(mapping) => mapping.slice(),
        }
    }

    fn slice_mut(&mut self) -> &mut [u8] {
        match self {
            Self::Owned(bytes) => bytes,
            #[cfg(unix)]
            Self::Mapped(mapping) => mapping.slice_mut(),
        }
    }

    /// The bytes in a `Vec`, which is what changing their length needs. A mapping is copied.
    fn owned(&mut self) -> &mut Vec<u8> {
        if let Self::Owned(bytes) = self {
            return bytes;
        }
        *self = Self::Owned(self.slice().to_vec());
        match self {
            Self::Owned(bytes) => bytes,
            #[cfg(unix)]
            Self::Mapped(_) => unreachable!(),
        }
    }
}

/// A private copy-on-write mapping of a file.
#[cfg(unix)]
#[derive(Debug)]
pub struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

#[cfg(unix)]
impl Mapping {
    fn new(file: &File, len: usize) -> io::Result<Self> {
        use std::os::unix::io::AsRawFd;
        // Mapping a file open for reading is enough for a private mapping, which never writes to
        // the file.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(addr as *mut u8).ok_or_else(|| io::Error::other("null mapping"))?;
        Ok(Self { ptr, len })
    }

    fn slice(&self) -> &[u8] {
        // The mapping of the file covers exactly `len` readable bytes and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    fn slice_mut(&mut self) -> &mut [u8] {
        // Writing to a private mapping reaches only this process's own copy of the pages.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

#[cfg(unix)]
impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.len);
        }
    }
}

// A private mapping belongs to whoever holds it and nothing else can write to it.
#[cfg(unix)]
unsafe impl Send for Mapping {}
#[cfg(unix)]
unsafe impl Sync for Mapping {}

/// Bytes of a file looked at to decide whether it is text.
pub const DETECT_BYTES: usize = 8 * 1024;

/// Whether the start of a file says it is not text.
pub fn is_binary(head: &[u8]) -> bool {
    const BYTE_ORDER_MARKS: &[&[u8]] = &[
        &[0xEF, 0xBB, 0xBF],
        &[0x00, 0x00, 0xFE, 0xFF],
        &[0xFF, 0xFE],
        &[0xFE, 0xFF],
    ];
    if BYTE_ORDER_MARKS.iter().any(|bom| head.starts_with(bom)) {
        return false;
    }
    if head.contains(&0) || head.starts_with(b"%PDF") || head.starts_with(b"\x89PNG") {
        return true;
    }
    // Text in a legacy encoding is not UTF-8 either, but unlike compressed or encrypted data it
    // has next to no control characters.
    let invalid = std::str::from_utf8(head).is_err_and(|err| err.error_len().is_some());
    let control = |byte: &&u8| **byte < 0x20 && !matches!(**byte, 0x07..=0x0d | 0x1b);
    invalid && head.iter().filter(control).count() > head.len() / 32
}

/// Parses pairs of hex digits: `7f454c46`, `7f 45 4c 46` or `0x7f, 0x45`.
pub fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    for word in text.split(|c: char| c.is_whitespace() || c == ',') {
        let digits = word.strip_prefix("0x").unwrap_or(word).as_bytes();
        if digits.len() % 2 != 0 {
            return None;
        }
        for pair in digits.chunks(2) {
            let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
            bytes.push(digit(pair[0])? << 4 | digit(pair[1])?);
        }
    }
    (!bytes.is_empty()).then_some(bytes)
}

pub fn format_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, byte) in bytes.iter().enumerate() {
        let _ = write!(out, "{}{byte:02x}", if i == 0 { "" } else { " " });
    }
    out
}

/// The column keys are typed into, which also decides how queries and registers are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Column {
    #[default]
    Hex,
    Text,
}

/// A selection of bytes. The cursor is on `head`, and both ends are part of the selection. An end
/// equal to the length of the buffer is the empty slot after the last byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn point(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }

    pub fn last(&self) -> usize {
        self.anchor.max(self.head)
    }

    pub fn contains(&self, at: usize) -> bool {
        (self.start()..=self.last()).contains(&at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexView {
    /// Sorted and disjoint, never empty.
    selections: Vec<Selection>,
    primary: usize,
    /// Offset of the first byte on screen, rounded down to a row when drawn.
    top: usize,
    pub column: Column,
    /// The high digit of the byte under each cursor was typed and the low one is next.
    pub half_typed: bool,
}

impl Default for HexView {
    fn default() -> Self {
        Self {
            selections: vec![Selection::point(0)],
            primary: 0,
            top: 0,
            column: Column::default(),
            half_typed: false,
        }
    }
}

impl HexView {
    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn primary(&self) -> Selection {
        self.selections[self.primary]
    }

    /// The selections that touch `span`.
    pub fn selections_in(&self, span: Span<usize>) -> &[Selection] {
        let from = self.selections.partition_point(|s| s.last() < span.start);
        let to = self.selections.partition_point(|s| s.start() < span.end);
        &self.selections[from..to.max(from)]
    }
}

/// Replaces the bytes in `span` with `bytes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub span: Span<usize>,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
struct Revision {
    id: usize,
    /// Sets of changes to apply last to first, to move to the other side of this revision.
    steps: Vec<Vec<Change>>,
    before: (Vec<Selection>, usize),
    after: (Vec<Selection>, usize),
}

#[derive(Debug, Default)]
pub struct HexBuffer {
    bytes: Bytes,
    views: HashMap<ViewId, HexView>,
    last_view: ViewId,
    undo: Vec<Revision>,
    redo: Vec<Revision>,
    next_id: usize,
    saved: usize,
    /// Edits join the latest revision until [`HexBuffer::commit`].
    grouping: bool,
    group_started: bool,
    /// Typing inserts bytes instead of replacing the ones under the cursor.
    pub inserting: bool,
    /// Inserting was asked for by the command that started this insert, not by the user's toggle.
    pub restore_overtype: bool,
    pub query: Vec<u8>,
}

impl HexBuffer {
    pub fn new(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            ..Self::default()
        }
    }

    pub fn bytes(&self) -> &[u8] {
        self.bytes.slice()
    }

    pub fn len(&self) -> usize {
        self.bytes().len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes().is_empty()
    }

    pub fn revision(&self) -> usize {
        self.undo.last().map_or(0, |revision| revision.id)
    }

    pub fn is_modified(&self) -> bool {
        self.revision() != self.saved
    }

    pub fn set_saved(&mut self, revision: usize) {
        self.saved = revision;
    }

    /// Replaces the contents with what is on disk, forgetting the history.
    pub fn reload(&mut self, bytes: Bytes) {
        self.bytes = bytes;
        self.undo.clear();
        self.redo.clear();
        self.saved = 0;
        self.commit();
        let len = self.bytes().len();
        for view in self.views.values_mut() {
            clamp(view, len);
        }
    }

    pub fn view(&self, id: ViewId) -> HexViewRef<'_> {
        match self
            .views
            .get(&id)
            .or_else(|| self.views.get(&self.last_view))
        {
            Some(view) => HexViewRef::Borrowed(view),
            None => HexViewRef::Owned(HexView::default()),
        }
    }

    /// The state of view `id`, which starts as a copy of the view used last, as splits do.
    pub fn view_mut(&mut self, id: ViewId) -> &mut HexView {
        if !self.views.contains_key(&id) {
            let view = self.view(id).clone();
            self.views.insert(id, view);
        }
        self.last_view = id;
        self.views.get_mut(&id).unwrap()
    }

    /// Forgets a closed view, unless it is the one a later view would start from.
    pub fn remove_view(&mut self, id: ViewId) {
        if id != self.last_view {
            self.views.remove(&id);
        }
    }

    pub fn set_selections(&mut self, id: ViewId, selections: Vec<Selection>, primary: usize) {
        let len = self.bytes().len();
        let view = self.view_mut(id);
        view.selections = selections;
        view.primary = primary;
        view.half_typed = false;
        clamp(view, len);
    }

    /// Moves every selection of a view.
    pub fn map_selections(&mut self, id: ViewId, map: impl Fn(&[u8], Selection) -> Selection) {
        let view = self.view(id).clone();
        let moved = view.selections.iter().map(|&s| map(self.bytes(), s));
        self.set_selections(id, moved.collect(), view.primary);
    }

    /// The bytes of a selection, without the slot past the end.
    pub fn span(&self, selection: Selection) -> Span<usize> {
        let end = (selection.last() + 1).min(self.bytes().len());
        selection.start().min(end)..end
    }

    /// Applies `changes`, which must be sorted and disjoint. `after` places the selections of the
    /// editing view; positions are mapped through the changes everywhere else.
    pub fn edit(&mut self, id: ViewId, changes: Vec<Change>, after: Vec<Selection>) {
        if changes.is_empty() {
            return;
        }
        let view = self.view(id).clone();
        let before = (view.selections, view.primary);
        let inverse = self.apply(&changes);
        self.redo.clear();
        if !(self.grouping && self.group_started) {
            self.next_id += 1;
            self.undo.push(Revision {
                id: self.next_id,
                steps: Vec::new(),
                before,
                after: (Vec::new(), 0),
            });
            self.group_started = true;
        }
        self.set_selections(id, after, view.primary);
        let view = self.view(id);
        let after = (view.selections.clone(), view.primary);
        let revision = self.undo.last_mut().unwrap();
        revision.steps.push(inverse);
        revision.after = after;
    }

    /// Makes the edits that follow one step to undo, until [`HexBuffer::commit`].
    pub fn group(&mut self) {
        self.grouping = true;
        self.group_started = false;
    }

    /// Starts a new step to undo without leaving the group.
    pub fn checkpoint(&mut self) {
        self.group_started = false;
    }

    pub fn commit(&mut self) {
        self.grouping = false;
        self.group_started = false;
        if std::mem::take(&mut self.restore_overtype) {
            self.inserting = false;
        }
        for view in self.views.values_mut() {
            view.half_typed = false;
        }
    }

    pub fn undo(&mut self, id: ViewId) -> bool {
        self.travel(id, true)
    }

    pub fn redo(&mut self, id: ViewId) -> bool {
        self.travel(id, false)
    }

    fn travel(&mut self, id: ViewId, back: bool) -> bool {
        let from = if back { &mut self.undo } else { &mut self.redo };
        let Some(mut revision) = from.pop() else {
            return false;
        };
        let steps = std::mem::take(&mut revision.steps);
        revision.steps = steps.iter().rev().map(|step| self.apply(step)).collect();
        let (selections, primary) = if back {
            revision.before.clone()
        } else {
            revision.after.clone()
        };
        self.set_selections(id, selections, primary);
        if back {
            self.redo.push(revision);
        } else {
            self.undo.push(revision);
        }
        true
    }

    /// Splices `changes` in and returns the changes that take them out again.
    fn apply(&mut self, changes: &[Change]) -> Vec<Change> {
        let mut shift = 0isize;
        let inverse: Vec<Change> = changes
            .iter()
            .map(|change| {
                let start = change.span.start.wrapping_add_signed(shift);
                shift += change.bytes.len() as isize - change.span.len() as isize;
                Change {
                    span: start..start + change.bytes.len(),
                    bytes: self.bytes()[change.span.clone()].to_vec(),
                }
            })
            .collect();

        if changes.iter().all(|c| c.bytes.len() == c.span.len()) {
            let bytes = self.bytes.slice_mut();
            for change in changes {
                bytes[change.span.clone()].copy_from_slice(&change.bytes);
            }
        } else if let [change] = changes {
            self.bytes
                .owned()
                .splice(change.span.clone(), change.bytes.iter().copied());
        } else {
            let current = self.bytes.slice();
            let mut bytes = Vec::with_capacity(current.len().wrapping_add_signed(shift));
            let mut at = 0;
            for change in changes {
                bytes.extend_from_slice(&current[at..change.span.start]);
                bytes.extend_from_slice(&change.bytes);
                at = change.span.end;
            }
            bytes.extend_from_slice(&current[at..]);
            self.bytes = Bytes::Owned(bytes);
        }

        let map = |at: usize| {
            let next = changes.partition_point(|change| change.span.start <= at);
            let Some(i) = next.checked_sub(1) else {
                return at;
            };
            let (old, new) = (&changes[i].span, &inverse[i].span);
            if at < old.end {
                new.start + (at - old.start).min(new.len())
            } else {
                new.end + (at - old.end)
            }
        };
        let len = self.bytes().len();
        for view in self.views.values_mut() {
            for selection in &mut view.selections {
                selection.anchor = map(selection.anchor);
                selection.head = map(selection.head);
            }
            view.top = map(view.top);
            clamp(view, len);
        }
        inverse
    }

    pub fn layout(&self, id: ViewId, area: Rect) -> Layout {
        let mut layout = Layout::new(self.bytes().len(), area);
        let view = self.view(id);
        layout.top = view.top / layout.per_row;
        layout.scroll_to(view.primary().head / layout.per_row, 0);
        layout
    }

    /// Scrolls so that the primary cursor is at least `margin` rows from the edges.
    pub fn ensure_visible(&mut self, id: ViewId, area: Rect, margin: usize) {
        let mut layout = self.layout(id, area);
        layout.scroll_to(self.view(id).primary().head / layout.per_row, margin);
        self.view_mut(id).top = layout.top * layout.per_row;
    }

    /// Puts `row` at the top of the view, as far as there are rows below it.
    pub fn set_top(&mut self, id: ViewId, area: Rect, row: usize) {
        let layout = self.layout(id, area);
        let last = self.bytes().len() / layout.per_row;
        self.view_mut(id).top = row.min(last) * layout.per_row;
    }

    /// The next place `needle` occurs from `from` on, or last occurs before it, wrapping around.
    pub fn find(&self, needle: &[u8], from: usize, forward: bool) -> Option<usize> {
        use memchr::memmem;
        if needle.is_empty() {
            return None;
        }
        let bytes = self.bytes();
        let from = from.min(bytes.len());
        if forward {
            memmem::find(&bytes[from..], needle)
                .map(|at| at + from)
                .or_else(|| memmem::find(bytes, needle))
        } else {
            let before = (from + needle.len() - 1).min(bytes.len());
            memmem::rfind(&bytes[..before], needle).or_else(|| memmem::rfind(bytes, needle))
        }
    }
}

pub enum HexViewRef<'a> {
    Borrowed(&'a HexView),
    Owned(HexView),
}

impl std::ops::Deref for HexViewRef<'_> {
    type Target = HexView;

    fn deref(&self) -> &HexView {
        match self {
            Self::Borrowed(view) => view,
            Self::Owned(view) => view,
        }
    }
}

/// Restores what [`HexView`] promises about its selections.
fn clamp(view: &mut HexView, len: usize) {
    view.top = view.top.min(len);
    for selection in &mut view.selections {
        selection.anchor = selection.anchor.min(len);
        selection.head = selection.head.min(len);
    }
    if view.selections.is_empty() {
        view.selections.push(Selection::point(0));
    }
    view.primary = view.primary.min(view.selections.len() - 1);
    let ordered = |pair: &[Selection]| pair[0].last() < pair[1].start();
    if view.selections.windows(2).all(ordered) {
        return;
    }
    let primary = view.primary();
    view.selections.sort_unstable_by_key(Selection::start);
    view.selections.dedup_by(|next, kept| {
        let overlap = next.start() <= kept.last();
        if overlap {
            let (start, last) = (kept.start(), kept.last().max(next.last()));
            *kept = if kept.head < kept.anchor {
                Selection {
                    anchor: last,
                    head: start,
                }
            } else {
                Selection {
                    anchor: start,
                    head: last,
                }
            };
        }
        overlap
    });
    let at = view.selections.partition_point(|s| s.last() < primary.head);
    view.primary = at.min(view.selections.len() - 1);
}

/// Where things are in a hex view of some size.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    /// The rows of bytes.
    pub area: Rect,
    /// The line that shows the value under the cursor, when there is room for it.
    pub inspector: Option<Rect>,
    pub per_row: usize,
    /// The first row on screen.
    pub top: usize,
    pub offset_digits: usize,
}

impl Layout {
    fn new(len: usize, area: Rect) -> Self {
        let digits = (usize::BITS - len.leading_zeros()).div_ceil(4) as usize;
        let mut layout = Self {
            area,
            inspector: None,
            per_row: 16,
            top: 0,
            offset_digits: digits.max(8),
        };
        while layout.per_row > 1 && layout.width() > area.width as usize {
            layout.per_row /= 2;
        }
        if area.height > 6 {
            layout.area.height -= 1;
            let y = layout.area.bottom();
            layout.inspector = Some(Rect::new(area.x, y, area.width, 1));
        }
        layout
    }

    fn width(&self) -> usize {
        self.text_column(self.per_row - 1) + 1
    }

    pub fn height(&self) -> usize {
        (self.area.height as usize).max(1)
    }

    /// The cell of the first digit of byte `i` of a row, from the left edge.
    pub fn hex_column(&self, i: usize) -> usize {
        1 + self.offset_digits + 2 + i * 3 + i / 8
    }

    pub fn text_column(&self, i: usize) -> usize {
        self.hex_column(self.per_row - 1) + 4 + i
    }

    fn scroll_to(&mut self, row: usize, margin: usize) {
        let height = self.height();
        let margin = margin.min((height - 1) / 2);
        self.top = self
            .top
            .min(row.saturating_sub(margin))
            .max((row + margin + 1).saturating_sub(height));
    }

    /// The byte drawn at a cell of the screen, and the column it is drawn in.
    pub fn hit(&self, x: u16, y: u16, len: usize) -> Option<(usize, Column)> {
        let row = y
            .checked_sub(self.area.y)
            .filter(|&r| r < self.area.height)?;
        let x = x
            .checked_sub(self.area.x)
            .filter(|&x| x < self.area.width)? as usize;
        let (column, i) = if x >= self.text_column(0) {
            (Column::Text, x - self.text_column(0))
        } else {
            let past = |i: &usize| self.hex_column(*i) <= x;
            (Column::Hex, (1..self.per_row).take_while(past).count())
        };
        let at = (self.top + row as usize) * self.per_row + i.min(self.per_row - 1);
        Some((at.min(len), column))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(span: Span<usize>, bytes: &[u8]) -> Change {
        Change {
            span,
            bytes: bytes.to_vec(),
        }
    }

    fn view() -> ViewId {
        ViewId::default()
    }

    #[test]
    fn detects_text_and_binary() {
        assert!(!is_binary(b""));
        assert!(!is_binary(b"plain text\nsecond line"));
        assert!(is_binary(b"text\0with nul"));
        assert!(is_binary(b"%PDF-1.7 ..."));
        assert!(!is_binary(b"\xFF\xFEt\0e\0x\0t\0"));
        assert!(!is_binary("sm\u{f6}rg\u{e5}s".as_bytes()));
        // Latin-1, which other code detects and decodes.
        assert!(!is_binary(b"sm\xf6rg\xe5s \xe4r gott\n"));
        // A character cut off by the end of the sample.
        assert!(!is_binary(b"text \xE2"));
        let noise: Vec<u8> = (1..=255).collect();
        assert!(is_binary(&noise));
    }

    #[test]
    fn parses_hex() {
        assert_eq!(parse_hex("7f454c46"), Some(vec![0x7f, 0x45, 0x4c, 0x46]));
        assert_eq!(parse_hex("0x7f, 0x45"), Some(vec![0x7f, 0x45]));
        assert_eq!(parse_hex(&format_hex(&[0, 255])), Some(vec![0, 255]));
        assert_eq!(parse_hex("7f4"), None);
        assert_eq!(parse_hex("ELF "), None);
        assert_eq!(parse_hex(""), None);
    }

    #[test]
    fn random_edits_match_a_model_and_undo() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..200 {
            let original: Vec<u8> = (0..random(60)).map(|_| random(256) as u8).collect();
            let mut buffer = HexBuffer::new(original.clone());
            let mut states = vec![original];
            for _ in 0..12 {
                let mut changes = Vec::new();
                let mut at = 0;
                let mut model = Vec::new();
                let old = states.last().unwrap().clone();
                for _ in 0..1 + random(4) {
                    let start = at + random(old.len() - at + 1);
                    let end = start + random((old.len() - start).min(5) + 1);
                    let bytes: Vec<u8> = (0..random(4)).map(|_| random(256) as u8).collect();
                    model.extend_from_slice(&old[at..start]);
                    model.extend_from_slice(&bytes);
                    changes.push(change(start..end, &bytes));
                    at = end;
                }
                model.extend_from_slice(&old[at..]);
                buffer.edit(view(), changes, vec![Selection::point(0)]);
                assert_eq!(buffer.bytes(), model);
                states.push(model);
            }
            for state in states.iter().rev().skip(1) {
                assert!(buffer.undo(view()));
                assert_eq!(buffer.bytes(), state);
            }
            assert!(!buffer.undo(view()) && !buffer.is_modified());
            for state in &states[1..] {
                assert!(buffer.redo(view()));
                assert_eq!(buffer.bytes(), state);
            }
        }
    }

    #[test]
    fn mapped_files_are_copied_on_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blob");
        let bytes: Vec<u8> = (0..=255u8).cycle().take(1 << 20).collect();
        std::fs::write(&path, &bytes).unwrap();

        let file = File::open(&path).unwrap();
        let mut buffer = HexBuffer::new(Bytes::map(file).unwrap());
        assert_eq!(buffer.bytes(), bytes);
        buffer.edit(view(), vec![change(10..12, b"\0\0")], vec![Selection::point(12)]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        // Changing the length moves the bytes out of the mapping, and undoing goes back.
        buffer.edit(view(), vec![change(0..0, b"xy")], vec![Selection::point(2)]);
        assert_eq!(&buffer.bytes()[..4], [b'x', b'y', 0, 1]);
        assert!(buffer.undo(view()) && buffer.undo(view()));
        assert_eq!(buffer.bytes(), bytes);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_files_are_mapped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blob");
        std::fs::write(&path, b"\0\0\0\0").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let mut bytes = Bytes::map(File::open(&path).unwrap()).unwrap();
        bytes.slice_mut()[1] = 7;
        assert_eq!(bytes.slice(), [0, 7, 0, 0]);
        assert_eq!(std::fs::read(&path).unwrap(), [0, 0, 0, 0]);
    }

    #[test]
    fn grouped_edits_undo_together() {
        let mut buffer = HexBuffer::new(b"abc".to_vec());
        buffer.group();
        buffer.edit(view(), vec![change(0..1, b"x")], vec![Selection::point(1)]);
        buffer.edit(view(), vec![change(1..1, b"yz")], vec![Selection::point(3)]);
        buffer.commit();
        assert_eq!(buffer.bytes(), b"xyzbc");
        let saved = buffer.revision();
        buffer.set_saved(saved);
        assert!(!buffer.is_modified());
        buffer.undo(view());
        assert_eq!(buffer.bytes(), b"abc");
        assert!(buffer.is_modified());
        buffer.redo(view());
        assert!(!buffer.is_modified());
    }

    #[test]
    fn selections_stay_sorted_and_merge() {
        let mut buffer = HexBuffer::new(vec![0; 100]);
        let selection = |anchor, head| Selection { anchor, head };
        let selections = vec![selection(50, 60), selection(5, 1), selection(4, 9)];
        buffer.set_selections(view(), selections, 0);
        let state = buffer.view(view());
        assert_eq!(state.selections(), [selection(9, 1), selection(50, 60)]);
        assert_eq!(state.primary(), selection(50, 60));
        assert_eq!(state.selections_in(9..50).len(), 1);
        assert_eq!(state.selections_in(10..50).len(), 0);
    }

    #[test]
    fn finds_in_both_directions_and_wraps() {
        let buffer = HexBuffer::new(b"ab..ab..ab".to_vec());
        assert_eq!(buffer.find(b"ab", 1, true), Some(4));
        assert_eq!(buffer.find(b"ab", 9, true), Some(0));
        assert_eq!(buffer.find(b"ab", 8, false), Some(4));
        assert_eq!(buffer.find(b"ab", 0, false), Some(8));
        assert_eq!(buffer.find(b"zz", 0, true), None);
    }

    #[test]
    fn layout_maps_cells_back_to_bytes() {
        for width in [20, 40, 80, 200] {
            let area = Rect::new(3, 2, width, 10);
            let buffer = HexBuffer::new(vec![0; 64]);
            let layout = buffer.layout(view(), area);
            assert!(layout.width() <= width as usize);
            for i in 0..layout.per_row {
                let y = area.y + 1;
                let at = layout.per_row + i;
                let x = area.x + layout.hex_column(i) as u16;
                assert_eq!(layout.hit(x, y, 64), Some((at, Column::Hex)));
                assert_eq!(layout.hit(x + 1, y, 64), Some((at, Column::Hex)));
                let x = area.x + layout.text_column(i) as u16;
                assert_eq!(layout.hit(x, y, 64), Some((at, Column::Text)));
            }
        }
    }
}
