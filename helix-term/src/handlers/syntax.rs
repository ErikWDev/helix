use std::time::Duration;

use helix_event::{register_hook, send_blocking};
use helix_view::{
    events::DocumentDidChange,
    handlers::{Handlers, SyntaxQueriesEvent},
    DocumentId,
};
use tokio::time::Instant;

use crate::job;

/// How long after the last edit the deferred syntax queries run. Short enough that the colours
/// of an identifier or a freshly typed injection settle before they are read, long enough that
/// a burst of typing only pays for them once.
const DEBOUNCE: Duration = Duration::from_millis(50);

#[derive(Debug, Default)]
pub(super) struct SyntaxQueriesHandler {
    docs: Vec<DocumentId>,
}

impl helix_event::AsyncHook for SyntaxQueriesHandler {
    type Event = SyntaxQueriesEvent;

    fn handle_event(&mut self, event: Self::Event, _existing: Option<Instant>) -> Option<Instant> {
        if !self.docs.contains(&event.doc) {
            self.docs.push(event.doc);
        }
        Some(Instant::now() + DEBOUNCE)
    }

    fn finish_debounce(&mut self) {
        let docs = std::mem::take(&mut self.docs);
        job::dispatch_blocking(move |editor, _| {
            let mut refreshed = false;
            for doc in docs {
                if let Some(doc) = editor.documents.get_mut(&doc) {
                    refreshed |= doc.refresh_syntax_queries();
                }
            }
            if refreshed {
                helix_event::request_redraw();
            }
        })
    }
}

pub(super) fn register_hooks(handlers: &Handlers) {
    let tx = handlers.syntax_queries.clone();
    register_hook!(move |event: &mut DocumentDidChange<'_>| {
        if event.doc.syntax_queries_stale() {
            send_blocking(&tx, SyntaxQueriesEvent { doc: event.doc.id() });
        }
        Ok(())
    });
}
