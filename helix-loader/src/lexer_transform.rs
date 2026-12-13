//! Rewrites generated tree-sitter lexers to scan runs of bytes in bulk.
//!
//! A generated lexer's content states accept a token and then advance one character at a time,
//! with a guard that is usually a predicate over `lookahead` (for example, "not a quote, not a
//! backslash, not a line break"). When such a state loops to itself, the per-character loop can
//! be replaced by one `lexer->skip_run` call with a 256-bit stop mask. The original guard is
//! kept and re-evaluated after the run, so a byte the run stops at (a guard byte, a line break,
//! a non-ASCII character or the end of the chunk/range) is handled exactly as before.
//!
//! Only states whose whole body is an optional `ACCEPT_TOKEN`, one self-`ADVANCE`, and
//! `END_STATE()` are touched, and only when the guard parses as a conjunction of
//! `lookahead != <byte>` atoms. Anything else is left as generated.

/// The generated lexer body after `static bool ts_lex(...) {`, rewritten where possible.
pub fn transform_lexer(source: &str) -> (String, usize) {
    let Some(fn_start) = source.find("static bool ts_lex(") else {
        return (source.to_owned(), 0);
    };
    let Some(open) = source[fn_start..].find('{').map(|i| i + fn_start) else {
        return (source.to_owned(), 0);
    };
    let Some(close) = matching_brace(source, open) else {
        return (source.to_owned(), 0);
    };
    let body = &source[open + 1..close];

    let mut lines = Vec::new();
    for line in body.split_inclusive('\n') {
        lines.push(line);
    }

    let mut out = String::with_capacity(source.len() + 512);
    let mut count = 0;
    let mut i = 0;
    while i < lines.len() {
        let Some(case_id) = case_id_of(lines[i]) else {
            out.push_str(lines[i]);
            i += 1;
            continue;
        };
        let start = i;
        i += 1;
        while i < lines.len() && case_id_of(lines[i]).is_none() {
            i += 1;
        }
        let block = &lines[start..i];
        match rewrite_case(case_id, block) {
            Some(rewritten) => {
                out.push_str(&rewritten);
                count += 1;
            }
            None => {
                for line in block {
                    out.push_str(line);
                }
            }
        }
    }

    if count == 0 {
        return (source.to_owned(), 0);
    }
    let mut result = String::with_capacity(source.len() + 512);
    result.push_str(&source[..open + 1]);
    result.push_str(&out);
    result.push_str(&source[close..]);
    (result, count)
}

/// Adds the `skip_run` hook to a generated `tree_sitter/parser.h`. Returns `None` when the
/// header does not define `TSLexer` in the expected form.
pub fn patch_parser_header(header: &str) -> Option<String> {
    if header.contains("skip_run") {
        return Some(header.to_owned());
    }
    let start = header.find("struct TSLexer {")?;
    let end = header[start..].find("\n};")? + start;
    let mut out = String::with_capacity(header.len() + 80);
    out.push_str(&header[..end]);
    out.push_str("\n  void (*skip_run)(TSLexer *, const uint8_t *stop_mask);");
    out.push_str(&header[end..]);
    Some(out)
}

fn case_id_of(line: &str) -> Option<u32> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("case ")?;
    let rest = rest.strip_suffix(':')?;
    rest.trim().parse().ok()
}

fn rewrite_case(case_id: u32, block: &[&str]) -> Option<String> {
    let case_line = block.first()?;
    let indent_len = case_line.len() - case_line.trim_start().len();
    let indent = &case_line[..indent_len];
    let stmt_indent = format!("{indent}  ");

    let statements = block[1..]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let compact = statements.join(" ");

    let mut rest = compact.trim();
    let mut accept: Option<String> = None;
    if let Some(after) = rest.strip_prefix("ACCEPT_TOKEN(") {
        let end = after.find(");")?;
        let symbol = &after[..end];
        if symbol.contains(')') || symbol.contains('(') {
            return None;
        }
        accept = Some(format!("ACCEPT_TOKEN({symbol});"));
        rest = after[end + 2..].trim_start();
    }

    let rest = rest.strip_prefix("if (")?;
    let advance_at = rest.rfind(") ADVANCE(")?;
    let condition = &rest[..advance_at];
    // Only a plain conjunction of byte comparisons is supported; anything else stays as
    // generated.
    if condition.contains('(') || condition.contains(')') || condition.contains("ADVANCE") {
        return None;
    }
    let after = &rest[advance_at + ") ADVANCE(".len()..];
    let end = after.find(");")?;
    let target: u32 = after[..end].trim().parse().ok()?;
    let tail = after[end + 2..].trim();
    if target != case_id || tail != "END_STATE();" {
        return None;
    }
    if rest[..advance_at].contains("ADVANCE") {
        return None;
    }

    let stops = parse_condition(condition)?;
    let mut mask = [0u8; 32];
    for byte in 0..=255u16 {
        let byte = byte as u8;
        let allowed = !stops.contains(&byte);
        // Newlines and non-ASCII bytes are left to the normal path: they change the row or need
        // decoding, and the run must not step over them.
        if !allowed || byte == 0 || byte == b'\n' || byte >= 0x80 {
            mask[(byte >> 3) as usize] |= 1 << (byte & 7);
        }
    }
    let mask = mask
        .iter()
        .map(|byte| byte.to_string())
        .collect::<Vec<_>>()
        .join(", ");

    let mut out = String::new();
    out.push_str(case_line);
    if let Some(accept) = accept {
        out.push_str(&format!("{stmt_indent}{accept}\n"));
    }
    out.push_str(&format!(
        "{stmt_indent}{{ static const uint8_t helix_stop_mask[32] = {{ {mask} }}; lexer->skip_run(lexer, helix_stop_mask); }}\n"
    ));
    out.push_str(&format!("{stmt_indent}lookahead = lexer->lookahead;\n"));
    out.push_str(&format!("{stmt_indent}if ({condition}) ADVANCE({target});\n"));
    out.push_str(&format!("{stmt_indent}END_STATE();\n"));
    Some(out)
}

/// Parses `lookahead != X && lookahead != Y ...`, returning the bytes that stop the run.
fn parse_condition(condition: &str) -> Option<Vec<u8>> {
    if condition.contains('|') {
        return None;
    }
    let mut stops = Vec::new();
    for atom in condition.split("&&") {
        let atom = atom.trim();
        let literal = atom.strip_prefix("lookahead != ")?;
        let byte = parse_byte_literal(literal.trim())?;
        stops.push(byte);
    }
    if stops.is_empty() {
        None
    } else {
        Some(stops)
    }
}

fn parse_byte_literal(text: &str) -> Option<u8> {
    if let Some(hex) = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
    {
        return u8::from_str_radix(hex, 16).ok();
    }
    if let Some(inner) = text.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        let bytes = inner.as_bytes();
        if bytes.len() == 1 && bytes[0] != b'\\' {
            return Some(bytes[0]);
        }
        if bytes.first() == Some(&b'\\') {
            return match &bytes[1..] {
                b"n" => Some(b'\n'),
                b"t" => Some(b'\t'),
                b"r" => Some(b'\r'),
                b"0" => Some(0),
                b"\\" => Some(b'\\'),
                b"'" => Some(b'\''),
                b"\"" => Some(b'"'),
                b"a" => Some(7),
                b"b" => Some(8),
                b"f" => Some(12),
                b"v" => Some(11),
                _ => None,
            };
        }
        return None;
    }
    text.parse::<u8>().ok()
}

fn matching_brace(source: &str, open: usize) -> Option<usize> {
    #[derive(Clone, Copy)]
    enum State {
        Normal,
        Char,
        Str,
        LineComment,
        BlockComment,
    }
    let bytes = source.as_bytes();
    let mut depth = 0i32;
    let mut state = State::Normal;
    let mut i = open;
    while i < bytes.len() {
        match state {
            State::Normal => match bytes[i] {
                b'\'' => state = State::Char,
                b'"' => state = State::Str,
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    state = State::LineComment;
                    i += 1;
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    state = State::BlockComment;
                    i += 1;
                }
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            },
            State::Char => {
                if bytes[i] == b'\\' {
                    i += 1;
                } else if bytes[i] == b'\'' {
                    state = State::Normal;
                }
            }
            State::Str => {
                if bytes[i] == b'\\' {
                    i += 1;
                } else if bytes[i] == b'"' {
                    state = State::Normal;
                }
            }
            State::LineComment => {
                if bytes[i] == b'\n' {
                    state = State::Normal;
                }
            }
            State::BlockComment => {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    state = State::Normal;
                    i += 1;
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEXER: &str = r#"static bool ts_lex(TSLexer *lexer, TSStateId state) {
  START_LEXER();
  switch (state) {
    case 0:
      if (lookahead == '"') ADVANCE(1);
      END_STATE();
    case 1:
      ACCEPT_TOKEN(sym_content);
      if (lookahead != 0 &&
          lookahead != '\n' &&
          lookahead != '"' &&
          lookahead != '\\') ADVANCE(1);
      END_STATE();
    case 2:
      if (lookahead == 'x') ADVANCE(1);
      if (lookahead == 'y') ADVANCE(2);
      END_STATE();
  }
}
"#;

    #[test]
    fn rewrites_simple_self_loop() {
        let (out, count) = transform_lexer(LEXER);
        assert_eq!(count, 1);
        assert!(out.contains("lexer->skip_run(lexer, helix_stop_mask)"));
        assert!(out.contains("lookahead = lexer->lookahead;"));
        // The fallback guard and accept are preserved.
        assert!(out.contains("ACCEPT_TOKEN(sym_content);"));
        assert!(out.contains("if (lookahead != 0 && lookahead != '\\n' && lookahead != '\"' && lookahead != '\\\\') ADVANCE(1);"));
        // State 2 has two ADVANCEs, so it is untouched.
        assert!(out.contains("if (lookahead == 'x') ADVANCE(1);"));
    }

    #[test]
    fn mask_stops_at_guard_bytes() {
        let (out, _) = transform_lexer(LEXER);
        let mask_line = out
            .lines()
            .find(|line| line.contains("helix_stop_mask"))
            .unwrap();
        assert!(mask_line.contains("lexer->skip_run"));
        // Compute the mask the same way the rewrite does and check a few bytes.
        let stops = parse_condition("lookahead != 0 && lookahead != '\\n' && lookahead != '\"' && lookahead != '\\\\'").unwrap();
        assert!(stops.contains(&0));
        assert!(stops.contains(&b'\n'));
        assert!(stops.contains(&b'"'));
        assert!(stops.contains(&b'\\'));
        assert!(!stops.contains(&b'a'));
    }

    #[test]
    fn patches_header() {
        let header = "typedef struct TSLexer TSLexer;\n\nstruct TSLexer {\n  int32_t lookahead;\n  void (*advance)(TSLexer *, bool);\n};\n";
        let patched = patch_parser_header(header).unwrap();
        assert!(patched.contains("void (*skip_run)(TSLexer *, const uint8_t *stop_mask);"));
        assert!(patched.ends_with("};\n"));
    }
}
