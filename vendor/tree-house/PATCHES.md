# Local changes to tree-house

This is tree-house 0.4.0 from crates.io with the changes below, alongside a vendored
tree-house-bindings 0.3.2 (`vendor/tree-house-bindings`). The workspace points at both through
`[patch.crates-io]` in the root `Cargo.toml`. When bumping either upstream version, copy the new
release in and re-apply these.

## Incremental injection and locals queries

`Syntax::update` used to re-run the injection query over every layer's whole tree and rebuild
all locals with a `0..u32::MAX` cursor on every edit. Both cost time proportional to the document,
not the edit: in `helix-term/src/commands.rs` (240KB of Rust) the injection query alone walked
~150k nodes per keystroke to find the same 617 injections, about 70% of the per-keystroke cost.

Now each layer's update recomputes only what the edit can have changed:

- `src/parse.rs` keeps the layer's pre-edit tree (a refcount bump) and asks tree-sitter which
  ranges changed (`Tree::changed_ranges`, added to the bindings). Edited text counts too, since
  predicates test text.
- `src/incremental.rs`: `Reach` parses a query's source to find how deep each pattern is and
  which node kinds it can be rooted at. A change can only affect matches rooted within that many
  levels above it, so `Reach::window` widens a changed range to the tokens at its ends (a range's
  ends often fall in whitespace, whose smallest containing node is far above) and up to the
  outermost ancestor a match it can affect may be rooted at.
- `src/injections_query.rs`: `InjectionsQuery::windows` turns the widened ranges into windows and
  grows them to a fixed point, until every old injection a window reaches and every match that
  reaches into a window has its content inside one. Only the windows are queried; injections
  outside them keep their positions, moved through the edits. A layer's ranges are rebuilt from
  its injections, and `Injection` records each match's `hull` (the span of everything it
  captured) and the pattern of a combined injection, so later matches join the same layer.
- `src/locals.rs`: scopes and definitions are moved through the edits, then only the innermost
  scope containing each window (widened until no definition the window touches lies outside it)
  is collected again and spliced into the arena, which is compacted as it goes. A window between
  scopes is collected as a fragment of the root covering the scopes it overlaps, so editing
  between top-level items stays incremental too. Queries with text predicates, a change of
  definition captures, or a scope that isn't captured where it was fall back to collecting the
  whole layer.

`Syntax::describe` prints every layer's tree, injections and locals canonically.
`helix-core`'s `incremental_update_matches_fresh_parse` uses it to check, over random edit
sequences on real Rust, Markdown and HTML, that an updated syntax is identical to one parsed from
scratch (`HELIX_SYNTAX_SEEDS=n` runs more sequences). Steps where tree-sitter's own incremental
reparse produces a different tree than a fresh parse, which it does not promise to avoid once
error recovery is involved, are skipped, since every query result follows from the tree.

## Precompiled query analysis (`vendor/tree-house-bindings`)

Compiling a tree-sitter query makes the library scan the grammar's entire parse table to work
out which steps are guaranteed to match and which patterns can occur inside repetitions. On a
large grammar that is tens of milliseconds per query, and it is a pure function of the grammar
and the query text.

`ts_query_new_with_analysis` accepts analysis computed earlier and, when it computes one, hands
it back in a small binary blob (flags per step, flags per pattern, and the repetition symbols).
`Query::new_with_analysis` exposes this in Rust, and `tree_house::QueryAnalysisStore` is the hook
helix uses to keep the blobs in `~/.cache/helix/query-analysis`, keyed by the grammar library's
size and modification time plus the query text. Queries that only `inherits` another's text (or
repeat it) share the same blob, and a changed query or rebuilt grammar simply misses the cache
and is recomputed.

Measured on this machine with the mylang4 grammar (14735 parse states): highlights query
compilation 104ms cold, 1ms from the cache; injections 28ms → 1ms.

## Bindings (`vendor/tree-house-bindings`)

- The vendored tree-sitter's cursor indexes each entry's visible and named siblings when the
  entry is pushed (`tree_cursor.c`, `tree_cursor.h`). Queries ask every node they visit whether
  it has later siblings of each kind; scanning the remaining siblings for that made visiting a
  node's children quadratic in their number, which is ruinous for wide nodes and for walking a
  whole document.

- `Tree::changed_ranges` wraps `ts_tree_get_changed_ranges`.
- `Grammar::is_concrete_kind` tells concrete node kinds apart from supertypes and unknown names.
- `Query::has_text_predicates`.
