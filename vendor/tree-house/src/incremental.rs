//! What an update has to recompute after an edit.
//!
//! A query match is a set of nodes rooted at the node its pattern starts at, and a pattern is a
//! fixed number of levels deep. A change to the tree can only alter matches rooted within that
//! many levels above it (plus one level for anchors and fields, which depend on siblings and
//! parents), so re-running a query over the outermost such ancestor finds every match the change
//! can have created or destroyed. [`Reach`] works out those depths from the query source, per root
//! kind, so the ancestor can be found by walking up from the change.

use hashbrown::HashMap;
use tree_sitter::{Grammar, InputEdit, Node};

use crate::Range;

/// The levels between a change and the furthest pattern root it can affect, beyond the depth of
/// the pattern itself: one for the parent whose children (anchors, negated fields) changed and one
/// for a change reported below the node it actually alters.
const MARGIN: u32 = 2;

#[derive(Debug, Default, Clone)]
pub(crate) struct Reach {
    /// The depth of the deepest pattern whose root can be a node of any kind.
    any: u32,
    /// The depth of the deepest pattern rooted at each node kind.
    kinds: HashMap<Box<str>, u32>,
    max: u32,
}

impl Reach {
    pub(crate) fn new(source: &str, grammar: Grammar) -> Reach {
        let mut reach = Reach::default();
        for pattern in parse(source).iter().filter(|sx| sx.is_node()) {
            let depth = pattern.depth() + MARGIN;
            let mut roots = Vec::new();
            if pattern.roots(grammar, &mut roots) {
                reach.any = reach.any.max(depth);
            } else {
                for root in roots {
                    let entry = reach.kinds.entry(root.into()).or_default();
                    *entry = (*entry).max(depth);
                }
            }
            reach.max = reach.max.max(depth);
        }
        reach
    }

    /// Whether any pattern of this query can match somewhere in `tree`. A pattern rooted at a
    /// node kind that does not occur in the tree cannot match, and neither can one rooted at a
    /// kind the grammar does not know; `any` patterns can match anywhere.
    pub(crate) fn may_match_in(&self, grammar: Grammar, tree: &tree_sitter::Tree) -> bool {
        if self.any > 0 {
            return true;
        }
        if self.kinds.is_empty() {
            return false;
        }
        let mut symbols = Vec::with_capacity(self.kinds.len());
        for kind in self.kinds.keys() {
            match grammar.symbol_for_kind(kind) {
                Some(symbol) => symbols.push(symbol),
                None => return true,
            }
        }
        tree.contains_any_symbol(&symbols)
    }

    /// The part of `root` a change in `range` can affect: `range` widened to every ancestor a
    /// match it can affect may be rooted at.
    ///
    /// A range can span several nodes, whose common ancestor may be far above both ends, so the
    /// ends are widened separately.
    pub(crate) fn window(&self, root: &Node<'_>, range: &Range) -> Range {
        let end = root.end_byte();
        let (start, stop) = (range.start.min(end), range.end.min(end));
        let mut window = start..stop;
        // The ends of a changed range can fall in whitespace, whose smallest containing node is
        // far above the tokens the change is about.
        let mut ends = [start, stop.saturating_sub(1).max(start)];
        ends.sort_unstable();
        for position in ends {
            let wide = self.widen(token_at(root, position)).byte_range();
            window.start = window.start.min(wide.start);
            window.end = window.end.max(wide.end);
        }
        window
    }

    /// The outermost ancestor of `node` that a match affected by a change at `node` can be
    /// rooted at.
    pub(crate) fn widen<'t>(&self, mut node: Node<'t>) -> Node<'t> {
        // Equal-range ancestors are the same place in the text, and distances count from the
        // outermost of them.
        while let Some(parent) = node.parent().filter(|p| p.byte_range() == node.byte_range()) {
            node = parent;
        }
        let mut widest = node.clone();
        let mut current = node;
        for distance in 1..=self.max {
            let Some(parent) = current.parent() else {
                break;
            };
            current = parent;
            let depth = self.kinds.get(current.kind()).copied().unwrap_or(0).max(self.any);
            if distance <= depth {
                widest = current.clone();
            }
        }
        widest
    }
}

#[derive(Debug)]
enum Sx {
    /// `(...)` when `true`, `[...]` otherwise.
    List(bool, Vec<Sx>),
    Atom(String),
    Str(String),
}

impl Sx {
    fn is_node(&self) -> bool {
        match self {
            Sx::List(true, items) => !matches!(items.first(), Some(Sx::Atom(a)) if a.starts_with('#')),
            Sx::List(false, _) | Sx::Str(_) => true,
            Sx::Atom(atom) => atom == "_",
        }
    }

    fn names_node(items: &[Sx]) -> Option<&str> {
        match items.first() {
            Some(Sx::Atom(name)) if !name.starts_with('#') => Some(name),
            _ => None,
        }
    }

    fn depth(&self) -> u32 {
        match self {
            Sx::Str(_) | Sx::Atom(_) => 1,
            // Alternatives: each is a pattern of its own.
            Sx::List(false, items) => items.iter().filter(|i| i.is_node()).map(Sx::depth).max().unwrap_or(0),
            Sx::List(true, items) => {
                let children = items.iter().filter(|i| i.is_node()).map(Sx::depth).max().unwrap_or(0);
                if Self::names_node(items).is_some() {
                    let negated = items.iter().any(|i| matches!(i, Sx::Atom(a) if a.starts_with('!')));
                    1 + children.max(negated as u32)
                } else {
                    // A group of sibling patterns: their parent takes part in the match too.
                    let siblings = items.iter().filter(|i| i.is_node()).count();
                    children + (siblings > 1) as u32
                }
            }
        }
    }

    /// Collects the kinds this pattern can be rooted at, returning `true` if it can be rooted at
    /// a node of any kind.
    fn roots<'a>(&'a self, grammar: Grammar, roots: &mut Vec<&'a str>) -> bool {
        match self {
            Sx::Atom(_) => true,
            Sx::Str(text) => {
                roots.push(text);
                !grammar.is_concrete_kind(text, false)
            }
            Sx::List(false, items) => items
                .iter()
                .filter(|i| i.is_node())
                .fold(false, |any, item| item.roots(grammar, roots) | any),
            Sx::List(true, items) => match Self::names_node(items) {
                Some(name) if name == "_" || name.contains('/') || name == "MISSING" => true,
                Some(name) => {
                    roots.push(name);
                    !grammar.is_concrete_kind(name, true)
                }
                None => {
                    let mut nodes = items.iter().filter(|i| i.is_node());
                    match (nodes.next(), nodes.next()) {
                        (Some(only), None) => only.roots(grammar, roots),
                        _ => true,
                    }
                }
            },
        }
    }
}

fn parse(source: &str) -> Vec<Sx> {
    let bytes = source.as_bytes();
    let mut stack: Vec<(bool, Vec<Sx>)> = vec![(true, Vec::new())];
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b';' => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'(' | b'[' => {
                stack.push((bytes[i] == b'(', Vec::new()));
                i += 1;
            }
            b')' | b']' => {
                if stack.len() > 1 {
                    let (paren, items) = stack.pop().unwrap();
                    stack.last_mut().unwrap().1.push(Sx::List(paren, items));
                }
                i += 1;
            }
            b'"' => {
                let mut text = String::new();
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                    }
                    let len = utf8_len(bytes[i]);
                    text.push_str(&source[i..(i + len).min(source.len())]);
                    i += len;
                }
                i += 1;
                stack.last_mut().unwrap().1.push(Sx::Str(text));
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                let start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(bytes[i], b'(' | b')' | b'[' | b']' | b'"' | b';')
                {
                    i += 1;
                }
                let atom = &source[start..i];
                // Captures, quantifiers, anchors and field names say nothing about shape.
                if !(atom.starts_with('@')
                    || matches!(atom, "." | "*" | "+" | "?")
                    || atom.ends_with(':'))
                {
                    stack.last_mut().unwrap().1.push(Sx::Atom(atom.to_owned()));
                }
            }
        }
    }
    while stack.len() > 1 {
        let (paren, items) = stack.pop().unwrap();
        stack.last_mut().unwrap().1.push(Sx::List(paren, items));
    }
    stack.pop().unwrap().1
}

fn utf8_len(first: u8) -> usize {
    match first {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    }
}

/// `edits`, as they are given to [`tree_sitter::Tree::edit`]: sorted, and with every position in
/// the coordinates of the text before any of them.
pub(crate) struct EditMap<'a> {
    edits: &'a [InputEdit],
    /// The shift each edit applies to everything after it, summed over the edits before it.
    shift: Vec<i64>,
}

impl<'a> EditMap<'a> {
    pub(crate) fn new(edits: &'a [InputEdit]) -> Self {
        let mut total = 0i64;
        let shift = edits
            .iter()
            .map(|edit| {
                let before = total;
                total += edit.new_end_byte as i64 - edit.old_end_byte as i64;
                before
            })
            .collect();
        EditMap { edits, shift }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    fn total(&self) -> i64 {
        self.edits.last().map_or(0, |edit| {
            self.shift[self.shift.len() - 1] + edit.new_end_byte as i64 - edit.old_end_byte as i64
        })
    }

    fn at(&self, i: usize, pos: u32) -> u32 {
        let shift = self.shift.get(i).copied().unwrap_or_else(|| self.total());
        (pos as i64 + shift).clamp(0, u32::MAX as i64) as u32
    }

    /// Maps the start of a range, moving it to the start of any edit it falls in.
    pub(crate) fn start(&self, pos: u32) -> u32 {
        if pos == u32::MAX {
            return pos;
        }
        let i = self.edits.partition_point(|edit| edit.old_end_byte < pos);
        match self.edits.get(i) {
            Some(edit) if edit.start_byte <= pos => self.at(i, edit.start_byte),
            _ => self.at(i, pos),
        }
    }

    /// Maps the end of a range, moving it to the end of any edit it falls in.
    pub(crate) fn end(&self, pos: u32) -> u32 {
        if pos == u32::MAX {
            return pos;
        }
        let i = self.edits.partition_point(|edit| edit.old_end_byte <= pos);
        match self.edits.get(i) {
            Some(edit) if edit.start_byte < pos => self.at(i, edit.new_end_byte),
            _ => self.at(i, pos),
        }
    }

    pub(crate) fn range(&self, range: &Range) -> Range {
        let start = self.start(range.start);
        start..self.end(range.end).max(start)
    }

    /// The text each edit inserted, in the coordinates of the text after all of them.
    pub(crate) fn new_ranges(&self) -> impl Iterator<Item = Range> + '_ {
        self.edits
            .iter()
            .enumerate()
            .map(|(i, edit)| self.at(i, edit.start_byte)..self.at(i, edit.new_end_byte))
    }
}

/// The token at `pos`, or the token nearest to it if `pos` is in whitespace: the deepest node
/// containing `pos`, or the first child that starts after it.
fn token_at<'t>(root: &Node<'t>, pos: u32) -> Node<'t> {
    let mut node = root.clone();
    loop {
        let mut next = None;
        let mut descended = false;
        for child in node.children() {
            if child.end_byte() <= pos {
                continue;
            }
            if child.start_byte() <= pos {
                node = child;
                descended = true;
            } else {
                next = Some(child);
            }
            break;
        }
        if descended {
            continue;
        }
        return next.unwrap_or(node);
    }
}

/// Sorts `ranges` and merges any that touch or overlap.
pub(crate) fn merge(ranges: &mut Vec<Range>) {
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range> = Vec::with_capacity(ranges.len());
    for range in ranges.drain(..) {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    *ranges = merged;
}

/// Whether two ranges overlap or touch, which is what can make a change at one reach the other.
pub(crate) fn touches(a: &Range, b: &Range) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// The index of the window in `windows` (sorted and merged) that `range` touches, if any.
pub(crate) fn touching(windows: &[Range], range: &Range) -> Option<usize> {
    let i = windows.partition_point(|window| window.end < range.start);
    windows.get(i).filter(|window| touches(window, range)).map(|_| i)
}

#[cfg(test)]
mod test {
    use super::*;

    fn edit(start: u32, old_end: u32, new_end: u32) -> InputEdit {
        InputEdit {
            start_byte: start,
            old_end_byte: old_end,
            new_end_byte: new_end,
            start_point: tree_sitter::Point::ZERO,
            old_end_point: tree_sitter::Point::ZERO,
            new_end_point: tree_sitter::Point::ZERO,
        }
    }

    #[test]
    fn maps_positions_through_edits() {
        // Insert 3 bytes at 10 and delete 20..25.
        let edits = [edit(10, 10, 13), edit(20, 25, 20)];
        let map = EditMap::new(&edits);
        assert_eq!(map.start(5), 5);
        assert_eq!(map.end(5), 5);
        // A range starting at the insertion grows to cover it.
        assert_eq!(map.start(10), 10);
        assert_eq!(map.end(10), 13);
        assert_eq!(map.start(15), 18);
        // Positions inside the deletion collapse onto it.
        assert_eq!(map.start(22), 23);
        assert_eq!(map.end(22), 23);
        assert_eq!(map.start(30), 28);
        assert_eq!(map.new_ranges().collect::<Vec<_>>(), [10..13, 23..23]);
    }

    #[test]
    fn parses_pattern_shapes() {
        let source = r#"
            ; a comment (with parens)
            ((macro_invocation
               macro: (identifier) @name
               (token_tree) @injection.content)
             (#eq? @name "html")
             (#set! injection.language "html"))
            [(line_comment !doc) (block_comment)] @injection.content
            ((a) . (b))
        "#;
        let patterns: Vec<_> = parse(source).into_iter().filter(Sx::is_node).collect();
        assert_eq!(patterns.len(), 3);
        assert_eq!(patterns[0].depth(), 2);
        assert_eq!(patterns[1].depth(), 2);
        // Siblings involve their parent.
        assert_eq!(patterns[2].depth(), 2);
    }
}
