mod grammar;
mod node;
mod parser;
pub mod query;
mod query_cursor;
mod tree;
mod tree_cursor;

#[cfg(feature = "ropey")]
mod ropey;
#[cfg(feature = "ropey")]
pub use ropey::RopeInput;

use std::ops;

pub use grammar::{Grammar, IncompatibleGrammarError};
pub use node::Node;
pub use parser::{ParseOptions, ParseState, Parser, ParserInputRaw};
pub use query::{Capture, Pattern, Query, QueryStr};
pub use query_cursor::{InactiveQueryCursor, MatchedNode, MatchedNodeIdx, QueryCursor, QueryMatch};
pub use tree::{InputEdit, Tree};
pub use tree_cursor::TreeCursor;

/// Replaces the allocator the tree-sitter runtime uses for everything it allocates.
///
/// # Safety
///
/// Must be called before any other tree-sitter function, and the four functions must have
/// C `malloc`/`calloc`/`realloc`/`free` semantics.
pub unsafe fn set_allocator(
    malloc: unsafe extern "C" fn(usize) -> *mut std::ffi::c_void,
    calloc: unsafe extern "C" fn(usize, usize) -> *mut std::ffi::c_void,
    realloc: unsafe extern "C" fn(*mut std::ffi::c_void, usize) -> *mut std::ffi::c_void,
    free: unsafe extern "C" fn(*mut std::ffi::c_void),
) {
    unsafe { ts_set_allocator(malloc, calloc, realloc, free) }
}

extern "C" {
    fn ts_set_allocator(
        malloc: unsafe extern "C" fn(usize) -> *mut std::ffi::c_void,
        calloc: unsafe extern "C" fn(usize, usize) -> *mut std::ffi::c_void,
        realloc: unsafe extern "C" fn(*mut std::ffi::c_void, usize) -> *mut std::ffi::c_void,
        free: unsafe extern "C" fn(*mut std::ffi::c_void),
    );
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Point {
    pub row: u32,
    pub col: u32,
}

impl Point {
    pub const ZERO: Self = Self { row: 0, col: 0 };
    pub const MAX: Self = Self {
        row: u32::MAX,
        col: u32::MAX,
    };
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Range {
    pub start_point: Point,
    pub end_point: Point,
    pub start_byte: u32,
    pub end_byte: u32,
}

impl Range {
    pub fn new(start_point: Point, end_point: Point, start_byte: u32, end_byte: u32) -> Range {
        debug_assert!(start_point <= end_point);
        debug_assert!(start_byte <= end_byte);
        Range {
            start_point,
            end_point,
            start_byte,
            end_byte,
        }
    }
}

pub trait Input {
    type Cursor: regex_cursor::Cursor;
    fn cursor_at(&mut self, offset: u32) -> &mut Self::Cursor;
    fn eq(&mut self, range1: ops::Range<u32>, range2: ops::Range<u32>) -> bool;
}

pub trait IntoInput {
    type Input: Input;
    fn into_input(self) -> Self::Input;
}

impl<T: Input> IntoInput for T {
    type Input = T;

    fn into_input(self) -> T {
        self
    }
}
