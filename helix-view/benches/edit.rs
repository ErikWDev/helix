//! Benchmarks for the per-keystroke edit path: what inserting one character into a document
//! costs before anything is drawn.

use std::{hint::black_box, sync::Arc};

use arc_swap::{access::Map, ArcSwap};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use helix_core::{Rope, Selection, Transaction};
use helix_view::{editor::Config, Document, ViewId};

/// A chunk of valid C, repeated to reach a given size.
const UNIT: &str = "
// A comment about compute, long enough to type inside of.
static unsigned long compute(const unsigned int *values, unsigned int n, unsigned int scale) {
    unsigned long total = 0;
    for (unsigned int i = 0; i < n; i++) {
        unsigned long weighted = (unsigned long)values[i] * (scale + i);
        if (weighted % 3 == 0) { total += weighted; } else { total -= weighted / 2; }
    }
    return total;
}
";

fn source(bytes: usize) -> String {
    UNIT.repeat(bytes.div_ceil(UNIT.len()))
}

/// The scopes a theme highlights, which is what turns on the locals query in the editor.
fn configure_scopes(loader: &helix_core::syntax::Loader) {
    let theme: toml::Value =
        toml::from_str(include_str!("../../runtime/themes/onedark.toml")).unwrap();
    let scopes = theme
        .as_table()
        .unwrap()
        .keys()
        .filter(|key| !key.starts_with("ui.") && *key != "palette")
        .cloned()
        .collect();
    loader.set_scopes(scopes);
}

/// Real files from this repository, which is what editing one actually costs.
fn real_rust(c: &mut Criterion) {
    let mut group = c.benchmark_group("real_rust");
    for (name, text) in [
        ("commands.rs", include_str!("../../helix-term/src/commands.rs")),
        ("document.rs", include_str!("../src/document.rs")),
    ] {
        let at = text.len() / 2;
        // Land on a character boundary inside the file.
        let at = text[..at].rfind('\n').unwrap_or(0) + 1;
        let at_chars = text[..at].chars().count();
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let mut doc = document(text, Some("rust"));
            b.iter(|| round_trip(&mut doc, at_chars, "x"));
        });
    }
    group.finish();
}

fn document(text: &str, language: Option<&str>) -> Document {
    let config = Arc::new(ArcSwap::from_pointee(Config::default()));
    let loader = Arc::new(ArcSwap::from_pointee(
        helix_core::config::default_lang_loader(),
    ));
    configure_scopes(&loader.load());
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
    doc
}

/// Applies an insertion and then its inverse, so each iteration leaves the document as it
/// found it and the timing is of a steady state rather than of a slowly growing token.
fn round_trip(doc: &mut Document, at: usize, text: &str) {
    let insert =
        Transaction::change(doc.text(), [(at, at, Some(text.into()))].into_iter())
            .with_selection(Selection::point(at + text.len()));
    black_box(doc.apply(&insert, ViewId::default()));
    let remove = Transaction::change(
        doc.text(),
        [(at, at + text.len(), None)].into_iter(),
    )
    .with_selection(Selection::point(at));
    black_box(doc.apply(&remove, ViewId::default()));
}

/// Where in a document an edit lands changes what the parser has to redo.
fn insert_char(c: &mut Criterion) {
    let mut group = c.benchmark_group("insert_char");
    for kb in [8usize, 128, 512] {
        let text = source(kb * 1024);
        // All three positions sit in the middle of the document, in the same repeated unit.
        let unit_start = (text.len() / 2 / UNIT.len()) * UNIT.len();
        let in_comment = unit_start + UNIT.find("about").unwrap();
        let in_identifier = unit_start + UNIT.find("compute").unwrap() + 3;
        let at_statement = unit_start + UNIT.find("unsigned long total").unwrap();

        for (what, at, insert) in [
            ("comment", in_comment, "x"),
            ("identifier", in_identifier, "x"),
            // Leaves the statement unparseable, which is what typing mid-line really does.
            ("error", at_statement, "zz "),
        ] {
            for language in [None, Some("c")] {
                let name = format!("{}KiB/{}/{}", kb, language.unwrap_or("no-syntax"), what);
                group.bench_function(BenchmarkId::from_parameter(name), |b| {
                    let mut doc = document(&text, language);
                    b.iter(|| round_trip(&mut doc, at, insert));
                });
            }
        }
    }
    group.finish();
}

/// A full parse of the same documents, to compare against the incremental reparse above.
fn full_parse(c: &mut Criterion) {
    let mut group = c.benchmark_group("full_parse");
    let loader = helix_core::config::default_lang_loader();
    let language = loader.language_for_name("c").unwrap();
    for kb in [8usize, 128, 512] {
        let text = Rope::from_str(&source(kb * 1024));
        group.bench_function(BenchmarkId::from_parameter(format!("{kb}KiB")), |b| {
            b.iter(|| {
                black_box(helix_core::Syntax::new(text.slice(..), language, &loader).unwrap());
            });
        });
    }
    group.finish();
}

/// Where the edit sits in the document, to tell re-lexing to the end of the file apart from
/// work that is done over the whole document regardless.
fn edit_position(c: &mut Criterion) {
    let mut group = c.benchmark_group("edit_position");
    let text = source(512 * 1024);
    let units = text.len() / UNIT.len();
    for (name, unit) in [("start", 1), ("middle", units / 2), ("end", units.saturating_sub(2))] {
        let at = unit * UNIT.len() + UNIT.find("compute").unwrap() + 3;
        group.bench_function(BenchmarkId::from_parameter(name), |b| {
            let mut doc = document(&text, Some("c"));
            b.iter(|| round_trip(&mut doc, at, "x"));
        });
    }
    group.finish();
}

criterion_group!(benches, real_rust, insert_char, full_parse, edit_position);
criterion_main!(benches);
