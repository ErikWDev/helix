use helix_core::tree_sitter::{Grammar, Node, Parser};
use std::path::Path;
use std::time::Duration;

fn load(name: &str, path: &str) -> Grammar {
    unsafe { Grammar::new(name, Path::new(path)).unwrap() }
}

fn dump(node: Node, out: &mut String) {
    out.push('(');
    out.push_str(node.kind());
    out.push(' ');
    out.push_str(&node.start_byte().to_string());
    out.push('-');
    out.push_str(&node.end_byte().to_string());
    for child in node.children() {
        out.push(' ');
        dump(child, out);
    }
    out.push(')');
}

fn tree(grammar: Grammar, text: &str) -> String {
    let rope = helix_core::Rope::from_str(text);
    let mut parser = Parser::new();
    parser.set_grammar(grammar).unwrap();
    let parsed = parser
        .parse_with_timeout(rope.slice(..), None, Duration::from_secs(60))
        .unwrap();
    let mut out = String::new();
    dump(parsed.root_node(), &mut out);
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // usage: treecompare <language> <old.so> <new.so> <file>
    let (lang, old, new, file) = (&args[0], &args[1], &args[2], &args[3]);
    let text = std::fs::read_to_string(file).unwrap();
    let a = tree(load(lang, old), &text);
    let b = tree(load(lang, new), &text);
    if a == b {
        println!("OK {lang} {file} ({} nodes)", a.matches('(').count());
    } else {
        let pos = a.bytes().zip(b.bytes()).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
        let start = pos.saturating_sub(80);
        println!("MISMATCH {lang} {file} at byte {pos}");
        println!("old: {}", &a[start..(pos + 80).min(a.len())]);
        println!("new: {}", &b[start..(pos + 80).min(b.len())]);
        std::process::exit(1);
    }
}
