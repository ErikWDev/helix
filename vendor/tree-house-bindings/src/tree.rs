use std::fmt;
use std::ptr::NonNull;

use crate::node::{Node, NodeRaw};
use crate::{Point, TreeCursor};

// opaque pointers
pub(super) enum SyntaxTreeData {}

pub struct Tree {
    ptr: NonNull<SyntaxTreeData>,
}

impl Tree {
    pub(super) unsafe fn from_raw(raw: NonNull<SyntaxTreeData>) -> Tree {
        Tree { ptr: raw }
    }

    pub(super) fn as_raw(&self) -> NonNull<SyntaxTreeData> {
        self.ptr
    }

    pub fn root_node(&self) -> Node<'_> {
        unsafe { Node::from_raw(ts_tree_root_node(self.ptr)).unwrap() }
    }

    pub fn edit(&mut self, edit: &InputEdit) {
        unsafe { ts_tree_edit(self.ptr, edit) }
    }

    pub fn walk(&self) -> TreeCursor<'_> {
        self.root_node().walk()
    }

    /// Whether any node in the tree has one of `symbols`. A cheap way to rule out a query whose
    /// patterns are all rooted at node kinds that do not occur in the tree.
    pub fn contains_any_symbol(&self, symbols: &[u16]) -> bool {
        unsafe { ts_tree_contains_any_symbol(self.ptr, symbols.as_ptr(), symbols.len() as u32) }
    }

    /// The ranges whose syntax differs between this tree and `new`.
    ///
    /// Comparing the tree from before an edit with the one after it says where the structure
    /// actually changed, which is usually a fraction of the document even though the edit
    /// shifted everything after it. Callers use this to avoid redoing work over text whose
    /// syntax did not move.
    pub fn changed_ranges(&self, new: &Tree) -> Vec<crate::Range> {
        let mut len: u32 = 0;
        // SAFETY: both trees are live, and the returned buffer belongs to the caller.
        unsafe {
            let ranges = ts_tree_get_changed_ranges(self.ptr, new.ptr, &mut len);
            let Some(ranges) = NonNull::new(ranges) else {
                return Vec::new();
            };
            let owned = std::slice::from_raw_parts(ranges.as_ptr(), len as usize).to_vec();
            free(ranges.as_ptr().cast());
            owned
        }
    }
}

impl fmt::Debug for Tree {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{{Tree {:?}}}", self.root_node())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        unsafe { ts_tree_delete(self.ptr) }
    }
}

impl Clone for Tree {
    fn clone(&self) -> Self {
        unsafe {
            Tree {
                ptr: ts_tree_copy(self.ptr),
            }
        }
    }
}

unsafe impl Send for Tree {}
unsafe impl Sync for Tree {}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct InputEdit {
    pub start_byte: u32,
    pub old_end_byte: u32,
    pub new_end_byte: u32,
    pub start_point: Point,
    pub old_end_point: Point,
    pub new_end_point: Point,
}

impl InputEdit {
    /// returns the offset between the old end of the edit and the new end of
    /// the edit. This offset needs to be added to every position that occurs
    /// after `self.old_end_byte` to may it to its old position
    ///
    /// This function assumes that the the source-file is smaller than 2GiB
    pub fn offset(&self) -> i32 {
        self.new_end_byte as i32 - self.old_end_byte as i32
    }
}

extern "C" {
    /// Create a shallow copy of the syntax tree. This is very fast. You need to
    /// copy a syntax tree in order to use it on more than one thread at a time,
    /// as syntax trees are not thread safe.
    fn ts_tree_copy(self_: NonNull<SyntaxTreeData>) -> NonNull<SyntaxTreeData>;
    /// Delete the syntax tree, freeing all of the memory that it used.
    fn ts_tree_delete(self_: NonNull<SyntaxTreeData>);
    /// Compare an old edited syntax tree to a new syntax tree representing the same document,
    /// returning an array of ranges whose syntactic structure has changed. The caller owns the
    /// returned array and must free it.
    fn ts_tree_get_changed_ranges(
        old_tree: NonNull<SyntaxTreeData>,
        new_tree: NonNull<SyntaxTreeData>,
        length: *mut u32,
    ) -> *mut crate::Range;
    /// Frees a buffer that tree-sitter allocated with malloc.
    fn free(ptr: *mut std::ffi::c_void);
    /// Get the root node of the syntax tree.
    fn ts_tree_root_node<'tree>(self_: NonNull<SyntaxTreeData>) -> NodeRaw;
    /// Whether any node in the tree has one of the given symbols.
    fn ts_tree_contains_any_symbol(
        self_: NonNull<SyntaxTreeData>,
        symbols: *const u16,
        symbol_count: u32,
    ) -> bool;
    /// Edit the syntax tree to keep it in sync with source code that has been
    /// edited.
    ///
    /// You must describe the edit both in terms of byte offsets and in terms of
    /// row/column coordinates.
    fn ts_tree_edit(self_: NonNull<SyntaxTreeData>, edit: &InputEdit);
}
