//! Checks that highlighting a window of a line gives the same highlights as highlighting the
//! whole document, for every line of the given files and several horizontal scroll offsets.
//!
//! usage: highlight_windows [--width N] <file>...

use helix_core::syntax::{self, HighlightEvent, Highlight};
use helix_core::{Rope, RopeSlice};

fn stacks(
    syntax: &syntax::Syntax,
    text: RopeSlice,
    loader: &syntax::Loader,
    range: std::ops::Range<u32>,
    seek: Option<std::ops::Range<u32>>,
) -> Vec<Vec<Highlight>> {
    let mut highlighter = syntax.highlighter(text, loader, range.clone());
    let window = match seek {
        Some(window) => {
            highlighter.seek(window.clone());
            window
        }
        None => range,
    };
    let mut stack: Vec<Highlight> = Vec::new();
    let mut out = Vec::with_capacity((window.end - window.start) as usize);
    let mut pos = highlighter.next_event_offset();
    for byte in window.start..window.end {
        while byte >= pos {
            let (event, highlights) = highlighter.advance();
            if event == HighlightEvent::Refresh {
                stack.clear();
            }
            stack.extend(highlights);
            pos = highlighter.next_event_offset();
        }
        out.push(stack.clone());
    }
    out
}

/// Bytes of the plain-ASCII prefix (one cell per byte), as the renderer's skip computes it.
fn plain_prefix(bytes: &[u8], max: usize) -> usize {
    bytes
        .iter()
        .take(max)
        .take_while(|b| b.is_ascii() && !matches!(b, b'\t' | b'\n' | b'\r'))
        .count()
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut width = 80usize;
    if args.first().map(String::as_str) == Some("--width") {
        width = args[1].parse().unwrap();
        args.drain(..2);
    }

    let loader = helix_core::config::user_lang_loader().unwrap();
    let theme_loader = helix_view::theme::Loader::new(&[helix_loader::config_dir()]
        .into_iter()
        .chain(helix_loader::runtime_dirs().iter().cloned())
        .collect::<Vec<_>>());
    let theme = theme_loader.load("kanagawa").unwrap_or_default();
    loader.set_scopes(theme.scopes().to_vec());

    let mut total_lines = 0usize;
    let mut total_windows = 0usize;
    let mut bad_windows = 0usize;
    for file in &args {
        let Ok(source) = std::fs::read_to_string(file) else { continue };
        let Some(language) = loader.language_for_filename(std::path::Path::new(file)) else {
            continue;
        };
        let rope = Rope::from_str(&source);
        let text = rope.slice(..);
        let Ok(syntax) = syntax::Syntax::new(text, language, &loader) else { continue };
        let len = text.len_bytes() as u32;
        let reference = stacks(&syntax, text, &loader, 0..len, None);
        let bytes = source.as_bytes();
        let mut reported = 0;
        for line in 0..text.len_lines() {
            let line_start = text.line_to_byte(line);
            let line_end = text.line_to_byte(line + 1);
            if line_start >= line_end {
                continue;
            }
            total_lines += 1;
            for offset in [0usize, 1, 7, 20, 40, 80, 120, 200] {
                // The renderer skips `offset` cells, one byte each while the prefix is plain.
                let skipped = plain_prefix(&bytes[line_start..line_end], offset);
                if skipped < offset && offset > 0 {
                    continue;
                }
                let start = line_start + skipped;
                if start >= line_end {
                    continue;
                }
                let visible =
                    plain_prefix(&bytes[start..line_end], width);
                let end = if visible == width { start + width } else { line_end };
                total_windows += 1;
                let got = stacks(
                    &syntax,
                    text,
                    &loader,
                    line_start as u32..line_end as u32,
                    Some(start as u32..end as u32),
                );
                let want = &reference[start..end];
                // A highlight repeated directly on top of itself renders the same.
                let norm = |h: &Vec<Highlight>| {
                    let mut h = h.clone();
                    h.dedup();
                    h
                };
                if let Some(i) = got.iter().zip(want).position(|(a, b)| norm(a) != norm(b)) {
                    bad_windows += 1;
                    if reported < 3 {
                        reported += 1;
                        let at = start + i;
                        let scopes = loader.scopes();
                        let name = |h: &Vec<Highlight>| {
                            h.iter()
                                .map(|h| scopes[h.idx()].clone())
                                .collect::<Vec<_>>()
                                .join(">")
                        };
                        println!(
                            "{file}:{}: offset {offset}: byte {} ({:?}) window {:?} got [{}] want [{}]",
                            line + 1,
                            at - line_start,
                            source[at..].chars().next().unwrap_or(' '),
                            (start - line_start)..(end - line_start),
                            name(&got[i]),
                            name(&want[i]),
                        );
                        println!("    {}", source[line_start..line_end].trim_end());
                    }
                }
            }
        }
    }
    println!(
        "{} files, {total_lines} lines, {total_windows} windows, {bad_windows} differ from whole-document highlighting",
        args.len()
    );
}
