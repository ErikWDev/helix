use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs};

fn main() {
    if env::var_os("DISABLED_TS_BUILD").is_some() {
        return;
    }
    println!("cargo:rerun-if-env-changed=HELIX_TS_PGO");
    let mut config = cc::Build::new();

    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"));
    let include_path = manifest_path.join("vendor/include");
    let src_path = manifest_path.join("vendor/src");
    for entry in fs::read_dir(&src_path).unwrap() {
        let entry = entry.unwrap();
        let path = src_path.join(entry.file_name());
        println!("cargo:rerun-if-changed={}", path.to_str().unwrap());
    }

    config
        .flag_if_supported("-std=c11")
        .flag_if_supported("-fvisibility=hidden")
        .flag_if_supported("-Wshadow")
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-incompatible-pointer-types")
        .include(&src_path)
        .include(&include_path)
        .define("_POSIX_C_SOURCE", "200112L")
        .define("_DEFAULT_SOURCE", None)
        .warnings(false);

    // The parser is one of the slowest things Helix does, and its hot loop is a per-character
    // state machine whose branches are hard to predict from source alone. Build the runtime
    // with a profile gathered by parsing a generated document at build time when the toolchain
    // supports it; otherwise build normally.
    match profile_data(manifest_path, &src_path, &include_path) {
        Some(profdata) => {
            config.flag(&format!("-fprofile-instr-use={}", profdata.display()));
        }
        None => {}
    }

    config
        .file(src_path.join("lib.c"))
        .compile("tree-sitter");
}

/// Builds the runtime once with instrumentation, runs a small parser over a generated workload,
/// merges the profile and returns its path. Returns `None` when this is not a native clang
/// build with `llvm-profdata` available and this checkout has the JSON grammar source.
fn profile_data(
    manifest_path: &Path,
    src_path: &Path,
    include_path: &Path,
) -> Option<PathBuf> {
    if env::var_os("HELIX_TS_PGO").is_some_and(|v| v == std::ffi::OsStr::new("0")) {
        return None;
    }
    if env::var("TARGET").ok()? != env::var("HOST").ok()? {
        return None;
    }
    let compiler = cc::Build::new().get_compiler();
    if !compiler.is_like_clang() {
        return None;
    }
    let profdata_tool = find_in_path("llvm-profdata")?;
    let json_src = manifest_path
        .join("../../runtime/grammars/sources/json/src")
        .canonicalize()
        .ok()?;
    let json_parser = json_src.join("parser.c");
    if !json_parser.exists() {
        return None;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR")?);
    let trainer = out.join("pgo_train.c");
    let profraw = out.join("ts_runtime.profraw");
    let profdata = out.join("ts_runtime.profdata");
    let exe = out.join("pgo_train");
    fs::write(&trainer, TRAINER).ok()?;

    let compile = |generate: bool| -> bool {
        let mut cmd = Command::new(compiler.path());
        for (key, value) in compiler.env() {
            cmd.env(key, value);
        }
        // The host's own default target is the one whose profiling runtime is installed;
        // cc's explicit `--target` makes clang look for one under a triple that may not exist.
        for arg in compiler.args() {
            if !arg.to_string_lossy().starts_with("--target=") {
                cmd.arg(arg);
            }
        }
        cmd.args(["-O3", "-std=c11", "-fvisibility=hidden"]);
        // Match the flags cc passes to the real build (notably `-march=native`).
        if let Ok(target) = env::var("TARGET") {
            let key = format!("CFLAGS_{}", target.replace('-', "_"));
            if let Some(flags) = env::var_os(&key).or_else(|| env::var_os("CFLAGS")) {
                cmd.args(flags.to_string_lossy().split_whitespace());
            }
        }
        cmd
            .arg("-I")
            .arg(src_path)
            .arg("-I")
            .arg(include_path)
            .arg("-I")
            .arg(&json_src)
            .arg("-D_POSIX_C_SOURCE=200112L")
            .arg("-D_DEFAULT_SOURCE");
        if generate {
            cmd.arg(format!("-fprofile-instr-generate={}", profraw.display()));
        }
        cmd.arg("-w")
            .arg(&trainer)
            .arg(src_path.join("lib.c"))
            .arg(&json_parser)
            .arg("-o")
            .arg(&exe)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };

    if !compile(true) {
        return None;
    }
    if !Command::new(&exe)
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
    {
        return None;
    }
    let merged = Command::new(profdata_tool)
        .arg("merge")
        .arg("-o")
        .arg(&profdata)
        .arg(&profraw)
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !merged {
        return None;
    }
    let _ = fs::remove_file(&exe);
    let _ = fs::remove_file(&profraw);
    Some(profdata)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Parses a few megabytes of generated JSON so the profile covers the lexer, subtree summaries
/// and the parser's stack handling, including long string tokens.
const TRAINER: &str = r#"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <tree_sitter/api.h>

extern const TSLanguage *tree_sitter_json(void);

int main(void) {
  size_t cap = 6u << 20;
  char *buf = malloc(cap);
  size_t len = 0;
  len += (size_t)sprintf(buf, "[");
  for (int i = 0; i < 20000 && len < cap - 9000; i++) {
    len += (size_t)sprintf(
      buf + len,
      "{\"id\":%d,\"name\":\"node_%d\",\"tags\":[\"a\",\"b\",\"c\"],"
      "\"nested\":{\"x\":%.3f,\"ok\":true,\"s\":\"some longer text value %d with words\"},"
      "\"doc\":\"%.2000s\"},",
      i, i, i * 0.5, i, "the quick brown fox jumps over the lazy dog and keeps running through the fields. ");
    if (len > cap - 9000) break;
  }
  len += (size_t)sprintf(buf + len, "null]");

  TSParser *parser = ts_parser_new();
  ts_parser_set_language(parser, tree_sitter_json());
  for (int i = 0; i < 5; i++) {
    TSTree *tree = ts_parser_parse_string(parser, NULL, buf, (uint32_t)len);
    if (!tree) return 1;
    ts_tree_delete(tree);
  }
  ts_parser_delete(parser);
  free(buf);
  return 0;
}
"#;
