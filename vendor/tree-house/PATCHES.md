# Local changes to tree-house

This is tree-house 0.4.0 from crates.io with the changes below. The workspace points at it
through `[patch.crates-io]` in the root `Cargo.toml`. When bumping the upstream version, copy the
new release in and re-apply these.

## `UpdateMode` (`src/parse.rs`, `src/injections_query.rs`, `src/lib.rs`)

`Syntax::update` re-ran the injection query over the whole root node and rebuilt all locals with
a `0..u32::MAX` cursor on every edit. Both are proportional to document size, which made typing
in a large file cost far more than parsing it: ~51ms each per keystroke in an 875KB C file, where
the incremental reparse itself was ~27ms.

`update_with_mode` takes an `UpdateMode`:

- `Full` is the old behaviour and stays the default for `update`.
- `Reparse` reparses and calls the new `Syntax::move_injections`, which maps existing injections
  through the edits and keeps their layers alive and queued, but runs neither query.

Under `Reparse` the parse tree — and so the highlights query — is exactly as accurate as before.
Injections miss ones the edit created or removed, and locals keep their pre-edit positions, which
only affects whether an identifier is coloured as a local. helix uses `Reparse` for edits to
documents over `editor.deferred-syntax-queries-above` bytes and calls `Syntax::refresh_queries`
(a `Full` update with no edits) once typing stops.
