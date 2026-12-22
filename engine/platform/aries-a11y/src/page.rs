//! The page's accessibility tree on the wire, and how it is kept up to date.
//!
//! A renderer process builds the full tree of its page (see
//! `aries_dom::accessibility::accessibility_platform_nodes`), compares it with
//! what it sent last ([`PageDiffer`]) and sends only the nodes that changed as
//! a [`PageUpdate`]. The browser process applies each update to its own copy
//! ([`PageMirror`]) and hands that to the window's accessibility tree
//! (`access.rs`). Both sides use the JSON form of these types.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

/// State bits of [`PageNode::flags`]. They are the bits of
/// `aries_dom::accessibility::platform_flag`.
pub mod flag {
    pub const FOCUSABLE: u32 = 1 << 0;
    pub const FOCUSED: u32 = 1 << 1;
    pub const DISABLED: u32 = 1 << 2;
    pub const CHECKABLE: u32 = 1 << 3;
    pub const CHECKED: u32 = 1 << 4;
    pub const MIXED: u32 = 1 << 5;
    pub const PRESSED: u32 = 1 << 6;
    pub const EXPANDABLE: u32 = 1 << 7;
    pub const EXPANDED: u32 = 1 << 8;
    pub const SELECTABLE: u32 = 1 << 9;
    pub const SELECTED: u32 = 1 << 10;
    pub const REQUIRED: u32 = 1 << 11;
    pub const INVALID: u32 = 1 << 12;
    pub const READ_ONLY: u32 = 1 << 13;
    pub const EDITABLE: u32 = 1 << 14;
    pub const MULTI_LINE: u32 = 1 << 15;
    pub const MODAL: u32 = 1 << 16;
    pub const BUSY: u32 = 1 << 17;
    pub const MULTISELECTABLE: u32 = 1 << 18;
    pub const HAS_POPUP: u32 = 1 << 19;
    pub const HORIZONTAL: u32 = 1 << 20;
    pub const VERTICAL: u32 = 1 << 21;
    pub const SINGLE_LINE: u32 = 1 << 22;
}

/// Largest update the browser accepts from a renderer.
pub const MAX_UPDATE_BYTES: usize = 8 * 1024 * 1024;

/// One node of the page tree.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageNode {
    pub id: u32,
    pub parent: u32,
    pub children: Vec<u32>,
    pub role: String,
    pub name: String,
    pub description: String,
    pub value: Option<String>,
    pub flags: u32,
    pub attrs: Vec<(String, String)>,
    pub relations: Vec<(String, Vec<u32>)>,
    pub range: Option<(f64, f64, f64)>,
    pub url: Option<String>,
    pub caret: Option<(u32, u32)>,
    /// `(x, y, width, height)` in CSS pixels of the document (scrolling does not change it).
    pub bounds: Option<(f64, f64, f64, f64)>,
}

impl PageNode {
    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }
}

/// What a renderer sends: the changes since its last update.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageUpdate {
    /// Identity of the document; a new document replaces the whole tree.
    pub document: u64,
    /// Counts up by one for every update of the same renderer tab.
    pub sequence: u64,
    /// The update holds every node (the receiver drops what it had).
    pub full: bool,
    /// Id of the document root.
    pub root: u32,
    /// New and changed nodes.
    pub upsert: Vec<PageNode>,
    pub removed: Vec<u32>,
    /// The node with keyboard focus (0 for none).
    pub focus: u32,
    /// Scroll position of the page in CSS pixels when the tree was read.
    pub scroll: (f64, f64),
}

impl PageUpdate {
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_UPDATE_BYTES {
            return Err("accessibility update too large".to_owned());
        }
        serde_json::from_slice(bytes).map_err(|error| error.to_string())
    }
}

/// Renderer side: remembers what was sent and produces the next update.
#[derive(Debug, Default)]
pub struct PageDiffer {
    document: u64,
    sequence: u64,
    root: u32,
    previous: HashMap<u32, PageNode>,
    started: bool,
}

impl PageDiffer {
    /// Forgets what was sent, so the next update is a full one.
    pub fn reset(&mut self) {
        self.started = false;
        self.previous.clear();
    }

    /// The update that brings the receiver from the last one to `nodes` (the
    /// first node is the document root). `force_full` sends everything.
    pub fn update(
        &mut self,
        document: u64,
        nodes: Vec<PageNode>,
        scroll: (f64, f64),
        force_full: bool,
    ) -> PageUpdate {
        let root = nodes.first().map_or(0, |node| node.id);
        let full = force_full || !self.started || document != self.document || root != self.root;
        self.sequence += 1;
        let mut update = PageUpdate {
            document,
            sequence: self.sequence,
            full,
            root,
            focus: nodes.iter().find(|node| node.has(flag::FOCUSED)).map_or(0, |node| node.id),
            scroll,
            ..PageUpdate::default()
        };
        if full {
            self.previous.clear();
        }
        let mut seen = HashSet::with_capacity(nodes.len());
        for node in nodes {
            seen.insert(node.id);
            if self.previous.get(&node.id) != Some(&node) {
                self.previous.insert(node.id, node.clone());
                update.upsert.push(node);
            }
        }
        let gone: Vec<u32> = self.previous.keys().copied().filter(|id| !seen.contains(id)).collect();
        for id in gone {
            self.previous.remove(&id);
            update.removed.push(id);
        }
        update.removed.sort_unstable();
        self.document = document;
        self.root = root;
        self.started = true;
        update
    }
}

/// Browser side: the page tree as the renderer last described it.
#[derive(Debug, Default, Clone)]
pub struct PageMirror {
    pub document: u64,
    pub sequence: u64,
    pub root: u32,
    pub focus: u32,
    pub scroll: (f64, f64),
    pub nodes: HashMap<u32, PageNode>,
}

/// Why an update could not be applied.
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyError {
    /// An update was missed: ask the renderer for a full one.
    OutOfSequence,
}

impl PageMirror {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Applies `update`. Returns `Err` when the update does not follow the
    /// last one, in which case the mirror is left as it was.
    pub fn apply(&mut self, update: PageUpdate) -> Result<(), ApplyError> {
        if !update.full && (update.document != self.document || update.sequence != self.sequence + 1) {
            return Err(ApplyError::OutOfSequence);
        }
        if update.full {
            self.nodes.clear();
        }
        for id in &update.removed {
            self.nodes.remove(id);
        }
        for node in update.upsert {
            self.nodes.insert(node.id, node);
        }
        self.document = update.document;
        self.sequence = update.sequence;
        self.root = update.root;
        self.focus = update.focus;
        self.scroll = update.scroll;
        Ok(())
    }

    /// Ids from the root down, parents before children, in reading order.
    pub fn preorder(&self) -> Vec<u32> {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut seen = HashSet::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(&id) else { continue };
            if !seen.insert(id) {
                continue;
            }
            order.push(id);
            stack.extend(node.children.iter().rev().copied());
        }
        order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u32, parent: u32, children: &[u32], name: &str) -> PageNode {
        PageNode {
            id,
            parent,
            children: children.to_vec(),
            role: "generic".to_owned(),
            name: name.to_owned(),
            ..PageNode::default()
        }
    }

    fn tree() -> Vec<PageNode> {
        vec![node(1, 0, &[2, 3], "doc"), node(2, 1, &[], "a"), node(3, 1, &[], "b")]
    }

    #[test]
    fn first_update_is_full_and_second_is_empty_when_nothing_changed() {
        let mut differ = PageDiffer::default();
        let first = differ.update(7, tree(), (0.0, 0.0), false);
        assert!(first.full);
        assert_eq!(first.upsert.len(), 3);
        assert_eq!(first.root, 1);
        let second = differ.update(7, tree(), (0.0, 0.0), false);
        assert!(!second.full);
        assert!(second.upsert.is_empty());
        assert!(second.removed.is_empty());
        assert_eq!(second.sequence, first.sequence + 1);
    }

    #[test]
    fn changed_and_removed_nodes_are_sent() {
        let mut differ = PageDiffer::default();
        differ.update(7, tree(), (0.0, 0.0), false);
        let mut next = tree();
        next[1].name = "renamed".to_owned();
        next.pop();
        next[0].children = vec![2];
        let update = differ.update(7, next, (0.0, 12.0), false);
        let changed: Vec<u32> = update.upsert.iter().map(|node| node.id).collect();
        assert_eq!(changed, vec![1, 2]);
        assert_eq!(update.removed, vec![3]);
        assert_eq!(update.scroll, (0.0, 12.0));
    }

    #[test]
    fn a_new_document_sends_everything() {
        let mut differ = PageDiffer::default();
        differ.update(7, tree(), (0.0, 0.0), false);
        let update = differ.update(8, tree(), (0.0, 0.0), false);
        assert!(update.full);
        assert_eq!(update.upsert.len(), 3);
    }

    #[test]
    fn mirror_follows_updates_and_detects_gaps() {
        let mut differ = PageDiffer::default();
        let mut mirror = PageMirror::default();
        mirror.apply(differ.update(7, tree(), (0.0, 0.0), false)).expect("full");
        assert_eq!(mirror.preorder(), vec![1, 2, 3]);
        let mut next = tree();
        next[2].flags |= flag::FOCUSED;
        let update = differ.update(7, next.clone(), (0.0, 0.0), false);
        assert_eq!(update.focus, 3);
        mirror.apply(update).expect("incremental");
        assert_eq!(mirror.focus, 3);
        // A lost update: the next one does not follow.
        next[1].name = "x".to_owned();
        let _lost = differ.update(7, next.clone(), (0.0, 0.0), false);
        next[1].name = "y".to_owned();
        let gap = differ.update(7, next, (0.0, 0.0), false);
        assert_eq!(mirror.apply(gap), Err(ApplyError::OutOfSequence));
        assert_eq!(mirror.nodes[&2].name, "a");
        // A forced full update repairs it.
        mirror.apply(differ.update(7, tree(), (0.0, 0.0), true)).expect("repair");
        assert_eq!(mirror.nodes[&2].name, "a");
    }

    #[test]
    fn update_survives_json() {
        let mut differ = PageDiffer::default();
        let mut nodes = tree();
        nodes[1].range = Some((0.0, 10.0, 5.0));
        nodes[1].bounds = Some((1.0, 2.0, 3.0, 4.0));
        nodes[1].relations = vec![("labelled-by".to_owned(), vec![3])];
        let update = differ.update(1, nodes, (1.5, 2.5), false);
        let back = PageUpdate::from_bytes(&update.to_bytes()).expect("round trip");
        assert_eq!(back, update);
        assert!(PageUpdate::from_bytes(b"not json").is_err());
    }

    #[test]
    fn flag_bits_match_the_dom_side() {
        // Mirrors `aries_dom::accessibility::platform_flag`; the dom crate
        // checks the same numbers.
        assert_eq!(flag::FOCUSABLE, 1);
        assert_eq!(flag::FOCUSED, 2);
        assert_eq!(flag::CHECKED, 16);
        assert_eq!(flag::SINGLE_LINE, 1 << 22);
    }
}
