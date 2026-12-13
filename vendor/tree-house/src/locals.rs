use std::{
    borrow::Cow,
    ops::{Index, IndexMut},
};

use hashbrown::HashMap;
use kstring::KString;
use ropey::RopeSlice;
use tree_sitter::{Capture, InactiveQueryCursor};

use std::sync::Arc;

use tree_sitter::Node;

use crate::highlighter::Highlight;
use crate::incremental::{self, EditMap};
use crate::injections_query::InjectionsQuery;
use crate::{LanguageLoader, Layer, Range, Syntax, TREE_SITTER_MATCH_LIMIT};

#[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
pub struct Scope(u32);

impl Scope {
    const ROOT: Scope = Scope(0);
    fn idx(self) -> usize {
        self.0 as usize
    }
}

/// What to collect again after a change.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stale {
    Scope(Scope),
    /// A range at the root level, for changes between scopes.
    Root(Range),
}

#[derive(Debug, Clone)]
pub struct Locals {
    scopes: Vec<ScopeData>,
    /// The definition captures these were collected with, or 0 if they never were.
    configuration: usize,
}

impl Default for Locals {
    fn default() -> Self {
        let mut scopes = Vec::with_capacity(4);
        scopes.push(ScopeData {
            definitions: HashMap::new(),
            range: 0..u32::MAX,
            inherit: false,
            children: Vec::new(),
            parent: None,
        });

        Self {
            scopes,
            configuration: 0,
        }
    }
}

impl Locals {
    fn push(&mut self, scope: ScopeData) -> Scope {
        let new_scope_id = Scope(self.scopes.len() as u32);
        let parent = scope
            .parent
            .expect("push cannot be used for the root layer");
        self[parent].children.push(new_scope_id);
        self.scopes.push(scope);
        new_scope_id
    }

    pub fn lookup_reference(&self, mut scope: Scope, name: &str) -> Option<&Definition> {
        loop {
            let scope_data = &self[scope];
            if let Some(def) = scope_data.definitions.get(name) {
                return Some(def);
            }
            if !scope_data.inherit {
                break;
            }
            scope = scope_data.parent?;
        }

        None
    }

    pub fn scope_cursor(&self, pos: u32) -> ScopeCursor<'_> {
        let mut scope = Scope::ROOT;
        let mut scope_stack = Vec::with_capacity(8);
        loop {
            let scope_data = &self[scope];
            let child_idx = scope_data
                .children
                .partition_point(|&child| self[child].range.end < pos);
            scope_stack.push((scope, child_idx as u32));
            let Some(&child) = scope_data.children.get(child_idx) else {
                break;
            };
            if pos < self[child].range.start {
                break;
            }
            scope = child;
        }
        ScopeCursor {
            locals: self,
            scope_stack,
        }
    }
}

impl Index<Scope> for Locals {
    type Output = ScopeData;

    fn index(&self, scope: Scope) -> &Self::Output {
        &self.scopes[scope.idx()]
    }
}

impl IndexMut<Scope> for Locals {
    fn index_mut(&mut self, scope: Scope) -> &mut Self::Output {
        &mut self.scopes[scope.idx()]
    }
}

#[derive(Debug)]
pub struct ScopeCursor<'a> {
    pub locals: &'a Locals,
    scope_stack: Vec<(Scope, u32)>,
}

impl ScopeCursor<'_> {
    pub fn advance(&mut self, to: u32) -> Scope {
        let (mut active_scope, mut child_idx) = self.scope_stack.pop().unwrap();
        loop {
            let scope_data = &self.locals[active_scope];
            if to < scope_data.range.end {
                break;
            }
            (active_scope, child_idx) = self.scope_stack.pop().unwrap();
            child_idx += 1;
        }
        'outer: loop {
            let scope_data = &self.locals[active_scope];
            loop {
                let Some(&child) = scope_data.children.get(child_idx as usize) else {
                    break 'outer;
                };
                if self.locals[child].range.start > to {
                    break 'outer;
                }
                if to < self.locals[child].range.end {
                    self.scope_stack.push((active_scope, child_idx));
                    active_scope = child;
                    child_idx = 0;
                    break;
                }
                child_idx += 1;
            }
        }
        self.scope_stack.push((active_scope, child_idx));
        active_scope
    }

    pub fn current_scope(&self) -> Scope {
        // The root scope is always active so `scope_stack` is never empty.
        self.scope_stack.last().unwrap().0
    }
}

#[derive(Debug, Clone)]
pub struct Definition {
    pub capture: Capture,
    pub range: Range,
}

#[derive(Debug, Clone, Default)]
pub struct ScopeData {
    definitions: HashMap<KString, Definition>,
    range: Range,
    inherit: bool,
    /// A list of sorted, non-overlapping child scopes.
    ///
    /// See the docs of the `Locals` type: locals information is laid out like a tree - similar
    /// to injections - per injection layer.
    children: Vec<Scope>,
    parent: Option<Scope>,
}

impl Locals {
    pub(crate) fn describe(&self, out: &mut String, indent: &str) {
        use std::fmt::Write;
        let mut stack = vec![(Scope::ROOT, 0usize)];
        while let Some((scope, depth)) = stack.pop() {
            let data = &self[scope];
            let mut definitions: Vec<_> = data
                .definitions
                .iter()
                .map(|(name, d)| (name.as_str(), d.capture, d.range.clone()))
                .collect();
            definitions.sort_unstable_by_key(|d| d.0);
            writeln!(
                out,
                "{indent}  {}scope {:?} inherit={} {:?}",
                "  ".repeat(depth),
                data.range,
                data.inherit,
                definitions
            )
            .unwrap();
            stack.extend(data.children.iter().rev().map(|&child| (child, depth + 1)));
        }
    }

    fn map(&mut self, map: &EditMap) {
        for scope in &mut self.scopes[1..] {
            scope.range = map.range(&scope.range);
        }
        for scope in &mut self.scopes {
            for definition in scope.definitions.values_mut() {
                definition.range = map.range(&definition.range);
            }
        }
    }

    /// The outermost scope with exactly the same range as `scope`.
    fn outermost(&self, mut scope: Scope) -> Scope {
        while let Some(parent) = self[scope].parent.filter(|&p| p != Scope::ROOT) {
            if self[parent].range != self[scope].range {
                break;
            }
            scope = parent;
        }
        scope
    }

    /// What to collect again so that everything `windows` can have changed is recomputed:
    /// scopes, and fragments of the root for changes that lie between scopes.
    fn stale(&self, windows: &[Range]) -> Vec<Stale> {
        let mut scopes = Vec::new();
        let mut fragments = Vec::new();
        for window in windows {
            // The innermost scope containing the window, or the scope around it if the window
            // straddles several.
            let mut scope = Scope::ROOT;
            loop {
                let children = &self[scope].children;
                let i = children.partition_point(|&child| self[child].range.end < window.end);
                let Some(&child) = children.get(i) else {
                    break;
                };
                if self[child].range.start > window.start {
                    break;
                }
                scope = child;
                if self[child].range == *window {
                    break;
                }
            }
            loop {
                scope = self.outermost(scope);
                if scope == Scope::ROOT {
                    // Between scopes: the change can only affect what the root itself holds.
                    fragments.push(self.fragment(window));
                    break;
                }
                let range = &self[scope].range;
                // A name the window can change that the scope can see from outside it has to be
                // collected where it is, which is a scope or the root above this one.
                let mut ancestor = Some(scope);
                let mut escapes = false;
                while let Some(current) = ancestor {
                    escapes |= self[current].definitions.values().any(|definition| {
                        incremental::touches(&definition.range, window)
                            && !(range.start <= definition.range.start
                                && definition.range.end <= range.end)
                    });
                    ancestor = self[current].parent;
                }
                if !escapes {
                    scopes.push(scope);
                    break;
                }
                match self[scope].parent {
                    Some(parent) if parent != Scope::ROOT => scope = parent,
                    _ => {
                        fragments.push(self.fragment(window));
                        break;
                    }
                }
            }
        }
        // Collecting a scope collects every scope inside it.
        scopes.sort_unstable_by_key(|&scope| (self[scope].range.start, std::cmp::Reverse(self[scope].range.end)));
        scopes.dedup_by(|a, b| self[*a].range == self[*b].range);
        let mut outer: Vec<Scope> = Vec::with_capacity(scopes.len());
        for scope in scopes {
            if outer.last().is_some_and(|&last| self[scope].range.end <= self[last].range.end) {
                continue;
            }
            outer.push(scope);
        }
        // A fragment collects everything inside it, including any scope it holds.
        outer.retain(|&scope| {
            let range = &self[scope].range;
            !fragments
                .iter()
                .any(|fragment| fragment.start <= range.start && range.end <= fragment.end)
        });
        incremental::merge(&mut fragments);
        let mut stale: Vec<Stale> = outer.into_iter().map(Stale::Scope).collect();
        stale.extend(fragments.into_iter().map(Stale::Root));
        stale
    }

    /// A range at the root level covering `window` and every scope of the root it overlaps.
    fn fragment(&self, window: &Range) -> Range {
        let mut fragment = window.clone();
        let children = &self[Scope::ROOT].children;
        let i = children.partition_point(|&child| self[child].range.end < window.start);
        for &child in &children[i..] {
            let range = &self[child].range;
            if range.start > window.end {
                break;
            }
            fragment.start = fragment.start.min(range.start);
            fragment.end = fragment.end.max(range.end);
        }
        fragment
    }

    /// Replaces each scope in `subtrees` with the scope tree collected for it.
    fn splice(&mut self, subtrees: Vec<(Scope, Locals)>) {
        for (scope, subtree) in subtrees {
            self.graft(scope, subtree, false);
        }
        self.compact();
    }

    /// Replaces what the root holds inside each fragment with what was collected for it.
    fn splice_root(&mut self, fragments: Vec<(Range, Locals)>) {
        let inside = |range: &Range| {
            fragments
                .iter()
                .any(|(fragment, _)| fragment.start <= range.start && range.end <= fragment.end)
        };
        let definitions: Vec<KString> = self[Scope::ROOT]
            .definitions
            .keys()
            .filter(|name| inside(&self[Scope::ROOT].definitions[*name].range))
            .cloned()
            .collect();
        for name in definitions {
            self[Scope::ROOT].definitions.remove(&name);
        }
        let children: Vec<Scope> = self[Scope::ROOT]
            .children
            .iter()
            .copied()
            .filter(|&child| inside(&self[child].range))
            .collect();
        self[Scope::ROOT]
            .children
            .retain(|child| !children.contains(child));
        for (_, subtree) in fragments {
            self.graft(Scope::ROOT, subtree, true);
        }
        let ranges: Vec<Range> = self[Scope::ROOT]
            .children
            .iter()
            .map(|&child| self[child].range.clone())
            .collect();
        let mut order: Vec<usize> = (0..ranges.len()).collect();
        order.sort_unstable_by_key(|&i| ranges[i].start);
        let children = self[Scope::ROOT].children.clone();
        self[Scope::ROOT].children = order.into_iter().map(|i| children[i]).collect();
        self.compact();
    }

    /// Moves the scope tree collected for `target` into this one, replacing what `target` holds
    /// or, for a fragment of the root, adding to it.
    fn graft(&mut self, target: Scope, mut subtree: Locals, extend: bool) {
        // Scope 0 of `subtree` becomes `target` itself, so the scopes after it are renumbered.
        let base = self.scopes.len() as u32 - 1;
        for scope in &mut subtree.scopes[1..] {
            if let Some(parent) = scope.parent {
                scope.parent = Some(if parent == Scope::ROOT {
                    target
                } else {
                    Scope(parent.0 + base)
                });
            }
            for child in &mut scope.children {
                *child = Scope(child.0 + base);
            }
        }
        let ScopeData {
            definitions,
            children,
            ..
        } = std::mem::take(&mut subtree.scopes[0]);
        let children: Vec<Scope> = children
            .into_iter()
            .map(|child| {
                if child == Scope::ROOT {
                    target
                } else {
                    Scope(child.0 + base)
                }
            })
            .collect();
        let data = &mut self[target];
        if extend {
            data.definitions.extend(definitions);
            data.children.extend(children);
        } else {
            data.definitions = definitions;
            data.children = children;
        }
        self.scopes.extend(subtree.scopes.into_iter().skip(1));
    }

    /// Renumbers the scopes in the order they appear in the text, dropping those no scope refers
    /// to any more.
    fn compact(&mut self) {
        fn take_scope(scope: &mut ScopeData) -> ScopeData {
            std::mem::replace(
                scope,
                ScopeData {
                    definitions: HashMap::new(),
                    range: 0..0,
                    inherit: false,
                    children: Vec::new(),
                    parent: None,
                },
            )
        }
        let mut old = std::mem::take(&mut self.scopes);
        let mut scopes: Vec<ScopeData> = Vec::with_capacity(old.len());
        let mut stack = vec![(0u32, None::<u32>)];
        while let Some((index, parent)) = stack.pop() {
            let id = scopes.len() as u32;
            let mut data = take_scope(&mut old[index as usize]);
            for child in data.children.iter().rev() {
                stack.push((child.0, Some(id)));
            }
            data.children.clear();
            data.parent = parent.map(Scope);
            if let Some(parent) = parent {
                scopes[parent as usize].children.push(Scope(id));
            }
            scopes.push(data);
        }
        self.scopes = scopes;
    }
}

impl InjectionsQuery {
    /// Collects the scopes and definitions in `range`: the whole layer if that is `0..u32::MAX`,
    /// the inside of a scope if `expect_self`, and otherwise a fragment of the root. Returns
    /// `None` if a scope isn't captured where it was, which would make collecting just it wrong.
    fn collect_locals(
        &self,
        definition_captures: &HashMap<Capture, Highlight>,
        root: &Node<'_>,
        range: Range,
        inherit: bool,
        expect_self: bool,
        source: RopeSlice<'_>,
    ) -> Option<Locals> {
        // Collecting the whole layer, or a fragment of the root, starts at the root itself.
        let whole = !expect_self;
        let whole = whole || range == (0..u32::MAX);
        let mut cursor = InactiveQueryCursor::new(range.clone(), TREE_SITTER_MATCH_LIMIT)
            .execute_query(&self.local_query, root, source);
        let mut locals = Locals::default();
        locals.scopes[0].range = range.clone();
        locals.scopes[0].inherit = inherit;
        let mut scope = Scope::ROOT;
        let mut found_self = whole;

        while let Some((query_match, node_idx)) = cursor.next_matched_node() {
            let matched_node = query_match.matched_node(node_idx);
            let node_range = matched_node.node.byte_range();
            let capture = matched_node.capture;
            if !whole {
                // What starts outside the scope belongs to the scopes around it.
                if node_range.start < range.start
                    || node_range.end > range.end
                    || node_range.start >= range.end
                {
                    continue;
                }
                if !found_self {
                    if Some(capture) == self.local_scope_capture && node_range == range {
                        found_self = true;
                        continue;
                    }
                    // Captured before the scope opens, so it belongs outside of it.
                    return None;
                }
            }

            while node_range.start >= locals[scope].range.end {
                scope = locals[scope].parent.expect("root node covers entire range");
            }

            if Some(capture) == self.local_scope_capture {
                scope = locals.push(ScopeData {
                    definitions: HashMap::new(),
                    range: node_range,
                    inherit: !self.not_scope_inherits.contains(&query_match.pattern()),
                    children: Vec::new(),
                    parent: Some(scope),
                });
            } else if definition_captures.contains_key(&capture) {
                let text = match source
                    .byte_slice(node_range.start as usize..node_range.end as usize)
                    .into()
                {
                    Cow::Borrowed(inner) => KString::from_ref(inner),
                    Cow::Owned(inner) => KString::from_string(inner),
                };
                locals[scope].definitions.insert(
                    text,
                    Definition {
                        capture,
                        range: node_range,
                    },
                );
            }
            // NOTE: `local.reference` captures are handled by the highlighter and are not
            // considered during parsing.
        }
        found_self.then_some(locals)
    }
}

impl Syntax {
    /// Collects the scopes and definitions in `layer`, given the ranges `changed` since its
    /// last update (or `None` to collect all of them).
    pub(crate) fn run_local_query(
        &mut self,
        layer: Layer,
        edits: &[tree_sitter::InputEdit],
        changed: Option<&[Range]>,
        source: RopeSlice<'_>,
        loader: &impl LanguageLoader,
    ) {
        let layer_data = &mut self.layer_mut(layer);
        let Some(config) = loader.get_config(layer_data.language) else {
            return;
        };
        let grammar = config.grammar;
        let injection_query = &config.injection_query;
        let definition_captures = injection_query.local_definition_captures.load();
        if definition_captures.is_empty() {
            return;
        }
        let configuration = Arc::as_ptr(&definition_captures) as usize;
        if changed.is_none()
            && layer_data
                .parse_tree
                .as_ref()
                .is_some_and(|tree| !injection_query.local_reach.may_match_in(grammar, tree))
        {
            let mut locals = Locals::default();
            locals.configuration = configuration;
            layer_data.locals = locals;
            return;
        }
        let root = layer_data.parse_tree.as_ref().unwrap().root_node();
        let locals = &mut layer_data.locals;
        // Collecting part of a layer is only exact when the rest was collected under the same
        // configuration, and when no pattern depends on text the change may have altered.
        let incremental = changed.filter(|_| {
            locals.configuration == configuration
                && !injection_query.local_query.has_text_predicates()
        });
        if let Some(changed) = incremental {
            locals.map(&EditMap::new(edits));
            if changed.is_empty() {
                return;
            }
            let mut windows: Vec<Range> = changed
                .iter()
                .map(|range| injection_query.local_reach.window(&root, &range))
                .collect();
            incremental::merge(&mut windows);
            let stale = locals.stale(&windows);
            let mut scopes = Vec::with_capacity(stale.len());
            let mut fragments = Vec::with_capacity(stale.len());
            let mut collected = true;
            for stale in stale {
                match stale {
                    Stale::Scope(scope) => {
                        let data = &locals[scope];
                        match injection_query.collect_locals(
                            &definition_captures,
                            &root,
                            data.range.clone(),
                            data.inherit,
                            true,
                            source,
                        ) {
                            Some(subtree) => scopes.push((scope, subtree)),
                            None => collected = false,
                        }
                    }
                    Stale::Root(fragment) => match injection_query.collect_locals(
                        &definition_captures,
                        &root,
                        fragment.clone(),
                        false,
                        false,
                        source,
                    ) {
                        Some(subtree) => fragments.push((fragment, subtree)),
                        None => collected = false,
                    },
                }
            }
            if collected {
                if !scopes.is_empty() {
                    locals.splice(scopes);
                }
                if !fragments.is_empty() {
                    locals.splice_root(fragments);
                }
                return;
            }
        }

        let mut locals = injection_query
            .collect_locals(&definition_captures, &root, 0..u32::MAX, false, false, source)
            .expect("the whole layer has no scope capture to find");
        locals.configuration = configuration;
        layer_data.locals = locals;
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn cursor() {
        let mut locals = Locals::default();
        let scope1 = locals.push(ScopeData {
            definitions: Default::default(),
            range: 5..105,
            inherit: true,
            // NOTE: the subsequent call to `push` below will add scope2 to scope1's children.
            children: Default::default(),
            parent: Some(Scope::ROOT),
        });
        let scope2 = locals.push(ScopeData {
            definitions: Default::default(),
            range: 10..100,
            inherit: true,
            children: Default::default(),
            parent: Some(scope1),
        });

        let mut cursor = locals.scope_cursor(0);
        assert_eq!(cursor.current_scope(), Scope::ROOT);
        assert_eq!(cursor.advance(3), Scope::ROOT);
        assert_eq!(cursor.advance(5), scope1);
        assert_eq!(cursor.advance(8), scope1);
        assert_eq!(cursor.advance(10), scope2);
        assert_eq!(cursor.advance(50), scope2);
        assert_eq!(cursor.advance(100), scope1);
        assert_eq!(cursor.advance(105), Scope::ROOT);
        assert_eq!(cursor.advance(110), Scope::ROOT);

        let mut cursor = locals.scope_cursor(8);
        assert_eq!(cursor.current_scope(), scope1);
        assert_eq!(cursor.advance(10), scope2);
        assert_eq!(cursor.advance(100), scope1);
        assert_eq!(cursor.advance(110), Scope::ROOT);

        let mut cursor = locals.scope_cursor(10);
        assert_eq!(cursor.current_scope(), scope2);
        assert_eq!(cursor.advance(100), scope1);
        assert_eq!(cursor.advance(110), Scope::ROOT);
    }
}
