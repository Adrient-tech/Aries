//! The accessibility tree for the platform bridge (AT-SPI2 and Orca).
//!
//! It walks the same projection as the protocol tree (so hidden, inert and
//! presentational nodes are skipped the same way and every name comes from the
//! same accessible-name computation), then adds what a screen reader needs and
//! the protocol payload leaves out: ARIA and native states, relations,
//! description, value and range, live-region attributes, table positions and
//! the caret of the focused text control. Bounds are filled in by the caller
//! from layout.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{
    NodeData, NodeId,
    forms::InputType,
    native::{DomHost, Element, FocusSupport, Node},
};

use super::AccessibilityInput;
use super::ax_projection::{AxIgnoredReason, AxTreeProjection};
use super::ax_properties::{
    ax_description, ax_element_by_id, ax_element_url, ax_labels_for_control, ax_name,
    ax_option_is_selected, ax_tree_scope_root, ax_value,
};
use super::ax_roles::heading_level;

/// Most nodes one platform tree carries.
pub const MAX_PLATFORM_NODES: usize = 6000;

/// State bits of [`PlatformAxNode::flags`].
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

/// One node of the platform tree. Field names are the JSON the browser
/// process reads (`aries_a11y::page::PageNode` has the same fields).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlatformAxNode {
    /// Backend node id; stable while the DOM node lives.
    pub id: u32,
    /// Id of the parent node, 0 for the document root.
    pub parent: u32,
    pub children: Vec<u32>,
    /// ARIA role name as the protocol tree spells it (`button`, `StaticText`, ...).
    pub role: String,
    pub name: String,
    pub description: String,
    pub value: Option<String>,
    pub flags: u32,
    /// Object attributes (`level`, `live`, `rowindex`, ...).
    pub attrs: Vec<(String, String)>,
    /// Relations as `(kind, target ids)`: `labelled-by`, `described-by`,
    /// `controller-for`, `flows-to`, `details`, `error-message`, `active-descendant`.
    pub relations: Vec<(String, Vec<u32>)>,
    /// `(minimum, maximum, current)` of a range widget.
    pub range: Option<(f64, f64, f64)>,
    /// Link or image address.
    pub url: Option<String>,
    /// Selection `(start, end)` in characters inside the value of the focused text control.
    pub caret: Option<(u32, u32)>,
    /// `(x, y, width, height)` in CSS pixels of the top document's viewport.
    pub bounds: Option<(f64, f64, f64, f64)>,
    /// The DOM node, so the caller can ask layout for `bounds`. Not sent.
    #[serde(skip)]
    pub dom: Option<NodeId>,
}

fn aria<'e>(element: &'e Element, name: &str) -> Option<&'e str> {
    element.attribute_ns("", name).map(str::trim)
}

fn aria_true(element: &Element, name: &str) -> bool {
    aria(element, name).is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

fn aria_false(element: &Element, name: &str) -> bool {
    aria(element, name).is_some_and(|value| value.eq_ignore_ascii_case("false"))
}

/// Characters (not UTF-16 units) before UTF-16 offset `offset` of `text`.
fn utf16_to_char_index(text: &str, offset: u32) -> u32 {
    let mut units = 0u32;
    let mut chars = 0u32;
    for character in text.chars() {
        if units >= offset {
            break;
        }
        units += character.len_utf16() as u32;
        chars += 1;
    }
    chars
}

fn live_for_role(role: &str) -> Option<&'static str> {
    match role {
        "alert" => Some("assertive"),
        "status" | "log" => Some("polite"),
        "timer" | "marquee" => Some("off"),
        _ => None,
    }
}

fn is_text_entry(element: &Element) -> bool {
    element.is_html_textarea()
        || (element.is_html_input()
            && matches!(
                element.input_type(),
                InputType::Email
                    | InputType::Number
                    | InputType::Password
                    | InputType::Search
                    | InputType::Tel
                    | InputType::Text
                    | InputType::Url
            ))
}

fn span(element: &Element, name: &str) -> usize {
    element
        .attribute_ns("", name)
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value >= 1)
        .unwrap_or(1)
}

fn cells_of_row(document: &DomHost, row: NodeId) -> Vec<NodeId> {
    document
        .child_ids(row)
        .filter(|id| {
            document
                .node(*id)
                .and_then(Node::as_element)
                .is_some_and(|cell| cell.is_html_element("td") || cell.is_html_element("th"))
        })
        .collect()
}

/// Rows of a table in document order (rows inside `thead`, `tbody`, `tfoot`
/// and directly in the table), without descending into nested tables.
fn table_rows(document: &DomHost, table: NodeId) -> Vec<NodeId> {
    let mut rows = Vec::new();
    let mut stack = document.child_ids_reversed(table).collect::<Vec<_>>();
    while let Some(id) = stack.pop() {
        let Some(element) = document.node(id).and_then(Node::as_element) else {
            continue;
        };
        if element.is_html_element("tr") {
            rows.push(id);
        } else if element.is_html_element("thead")
            || element.is_html_element("tbody")
            || element.is_html_element("tfoot")
        {
            stack.extend(document.child_ids_reversed(id));
        }
    }
    rows
}

/// Row index (1-based) of every row of the tables met so far, and the table's `(rows, columns)`.
#[derive(Default)]
struct TableCache {
    row_index: HashMap<NodeId, usize>,
    sizes: HashMap<NodeId, (usize, usize)>,
}

impl TableCache {
    fn fill(&mut self, document: &DomHost, table: NodeId) -> (usize, usize) {
        if let Some(size) = self.sizes.get(&table) {
            return *size;
        }
        let rows = table_rows(document, table);
        let mut columns = 0;
        for (index, row) in rows.iter().enumerate() {
            self.row_index.insert(*row, index + 1);
            let width = cells_of_row(document, *row)
                .into_iter()
                .filter_map(|cell| document.node(cell).and_then(Node::as_element))
                .map(|cell| span(cell, "colspan"))
                .sum::<usize>();
            columns = columns.max(width);
        }
        let size = (rows.len(), columns);
        self.sizes.insert(table, size);
        size
    }

    fn table_of_row(document: &DomHost, row: NodeId) -> Option<NodeId> {
        let mut current = document.parent_node(row);
        while let Some(id) = current {
            if document
                .node(id)
                .and_then(Node::as_element)
                .is_some_and(|element| element.is_html_element("table"))
            {
                return Some(id);
            }
            current = document.parent_node(id);
        }
        None
    }

    /// `(row, column, rowspan, colspan)` of a `td` or `th`, 1-based.
    fn position(&mut self, document: &DomHost, cell: NodeId) -> Option<(usize, usize, usize, usize)> {
        let row = document.parent_node(cell)?;
        if !document.node(row).and_then(Node::as_element)?.is_html_element("tr") {
            return None;
        }
        let table = Self::table_of_row(document, row)?;
        self.fill(document, table);
        let row_index = *self.row_index.get(&row)?;
        let mut column = 1;
        for sibling in cells_of_row(document, row) {
            let element = document.node(sibling).and_then(Node::as_element)?;
            if sibling == cell {
                return Some((row_index, column, span(element, "rowspan"), span(element, "colspan")));
            }
            column += span(element, "colspan");
        }
        None
    }
}

fn push_attr(attrs: &mut Vec<(String, String)>, key: &str, value: impl Into<String>) {
    attrs.push((key.to_owned(), value.into()));
}

fn parse_number(value: Option<&str>) -> Option<f64> {
    value.and_then(|text| text.trim().parse::<f64>().ok()).filter(|number| number.is_finite())
}

/// Builds the platform nodes for the document at `root`. `backend` maps a DOM
/// node to its protocol backend id. Returns `None` when a style is missing
/// (the same condition that makes the protocol tree unavailable).
pub fn accessibility_platform_nodes(
    document: &DomHost,
    input: &mut AccessibilityInput<'_>,
    root: NodeId,
    backend: &mut dyn FnMut(NodeId) -> Option<u32>,
) -> Option<Vec<PlatformAxNode>> {
    let root = document.shadow_root_host(root).unwrap_or(root);
    let mut projection = AxTreeProjection::new(document, root, input)?;
    if !projection.is_rendered(root).ok()? {
        return Some(Vec::new());
    }
    let focused = document.active_element_handle();
    let mut tables = TableCache::default();
    let mut out: Vec<PlatformAxNode> = Vec::new();
    let mut stack: Vec<(NodeId, Option<usize>)> = vec![(root, None)];
    while let Some((id, parent_index)) = stack.pop() {
        if out.len() >= MAX_PLATFORM_NODES {
            break;
        }
        let projected = projection.node(id).ok()??;
        if projected.ignored_reason == Some(AxIgnoredReason::NotRendered) {
            continue;
        }
        let mut next_parent = parent_index;
        if projected.ignored_reason.is_none() {
            let mut built = build_node(
                document,
                &mut projection,
                &mut tables,
                id,
                projected.role,
                focused,
                backend,
            )?;
            if parent_index.is_some() && is_collapsible(&built) {
                // A plain generic wrapper adds nothing for a screen reader.
            } else {
                built.parent = parent_index.map_or(0, |index| out[index].id);
                if let Some(index) = parent_index {
                    let child_id = built.id;
                    out[index].children.push(child_id);
                }
                next_parent = Some(out.len());
                out.push(built);
            }
        }
        let children = projection.children(id).ok()?;
        for child in children.into_iter().rev() {
            stack.push((child, next_parent));
        }
    }
    Some(out)
}

/// A generic wrapper without a name, state or relation.
fn is_collapsible(node: &PlatformAxNode) -> bool {
    node.role == "generic"
        && node.name.is_empty()
        && node.description.is_empty()
        && node.value.is_none()
        && node.flags & !flag::HORIZONTAL & !flag::VERTICAL == 0
        && node.attrs.iter().all(|(key, _)| key == "tag" || key == "id" || key == "xml-roles")
        && node.relations.is_empty()
}

fn build_node(
    document: &DomHost,
    projection: &mut AxTreeProjection<'_, '_>,
    tables: &mut TableCache,
    id: NodeId,
    role: super::ax_roles::AxRole,
    focused: Option<NodeId>,
    backend: &mut dyn FnMut(NodeId) -> Option<u32>,
) -> Option<PlatformAxNode> {
    let node = document.node(id)?;
    let name = ax_name(document, projection, node).ok()?;
    let role_name = role.with_name(&name);
    let mut out = PlatformAxNode {
        id: backend(id)?,
        role: role_name.to_owned(),
        name: name.clone(),
        dom: Some(id),
        ..PlatformAxNode::default()
    };
    if let Some(own) = node.as_document() {
        out.url = Some(own.url().to_string());
        out.flags |= flag::FOCUSABLE;
        return Some(out);
    }
    let Some(element) = node.as_element() else {
        // Static text and other leaves: the name is the text.
        return Some(out);
    };

    out.description = ax_description(document, projection, id, &name).ok()?;
    out.value = ax_value(document, id, node).and_then(|value| {
        value.get("value").and_then(|text| text.as_str().map(str::to_owned))
    });
    out.url = ax_element_url(document, node, element, role_name).map(|url| url.to_string());

    let tag = element.local_name().to_owned();
    push_attr(&mut out.attrs, "tag", tag.clone());
    if let Some(element_id) = element.id().filter(|value| !value.is_empty()) {
        push_attr(&mut out.attrs, "id", element_id);
    }
    push_attr(&mut out.attrs, "xml-roles", role_name);

    // Focus, enablement.
    if document.focus_support(id) == FocusSupport::Supported {
        out.flags |= flag::FOCUSABLE;
    }
    if focused == Some(id) {
        out.flags |= flag::FOCUSED;
    }
    if document.is_disabled_form_control(id) || aria_true(element, "aria-disabled") {
        out.flags |= flag::DISABLED;
    }

    // Checked, pressed, expanded, selected.
    let native_checkable = element.is_html_input()
        && matches!(element.input_type(), InputType::Checkbox | InputType::Radio);
    let aria_checkable = matches!(
        role_name,
        "checkbox" | "radio" | "switch" | "menuitemcheckbox" | "menuitemradio"
    );
    if native_checkable || aria_checkable {
        out.flags |= flag::CHECKABLE;
        if native_checkable {
            if element.input_type() == InputType::Checkbox && element.indeterminate() {
                out.flags |= flag::MIXED;
            } else if element.checked() {
                out.flags |= flag::CHECKED;
            }
        } else {
            match aria(element, "aria-checked") {
                Some(value) if value.eq_ignore_ascii_case("true") => out.flags |= flag::CHECKED,
                Some(value) if value.eq_ignore_ascii_case("mixed") => out.flags |= flag::MIXED,
                _ => {}
            }
        }
    }
    if let Some(value) = aria(element, "aria-pressed") {
        out.flags |= flag::CHECKABLE;
        if value.eq_ignore_ascii_case("true") {
            out.flags |= flag::PRESSED | flag::CHECKED;
        } else if value.eq_ignore_ascii_case("mixed") {
            out.flags |= flag::MIXED;
        }
    }
    if let Some(value) = aria(element, "aria-expanded") {
        out.flags |= flag::EXPANDABLE;
        if value.eq_ignore_ascii_case("true") {
            out.flags |= flag::EXPANDED;
        }
    }
    if element.is_html_element("details") {
        out.flags |= flag::EXPANDABLE;
        if element.has_attribute("open") {
            out.flags |= flag::EXPANDED;
        }
    }
    if element.is_html_element("summary")
        && let Some(parent) = node.parent_node_id()
        && let Some(details) = document.node(parent).and_then(Node::as_element)
        && details.is_html_element("details")
    {
        out.flags |= flag::EXPANDABLE;
        if details.has_attribute("open") {
            out.flags |= flag::EXPANDED;
        }
    }
    if element.is_html_element("select") {
        out.flags |= flag::HAS_POPUP | flag::EXPANDABLE;
        if element.has_attribute("multiple") {
            out.flags |= flag::MULTISELECTABLE;
        }
    }
    if element.is_html_option() {
        out.flags |= flag::SELECTABLE;
        if ax_option_is_selected(document, id) {
            out.flags |= flag::SELECTED;
        }
    }
    if let Some(value) = aria(element, "aria-selected") {
        out.flags |= flag::SELECTABLE;
        if value.eq_ignore_ascii_case("true") {
            out.flags |= flag::SELECTED;
        }
    }
    if aria_true(element, "aria-multiselectable") {
        out.flags |= flag::MULTISELECTABLE;
    }
    if aria(element, "aria-haspopup").is_some_and(|value| {
        !value.is_empty() && !value.eq_ignore_ascii_case("false")
    }) {
        out.flags |= flag::HAS_POPUP;
    }

    // Form state.
    let form_control = element.is_html_input()
        || element.is_html_textarea()
        || element.is_html_element("select");
    if (form_control && element.has_attribute("required")) || aria_true(element, "aria-required") {
        out.flags |= flag::REQUIRED;
    }
    if aria(element, "aria-invalid").is_some_and(|value| {
        !value.is_empty() && !value.eq_ignore_ascii_case("false")
    }) {
        out.flags |= flag::INVALID;
    }
    let readonly = ((element.is_html_input() || element.is_html_textarea())
        && element.has_attribute("readonly"))
        || aria_true(element, "aria-readonly");
    if readonly {
        out.flags |= flag::READ_ONLY;
    }
    if is_text_entry(element) {
        if !readonly && out.flags & flag::DISABLED == 0 {
            out.flags |= flag::EDITABLE;
        }
        out.flags |= if element.is_html_textarea() { flag::MULTI_LINE } else { flag::SINGLE_LINE };
        if element.is_html_input() {
            push_attr(&mut out.attrs, "text-input-type", element.input_type().to_string());
        }
        if let Some(placeholder) = element.attribute("placeholder").filter(|text| !text.is_empty()) {
            push_attr(&mut out.attrs, "placeholder-text", placeholder);
        }
        if focused == Some(id) {
            let text = out.value.clone().unwrap_or_default();
            if element.input_type() == InputType::Password && !element.is_html_textarea() {
                // The bullets stand for the characters, one each.
                let length = text.chars().count() as u32;
                out.caret = Some((
                    element.selection_start().min(length),
                    element.selection_end().min(length),
                ));
            } else {
                out.caret = Some((
                    utf16_to_char_index(&text, element.selection_start()),
                    utf16_to_char_index(&text, element.selection_end()),
                ));
            }
        }
    } else if matches!(aria(element, "contenteditable"), Some("" | "true" | "plaintext-only")) {
        out.flags |= flag::EDITABLE | flag::MULTI_LINE;
    }
    if aria_true(element, "aria-multiline") {
        out.flags |= flag::MULTI_LINE;
    }
    if aria_true(element, "aria-modal") {
        out.flags |= flag::MODAL;
    }
    if aria_true(element, "aria-busy") {
        out.flags |= flag::BUSY;
    }
    match aria(element, "aria-orientation") {
        Some(value) if value.eq_ignore_ascii_case("horizontal") => out.flags |= flag::HORIZONTAL,
        Some(value) if value.eq_ignore_ascii_case("vertical") => out.flags |= flag::VERTICAL,
        _ => {
            if matches!(role_name, "scrollbar" | "tablist" | "toolbar" | "separator" | "slider") && tag == "hr" {
                out.flags |= flag::HORIZONTAL;
            }
        }
    }

    // Structure attributes.
    if role_name == "heading" {
        let level = aria(element, "aria-level")
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|level| *level >= 1)
            .or_else(|| heading_level(element.local_name()));
        if let Some(level) = level {
            push_attr(&mut out.attrs, "level", level.to_string());
        }
    } else if let Some(level) = aria(element, "aria-level").filter(|value| !value.is_empty()) {
        push_attr(&mut out.attrs, "level", level);
    }
    let mut position = aria(element, "aria-posinset").and_then(|value| value.parse::<usize>().ok());
    let mut size = aria(element, "aria-setsize").and_then(|value| value.parse::<usize>().ok());
    if role_name == "listitem" && element.is_html_element("li") && (position.is_none() || size.is_none()) {
        if let Some(parent) = node.parent_node_id() {
            let items = document
                .child_ids(parent)
                .filter(|sibling| {
                    document
                        .node(*sibling)
                        .and_then(Node::as_element)
                        .is_some_and(|item| item.is_html_element("li"))
                })
                .collect::<Vec<_>>();
            position = position.or_else(|| items.iter().position(|item| *item == id).map(|index| index + 1));
            size = size.or(Some(items.len()));
        }
    }
    if let Some(position) = position {
        push_attr(&mut out.attrs, "posinset", position.to_string());
    }
    if let Some(size) = size {
        push_attr(&mut out.attrs, "setsize", size.to_string());
    }
    for (attribute, key) in [
        ("aria-roledescription", "roledescription"),
        ("aria-autocomplete", "autocomplete"),
        ("aria-sort", "sort"),
        ("aria-current", "current"),
        ("aria-keyshortcuts", "keyshortcuts"),
        ("aria-valuetext", "valuetext"),
        ("aria-colcount", "colcount"),
        ("aria-rowcount", "rowcount"),
        ("aria-colindex", "colindex"),
        ("aria-rowindex", "rowindex"),
        ("aria-colspan", "colspan"),
        ("aria-rowspan", "rowspan"),
    ] {
        if let Some(value) = aria(element, attribute).filter(|value| !value.is_empty()) {
            push_attr(&mut out.attrs, key, value);
        }
    }

    // Tables: positions are computed unless the author gave them.
    if element.is_html_element("table") {
        let (rows, columns) = tables.fill(document, id);
        if !out.attrs.iter().any(|(key, _)| key == "rowcount") {
            push_attr(&mut out.attrs, "rowcount", rows.to_string());
        }
        if !out.attrs.iter().any(|(key, _)| key == "colcount") {
            push_attr(&mut out.attrs, "colcount", columns.to_string());
        }
    }
    if (element.is_html_element("td") || element.is_html_element("th"))
        && let Some((row, column, row_span, column_span)) = tables.position(document, id)
    {
        for (key, value) in [
            ("rowindex", row),
            ("colindex", column),
            ("rowspan", row_span),
            ("colspan", column_span),
        ] {
            if !out.attrs.iter().any(|(existing, _)| existing == key) {
                push_attr(&mut out.attrs, key, value.to_string());
            }
        }
    }

    // Live regions.
    let live = aria(element, "aria-live")
        .filter(|value| matches!(value.to_ascii_lowercase().as_str(), "off" | "polite" | "assertive"))
        .map(str::to_ascii_lowercase)
        .or_else(|| live_for_role(role_name).map(str::to_owned));
    if let Some(live) = live {
        push_attr(&mut out.attrs, "live", live);
        let atomic = if aria_true(element, "aria-atomic") {
            true
        } else if aria_false(element, "aria-atomic") {
            false
        } else {
            matches!(role_name, "alert" | "status")
        };
        push_attr(&mut out.attrs, "atomic", if atomic { "true" } else { "false" });
        let relevant = aria(element, "aria-relevant")
            .filter(|value| !value.is_empty())
            .map_or_else(|| "additions text".to_owned(), |value| value.to_ascii_lowercase());
        push_attr(&mut out.attrs, "relevant", relevant);
    }

    // Range widgets.
    out.range = range_of(element, role_name);

    // Relations.
    let scope = ax_tree_scope_root(document, id);
    let mut resolve = |attribute: &str| -> Vec<u32> {
        aria(element, attribute)
            .map(|ids| {
                ids.split_whitespace()
                    .filter_map(|reference| ax_element_by_id(document, scope, reference))
                    .filter_map(&mut *backend)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let mut relations: Vec<(String, Vec<u32>)> = Vec::new();
    for (attribute, kind) in [
        ("aria-labelledby", "labelled-by"),
        ("aria-describedby", "described-by"),
        ("aria-controls", "controller-for"),
        ("aria-flowto", "flows-to"),
        ("aria-details", "details"),
        ("aria-errormessage", "error-message"),
        ("aria-activedescendant", "active-descendant"),
    ] {
        let targets = resolve(attribute);
        if !targets.is_empty() {
            relations.push((kind.to_owned(), targets));
        }
    }
    if !relations.iter().any(|(kind, _)| kind == "labelled-by") {
        let labels = ax_labels_for_control(document, id)
            .into_iter()
            .filter_map(&mut *backend)
            .collect::<Vec<_>>();
        if !labels.is_empty() {
            relations.push(("labelled-by".to_owned(), labels));
        }
    }
    out.relations = relations;
    Some(out)
}

fn range_of(element: &Element, role: &str) -> Option<(f64, f64, f64)> {
    if element.is_html_element("progress") {
        let max = parse_number(element.attribute("max")).filter(|max| *max > 0.0).unwrap_or(1.0);
        let value = parse_number(element.attribute("value"))?;
        return Some((0.0, max, value.clamp(0.0, max)));
    }
    if element.is_html_element("meter") {
        let min = parse_number(element.attribute("min")).unwrap_or(0.0);
        let max = parse_number(element.attribute("max")).unwrap_or(1.0).max(min);
        let value = parse_number(element.attribute("value")).unwrap_or(min);
        return Some((min, max, value.clamp(min, max)));
    }
    if element.is_html_input() && element.input_type() == InputType::Range {
        let min = parse_number(element.attribute("min")).unwrap_or(0.0);
        let max = parse_number(element.attribute("max")).unwrap_or(100.0).max(min);
        let value = parse_number(Some(element.input_value().as_str())).unwrap_or((min + max) / 2.0);
        return Some((min, max, value.clamp(min, max)));
    }
    if element.is_html_input() && element.input_type() == InputType::Number {
        let min = parse_number(element.attribute("min")).unwrap_or(f64::MIN);
        let max = parse_number(element.attribute("max")).unwrap_or(f64::MAX);
        let value = parse_number(Some(element.input_value().as_str()))?;
        return Some((min, max, value));
    }
    if matches!(role, "slider" | "spinbutton" | "scrollbar" | "progressbar" | "meter" | "separator") {
        let now = parse_number(aria(element, "aria-valuenow"))?;
        let default_max = if role == "slider" || role == "scrollbar" { 100.0 } else { now.max(100.0) };
        let min = parse_number(aria(element, "aria-valuemin")).unwrap_or(0.0);
        let max = parse_number(aria(element, "aria-valuemax")).unwrap_or(default_max);
        return Some((min, max, now));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::super::AccessibilityFrameState;
    use super::super::tests::FixtureStyles;
    use super::*;
    use crate::native::NativeDom;

    fn new_document() -> DomHost {
        DomHost::from_dom(NativeDom::new_html(
            url::Url::parse("https://example.test/dir/page.html").expect("valid document URL"),
        ))
    }

    fn element(document: &mut DomHost, parent: NodeId, tag: &str) -> NodeId {
        let created = document.create_element(tag);
        assert!(document.append_child(parent, created));
        created
    }

    fn text(document: &mut DomHost, parent: NodeId, data: &str) {
        let created = document.create_text_node(data);
        assert!(document.append_child(parent, created));
    }

    fn attribute(document: &mut DomHost, node: NodeId, name: &str, value: &str) {
        assert!(document.set_attribute(node, name, value));
    }

    fn platform(document: &DomHost) -> Vec<PlatformAxNode> {
        let mut styles = FixtureStyles::visible(document);
        let mut input = AccessibilityInput::new(&mut styles, AccessibilityFrameState::Active);
        accessibility_platform_nodes(document, &mut input, document.document_node_id(), &mut |node| {
            Some(u32::try_from(node.index() + 1).expect("fixture backend id"))
        })
        .expect("platform tree")
    }

    fn backend(node: NodeId) -> u32 {
        u32::try_from(node.index() + 1).expect("fixture backend id")
    }

    fn by_id(nodes: &[PlatformAxNode], node: NodeId) -> &PlatformAxNode {
        nodes
            .iter()
            .find(|candidate| candidate.id == backend(node))
            .unwrap_or_else(|| panic!("no platform node for {node:?}"))
    }

    fn attr<'a>(node: &'a PlatformAxNode, key: &str) -> Option<&'a str> {
        node.attrs.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
    }

    #[test]
    fn aria_labelledby_beats_aria_label_and_content() {
        let mut document = new_document();
        let root = document.document_node_id();
        let label = element(&mut document, root, "span");
        attribute(&mut document, label, "id", "l");
        text(&mut document, label, "Save   file");
        let button = element(&mut document, root, "button");
        attribute(&mut document, button, "aria-labelledby", "l");
        attribute(&mut document, button, "aria-label", "ignored");
        text(&mut document, button, "also ignored");
        let nodes = platform(&document);
        let node = by_id(&nodes, button);
        assert_eq!(node.role, "button");
        assert_eq!(node.name, "Save file");
        assert_eq!(node.relations, vec![("labelled-by".to_owned(), vec![backend(label)])]);
        assert_ne!(node.flags & flag::FOCUSABLE, 0);
    }

    #[test]
    fn description_comes_from_describedby_then_title() {
        let mut document = new_document();
        let root = document.document_node_id();
        let hint = element(&mut document, root, "p");
        attribute(&mut document, hint, "id", "hint");
        text(&mut document, hint, "At least 8 characters");
        let input = element(&mut document, root, "input");
        attribute(&mut document, input, "aria-label", "Password");
        attribute(&mut document, input, "aria-describedby", "hint");
        let link = element(&mut document, root, "a");
        attribute(&mut document, link, "href", "next.html");
        attribute(&mut document, link, "title", "Go to the next page");
        text(&mut document, link, "Next");
        let nodes = platform(&document);
        assert_eq!(by_id(&nodes, input).description, "At least 8 characters");
        let link_node = by_id(&nodes, link);
        assert_eq!(link_node.role, "link");
        assert_eq!(link_node.name, "Next");
        assert_eq!(link_node.description, "Go to the next page");
        assert_eq!(link_node.url.as_deref(), Some("https://example.test/dir/next.html"));
    }

    #[test]
    fn title_used_as_name_is_not_repeated_as_description() {
        let mut document = new_document();
        let root = document.document_node_id();
        let button = element(&mut document, root, "button");
        attribute(&mut document, button, "title", "Close");
        let nodes = platform(&document);
        let node = by_id(&nodes, button);
        assert_eq!(node.name, "Close");
        assert_eq!(node.description, "");
    }

    #[test]
    fn native_label_names_the_control_and_links_back() {
        let mut document = new_document();
        let root = document.document_node_id();
        let label = element(&mut document, root, "label");
        attribute(&mut document, label, "for", "email");
        text(&mut document, label, "Email");
        let input = element(&mut document, root, "input");
        attribute(&mut document, input, "id", "email");
        attribute(&mut document, input, "type", "email");
        attribute(&mut document, input, "required", "");
        let nodes = platform(&document);
        let node = by_id(&nodes, input);
        assert_eq!(node.role, "textbox");
        assert_eq!(node.name, "Email");
        assert_ne!(node.flags & flag::REQUIRED, 0);
        assert_ne!(node.flags & flag::EDITABLE, 0);
        assert_ne!(node.flags & flag::SINGLE_LINE, 0);
        assert!(node.relations.contains(&("labelled-by".to_owned(), vec![backend(label)])));
    }

    #[test]
    fn headings_carry_levels_and_aria_level_wins() {
        let mut document = new_document();
        let root = document.document_node_id();
        let h2 = element(&mut document, root, "h2");
        text(&mut document, h2, "Title");
        let custom = element(&mut document, root, "div");
        attribute(&mut document, custom, "role", "heading");
        attribute(&mut document, custom, "aria-level", "4");
        text(&mut document, custom, "Custom");
        let nodes = platform(&document);
        assert_eq!(attr(by_id(&nodes, h2), "level"), Some("2"));
        assert_eq!(by_id(&nodes, h2).role, "heading");
        assert_eq!(attr(by_id(&nodes, custom), "level"), Some("4"));
    }

    #[test]
    fn aria_states_map_to_flags() {
        let mut document = new_document();
        let root = document.document_node_id();
        let checkbox = element(&mut document, root, "div");
        attribute(&mut document, checkbox, "role", "checkbox");
        attribute(&mut document, checkbox, "aria-checked", "true");
        attribute(&mut document, checkbox, "tabindex", "0");
        let mixed = element(&mut document, root, "div");
        attribute(&mut document, mixed, "role", "checkbox");
        attribute(&mut document, mixed, "aria-checked", "mixed");
        let toggle = element(&mut document, root, "button");
        attribute(&mut document, toggle, "aria-pressed", "true");
        attribute(&mut document, toggle, "aria-expanded", "false");
        attribute(&mut document, toggle, "aria-haspopup", "menu");
        let disabled = element(&mut document, root, "div");
        attribute(&mut document, disabled, "role", "button");
        attribute(&mut document, disabled, "aria-disabled", "true");
        let nodes = platform(&document);
        let checked = by_id(&nodes, checkbox);
        assert_eq!(checked.role, "checkbox");
        assert_ne!(checked.flags & flag::CHECKABLE, 0);
        assert_ne!(checked.flags & flag::CHECKED, 0);
        assert_ne!(by_id(&nodes, mixed).flags & flag::MIXED, 0);
        let pressed = by_id(&nodes, toggle);
        assert_ne!(pressed.flags & flag::PRESSED, 0);
        assert_ne!(pressed.flags & flag::EXPANDABLE, 0);
        assert_eq!(pressed.flags & flag::EXPANDED, 0);
        assert_ne!(pressed.flags & flag::HAS_POPUP, 0);
        assert_ne!(by_id(&nodes, disabled).flags & flag::DISABLED, 0);
    }

    #[test]
    fn native_checkbox_and_select_states() {
        let mut document = new_document();
        let root = document.document_node_id();
        let checkbox = element(&mut document, root, "input");
        attribute(&mut document, checkbox, "type", "checkbox");
        attribute(&mut document, checkbox, "checked", "");
        attribute(&mut document, checkbox, "aria-label", "Agree");
        let select = element(&mut document, root, "select");
        attribute(&mut document, select, "aria-label", "Size");
        let option = element(&mut document, select, "option");
        text(&mut document, option, "Small");
        let nodes = platform(&document);
        let checkbox_node = by_id(&nodes, checkbox);
        assert_eq!(checkbox_node.role, "checkbox");
        assert_ne!(checkbox_node.flags & flag::CHECKED, 0);
        assert_eq!(by_id(&nodes, select).role, "combobox");
        assert_ne!(by_id(&nodes, select).flags & flag::HAS_POPUP, 0);
        assert_eq!(by_id(&nodes, option).role, "option");
        assert_ne!(by_id(&nodes, option).flags & flag::SELECTABLE, 0);
    }

    #[test]
    fn hidden_subtrees_are_not_exposed() {
        let mut document = new_document();
        let root = document.document_node_id();
        let hidden = element(&mut document, root, "div");
        attribute(&mut document, hidden, "aria-hidden", "true");
        let inner = element(&mut document, hidden, "button");
        text(&mut document, inner, "Secret");
        let shown = element(&mut document, root, "button");
        text(&mut document, shown, "Open");
        let nodes = platform(&document);
        assert!(nodes.iter().all(|node| node.id != backend(inner)));
        assert_eq!(by_id(&nodes, shown).name, "Open");
    }

    #[test]
    fn tables_get_counts_and_cell_positions() {
        let mut document = new_document();
        let root = document.document_node_id();
        let table = element(&mut document, root, "table");
        let body = element(&mut document, table, "tbody");
        let first = element(&mut document, body, "tr");
        let head = element(&mut document, first, "th");
        text(&mut document, head, "Name");
        let wide = element(&mut document, first, "th");
        attribute(&mut document, wide, "colspan", "2");
        text(&mut document, wide, "Info");
        let second = element(&mut document, body, "tr");
        let cell_a = element(&mut document, second, "td");
        text(&mut document, cell_a, "A");
        let cell_b = element(&mut document, second, "td");
        text(&mut document, cell_b, "B");
        let nodes = platform(&document);
        let table_node = by_id(&nodes, table);
        assert_eq!(table_node.role, "table");
        assert_eq!(attr(table_node, "rowcount"), Some("2"));
        assert_eq!(attr(table_node, "colcount"), Some("3"));
        assert_eq!(by_id(&nodes, head).role, "columnheader");
        assert_eq!(attr(by_id(&nodes, wide), "colindex"), Some("2"));
        assert_eq!(attr(by_id(&nodes, wide), "colspan"), Some("2"));
        assert_eq!(attr(by_id(&nodes, cell_a), "rowindex"), Some("2"));
        assert_eq!(attr(by_id(&nodes, cell_b), "colindex"), Some("2"));
    }

    #[test]
    fn live_regions_report_politeness_atomic_and_relevant() {
        let mut document = new_document();
        let root = document.document_node_id();
        let alert = element(&mut document, root, "div");
        attribute(&mut document, alert, "role", "alert");
        text(&mut document, alert, "Saved");
        let region = element(&mut document, root, "div");
        attribute(&mut document, region, "aria-live", "Polite");
        attribute(&mut document, region, "aria-atomic", "true");
        attribute(&mut document, region, "aria-relevant", "additions removals");
        text(&mut document, region, "3 results");
        let nodes = platform(&document);
        let alert_node = by_id(&nodes, alert);
        assert_eq!(attr(alert_node, "live"), Some("assertive"));
        assert_eq!(attr(alert_node, "atomic"), Some("true"));
        let region_node = by_id(&nodes, region);
        assert_eq!(attr(region_node, "live"), Some("polite"));
        assert_eq!(attr(region_node, "relevant"), Some("additions removals"));
    }

    #[test]
    fn range_widgets_report_min_max_and_now() {
        let mut document = new_document();
        let root = document.document_node_id();
        let slider = element(&mut document, root, "div");
        attribute(&mut document, slider, "role", "slider");
        attribute(&mut document, slider, "aria-valuemin", "10");
        attribute(&mut document, slider, "aria-valuemax", "20");
        attribute(&mut document, slider, "aria-valuenow", "15");
        attribute(&mut document, slider, "aria-label", "Volume");
        let progress = element(&mut document, root, "progress");
        attribute(&mut document, progress, "max", "50");
        attribute(&mut document, progress, "value", "25");
        let nodes = platform(&document);
        assert_eq!(by_id(&nodes, slider).range, Some((10.0, 20.0, 15.0)));
        assert_eq!(by_id(&nodes, progress).range, Some((0.0, 50.0, 25.0)));
    }

    #[test]
    fn plain_wrappers_collapse_but_named_regions_stay() {
        let mut document = new_document();
        let root = document.document_node_id();
        let wrapper = element(&mut document, root, "div");
        let nav = element(&mut document, wrapper, "nav");
        attribute(&mut document, nav, "aria-label", "Main");
        let link = element(&mut document, nav, "a");
        attribute(&mut document, link, "href", "/");
        text(&mut document, link, "Home");
        let nodes = platform(&document);
        assert!(nodes.iter().all(|node| node.id != backend(wrapper)));
        let nav_node = by_id(&nodes, nav);
        assert_eq!(nav_node.role, "navigation");
        assert_eq!(nav_node.name, "Main");
        assert!(nav_node.children.contains(&backend(link)));
        assert_eq!(by_id(&nodes, link).parent, backend(nav));
    }

    #[test]
    fn utf16_offsets_become_character_offsets() {
        assert_eq!(utf16_to_char_index("a😀b", 0), 0);
        assert_eq!(utf16_to_char_index("a😀b", 1), 1);
        assert_eq!(utf16_to_char_index("a😀b", 3), 2);
        assert_eq!(utf16_to_char_index("a😀b", 4), 3);
        assert_eq!(utf16_to_char_index("ab", 10), 2);
    }

    #[test]
    fn json_round_trip_keeps_wire_fields() {
        let node = PlatformAxNode {
            id: 4,
            parent: 2,
            role: "button".to_owned(),
            name: "Go".to_owned(),
            flags: flag::FOCUSABLE,
            bounds: Some((1.0, 2.0, 3.0, 4.0)),
            dom: Some(NodeId::new(3)),
            ..PlatformAxNode::default()
        };
        let json = serde_json::to_value(&node).expect("serialize");
        assert!(json.get("dom").is_none());
        assert_eq!(json["role"], "button");
        let back: PlatformAxNode = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back.dom, None);
        assert_eq!(back.name, "Go");
        assert_eq!(back.bounds, Some((1.0, 2.0, 3.0, 4.0)));
    }
}
