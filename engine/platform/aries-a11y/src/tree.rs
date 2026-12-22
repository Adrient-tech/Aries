//! The accessibility tree the window hands to the bridge.
//!
//! The browser builds an [`AccessNode`] tree for the page (and one for its own
//! controls such as back, reload and the address bar) from its layout. The
//! bridge flattens it, numbers the nodes and answers Orca's questions.

use std::collections::BTreeMap;

/// Roles, numbered as in the AT-SPI2 `Role` enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Role {
    Invalid = 0,
    Alert = 2,
    Canvas = 6,
    CheckBox = 7,
    ComboBox = 11,
    Dialog = 16,
    Frame = 23,
    Image = 27,
    Label = 29,
    List = 31,
    ListItem = 32,
    Menu = 33,
    MenuBar = 34,
    MenuItem = 35,
    PageTab = 37,
    PageTabList = 38,
    Panel = 39,
    PasswordText = 40,
    Button = 43,
    RadioButton = 44,
    ScrollBar = 48,
    Separator = 50,
    Slider = 51,
    StatusBar = 54,
    Table = 55,
    TableCell = 56,
    Text = 61,
    ToggleButton = 62,
    ToolBar = 63,
    Window = 69,
    Footer = 72,
    Paragraph = 73,
    Application = 75,
    Entry = 79,
    Heading = 83,
    Section = 85,
    Form = 87,
    Link = 88,
    TableRow = 90,
    DocumentWeb = 95,
    Article = 109,
    Landmark = 110,
    Math = 113,
    Static = 116,
}

impl Role {
    /// The lower-case English name AT-SPI clients show.
    pub fn name(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::Alert => "alert",
            Self::Canvas => "canvas",
            Self::CheckBox => "check box",
            Self::ComboBox => "combo box",
            Self::Dialog => "dialog",
            Self::Frame => "frame",
            Self::Image => "image",
            Self::Label => "label",
            Self::List => "list",
            Self::ListItem => "list item",
            Self::Menu => "menu",
            Self::MenuBar => "menu bar",
            Self::MenuItem => "menu item",
            Self::PageTab => "page tab",
            Self::PageTabList => "page tab list",
            Self::Panel => "panel",
            Self::PasswordText => "password text",
            Self::Button => "push button",
            Self::RadioButton => "radio button",
            Self::ScrollBar => "scroll bar",
            Self::Separator => "separator",
            Self::Slider => "slider",
            Self::StatusBar => "status bar",
            Self::Table => "table",
            Self::TableCell => "table cell",
            Self::Text => "text",
            Self::ToggleButton => "toggle button",
            Self::ToolBar => "tool bar",
            Self::Window => "window",
            Self::Footer => "footer",
            Self::Paragraph => "paragraph",
            Self::Application => "application",
            Self::Entry => "entry",
            Self::Heading => "heading",
            Self::Section => "section",
            Self::Form => "form",
            Self::Link => "link",
            Self::TableRow => "table row",
            Self::DocumentWeb => "document web",
            Self::Article => "article",
            Self::Landmark => "landmark",
            Self::Math => "math",
            Self::Static => "static",
        }
    }
}

/// State flags. Bit positions are the AT-SPI2 `StateType` numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct States(pub u64);

impl States {
    pub const CHECKED: u64 = 1 << 4;
    pub const EDITABLE: u64 = 1 << 7;
    pub const ENABLED: u64 = 1 << 8;
    pub const EXPANDABLE: u64 = 1 << 9;
    pub const EXPANDED: u64 = 1 << 10;
    pub const FOCUSABLE: u64 = 1 << 11;
    pub const FOCUSED: u64 = 1 << 12;
    pub const MULTI_LINE: u64 = 1 << 17;
    pub const SELECTABLE: u64 = 1 << 22;
    pub const SELECTED: u64 = 1 << 23;
    pub const SENSITIVE: u64 = 1 << 24;
    pub const SHOWING: u64 = 1 << 25;
    pub const SINGLE_LINE: u64 = 1 << 26;
    pub const VISIBLE: u64 = 1 << 30;
    pub const REQUIRED: u64 = 1 << 33;
    pub const READ_ONLY: u64 = 1 << 43;

    /// A normal, visible, enabled element.
    pub const fn shown() -> Self {
        Self(Self::ENABLED | Self::SENSITIVE | Self::SHOWING | Self::VISIBLE)
    }

    pub const fn with(self, flags: u64) -> Self {
        Self(self.0 | flags)
    }

    pub const fn without(self, flags: u64) -> Self {
        Self(self.0 & !flags)
    }

    pub const fn contains(self, flag: u64) -> bool {
        self.0 & flag == flag
    }

    /// The two 32-bit words `GetState` returns.
    pub const fn words(self) -> [u32; 2] {
        [self.0 as u32, (self.0 >> 32) as u32]
    }
}

/// Screen rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

/// One element, with its children.
#[derive(Debug, Clone)]
pub struct AccessNode {
    pub role: Role,
    /// What a screen reader speaks.
    pub name: String,
    pub description: String,
    /// Screen coordinates.
    pub bounds: Rect,
    pub states: States,
    /// Extra attributes, for example `level` on a heading or `href` on a link.
    pub attributes: BTreeMap<String, String>,
    pub children: Vec<AccessNode>,
}

impl AccessNode {
    pub fn new(role: Role, name: impl Into<String>) -> Self {
        Self {
            role,
            name: name.into(),
            description: String::new(),
            bounds: Rect::default(),
            states: States::shown(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    pub fn with_bounds(mut self, bounds: Rect) -> Self {
        self.bounds = bounds;
        self
    }

    pub fn with_states(mut self, states: States) -> Self {
        self.states = states;
        self
    }

    pub fn with_children(mut self, children: Vec<AccessNode>) -> Self {
        self.children = children;
        self
    }

    pub fn with_attribute(mut self, key: &str, value: &str) -> Self {
        self.attributes.insert(key.to_owned(), value.to_owned());
        self
    }
}

/// A node after flattening: children and parent are ids.
#[derive(Debug, Clone)]
pub struct FlatNode {
    pub role: Role,
    pub name: String,
    pub description: String,
    pub bounds: Rect,
    pub states: States,
    pub attributes: BTreeMap<String, String>,
    pub parent: u64,
    pub index_in_parent: i32,
    pub children: Vec<u64>,
}

/// Most nodes published to Orca; the rest of a huge page is cut off.
pub const MAX_NODES: usize = 4000;

/// Numbers `roots` from `first_id`, as children of `parent`, into `out`.
/// Returns the ids of the top-level nodes. Stops at [`MAX_NODES`] in total.
pub fn flatten(
    roots: Vec<AccessNode>,
    parent: u64,
    next_id: &mut u64,
    out: &mut BTreeMap<u64, FlatNode>,
) -> Vec<u64> {
    let mut ids = Vec::new();
    for (index, node) in roots.into_iter().enumerate() {
        if out.len() >= MAX_NODES {
            break;
        }
        let id = *next_id;
        *next_id += 1;
        out.insert(
            id,
            FlatNode {
                role: node.role,
                name: node.name,
                description: node.description,
                bounds: node.bounds,
                states: node.states,
                attributes: node.attributes,
                parent,
                index_in_parent: index as i32,
                children: Vec::new(),
            },
        );
        let children = flatten(node.children, id, next_id, out);
        if let Some(flat) = out.get_mut(&id) {
            flat.children = children;
        }
        ids.push(id);
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_with_parents() {
        let tree = AccessNode::new(Role::DocumentWeb, "Page").with_children(vec![
            AccessNode::new(Role::Heading, "Title"),
            AccessNode::new(Role::Link, "More"),
        ]);
        let mut out = BTreeMap::new();
        let mut next = 2;
        let top = flatten(vec![tree], 1, &mut next, &mut out);
        assert_eq!(top, vec![2]);
        assert_eq!(out[&2].children, vec![3, 4]);
        assert_eq!(out[&4].parent, 2);
        assert_eq!(out[&4].index_in_parent, 1);
    }

    #[test]
    fn state_words_split() {
        let s = States::shown().with(States::REQUIRED);
        assert_eq!(s.words()[1], 1 << 1);
        assert!(s.contains(States::VISIBLE));
    }
}
