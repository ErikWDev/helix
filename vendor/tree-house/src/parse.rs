use std::mem::take;
use std::time::Duration;

use ropey::RopeSlice;
use tree_sitter::Parser;

use crate::config::LanguageLoader;
use crate::incremental::{self, EditMap};
use crate::{Error, LayerData, Syntax};

impl Syntax {
    pub fn update(
        &mut self,
        source: RopeSlice,
        timeout: Duration,
        edits: &[tree_sitter::InputEdit],
        loader: &impl LanguageLoader,
    ) -> Result<(), Error> {
        // size limit of 512MiB, TS just cannot handle files this big (too
        // slow). Furthermore, TS uses 32 (signed) bit indices so this limit
        // must never be raised above 2GiB
        if source.len_bytes() >= 512 * 1024 * 1024 {
            return Err(Error::ExceededMaximumSize);
        }

        let mut queue = Vec::with_capacity(32);
        let root_flags = &mut self.layer_mut(self.root).flags;
        // The root layer is always considered.
        root_flags.touched = true;
        // If there was an edit then the root layer must've been modified.
        root_flags.modified = true;
        queue.push(self.root);

        let mut parser = Parser::new();
        let map = EditMap::new(edits);
        let mut changed = Vec::new();

        while let Some(layer) = queue.pop() {
            let relocated = self.layer(layer).flags.relocated;
            let layer_data = self.layer_mut(layer);
            // A layer that covers different text has to be parsed and queried from scratch.
            layer_data.flags.modified |= relocated;
            if layer_data.ranges.is_empty() {
                // Skip re-parsing and querying layers without any ranges.
                continue;
            }
            // Only the injection and locals queries need the changed ranges. Languages without
            // them (most data formats) would otherwise pay for the whole changed-range walk on
            // every edit for nothing.
            let needs_changed = loader.get_config(layer_data.language).is_some_and(|config| {
                config.injection_query.has_injections() || config.injection_query.has_locals()
            });
            changed.clear();
            // Whether everything in the layer has to be looked at again.
            let mut whole = true;
            if let Some(tree) = &mut layer_data.parse_tree {
                if layer_data.flags.moved || layer_data.flags.modified {
                    for edit in edits.iter().rev() {
                        // Apply the edits in reverse.
                        // If we applied them in order then edit 1 would disrupt the positioning
                        // of edit 2.
                        tree.edit(edit);
                    }
                }
                if layer_data.flags.modified {
                    // Re-parse the tree.
                    let old = needs_changed.then(|| tree.clone());
                    if layer_data.parse(&mut parser, source, timeout, loader)? {
                        if let Some(old) = old {
                            let new = layer_data.parse_tree.as_ref().unwrap();
                            changed.extend(
                                old.changed_ranges(new)
                                    .iter()
                                    .map(|range| range.start_byte..range.end_byte),
                            );
                            changed.extend(
                                map.new_ranges()
                                    .filter(|range| incremental::touches(range, &span(layer_data))),
                            );
                            incremental::merge(&mut changed);
                        }
                        whole = false;
                    }
                } else {
                    whole = false;
                }
            } else {
                // always parse if this layer has never been parsed before
                layer_data.parse(&mut parser, source, timeout, loader)?;
            }
            if needs_changed && !whole && !self.layer(layer).flags.modified {
                // Text can change without the tree's shape changing, and queries test text.
                let span = span(self.layer(layer));
                changed.extend(
                    map.new_ranges()
                        .filter(|range| incremental::touches(range, &span)),
                );
                incremental::merge(&mut changed);
            }
            let whole = whole || relocated;
            let changed = (!whole).then_some(&changed[..]);
            self.run_injection_query(layer, edits, changed, source, loader, |layer| {
                queue.push(layer)
            });
            self.run_local_query(layer, edits, changed, source, loader);
        }

        if self.layer(self.root).parse_tree.is_none() {
            return Err(Error::NoRootConfig);
        }

        self.prune_dead_layers();
        Ok(())
    }

    /// Reset all `LayerUpdateFlags` and remove all untouched layers
    fn prune_dead_layers(&mut self) {
        self.layers
            .retain(|_, layer| take(&mut layer.flags).touched);
    }
}

fn span(layer: &LayerData) -> crate::Range {
    layer.ranges.first().map_or(0, |r| r.start_byte)..layer.ranges.last().map_or(0, |r| r.end_byte)
}

impl LayerData {
    /// Parses the layer, returning whether its previous tree was reused.
    fn parse(
        &mut self,
        parser: &mut Parser,
        source: RopeSlice,
        timeout: Duration,
        loader: &impl LanguageLoader,
    ) -> Result<bool, Error> {
        let Some(config) = loader.get_config(self.language) else {
            return Ok(false);
        };
        if let Err(err) = parser.set_grammar(config.grammar) {
            return Err(Error::IncompatibleGrammar(self.language, err));
        }
        parser
            .set_included_ranges(&self.ranges)
            .map_err(|_| Error::InvalidRanges)?;

        // HACK:
        // This is a workaround for a bug within the lexer (in the C library) or maybe within
        // tree-sitter-markdown which needs more debugging. When adding a new range to a combined
        // injection and passing the old tree, if the old tree doesn't already cover a wider range
        // than the newly added range, some assumptions are violated in the lexer and it tries to
        // access some invalid memory, resulting in a segfault. This workaround avoids that
        // situation by avoiding passing the old tree when the old tree's range doesn't cover the
        // total range of `self.ranges`.
        //
        // See <https://github.com/helix-editor/helix/pull/12972#issuecomment-2725410409>.
        let tree = self.parse_tree.as_ref().filter(|tree| {
            let included_ranges_range = self.ranges.first().map(|r| r.start_byte).unwrap_or(0)
                ..self.ranges.last().map(|r| r.end_byte).unwrap_or(u32::MAX);
            // Allow re-parsing the root layer even though the range is larger. The root always
            // covers `0..u32::MAX`:
            if included_ranges_range == (0..u32::MAX) {
                return true;
            }
            let tree_range = tree.root_node().byte_range();
            tree_range.start <= included_ranges_range.start
                && tree_range.end >= included_ranges_range.end
        });

        let reused = tree.is_some();
        let tree = parser
            .parse_with_timeout(source, tree, timeout)
            .ok_or(Error::Timeout)?;
        self.parse_tree = Some(tree);
        Ok(reused)
    }
}

#[derive(Debug, PartialEq, Eq, Default, Clone)]
pub(crate) struct LayerUpdateFlags {
    pub reused: bool,
    pub modified: bool,
    pub moved: bool,
    pub touched: bool,
    /// The ranges this layer covers changed, so everything derived from its old tree is stale.
    pub relocated: bool,
}
