//! Benchmarks for drawing a screen of a document: what a frame costs with and without
//! highlighting, which is what scrolling pays per keypress.

use std::{hint::black_box, sync::Arc};

use arc_swap::{access::Map, ArcSwap};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use helix_core::{syntax, text_annotations::TextAnnotations, Rope};
use helix_term::ui::{document::render_document, text_decorations::DecorationManager, EditorView};
use helix_view::{editor::Config, graphics::Rect, view::ViewPosition, Document, Theme, ViewId};
use tui::buffer::Buffer as Surface;

const UNIT: &str = "
static unsigned long compute(const unsigned int *values, unsigned int n, unsigned int scale) {
    unsigned long total = 0;
    for (unsigned int i = 0; i < n; i++) {
        unsigned long weighted = (unsigned long)values[i] * (scale + i);
        if (weighted % 3 == 0) { total += weighted; } else { total -= weighted / 2; }
    }
    return total;
}
";

fn document(text: &str, language: Option<&str>) -> (Document, Arc<ArcSwap<syntax::Loader>>) {
    let config = Arc::new(ArcSwap::from_pointee(Config::default()));
    let loader = Arc::new(ArcSwap::from_pointee(
        helix_core::config::default_lang_loader(),
    ));
    let mut doc = Document::from(
        Rope::from_str(text),
        None,
        Arc::new(Map::new(Arc::clone(&config), |config: &Config| config)),
        Arc::clone(&loader),
    );
    doc.ensure_view_init(ViewId::default());
    if let Some(language) = language {
        doc.set_language_by_language_id(language, &loader.load())
            .unwrap();
    }
    (doc, loader)
}

fn frame(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame");
    let text = UNIT.repeat((256usize * 1024).div_ceil(UNIT.len()));
    let theme = Theme::default();
    // A large terminal, where a frame costs the most.
    let area = Rect::new(0, 0, 200, 50);

    for language in [None, Some("c")] {
        let (doc, loader) = document(&text, language);
        let name = language.unwrap_or("no-syntax");
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let mut surface = Surface::empty(area);
            // Scroll a line per iteration so no frame repeats the last one's work.
            let mut line = 0usize;
            b.iter(|| {
                line = (line + 1) % 1000;
                let anchor = doc.text().line_to_char(line);
                let offset = ViewPosition {
                    anchor,
                    horizontal_offset: 0,
                    vertical_offset: 0,
                };
                let loader = loader.load();
                let highlighter =
                    EditorView::doc_syntax_highlighter(&doc, anchor, area.height, &loader);
                render_document(
                    &mut surface,
                    area,
                    &doc,
                    offset,
                    &TextAnnotations::default(),
                    highlighter,
                    Vec::new(),
                    &theme,
                    DecorationManager::default(),
                );
                black_box(&surface);
            });
        });
    }
    group.finish();
}

/// Splits the cost of a highlighted frame: building the highlighter for the viewport, versus
/// drawing with it.
fn highlighting(c: &mut Criterion) {
    let mut group = c.benchmark_group("highlighting");
    let text = UNIT.repeat((256usize * 1024).div_ceil(UNIT.len()));
    let (doc, loader) = document(&text, Some("c"));
    let area = Rect::new(0, 0, 200, 50);

    // The same code with the comments stripped, to price the comment injections helix adds for
    // every comment in view.
    let bare: String = UNIT
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let bare = bare.repeat((256usize * 1024).div_ceil(bare.len()));
    let (bare_doc, bare_loader) = document(&bare, Some("c"));
    group.bench_function("drain_events_no_comments", |b| {
        let mut line = 0usize;
        b.iter(|| {
            line = (line + 1) % 1000;
            let anchor = bare_doc.text().line_to_char(line);
            let loader = bare_loader.load();
            let Some(mut highlighter) =
                EditorView::doc_syntax_highlighter(&bare_doc, anchor, area.height, &loader)
            else {
                return;
            };
            let end = anchor + 200 * 50;
            while highlighter.next_event_offset() != u32::MAX
                && (highlighter.next_event_offset() as usize) < end
            {
                black_box(highlighter.advance());
            }
        });
    });

    group.bench_function("build_highlighter", |b| {
        let mut line = 0usize;
        b.iter(|| {
            line = (line + 1) % 1000;
            let anchor = doc.text().line_to_char(line);
            let loader = loader.load();
            black_box(EditorView::doc_syntax_highlighter(
                &doc,
                anchor,
                area.height,
                &loader,
            ));
        });
    });

    // Draining every highlight event the viewport produces, without drawing anything.
    group.bench_function("drain_events", |b| {
        let mut line = 0usize;
        b.iter(|| {
            line = (line + 1) % 1000;
            let anchor = doc.text().line_to_char(line);
            let loader = loader.load();
            let Some(mut highlighter) =
                EditorView::doc_syntax_highlighter(&doc, anchor, area.height, &loader)
            else {
                return;
            };
            let end = anchor + 200 * 50;
            while highlighter.next_event_offset() != u32::MAX
                && (highlighter.next_event_offset() as usize) < end
            {
                black_box(highlighter.advance());
            }
        });
    });
    group.finish();
}

criterion_group!(benches, frame, highlighting);
criterion_main!(benches);
