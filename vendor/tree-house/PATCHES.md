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

## Re-seeking a highlighter

A horizontally scrolled view shows a window of each line, but the highlighter was given whole
lines, so each keystroke ran the query cursor and the status walk over every off-screen byte of
every visible line (600KB per key on a file of 12KB lines).

`Highlighter::seek(range)` and `QueryIter::seek` re-range the query in place: the layer manager's
maps and vectors are cleared and reused, layers are reinitialized from the new range, and the
highlighter drops its active stack and re-reads the first event. Helix seeks once per visible
line to that line's drawn window (the formatter skips to the first visible column first), so the
query only walks the cells on screen. Captures that start before the window are still reported by
tree-sitter because their nodes overlap it, so colors are unchanged.

- `Syntax::update` only walks the trees for changed ranges when the language's injection or
  locals query can use them. Editing a JSONL line used to pay for `ts_tree_get_changed_ranges`
  (and the tree diff iterators under it) on every keystroke because JSON has a comment injection,
  even with no comments in the file.

In `helix-view`, an update that runs out of time now keeps the (edited) previous tree instead of
dropping the document's syntax. Only the changed text is unreparsed; before, one slow edit left
the whole buffer unhighlighted until it was reopened.

## Skipping queries that cannot match

`Syntax::new` runs each layer's injection and locals queries over the whole tree. JSON's
comment injection made that a walk of every node in the document even when the file has no
comments: 186ms of the 603ms it took to open a 17MB JSONL file.

`Reach` (the per-pattern root kinds computed for incremental updates) can now answer whether any
pattern can match in a given tree: a pattern rooted at a node kind the tree does not contain
cannot match, and `Tree::contains_any_symbol` checks that with a subtree walk in C, far cheaper
than the query engine. Patterns rooted at any node kind are treated as always possible. When the
answer is no, the whole-layer query is skipped and any previously collected injections or locals
are cleared.

## Parser read callback

The callback that feeds bytes to the lexer is called for every token; it no longer sets up a
`catch_unwind` boundary per call. `Input::cursor_at` is only asked for in-bounds offsets, and a
panic there aborts at the `extern "C"` boundary instead of unwinding into C.

## Runtime lexer and PGO (`vendor/tree-house-bindings`)

The lexer advances one character at a time through generated parsers, and each step decoded
UTF-8 through a function pointer picked from the input encoding. `Lexer` now caches the decode
function when the input is set, and `ts_lexer__do_advance` has a fast path when both the
consumed and the next character are single-byte ASCII inside the current chunk (no newline, no
included-range boundary), skipping the range loop, chunk reload and decode.

The build script also profiles the runtime: when building for the host with clang and
`llvm-profdata`, it compiles `lib.c` with `-fprofile-instr-generate`, runs a small parser over a
generated JSON workload, merges the profile, and rebuilds with `-fprofile-instr-use`. Parsing
the 17MB JSONL went from 42.3 to 47.3 MB/s with the profile (the fast path alone is worth a few
percent more). Set `HELIX_TS_PGO=0` to build without it; it is skipped for cross builds, non-clang
toolchains, missing `llvm-profdata`, or a checkout without the JSON grammar source.

## Generated-lexer run scanning (`helix-loader`, `vendor/tree-house-bindings`)

A generated lexer accepts a token and then advances one character at a time through states whose
guard is a predicate on `lookahead`. On the 17MB JSONL that was 529k `advance` calls and 519k
`mark_end` calls for 529k bytes, and the lexer was ~40% of the parse's instructions.

`helix-loader` now rewrites the generated `parser.c` at build time: a case whose entire body is an
optional `ACCEPT_TOKEN`, one `ADVANCE` to itself and `END_STATE()` — with a guard that is a
conjunction of `lookahead != <byte>` — is replaced by a `lexer->skip_run(lexer, mask)` call that
scans the run with a 256-bit stop mask, then reloads `lookahead` and keeps the original guard as
the fallback for the byte where the run stopped (a guard byte, a line break, a non-ASCII byte or
the end of the chunk/range). The grammar's own `tree_sitter/parser.h` is copied with the
`skip_run` field appended and placed first on the include path; the runtime implements the hook.
No language is named anywhere: the rewrite only matches the generated code's shape, and any case
it does not fully understand is left exactly as generated.

Validated by parsing corpora with the old and new libraries and comparing every node and byte
range: identical trees for JSONL (769,317 nodes), Rust, Markdown, HTML, Python, C, TOML and Bash.
JSONL parse throughput went from 48.8 to 68.0 MB/s in the C benchmark, and editor open time from
~560ms to ~440ms.

Grammar libraries built this way call a hook older runtimes do not have, so they are installed in
`runtime/grammars/v2/`; an older binary keeps loading the older libraries rather than jumping
through a missing pointer.
