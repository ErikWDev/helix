//! Keeping the analysis tree-sitter computes for a query.

use tree_sitter::{
    query::{InvalidPredicateError, ParseError, UserPredicate},
    Grammar, Pattern, Query,
};

/// Keeps query analyses between compiles.
///
/// Compiling a query makes tree-sitter walk the grammar's whole parse table to work out which
/// steps are guaranteed to match and which patterns can appear inside repetitions. That is a
/// pure function of the grammar and the query text, but it costs tens of milliseconds on large
/// grammars, so a caller that compiles the same queries on every launch can keep the results.
pub trait QueryAnalysisStore {
    /// The analysis previously stored for `query` with this grammar, if any.
    fn load(&self, grammar: Grammar, query: &str) -> Option<Vec<u8>>;
    /// Remembers the analysis computed for `query`, to be returned by [`Self::load`].
    fn store(&self, grammar: Grammar, query: &str, analysis: &[u8]);
}

/// A store that keeps nothing.
impl QueryAnalysisStore for () {
    fn load(&self, _grammar: Grammar, _query: &str) -> Option<Vec<u8>> {
        None
    }
    fn store(&self, _grammar: Grammar, _query: &str, _analysis: &[u8]) {}
}

pub(crate) fn compile_query(
    grammar: Grammar,
    source: &str,
    store: &dyn QueryAnalysisStore,
    custom_predicate: impl FnMut(Pattern, UserPredicate) -> Result<(), InvalidPredicateError>,
) -> Result<Query, ParseError> {
    let cached = store.load(grammar, source);
    let (query, analysis) =
        Query::new_with_analysis(grammar, source, cached.as_deref(), custom_predicate)?;
    if let Some(analysis) = &analysis {
        store.store(grammar, source, analysis);
    }
    Ok(query)
}
