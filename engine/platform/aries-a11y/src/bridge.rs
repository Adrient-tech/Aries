//! AT-SPI2 bridge: publishes Aries's window and page tree on the
//! accessibility bus so Orca and other assistive tools can read it.
//!
//! How it works (the AT-SPI2 application side, Linux only):
//!
//! 1. Ask the session bus for the accessibility bus address
//!    (`org.a11y.Bus.GetAddress`) and connect to it.
//! 2. Publish objects at `/org/a11y/atspi/accessible/<id>`. The application
//!    root is `.../root`, the window frame is id 1, everything else gets a
//!    fresh id on each [`Bridge::set_window`]. Every object has the
//!    `Accessible` interface; the root also has `Application`, all others
//!    `Component` (position and size).
//! 3. Tell the registry about the app (`org.a11y.atspi.Socket.Embed`).
//! 4. After a change, emit `ChildrenChanged` and `Document.LoadComplete`
//!    so a running screen reader re-reads the tree.
//!
//! Handlers only read a snapshot behind a lock; they never call into the GUI.
//! Not provided yet: the `Action`, `Text`, `Value` and `Selection` interfaces,
//! so Orca can read and navigate, but cannot click or edit through AT-SPI.
//! All coordinate types (screen, window, parent) are answered as screen
//! coordinates.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use zbus::blocking::{Connection, Proxy, connection::Builder};
use zbus::interface;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, StructureBuilder, Value};

use crate::tree::{AccessNode, FlatNode, MAX_NODES, Rect, Role, States, flatten};

const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const PATH_PREFIX: &str = "/org/a11y/atspi/accessible";
/// The window frame always has this id.
const FRAME_ID: u64 = 1;

type ObjRef = (String, OwnedObjectPath);

fn object_path(id: u64) -> OwnedObjectPath {
    let text = if id == 0 { ROOT_PATH.to_owned() } else { format!("{PATH_PREFIX}/{id}") };
    OwnedObjectPath::try_from(text.as_str())
        .unwrap_or_else(|_| OwnedObjectPath::from(ObjectPath::from_static_str_unchecked("/")))
}

#[derive(Default)]
struct Model {
    nodes: BTreeMap<u64, FlatNode>,
    /// Children of the frame: window controls, then the page document.
    frame_children: Vec<u64>,
}

struct Shared {
    app_name: String,
    version: String,
    bus_name: RwLock<String>,
    /// The registry's own root, the parent of our application root.
    registry_root: RwLock<ObjRef>,
    model: RwLock<Model>,
    /// Called when a screen reader asks to focus a node (`GrabFocus`).
    on_focus: Box<dyn Fn(u64) + Send + Sync>,
}

/// One object's data, copied out of the model so no lock is held while replying.
struct View {
    role: Role,
    name: String,
    description: String,
    bounds: Rect,
    states: States,
    attributes: BTreeMap<String, String>,
    parent: ObjRef,
    index: i32,
    children: Vec<u64>,
}

impl Shared {
    fn node_ref(&self, id: u64) -> ObjRef {
        (self.bus_name.read().clone(), object_path(id))
    }

    fn view(&self, id: u64) -> Option<View> {
        let model = self.model.read();
        if id == 0 {
            return Some(View {
                role: Role::Application,
                name: self.app_name.clone(),
                description: String::new(),
                bounds: Rect::default(),
                states: States::shown(),
                attributes: BTreeMap::new(),
                parent: self.registry_root.read().clone(),
                index: -1,
                children: vec![FRAME_ID],
            });
        }
        let node = model.nodes.get(&id)?;
        Some(View {
            role: node.role,
            name: node.name.clone(),
            description: node.description.clone(),
            bounds: node.bounds,
            states: node.states,
            attributes: node.attributes.clone(),
            parent: self.node_ref(node.parent),
            index: node.index_in_parent,
            children: node.children.clone(),
        })
    }

    fn children_refs(&self, id: u64) -> Vec<ObjRef> {
        self.view(id)
            .map(|v| v.children.iter().map(|c| self.node_ref(*c)).collect())
            .unwrap_or_default()
    }

    /// The deepest node under the point, searching from `id`.
    fn node_at(&self, id: u64, x: i32, y: i32) -> Option<u64> {
        let view = self.view(id)?;
        for child in view.children.iter().rev() {
            if let Some(hit) = self.node_at(*child, x, y) {
                return Some(hit);
            }
        }
        (id != 0 && view.bounds.contains(x, y)).then_some(id)
    }
}

/// `org.a11y.atspi.Accessible` for one node.
struct Accessible {
    shared: Arc<Shared>,
    id: u64,
}

#[interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    #[zbus(property)]
    fn name(&self) -> String {
        self.shared.view(self.id).map(|v| v.name).unwrap_or_default()
    }

    #[zbus(property)]
    fn description(&self) -> String {
        self.shared.view(self.id).map(|v| v.description).unwrap_or_default()
    }

    #[zbus(property)]
    fn parent(&self) -> ObjRef {
        self.shared
            .view(self.id)
            .map(|v| v.parent)
            .unwrap_or_else(|| self.shared.registry_root.read().clone())
    }

    #[zbus(property)]
    fn child_count(&self) -> i32 {
        self.shared.view(self.id).map_or(0, |v| v.children.len() as i32)
    }

    #[zbus(property)]
    fn locale(&self) -> String {
        std::env::var("LANG").unwrap_or_default()
    }

    #[zbus(property)]
    fn accessible_id(&self) -> String {
        format!("aries-{}", self.id)
    }

    fn get_children(&self) -> Vec<ObjRef> {
        self.shared.children_refs(self.id)
    }

    fn get_child_at_index(&self, index: i32) -> zbus::fdo::Result<ObjRef> {
        let children = self.shared.children_refs(self.id);
        usize::try_from(index)
            .ok()
            .and_then(|i| children.get(i).cloned())
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("no child at that index".to_owned()))
    }

    fn get_index_in_parent(&self) -> i32 {
        self.shared.view(self.id).map_or(-1, |v| v.index)
    }

    fn get_role(&self) -> u32 {
        self.shared.view(self.id).map_or(0, |v| v.role as u32)
    }

    fn get_role_name(&self) -> String {
        self.shared.view(self.id).map_or("invalid", |v| v.role.name()).to_owned()
    }

    fn get_localized_role_name(&self) -> String {
        self.get_role_name()
    }

    fn get_state(&self) -> Vec<u32> {
        let states = self.shared.view(self.id).map_or(States::default(), |v| v.states);
        states.words().to_vec()
    }

    fn get_attributes(&self) -> HashMap<String, String> {
        let mut attrs: HashMap<String, String> = self
            .shared
            .view(self.id)
            .map(|v| v.attributes.into_iter().collect())
            .unwrap_or_default();
        attrs.insert("toolkit".to_owned(), "Aries".to_owned());
        attrs
    }

    fn get_application(&self) -> ObjRef {
        self.shared.node_ref(0)
    }

    fn get_interfaces(&self) -> Vec<String> {
        let mut list = vec!["org.a11y.atspi.Accessible".to_owned()];
        list.push(if self.id == 0 { "org.a11y.atspi.Application" } else { "org.a11y.atspi.Component" }.to_owned());
        list
    }

    fn get_relation_set(&self) -> Vec<(u32, Vec<ObjRef>)> {
        Vec::new()
    }
}

/// `org.a11y.atspi.Component` (position and size) for one node.
struct Component {
    shared: Arc<Shared>,
    id: u64,
}

#[interface(name = "org.a11y.atspi.Component")]
impl Component {
    fn contains(&self, x: i32, y: i32, _coord_type: u32) -> bool {
        self.shared.view(self.id).is_some_and(|v| v.bounds.contains(x, y))
    }

    fn get_accessible_at_point(&self, x: i32, y: i32, _coord_type: u32) -> ObjRef {
        match self.shared.node_at(self.id, x, y) {
            Some(id) => self.shared.node_ref(id),
            // AT-SPI says "nothing here" with the null reference.
            None => (String::new(), object_path(0)),
        }
    }

    fn get_extents(&self, _coord_type: u32) -> (i32, i32, i32, i32) {
        let b = self.shared.view(self.id).map(|v| v.bounds).unwrap_or_default();
        (b.x, b.y, b.width, b.height)
    }

    fn get_position(&self, _coord_type: u32) -> (i32, i32) {
        let b = self.shared.view(self.id).map(|v| v.bounds).unwrap_or_default();
        (b.x, b.y)
    }

    fn get_size(&self) -> (i32, i32) {
        let b = self.shared.view(self.id).map(|v| v.bounds).unwrap_or_default();
        (b.width, b.height)
    }

    /// 3 is the "widget" layer.
    fn get_layer(&self) -> u32 {
        3
    }

    #[zbus(name = "GetMDIZOrder")]
    fn get_mdi_z_order(&self) -> i16 {
        0
    }

    fn grab_focus(&self) -> bool {
        let focusable = self
            .shared
            .view(self.id)
            .is_some_and(|v| v.states.contains(States::FOCUSABLE));
        if focusable {
            (self.shared.on_focus)(self.id);
        }
        focusable
    }

    fn get_alpha(&self) -> f64 {
        1.0
    }
}

/// `org.a11y.atspi.Application` on the root object.
struct Application {
    shared: Arc<Shared>,
}

#[interface(name = "org.a11y.atspi.Application")]
impl Application {
    #[zbus(property)]
    fn toolkit_name(&self) -> String {
        "Aries".to_owned()
    }

    #[zbus(property)]
    fn version(&self) -> String {
        self.shared.version.clone()
    }

    #[zbus(property)]
    fn atspi_version(&self) -> String {
        "2.1".to_owned()
    }

    #[zbus(property)]
    fn id(&self) -> i32 {
        0
    }

    fn get_locale(&self, _lctype: u32) -> String {
        std::env::var("LANG").unwrap_or_default()
    }
}

/// Connection to the accessibility bus. Dropping it removes the app.
pub struct Bridge {
    conn: Connection,
    shared: Arc<Shared>,
    registered: Mutex<BTreeSet<u64>>,
    next_id: Mutex<u64>,
}

/// True when the desktop says assistive technology is on
/// (`org.a11y.Status.IsEnabled` or `ScreenReaderEnabled`). Start the bridge
/// only then, so people without a screen reader pay nothing.
pub fn desktop_accessibility_enabled() -> bool {
    let Ok(session) = Connection::session() else { return false };
    let Ok(status) = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status")
    else {
        return false;
    };
    ["IsEnabled", "ScreenReaderEnabled"]
        .iter()
        .any(|property| status.get_property::<bool>(property).unwrap_or(false))
}

impl Bridge {
    /// Connects to the accessibility bus and registers the application.
    /// `on_focus` runs on a bus thread when a screen reader asks to focus a node.
    pub fn start(
        app_name: &str,
        version: &str,
        on_focus: impl Fn(u64) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let session = Connection::session().map_err(|e| format!("no session bus: {e}"))?;
        let locator = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
            .map_err(|e| e.to_string())?;
        let address: String = locator
            .call("GetAddress", &())
            .map_err(|e| format!("no accessibility bus: {e}"))?;
        let conn = Builder::address(address.as_str())
            .and_then(|builder| builder.build())
            .map_err(|e| format!("cannot join accessibility bus: {e}"))?;

        let bus_name = conn
            .unique_name()
            .map(|name| name.to_string())
            .ok_or("accessibility bus gave no name")?;
        let shared = Arc::new(Shared {
            app_name: app_name.to_owned(),
            version: version.to_owned(),
            bus_name: RwLock::new(bus_name.clone()),
            registry_root: RwLock::new((String::new(), object_path(0))),
            model: RwLock::new(Model::default()),
            on_focus: Box::new(on_focus),
        });

        let server = conn.object_server();
        server
            .at(ROOT_PATH, Accessible { shared: shared.clone(), id: 0 })
            .map_err(|e| e.to_string())?;
        server
            .at(ROOT_PATH, Application { shared: shared.clone() })
            .map_err(|e| e.to_string())?;

        // Tell the registry we exist; it answers with its own root object.
        let socket = Proxy::new(
            &conn,
            "org.a11y.atspi.Registry",
            ROOT_PATH,
            "org.a11y.atspi.Socket",
        )
        .map_err(|e| e.to_string())?;
        let me = (bus_name, object_path(0));
        let registry_root: ObjRef = socket
            .call("Embed", &(me,))
            .map_err(|e| format!("registry refused the app: {e}"))?;
        *shared.registry_root.write() = registry_root;

        let bridge = Self {
            conn,
            shared,
            registered: Mutex::new(BTreeSet::new()),
            next_id: Mutex::new(FRAME_ID + 1),
        };
        bridge.set_window("Aries", Rect::default(), Vec::new(), None);
        Ok(bridge)
    }

    /// Replaces what screen readers see: the window `title`, its `controls`
    /// (toolbar, tabs, address bar) and the page `document`. Call after the
    /// page or controls change, not on every frame: each call publishes the
    /// whole tree again (at most [`MAX_NODES`] nodes).
    pub fn set_window(
        &self,
        title: &str,
        bounds: Rect,
        controls: Vec<AccessNode>,
        document: Option<AccessNode>,
    ) {
        let mut next = self.next_id.lock();
        let mut nodes = BTreeMap::new();
        nodes.insert(
            FRAME_ID,
            FlatNode {
                role: Role::Frame,
                name: title.to_owned(),
                description: String::new(),
                bounds,
                states: States::shown().with(States::FOCUSABLE),
                attributes: BTreeMap::new(),
                parent: 0,
                index_in_parent: 0,
                children: Vec::new(),
            },
        );
        let mut top = controls;
        let has_document = document.is_some();
        top.extend(document);
        let children = flatten(top, FRAME_ID, &mut next, &mut nodes);
        let document_id = has_document.then(|| children.last().copied()).flatten();
        if let Some(frame) = nodes.get_mut(&FRAME_ID) {
            frame.children = children.clone();
        }
        let wanted: BTreeSet<u64> = nodes.keys().copied().collect();
        debug_assert!(wanted.len() <= MAX_NODES + 1);
        drop(next);

        {
            let mut model = self.shared.model.write();
            model.nodes = nodes;
            model.frame_children = children;
        }
        self.sync_objects(&wanted);
        self.announce(document_id);
    }

    /// Publishes new objects and removes those that are gone.
    fn sync_objects(&self, wanted: &BTreeSet<u64>) {
        let server = self.conn.object_server();
        let mut registered = self.registered.lock();
        for gone in registered.difference(wanted).copied().collect::<Vec<_>>() {
            let path = object_path(gone);
            let _ = server.remove::<Accessible, _>(&path);
            let _ = server.remove::<Component, _>(&path);
        }
        for added in wanted.difference(&registered).copied().collect::<Vec<_>>() {
            let path = object_path(added);
            let _ = server.at(&path, Accessible { shared: self.shared.clone(), id: added });
            let _ = server.at(&path, Component { shared: self.shared.clone(), id: added });
        }
        *registered = wanted.clone();
    }

    /// Emits the signals that make a running screen reader re-read the tree.
    fn announce(&self, document_id: Option<u64>) {
        let props: HashMap<String, Value<'_>> = HashMap::new();
        let frame_path = object_path(FRAME_ID);
        let child = self.shared.children_refs(FRAME_ID).into_iter().next_back();
        if let Some((bus, path)) = child {
            let built = StructureBuilder::new().add_field(bus).add_field(path).build();
            if let Ok(structure) = built {
                let _ = self.conn.emit_signal(
                    None::<&str>,
                    &frame_path,
                    "org.a11y.atspi.Event.Object",
                    "ChildrenChanged",
                    &("add", 0i32, 0i32, Value::Structure(structure), &props),
                );
            }
        }
        if let Some(id) = document_id {
            let _ = self.conn.emit_signal(
                None::<&str>,
                &object_path(id),
                "org.a11y.atspi.Event.Document",
                "LoadComplete",
                &("", 0i32, 0i32, Value::from(0i32), &props),
            );
        }
    }

    /// Tells screen readers that node `id` now has keyboard focus.
    pub fn set_focus(&self, id: u64) {
        let mut model = self.shared.model.write();
        for (node_id, node) in model.nodes.iter_mut() {
            node.states = if *node_id == id {
                node.states.with(States::FOCUSED)
            } else {
                node.states.without(States::FOCUSED)
            };
        }
        drop(model);
        let props: HashMap<String, Value<'_>> = HashMap::new();
        let _ = self.conn.emit_signal(
            None::<&str>,
            &object_path(id),
            "org.a11y.atspi.Event.Object",
            "StateChanged",
            &("focused", 1i32, 0i32, Value::from(0i32), &props),
        );
    }

    /// Id of the first node whose name equals `name`; handy for `set_focus`.
    pub fn find_by_name(&self, name: &str) -> Option<u64> {
        let model = self.shared.model.read();
        model.nodes.iter().find(|(_, n)| n.name == name).map(|(id, _)| *id)
    }
}
