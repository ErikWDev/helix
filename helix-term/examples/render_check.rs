//! Renders files through the real renderer at a narrow width and several horizontal scroll
//! offsets, and checks every cell against a render of the same lines at a width wide enough to
//! show them whole. Runs once with no annotations and once with an annotation layer present,
//! which turns off the renderer's column and line skips.
//!
//! usage: render_check <file>...

use std::sync::Arc;

use arc_swap::{access::Map, ArcSwap};
use helix_core::text_annotations::{Overlay, TextAnnotations};
use helix_core::Rope;
use helix_term::ui::{document::render_document, text_decorations::DecorationManager, EditorView};
use helix_view::{editor::Config, graphics::Rect, view::ViewPosition, Document, ViewId};
use tui::buffer::Buffer as Surface;

const HEIGHT: u16 = 24;
const WIDTH: u16 = 80;
const REFERENCE_WIDTH: u16 = 4000;

fn render(
    doc: &Document,
    loader: &helix_core::syntax::Loader,
    theme: &helix_view::Theme,
    anchor: usize,
    horizontal: usize,
    width: u16,
    annotations: &TextAnnotations,
) -> Surface {
    let area = Rect::new(0, 0, width, HEIGHT);
    let mut surface = Surface::empty(area);
    let highlighter = EditorView::doc_syntax_highlighter(doc, anchor, HEIGHT, loader);
    render_document(
        &mut surface,
        area,
        doc,
        ViewPosition {
            anchor,
            horizontal_offset: horizontal,
            vertical_offset: 0,
        },
        annotations,
        highlighter,
        Vec::new(),
        theme,
        DecorationManager::default(),
    );
    surface
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    let loader = helix_core::config::user_lang_loader().unwrap();
    let dirs: Vec<_> = std::iter::once(helix_loader::config_dir())
        .chain(helix_loader::runtime_dirs().iter().cloned())
        .collect();
    let theme = helix_view::theme::Loader::new(&dirs)
        .load("kanagawa")
        .unwrap_or_default();
    loader.set_scopes(theme.scopes().to_vec());
    let loader_swap = Arc::new(ArcSwap::from_pointee(loader));
    let config = Arc::new(ArcSwap::from_pointee(Config::default()));

    let mut compared = 0usize;
    let mut bad = 0usize;
    for file in &files {
        let Ok(source) = std::fs::read_to_string(file) else { continue };
        let mut doc = Document::from(
            Rope::from_str(&source),
            None,
            Arc::new(Map::new(Arc::clone(&config), |config: &Config| config)),
            Arc::clone(&loader_swap),
        );
        doc.ensure_view_init(ViewId::default());
        doc.set_path(Some(std::path::Path::new(file)));
        let loader = loader_swap.load();
        doc.detect_language(&loader);
        if doc.syntax().is_none() {
            continue;
        }
        let text = doc.text().slice(..);
        let lines = text.len_lines();
        // An overlay on the last character of the document is never on screen here, but its
        // presence makes the annotations non-empty.
        let overlay = [Overlay::new(text.len_chars().saturating_sub(1), "~")];
        let mut with_overlay = TextAnnotations::default();
        with_overlay.add_overlay(&overlay, None);
        let empty = TextAnnotations::default();
        let mut reported = 0;

        let mut top = 0;
        while top + 1 < lines.saturating_sub(HEIGHT as usize) || top == 0 {
            let anchor = text.line_to_char(top);
            let reference = render(&doc, &loader, &theme, anchor, 0, REFERENCE_WIDTH, &empty);
            for (label, annotations) in [("plain", &empty), ("annotated", &with_overlay)] {
                for horizontal in [0usize, 5, 40, 79, 80, 81, 120, 160] {
                    let got = render(&doc, &loader, &theme, anchor, horizontal, WIDTH, annotations);
                    for row in 0..HEIGHT {
                        let line = top + row as usize;
                        if line + 3 >= lines {
                            break;
                        }
                        let content = text.line(line);
                        // Columns equal bytes only on plain-ASCII lines.
                        if content.chars().any(|c| !c.is_ascii() || c == '\t') {
                            continue;
                        }
                        for x in 0..WIDTH {
                            let want = &reference[(x + horizontal as u16, row)];
                            let have = &got[(x, row)];
                            compared += 1;
                            if (have.symbol(), have.fg, have.bg, have.modifier)
                                != (want.symbol(), want.fg, want.bg, want.modifier)
                            {
                                bad += 1;
                                if reported < 4 {
                                    reported += 1;
                                    println!(
                                        "{file}:{} [{label} h={horizontal}] col {}: got {:?} {:?} want {:?} {:?}",
                                        line + 1,
                                        x as usize + horizontal,
                                        have.symbol(),
                                        have.fg,
                                        want.symbol(),
                                        want.fg
                                    );
                                }
                                break;
                            }
                        }
                    }
                }
            }
            top += HEIGHT as usize;
            if top + 1 >= lines {
                break;
            }
        }
    }
    println!("{} files, {compared} cells compared, {bad} rows differ", files.len());
}
