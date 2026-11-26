// Prints a binary preview to stdout, for eyeballing formats. Set TIME=1 for timings.
fn main() {
    let path = std::env::args().nth(1).expect("usage: show_preview <file>");
    let theme = helix_view::Theme::default();
    let path = std::path::Path::new(&path);
    if std::env::var_os("TIME").is_some() {
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let lines = helix_term::ui::preview::binary(path, &theme, 60, 30);
            eprintln!("{:>8.1} ms  ({} lines)", start.elapsed().as_secs_f64() * 1000.0, lines.len());
        }
        return;
    }
    for spans in helix_term::ui::preview::binary(path, &theme, 60, 30) {
        let line: String = spans.0.iter().map(|s| s.content.as_ref()).collect();
        println!("{line}");
    }
}
