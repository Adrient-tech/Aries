//! Turns the page tree ([`PageMirror`]) into AccessKit nodes.
//!
//! The browser window publishes its own interface to the desktop through the
//! window toolkit's AccessKit adapter (AT-SPI2 on Linux, which is what Orca
//! reads). The page is added to that same tree as the children of one node:
//! [`build`] makes those children. Static text becomes `TextRun` nodes (the
//! Text interface), the caret of the focused text control becomes the text
//! selection of its node, and the roles, states and relations follow the
//! ARIA to platform mappings.

use std::collections::{HashMap, HashSet};

use accesskit::{
    Action, AriaCurrent, AutoComplete, HasPopup, Invalid, Live, Node, NodeId, Orientation, Rect,
    Role, SortDirection, TextPosition, TextSelection, Toggled,
};

use crate::page::{PageMirror, PageNode, flag};

/// Where the page sits in the window, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    /// Top-left corner of the page viewport in the window.
    pub origin: (f64, f64),
    /// Physical pixels per CSS pixel (window scale factor times page zoom).
    pub scale: f64,
}

/// The actions a node supports and where its centre is (for a click).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeActions {
    pub id: NodeId,
    /// The page's backend node id.
    pub backend: u32,
    pub actions: Vec<Action>,
    /// Centre in physical window pixels.
    pub center: (f64, f64),
}

/// The AccessKit nodes of one page.
#[derive(Debug, Default)]
pub struct Built {
    pub title: String,
    pub url: String,
    /// Every node except the document root, in no particular order.
    pub nodes: Vec<(NodeId, Node)>,
    /// The document root's children, in reading order.
    pub roots: Vec<NodeId>,
    /// The node of the page's focused element.
    pub focus: Option<NodeId>,
    pub actions: Vec<NodeActions>,
}

/// Most characters in one text run. Runs also end at a line break.
pub const MAX_RUN_CHARS: usize = 200;

/// Splits text into runs: at each line break (kept at the end of its run) and
/// after at most [`MAX_RUN_CHARS`] characters, preferably after a space.
pub fn text_runs(text: &str) -> Vec<String> {
    let mut runs = Vec::new();
    for line in text.split_inclusive('\n') {
        let chars: Vec<char> = line.chars().collect();
        let mut start = 0;
        while start < chars.len() {
            let mut end = (start + MAX_RUN_CHARS).min(chars.len());
            if end < chars.len()
                && let Some(space) = chars[start..end].iter().rposition(|c| c.is_whitespace())
                && space > 0
            {
                end = start + space + 1;
            }
            runs.push(chars[start..end].iter().collect());
            start = end;
        }
    }
    runs
}

/// A `TextRun` node for `text` (at most [`MAX_RUN_CHARS`] characters).
fn text_run_node(text: &str, bounds: Option<Rect>) -> Node {
    let mut node = Node::new(Role::TextRun);
    node.set_value(text.to_owned());
    node.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<u8>>());
    let mut starts = Vec::new();
    let mut previous_space = true;
    for (index, character) in text.chars().enumerate() {
        let space = character.is_whitespace();
        if !space && previous_space && index > 0 {
            starts.push(index as u8);
        }
        previous_space = space;
    }
    if !starts.is_empty() {
        node.set_word_starts(starts);
    }
    if let Some(bounds) = bounds {
        node.set_bounds(bounds);
    }
    node
}

/// The AccessKit role for a page node.
pub fn map_role(node: &PageNode) -> Role {
    let input_type = node.attr("text-input-type").unwrap_or("");
    match node.role.as_str() {
        "StaticText" | "LineBreak" => Role::TextRun,
        "generic" => Role::GenericContainer,
        "paragraph" => Role::Paragraph,
        "heading" => Role::Heading,
        "link" | "doc-backlink" | "doc-biblioref" | "doc-glossref" | "doc-noteref" => Role::Link,
        "button" => Role::Button,
        "image" | "img" | "doc-cover" => Role::Image,
        "graphics-symbol" => Role::GraphicsSymbol,
        "graphics-object" => Role::GraphicsObject,
        "graphics-document" => Role::GraphicsDocument,
        "list" => Role::List,
        "listitem" | "doc-biblioentry" | "doc-endnote" => Role::ListItem,
        "table" => Role::Table,
        "grid" => Role::Grid,
        "treegrid" => Role::TreeGrid,
        "row" => Role::Row,
        "rowgroup" => Role::RowGroup,
        "cell" => Role::Cell,
        "gridcell" => Role::GridCell,
        "columnheader" => Role::ColumnHeader,
        "rowheader" => Role::RowHeader,
        "caption" => Role::Caption,
        "textbox" => match input_type {
            "password" => Role::PasswordInput,
            "email" => Role::EmailInput,
            "tel" => Role::PhoneNumberInput,
            "url" => Role::UrlInput,
            _ if node.has(flag::MULTI_LINE) => Role::MultilineTextInput,
            _ => Role::TextInput,
        },
        "searchbox" => Role::SearchInput,
        "spinbutton" => Role::SpinButton,
        "slider" => Role::Slider,
        "scrollbar" => Role::ScrollBar,
        "checkbox" => Role::CheckBox,
        "switch" => Role::Switch,
        "radio" => Role::RadioButton,
        "radiogroup" => Role::RadioGroup,
        "combobox" => {
            if node.has(flag::EDITABLE) {
                Role::EditableComboBox
            } else {
                Role::ComboBox
            }
        }
        "listbox" => Role::ListBox,
        "option" => Role::ListBoxOption,
        "tab" => Role::Tab,
        "tablist" => Role::TabList,
        "tabpanel" => Role::TabPanel,
        "dialog" => Role::Dialog,
        "alertdialog" => Role::AlertDialog,
        "alert" => Role::Alert,
        "status" => Role::Status,
        "log" => Role::Log,
        "timer" => Role::Timer,
        "marquee" => Role::Marquee,
        "navigation" => Role::Navigation,
        "banner" => Role::Banner,
        "complementary" => Role::Complementary,
        "contentinfo" => Role::ContentInfo,
        "main" => Role::Main,
        "region" => Role::Region,
        "search" => Role::Search,
        "form" => Role::Form,
        "article" => Role::Article,
        "feed" => Role::Feed,
        "figure" => Role::Figure,
        "group" => Role::Group,
        "toolbar" => Role::Toolbar,
        "tooltip" => Role::Tooltip,
        "menu" => Role::Menu,
        "menubar" => Role::MenuBar,
        "menuitem" => Role::MenuItem,
        "menuitemcheckbox" => Role::MenuItemCheckBox,
        "menuitemradio" => Role::MenuItemRadio,
        "tree" => Role::Tree,
        "treeitem" => Role::TreeItem,
        "progressbar" => Role::ProgressIndicator,
        "meter" => Role::Meter,
        "separator" => Role::Splitter,
        "blockquote" => Role::Blockquote,
        "code" => Role::Code,
        "emphasis" => Role::Emphasis,
        "strong" => Role::Strong,
        "deletion" => Role::ContentDeletion,
        "insertion" => Role::ContentInsertion,
        "mark" => Role::Mark,
        "term" => Role::Term,
        "definition" => Role::Definition,
        "time" => Role::Time,
        "note" => Role::Note,
        "comment" => Role::Comment,
        "suggestion" => Role::Suggestion,
        "math" => Role::Math,
        "document" => Role::Document,
        "application" => Role::Application,
        "Iframe" => Role::Iframe,
        "IframePresentational" => Role::IframePresentational,
        "color" => Role::ColorWell,
        "month" => Role::MonthInput,
        "file" => Role::Button,
        // Subscript and superscript have no role of their own in AccessKit.
        "subscript" | "superscript" => Role::GenericContainer,
        role if role.starts_with("doc-") => Role::Section,
        _ => Role::GenericContainer,
    }
}

fn is_clickable(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "checkbox"
            | "radio"
            | "switch"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "tab"
            | "option"
            | "treeitem"
            | "combobox"
            | "doc-backlink"
            | "doc-biblioref"
            | "doc-glossref"
            | "doc-noteref"
    )
}

fn rect_of(node: &PageNode, scroll: (f64, f64), geometry: Geometry) -> Option<Rect> {
    let (x, y, width, height) = node.bounds?;
    let x0 = geometry.origin.0 + (x - scroll.0) * geometry.scale;
    let y0 = geometry.origin.1 + (y - scroll.1) * geometry.scale;
    Some(Rect { x0, y0, x1: x0 + width * geometry.scale, y1: y0 + height * geometry.scale })
}

fn attr_flag(node: &PageNode, key: &str) -> bool {
    node.attr(key).is_some_and(|value| value == "true")
}

/// Builds the nodes of `mirror`. `id_for(backend, part)` gives the stable
/// AccessKit id of a node (`part` 0) or of the `part`-th extra node made for
/// it (text runs); it must not give the same id twice.
pub fn build(mirror: &PageMirror, geometry: Geometry, id_for: &dyn Fn(u32, u32) -> NodeId) -> Built {
    let mut built = Built::default();
    let Some(root) = mirror.nodes.get(&mirror.root) else {
        return built;
    };
    built.title = root.name.clone();
    built.url = root.url.clone().unwrap_or_default();
    let order = mirror.preorder();
    let exists: HashSet<u32> = order.iter().copied().collect();

    // Rectangles first (a node without one uses its parent's).
    let mut rects: HashMap<u32, Rect> = HashMap::new();
    for id in &order {
        let Some(node) = mirror.nodes.get(id) else { continue };
        let rect = rect_of(node, mirror.scroll, geometry)
            .or_else(|| rects.get(&node.parent).copied());
        if let Some(rect) = rect {
            rects.insert(*id, rect);
        }
    }

    let mut ids_of: HashMap<u32, Vec<NodeId>> = HashMap::new();
    for id in order.iter().copied().skip(1) {
        let Some(node) = mirror.nodes.get(&id) else { continue };
        let rect = rects.get(&id).copied();
        if node.role == "StaticText" || node.role == "LineBreak" {
            let text = if node.role == "LineBreak" { "\n" } else { node.name.as_str() };
            let mut ids = Vec::new();
            for (part, run) in text_runs(text).into_iter().enumerate() {
                let run_id = id_for(id, part as u32);
                built.nodes.push((run_id, text_run_node(&run, rect)));
                ids.push(run_id);
            }
            ids_of.insert(id, ids);
            continue;
        }
        let node_id = id_for(id, 0);
        let mut out = Node::new(map_role(node));
        convert(node, &mut out, rect, &exists, id_for);
        // Text controls get their text as runs so the Text interface and the caret work.
        let editable_text = node.has(flag::EDITABLE)
            && matches!(
                out.role(),
                Role::TextInput
                    | Role::MultilineTextInput
                    | Role::SearchInput
                    | Role::PasswordInput
                    | Role::EmailInput
                    | Role::PhoneNumberInput
                    | Role::UrlInput
                    | Role::NumberInput
                    | Role::EditableComboBox
            );
        let mut own_runs = Vec::new();
        if editable_text {
            let value = node.value.clone().unwrap_or_default();
            let runs = text_runs(&value);
            let mut lengths = Vec::new();
            for (part, run) in runs.iter().enumerate() {
                let run_id = id_for(id, 1 + part as u32);
                lengths.push((run_id, run.chars().count()));
                built.nodes.push((run_id, text_run_node(run, rect)));
                own_runs.push(run_id);
            }
            if let Some((start, end)) = node.caret {
                let locate = |mut offset: usize| -> Option<TextPosition> {
                    let mut last = None;
                    for (run_id, length) in &lengths {
                        if offset <= *length {
                            return Some(TextPosition { node: *run_id, character_index: offset });
                        }
                        offset -= *length;
                        last = Some((*run_id, *length));
                    }
                    last.map(|(run_id, length)| TextPosition { node: run_id, character_index: length })
                };
                if let (Some(anchor), Some(focus)) = (locate(start as usize), locate(end as usize)) {
                    out.set_text_selection(TextSelection { anchor, focus });
                }
            }
        }
        ids_of.insert(id, vec![node_id]);
        // Children are set after all nodes exist (below); runs of a text control come first.
        for run_id in own_runs {
            out.push_child(run_id);
        }
        if node.has(flag::FOCUSED) {
            built.focus = Some(node_id);
        }
        built.nodes.push((node_id, out));
        let actions = actions_for(node);
        if !actions.is_empty() {
            let center = rect
                .map(|rect| ((rect.x0 + rect.x1) / 2.0, (rect.y0 + rect.y1) / 2.0))
                .unwrap_or_default();
            built.actions.push(NodeActions { id: node_id, backend: id, actions, center });
        }
    }

    // Children, now that every node has its ids.
    let mut index: HashMap<NodeId, usize> = HashMap::new();
    for (position, (node_id, _)) in built.nodes.iter().enumerate() {
        index.insert(*node_id, position);
    }
    for id in order.iter().copied().skip(1) {
        let Some(node) = mirror.nodes.get(&id) else { continue };
        let Some(own) = ids_of.get(&id).and_then(|ids| ids.first().copied()) else { continue };
        if node.role == "StaticText" || node.role == "LineBreak" {
            continue;
        }
        let Some(position) = index.get(&own).copied() else { continue };
        for child in &node.children {
            if let Some(ids) = ids_of.get(child) {
                for child_id in ids {
                    built.nodes[position].1.push_child(*child_id);
                }
            }
        }
    }
    if let Some(root) = mirror.nodes.get(&mirror.root) {
        for child in &root.children {
            if let Some(ids) = ids_of.get(child) {
                built.roots.extend(ids.iter().copied());
            }
        }
    }
    built
}

fn actions_for(node: &PageNode) -> Vec<Action> {
    let mut actions = vec![Action::ScrollIntoView];
    if node.has(flag::FOCUSABLE) && !node.has(flag::DISABLED) {
        actions.push(Action::Focus);
    }
    if is_clickable(&node.role) && !node.has(flag::DISABLED) {
        actions.push(Action::Click);
    }
    if node.has(flag::EXPANDABLE) && !node.has(flag::DISABLED) {
        actions.push(if node.has(flag::EXPANDED) { Action::Collapse } else { Action::Expand });
    }
    if matches!(node.role.as_str(), "slider" | "spinbutton") && !node.has(flag::DISABLED) {
        actions.push(Action::Increment);
        actions.push(Action::Decrement);
    }
    actions
}

fn convert(
    node: &PageNode,
    out: &mut Node,
    rect: Option<Rect>,
    exists: &HashSet<u32>,
    id_for: &dyn Fn(u32, u32) -> NodeId,
) {
    if let Some(rect) = rect {
        out.set_bounds(rect);
    }
    if !node.name.is_empty() {
        out.set_label(node.name.clone());
    }
    if !node.description.is_empty() {
        out.set_description(node.description.clone());
    }
    if let Some(value) = node.attr("valuetext").map(str::to_owned).or_else(|| {
        // The text of a form control; not for text controls, which expose runs.
        node.value.clone().filter(|_| !node.has(flag::EDITABLE))
    }) {
        out.set_value(value);
    }
    if let Some(url) = &node.url
        && out.role() == Role::Link
    {
        out.set_url(url.clone());
    }
    if let Some(id) = node.attr("id") {
        out.set_author_id(id.to_owned());
    }
    if let Some(text) = node.attr("placeholder-text") {
        out.set_placeholder(text.to_owned());
    }
    if let Some(text) = node.attr("roledescription") {
        out.set_role_description(text.to_owned());
    }
    if let Some(text) = node.attr("keyshortcuts") {
        out.set_keyboard_shortcut(text.to_owned());
    }
    let number = |key: &str| node.attr(key).and_then(|value| value.trim().parse::<usize>().ok());
    if let Some(level) = number("level") {
        out.set_level(level);
    }
    if let Some(position) = number("posinset") {
        out.set_position_in_set(position.saturating_sub(1));
    }
    if let Some(size) = number("setsize") {
        out.set_size_of_set(size);
    }
    if let Some(count) = number("rowcount") {
        out.set_row_count(count);
    }
    if let Some(count) = number("colcount") {
        out.set_column_count(count);
    }
    if let Some(index) = number("rowindex") {
        out.set_row_index(index.saturating_sub(1));
    }
    if let Some(index) = number("colindex") {
        out.set_column_index(index.saturating_sub(1));
    }
    if let Some(span) = number("rowspan") {
        out.set_row_span(span);
    }
    if let Some(span) = number("colspan") {
        out.set_column_span(span);
    }
    if let Some(live) = node.attr("live") {
        out.set_live(match live {
            "assertive" => Live::Assertive,
            "polite" => Live::Polite,
            _ => Live::Off,
        });
        if attr_flag(node, "atomic") {
            out.set_live_atomic();
        }
    }
    match node.attr("current") {
        Some("true") => out.set_aria_current(AriaCurrent::True),
        Some("page") => out.set_aria_current(AriaCurrent::Page),
        Some("step") => out.set_aria_current(AriaCurrent::Step),
        Some("location") => out.set_aria_current(AriaCurrent::Location),
        Some("date") => out.set_aria_current(AriaCurrent::Date),
        Some("time") => out.set_aria_current(AriaCurrent::Time),
        _ => {}
    }
    match node.attr("sort") {
        Some("ascending") => out.set_sort_direction(SortDirection::Ascending),
        Some("descending") => out.set_sort_direction(SortDirection::Descending),
        Some("other") => out.set_sort_direction(SortDirection::Other),
        _ => {}
    }
    match node.attr("autocomplete") {
        Some("inline") => out.set_auto_complete(AutoComplete::Inline),
        Some("list") => out.set_auto_complete(AutoComplete::List),
        Some("both") => out.set_auto_complete(AutoComplete::Both),
        _ => {}
    }
    if node.has(flag::HAS_POPUP) {
        out.set_has_popup(HasPopup::Menu);
    }
    if node.has(flag::HORIZONTAL) {
        out.set_orientation(Orientation::Horizontal);
    } else if node.has(flag::VERTICAL) {
        out.set_orientation(Orientation::Vertical);
    }
    if node.has(flag::DISABLED) {
        out.set_disabled();
    }
    if node.has(flag::REQUIRED) {
        out.set_required();
    }
    if node.has(flag::READ_ONLY) {
        out.set_read_only();
    }
    if node.has(flag::INVALID) {
        out.set_invalid(Invalid::True);
    }
    if node.has(flag::MODAL) {
        out.set_modal();
    }
    if node.has(flag::BUSY) {
        out.set_busy();
    }
    if node.has(flag::MULTISELECTABLE) {
        out.set_multiselectable();
    }
    if node.has(flag::CHECKABLE) {
        out.set_toggled(if node.has(flag::MIXED) {
            Toggled::Mixed
        } else if node.has(flag::CHECKED) || node.has(flag::PRESSED) {
            Toggled::True
        } else {
            Toggled::False
        });
    }
    if node.has(flag::EXPANDABLE) {
        out.set_expanded(node.has(flag::EXPANDED));
    }
    if node.has(flag::SELECTABLE) {
        out.set_selected(node.has(flag::SELECTED));
    }
    if let Some((min, max, now)) = node.range {
        out.set_min_numeric_value(min);
        out.set_max_numeric_value(max);
        out.set_numeric_value(now);
    }
    for (kind, targets) in &node.relations {
        let ids: Vec<NodeId> = targets
            .iter()
            .filter(|target| exists.contains(*target) && **target != node.id)
            .map(|target| id_for(*target, 0))
            .collect();
        if ids.is_empty() {
            continue;
        }
        match kind.as_str() {
            "labelled-by" => out.set_labelled_by(ids),
            "described-by" => out.set_described_by(ids),
            "controller-for" => out.set_controls(ids),
            "flows-to" => out.set_flow_to(ids),
            "details" => out.set_details(ids),
            "error-message" => out.set_error_message(ids[0]),
            "active-descendant" => out.set_active_descendant(ids[0]),
            _ => {}
        }
    }
    for action in actions_for(node) {
        out.add_action(action);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::PageDiffer;

    fn geometry() -> Geometry {
        Geometry { origin: (10.0, 100.0), scale: 2.0 }
    }

    fn id_for(backend: u32, part: u32) -> NodeId {
        NodeId(u64::from(backend) * 1000 + u64::from(part) + 1)
    }

    fn node(id: u32, parent: u32, role: &str, name: &str, children: &[u32]) -> PageNode {
        PageNode {
            id,
            parent,
            children: children.to_vec(),
            role: role.to_owned(),
            name: name.to_owned(),
            ..PageNode::default()
        }
    }

    fn mirror(nodes: Vec<PageNode>, scroll: (f64, f64)) -> PageMirror {
        let mut mirror = PageMirror::default();
        mirror.apply(PageDiffer::default().update(1, nodes, scroll, false)).expect("full update");
        mirror
    }

    fn find<'a>(built: &'a Built, id: NodeId) -> &'a Node {
        &built.nodes.iter().find(|(node_id, _)| *node_id == id).expect("node").1
    }

    #[test]
    fn text_runs_split_at_lines_and_long_runs() {
        assert_eq!(text_runs("one\ntwo"), vec!["one\n".to_owned(), "two".to_owned()]);
        assert!(text_runs("").is_empty());
        let long = "word ".repeat(100);
        let runs = text_runs(&long);
        assert!(runs.len() >= 3);
        assert!(runs.iter().all(|run| run.chars().count() <= MAX_RUN_CHARS));
        assert_eq!(runs.concat(), long);
    }

    #[test]
    fn text_run_lengths_sum_to_the_text_and_words_are_marked() {
        let run = text_run_node("héllo big  world", None);
        let lengths = run.character_lengths();
        assert_eq!(lengths.iter().map(|length| usize::from(*length)).sum::<usize>(), "héllo big  world".len());
        assert_eq!(run.word_starts(), &[6u8, 11]);
        assert_eq!(run.role(), Role::TextRun);
    }

    #[test]
    fn roles_follow_the_aria_mapping() {
        let role = |name: &str| map_role(&node(2, 1, name, "", &[]));
        assert_eq!(role("button"), Role::Button);
        assert_eq!(role("heading"), Role::Heading);
        assert_eq!(role("navigation"), Role::Navigation);
        assert_eq!(role("separator"), Role::Splitter);
        assert_eq!(role("option"), Role::ListBoxOption);
        assert_eq!(role("progressbar"), Role::ProgressIndicator);
        assert_eq!(role("doc-noteref"), Role::Link);
        assert_eq!(role("doc-chapter"), Role::Section);
        assert_eq!(role("unheard-of"), Role::GenericContainer);
        let mut area = node(2, 1, "textbox", "", &[]);
        assert_eq!(map_role(&area), Role::TextInput);
        area.flags |= flag::MULTI_LINE;
        assert_eq!(map_role(&area), Role::MultilineTextInput);
        let mut password = node(2, 1, "textbox", "", &[]);
        password.attrs.push(("text-input-type".to_owned(), "password".to_owned()));
        assert_eq!(map_role(&password), Role::PasswordInput);
    }

    #[test]
    fn page_becomes_a_tree_with_names_states_and_bounds() {
        let mut button = node(3, 1, "button", "Save", &[4]);
        button.flags = flag::FOCUSABLE | flag::FOCUSED | flag::EXPANDABLE;
        button.bounds = Some((10.0, 50.0, 40.0, 20.0));
        let mut label = node(4, 3, "StaticText", "Save", &[]);
        label.bounds = None;
        let mut heading = node(2, 1, "heading", "Title", &[]);
        heading.attrs.push(("level".to_owned(), "2".to_owned()));
        let mut root = node(1, 0, "RootWebArea", "Page title", &[2, 3]);
        root.url = Some("https://example.test/".to_owned());
        let built = build(&mirror(vec![root, heading, button, label], (0.0, 20.0)), geometry(), &id_for);

        assert_eq!(built.title, "Page title");
        assert_eq!(built.url, "https://example.test/");
        assert_eq!(built.roots, vec![id_for(2, 0), id_for(3, 0)]);
        assert_eq!(built.focus, Some(id_for(3, 0)));
        let heading_node = find(&built, id_for(2, 0));
        assert_eq!(heading_node.role(), Role::Heading);
        assert_eq!(heading_node.label(), Some("Title"));
        assert_eq!(heading_node.level(), Some(2));
        let button_node = find(&built, id_for(3, 0));
        assert_eq!(button_node.role(), Role::Button);
        assert_eq!(button_node.is_expanded(), Some(false));
        assert_eq!(button_node.children(), &[id_for(4, 0)]);
        // x: 10 + (10 - 0) * 2, y: 100 + (50 - 20) * 2.
        let bounds = button_node.bounds().expect("bounds");
        assert_eq!((bounds.x0, bounds.y0, bounds.x1, bounds.y1), (30.0, 160.0, 110.0, 200.0));
        // The text run has no rectangle of its own and takes its parent's.
        let run = find(&built, id_for(4, 0));
        assert_eq!(run.role(), Role::TextRun);
        assert_eq!(run.value(), Some("Save"));
        assert_eq!(run.bounds(), Some(bounds));
        let click = built.actions.iter().find(|entry| entry.backend == 3).expect("actions");
        assert!(click.actions.contains(&Action::Click));
        assert!(click.actions.contains(&Action::Focus));
        assert_eq!(click.center, (70.0, 180.0));
    }

    #[test]
    fn relations_link_existing_nodes_only() {
        let mut input = node(2, 1, "textbox", "Email", &[]);
        input.relations = vec![
            ("labelled-by".to_owned(), vec![3, 99]),
            ("described-by".to_owned(), vec![99]),
        ];
        let label = node(3, 1, "StaticText", "Email", &[]);
        let root = node(1, 0, "RootWebArea", "", &[2, 3]);
        let built = build(&mirror(vec![root, input, label], (0.0, 0.0)), geometry(), &id_for);
        let input_node = find(&built, id_for(2, 0));
        assert_eq!(input_node.labelled_by(), &[id_for(3, 0)]);
        assert!(input_node.described_by().is_empty());
    }

    #[test]
    fn focused_text_control_exposes_runs_and_caret() {
        let mut input = node(2, 1, "textbox", "Name", &[]);
        input.flags = flag::FOCUSABLE | flag::FOCUSED | flag::EDITABLE | flag::MULTI_LINE;
        input.value = Some("ab\ncd".to_owned());
        input.caret = Some((4, 4));
        let root = node(1, 0, "RootWebArea", "", &[2]);
        let built = build(&mirror(vec![root, input], (0.0, 0.0)), geometry(), &id_for);
        let control = find(&built, id_for(2, 0));
        assert_eq!(control.role(), Role::MultilineTextInput);
        assert_eq!(control.children(), &[id_for(2, 1), id_for(2, 2)]);
        let selection = control.text_selection().expect("caret");
        assert_eq!(selection.focus, TextPosition { node: id_for(2, 2), character_index: 1 });
        assert_eq!(selection.anchor, selection.focus);
    }

    #[test]
    fn checkable_and_live_state_reach_the_node() {
        let mut check = node(2, 1, "checkbox", "Agree", &[]);
        check.flags = flag::CHECKABLE | flag::CHECKED | flag::REQUIRED;
        let mut region = node(3, 1, "status", "", &[]);
        region.attrs = vec![("live".to_owned(), "polite".to_owned()), ("atomic".to_owned(), "true".to_owned())];
        let root = node(1, 0, "RootWebArea", "", &[2, 3]);
        let built = build(&mirror(vec![root, check, region], (0.0, 0.0)), geometry(), &id_for);
        let check_node = find(&built, id_for(2, 0));
        assert_eq!(check_node.toggled(), Some(Toggled::True));
        assert!(check_node.is_required());
        let live_node = find(&built, id_for(3, 0));
        assert_eq!(live_node.live(), Some(Live::Polite));
        assert!(live_node.is_live_atomic());
    }

    #[test]
    fn empty_mirror_builds_nothing() {
        let built = build(&PageMirror::default(), geometry(), &id_for);
        assert!(built.nodes.is_empty());
        assert!(built.roots.is_empty());
    }
}
