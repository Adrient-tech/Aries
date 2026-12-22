//! CSS 3D planes: exact perspective and depth sorting of preserve-3d contexts.
//!
//! Each box that paint draws as a 3D plane gets a `PaintFilter::Plane` layer.
//! Its content is painted with the box's affine paint transform (the
//! first-order fit of its 3D transform at the box centre). The plane carries
//! the homography from that pre-warp drawing to the exact projection, which
//! the rasterizer applies.
//!
//! After the paint stream is complete, [`sort_3d_contexts`] takes every
//! preserve-3d rendering context apart: each participating plane is cut out
//! of its parent's layer and the planes are re-emitted back to front by a BSP
//! tree. A plane that crosses another is split along their line of
//! intersection; each piece repeats the plane's content limited to a screen
//! half-plane, which is exact because a plane maps onto the screen by a
//! homography that preserves straight lines.

use std::{fmt::Debug, hash::Hash, sync::Arc};

use crate::{
    LayoutBoxId, LayoutRect, LayoutTransform2D, PaintFilter, PaintFragment, PaintPlane,
    projection::PaintProjection,
};

type Mat3 = [f64; 9];

fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [0.0; 9];
    for row in 0..3 {
        for column in 0..3 {
            out[row * 3 + column] = (0..3).map(|k| a[row * 3 + k] * b[k * 3 + column]).sum();
        }
    }
    out
}

fn affine_to_mat3(transform: LayoutTransform2D) -> Mat3 {
    let [a, b, c, d, e, f] = transform.coefficients;
    [a, c, e, b, d, f, 0.0, 0.0, 1.0]
}

/// Builds the plane for a stacking context, or `None` when it needs none.
///
/// `local_to_surface` is the box's pre-warp paint transform and
/// `source_viewport` the ink bounds of its contents in viewport coordinates.
pub(super) fn plane_for_box<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    viewport_to_surface: LayoutTransform2D,
    source_viewport: Option<LayoutRect>,
) -> Option<PaintPlane>
where
    N: Copy + Debug + Eq + Hash,
{
    let spec = crate::overflow::plane_3d_spec(projection.world, id)?;
    let local_to_surface = box_local_to_surface(projection, id, viewport_to_surface);
    let root_local_to_surface = box_local_to_surface(projection, spec.root, viewport_to_surface);
    // Root's own frame -> surface: its paint transform without its own
    // (affine) transform.
    let root_affine = projection.resolved_transform(spec.root);
    let root_frame_to_surface = root_local_to_surface.concatenate(root_affine.inverse()?);
    let m = &spec.matrix.0;
    // Box local plane (z = 0) -> root frame, homogeneous.
    let local_to_root: Mat3 = [
        m[0][0], m[1][0], m[3][0], //
        m[0][1], m[1][1], m[3][1], //
        m[0][3], m[1][3], m[3][3],
    ];
    let exact = mat3_mul(&affine_to_mat3(root_frame_to_surface), &local_to_root);
    let pre_warp_inverse = local_to_surface.inverse()?;
    let homography = mat3_mul(&exact, &affine_to_mat3(pre_warp_inverse));

    let layout = projection.world.boxes[id].final_layout;
    let border_surface = local_to_surface
        .map_rect(LayoutRect::new(0.0, 0.0, layout.size.width, layout.size.height))
        .bounding_rect();
    let source = source_viewport
        .map(|rect| viewport_to_surface.map_rect(rect).bounding_rect())
        .map(|rect| rect.union(border_surface))
        .unwrap_or_else(|| {
            // Unbounded contents: keep a generous margin around the box.
            const MARGIN: f32 = 512.0;
            LayoutRect::new(
                border_surface.x - MARGIN,
                border_surface.y - MARGIN,
                border_surface.width + 2.0 * MARGIN,
                border_surface.height + 2.0 * MARGIN,
            )
        });

    // Depth polygon: the content bounds in the box's local frame, mapped
    // through the full 4x4 and divided by w (an orthographic depth space).
    let local_bounds = pre_warp_inverse.map_rect(source).bounding_rect();
    let corners = [
        (local_bounds.x, local_bounds.y),
        (local_bounds.right(), local_bounds.y),
        (local_bounds.right(), local_bounds.bottom()),
        (local_bounds.x, local_bounds.bottom()),
    ];
    let polygon = corners.map(|(x, y)| {
        let (x, y) = (f64::from(x), f64::from(y));
        let px = x * m[0][0] + y * m[1][0] + m[3][0];
        let py = x * m[0][1] + y * m[1][1] + m[3][1];
        let pz = x * m[0][2] + y * m[1][2] + m[3][2];
        let w = (x * m[0][3] + y * m[1][3] + m[3][3]).max(1e-6);
        let point = root_frame_to_surface.map_point(crate::LayoutPoint::new(
            (px / w) as f32,
            (py / w) as f32,
        ));
        [f64::from(point.x), f64::from(point.y), pz / w]
    });

    let plane = PaintPlane {
        homography,
        source,
        half_planes: Vec::new(),
        context: spec
            .sorted
            .then(|| projection.world.boxes.index_of(spec.root) as u32),
        context_root: spec.root == id,
        polygon,
        hides_backface: crate::style::hides_backface(&projection.world.boxes[id].style),
    };
    plane.is_finite().then_some(plane)
}

fn box_local_to_surface<N>(
    projection: &PaintProjection<'_, N>,
    id: LayoutBoxId,
    viewport_to_surface: LayoutTransform2D,
) -> LayoutTransform2D
where
    N: Copy + Debug + Eq + Hash,
{
    let geometry = projection.geometry(projection.world.boxes.index_of(id));
    projection.paint_spaces[geometry.coordinate_space.index()]
        .with_outer_transform(viewport_to_surface)
        .local_transform()
}

// ---- stream restructuring --------------------------------------------------

enum Node {
    Leaf(PaintFragment),
    Span {
        open: PaintFragment,
        children: Vec<Node>,
    },
}

fn parse(fragments: Vec<PaintFragment>) -> Vec<Node> {
    // The first frame is the root and has no opener.
    let mut root: Vec<Node> = Vec::new();
    let mut stack: Vec<(PaintFragment, Vec<Node>)> = Vec::new();
    fn push_node(root: &mut Vec<Node>, stack: &mut [(PaintFragment, Vec<Node>)], node: Node) {
        match stack.last_mut() {
            Some((_, children)) => children.push(node),
            None => root.push(node),
        }
    }
    for fragment in fragments {
        match fragment {
            PaintFragment::PushLayer { .. } | PaintFragment::PushClip { .. } => {
                stack.push((fragment, Vec::new()));
            }
            PaintFragment::PopLayer => {
                // A pop without an open frame is ignored.
                if let Some((open, children)) = stack.pop() {
                    push_node(&mut root, &mut stack, Node::Span { open, children });
                }
            }
            leaf => push_node(&mut root, &mut stack, Node::Leaf(leaf)),
        }
    }
    // Unbalanced streams are rejected by validation; close what is open.
    while let Some((open, children)) = stack.pop() {
        push_node(&mut root, &mut stack, Node::Span { open, children });
    }
    root
}

fn flatten(nodes: Vec<Node>, out: &mut Vec<PaintFragment>) {
    for node in nodes {
        match node {
            Node::Leaf(fragment) => out.push(fragment),
            Node::Span { open, children } => {
                out.push(open);
                flatten(children, out);
                out.push(PaintFragment::PopLayer);
            }
        }
    }
}

fn plane_of(open: &PaintFragment) -> Option<&Arc<PaintPlane>> {
    match open {
        PaintFragment::PushLayer {
            filter: Some(PaintFilter::Plane(plane)),
            ..
        } => Some(plane),
        _ => None,
    }
}

/// One participant of a 3D context with its own content only.
struct Piece {
    open: PaintFragment,
    plane: Arc<PaintPlane>,
    /// Openers between the context root and this plane (clips and layers of
    /// the 3D-flattening ancestors are never here; these are clip-chain and
    /// output clips), replayed around the piece.
    wrappers: Vec<PaintFragment>,
    content: Vec<Node>,
}

/// Restructures every preserve-3d context in the stream into depth order.
pub(super) fn sort_3d_contexts(fragments: Vec<PaintFragment>) -> Vec<PaintFragment> {
    if !fragments.iter().any(|fragment| {
        plane_of(fragment).is_some_and(|plane| plane.context_root && plane.context.is_some())
    }) {
        return fragments;
    }
    let nodes = process(parse(fragments));
    let mut out = Vec::new();
    flatten(nodes, &mut out);
    out
}

fn process(nodes: Vec<Node>) -> Vec<Node> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            Node::Leaf(_) => out.push(node),
            Node::Span { open, children } => {
                let root_context = plane_of(&open)
                    .filter(|plane| plane.context_root)
                    .and_then(|plane| plane.context);
                match root_context {
                    Some(context) => out.extend(sort_context(context, open, children)),
                    None => out.push(Node::Span {
                        open,
                        children: process(children),
                    }),
                }
            }
        }
    }
    out
}

fn sort_context(context: u32, open: PaintFragment, children: Vec<Node>) -> Vec<Node> {
    let Some(plane) = plane_of(&open).cloned() else {
        return vec![Node::Span {
            open,
            children: process(children),
        }];
    };
    let mut pieces = Vec::new();
    let mut root = Piece {
        open,
        plane,
        wrappers: Vec::new(),
        content: Vec::new(),
    };
    root.content = extract(context, children, &[], &mut pieces);
    pieces.insert(0, root);
    // Other contexts nested inside a piece's own content are independent.
    for piece in &mut pieces {
        piece.content = process(std::mem::take(&mut piece.content));
    }

    let order = bsp_order(&pieces);
    let mut out = Vec::new();
    for (index, half_planes) in order {
        let piece = &pieces[index];
        let mut plane = (*piece.plane).clone();
        plane.half_planes.extend(half_planes);
        // Once sorted, the piece is an ordinary warped layer.
        plane.context = None;
        plane.context_root = false;
        let PaintFragment::PushLayer {
            opacity,
            blend_mode,
            composite,
            clip,
            transform,
            ..
        } = &piece.open
        else {
            continue;
        };
        let mut node = Node::Span {
            open: PaintFragment::PushLayer {
                opacity: *opacity,
                blend_mode: *blend_mode,
                composite: *composite,
                clip: clip.clone(),
                transform: *transform,
                filter: Some(PaintFilter::Plane(Arc::new(plane))),
            },
            children: clone_nodes(&piece.content),
        };
        for wrapper in piece.wrappers.iter().rev() {
            node = Node::Span {
                open: wrapper.clone(),
                children: vec![node],
            };
        }
        out.push(node);
    }
    out
}

fn clone_nodes(nodes: &[Node]) -> Vec<Node> {
    nodes
        .iter()
        .map(|node| match node {
            Node::Leaf(fragment) => Node::Leaf(fragment.clone()),
            Node::Span { open, children } => Node::Span {
                open: open.clone(),
                children: clone_nodes(children),
            },
        })
        .collect()
}

/// Removes this context's participants from `nodes`, returning what is left
/// (the enclosing plane's own content).
fn extract(
    context: u32,
    nodes: Vec<Node>,
    wrappers: &[PaintFragment],
    pieces: &mut Vec<Piece>,
) -> Vec<Node> {
    let mut own = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            Node::Leaf(_) => own.push(node),
            Node::Span { open, children } => {
                let member = plane_of(&open)
                    .filter(|plane| plane.context == Some(context) && !plane.context_root)
                    .cloned();
                if let Some(plane) = member {
                    let index = pieces.len();
                    pieces.push(Piece {
                        open,
                        plane,
                        wrappers: wrappers.to_vec(),
                        content: Vec::new(),
                    });
                    // Participants nested in this one still sit inside the
                    // same outside-context clips.
                    let content = extract(context, children, wrappers, pieces);
                    pieces[index].content = content;
                } else if plane_of(&open).is_some() {
                    // A plane of another context is content of this one.
                    own.push(Node::Span { open, children });
                } else {
                    let mut nested = wrappers.to_vec();
                    nested.push(open.clone());
                    let children = extract(context, children, &nested, pieces);
                    own.push(Node::Span { open, children });
                }
            }
        }
    }
    own
}

// ---- BSP depth ordering ----------------------------------------------------

type Vec3 = [f64; 3];

fn sub(a: Vec3, b: Vec3) -> Vec3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: Vec3, b: Vec3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[derive(Clone, Copy)]
struct Plane3 {
    normal: Vec3,
    offset: f64,
}

impl Plane3 {
    fn from_polygon(points: &[Vec3]) -> Option<Self> {
        // Newell's method: robust for any planar polygon.
        let mut normal = [0.0; 3];
        for (index, &a) in points.iter().enumerate() {
            let b = points[(index + 1) % points.len()];
            normal[0] += (a[1] - b[1]) * (a[2] + b[2]);
            normal[1] += (a[2] - b[2]) * (a[0] + b[0]);
            normal[2] += (a[0] - b[0]) * (a[1] + b[1]);
        }
        let length = dot(normal, normal).sqrt();
        if !(length > 1e-9) {
            return None;
        }
        let normal = [normal[0] / length, normal[1] / length, normal[2] / length];
        Some(Self {
            normal,
            offset: -dot(normal, points[0]),
        })
    }

    fn distance(&self, point: Vec3) -> f64 {
        dot(self.normal, point) + self.offset
    }

    /// The screen half-plane `a x + b y + c >= 0` of points on `on` that are
    /// on the positive side of `self`. `None` when `on` is edge-on.
    fn half_plane_on(&self, on: &Plane3, positive: bool) -> Option<[f64; 3]> {
        let [nx, ny, nz] = on.normal;
        if nz.abs() < 1e-9 {
            return None;
        }
        // On `on`: z = -(nx x + ny y + d) / nz.
        let [mx, my, mz] = self.normal;
        let a = mx - mz * nx / nz;
        let b = my - mz * ny / nz;
        let c = self.offset - mz * on.offset / nz;
        Some(if positive { [a, b, c] } else { [-a, -b, -c] })
    }
}

const EPSILON: f64 = 1e-4;

struct BspPolygon {
    piece: usize,
    points: Vec<Vec3>,
    plane: Option<Plane3>,
    half_planes: Vec<[f64; 3]>,
}

enum Side {
    Front,
    Back,
    Coplanar,
    Spanning,
}

fn classify(splitter: &Plane3, polygon: &BspPolygon) -> Side {
    let (mut front, mut back) = (false, false);
    for &point in &polygon.points {
        let distance = splitter.distance(point);
        front |= distance > EPSILON;
        back |= distance < -EPSILON;
    }
    match (front, back) {
        (true, true) => Side::Spanning,
        (true, false) => Side::Front,
        (false, true) => Side::Back,
        (false, false) => Side::Coplanar,
    }
}

fn split(splitter: &Plane3, polygon: BspPolygon) -> (Option<BspPolygon>, Option<BspPolygon>) {
    let (mut front, mut back) = (Vec::new(), Vec::new());
    let count = polygon.points.len();
    for index in 0..count {
        let a = polygon.points[index];
        let b = polygon.points[(index + 1) % count];
        let (da, db) = (splitter.distance(a), splitter.distance(b));
        if da >= -EPSILON {
            front.push(a);
        }
        if da <= EPSILON {
            back.push(a);
        }
        if (da > EPSILON && db < -EPSILON) || (da < -EPSILON && db > EPSILON) {
            let t = da / (da - db);
            let point = [
                a[0] + (b[0] - a[0]) * t,
                a[1] + (b[1] - a[1]) * t,
                a[2] + (b[2] - a[2]) * t,
            ];
            front.push(point);
            back.push(point);
        }
    }
    let own = polygon.plane;
    let make = |points: Vec<Vec3>, positive: bool| {
        (points.len() >= 3).then(|| {
            let mut half_planes = polygon.half_planes.clone();
            if let Some(own) = own.as_ref()
                && let Some(half) = splitter.half_plane_on(own, positive)
            {
                half_planes.push(half);
            }
            BspPolygon {
                piece: polygon.piece,
                points,
                plane: own,
                half_planes,
            }
        })
    };
    (make(front, true), make(back, false))
}

struct BspNode {
    plane: Plane3,
    coplanar: Vec<BspPolygon>,
    front: Option<Box<BspNode>>,
    back: Option<Box<BspNode>>,
}

fn build(mut polygons: Vec<BspPolygon>, depth: usize) -> Option<Box<BspNode>> {
    if polygons.is_empty() {
        return None;
    }
    let first = polygons.remove(0);
    let Some(plane) = first.plane else {
        // Degenerate (edge-on or zero-area) planes are invisible.
        return build(polygons, depth);
    };
    let mut coplanar = vec![first];
    let (mut front, mut back) = (Vec::new(), Vec::new());
    for polygon in polygons {
        if depth > 32 {
            // Pathological input: stop splitting and keep stream order.
            coplanar.push(polygon);
            continue;
        }
        match classify(&plane, &polygon) {
            Side::Front => front.push(polygon),
            Side::Back => back.push(polygon),
            Side::Coplanar => coplanar.push(polygon),
            Side::Spanning => {
                let (f, b) = split(&plane, polygon);
                front.extend(f);
                back.extend(b);
            }
        }
    }
    Some(Box::new(BspNode {
        plane,
        coplanar,
        front: build(front, depth + 1),
        back: build(back, depth + 1),
    }))
}

/// Back-to-front traversal for a viewer at +z infinity (the depth space is
/// already perspective-divided).
fn traverse(node: &Option<Box<BspNode>>, out: &mut Vec<(usize, Vec<[f64; 3]>)>) {
    let Some(node) = node else {
        return;
    };
    let facing_viewer = node.plane.normal[2] > 0.0;
    let (first, second) = if facing_viewer {
        (&node.back, &node.front)
    } else {
        (&node.front, &node.back)
    };
    traverse(first, out);
    // Coplanar planes keep paint (DOM / z-index) order.
    let mut coplanar: Vec<&BspPolygon> = node.coplanar.iter().collect();
    coplanar.sort_by_key(|polygon| polygon.piece);
    for polygon in coplanar {
        out.push((polygon.piece, polygon.half_planes.clone()));
    }
    traverse(second, out);
}

fn bsp_order(pieces: &[Piece]) -> Vec<(usize, Vec<[f64; 3]>)> {
    let polygons = pieces
        .iter()
        .enumerate()
        .map(|(index, piece)| {
            let points = piece.plane.polygon.to_vec();
            BspPolygon {
                piece: index,
                plane: Plane3::from_polygon(&points),
                points,
                half_planes: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    // Planes seen edge-on have no area on screen; keep them out of the tree
    // so they neither split nor draw.
    let (visible, _edge_on): (Vec<_>, Vec<_>) = polygons
        .into_iter()
        .partition(|polygon| polygon.plane.is_some_and(|plane| plane.normal[2].abs() > 1e-9));
    let tree = build(visible, 0);
    let mut out = Vec::new();
    traverse(&tree, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(z: f64) -> Vec<Vec3> {
        vec![[0.0, 0.0, z], [10.0, 0.0, z], [10.0, 10.0, z], [0.0, 10.0, z]]
    }

    fn order(polygons: Vec<Vec<Vec3>>) -> Vec<usize> {
        let list = polygons
            .into_iter()
            .enumerate()
            .map(|(piece, points)| BspPolygon {
                piece,
                plane: Plane3::from_polygon(&points),
                points,
                half_planes: Vec::new(),
            })
            .collect();
        let mut out = Vec::new();
        traverse(&build(list, 0), &mut out);
        out.into_iter().map(|(piece, _)| piece).collect()
    }

    #[test]
    fn nearer_planes_paint_last_regardless_of_dom_order() {
        assert_eq!(order(vec![quad(10.0), quad(-10.0)]), vec![1, 0]);
        assert_eq!(order(vec![quad(-10.0), quad(10.0)]), vec![0, 1]);
    }

    #[test]
    fn crossing_planes_are_split_with_half_planes() {
        // A tilted plane crossing z = 0 along x = 5.
        let tilted = vec![[0.0, 0.0, -5.0], [10.0, 0.0, 5.0], [10.0, 10.0, 5.0], [0.0, 10.0, -5.0]];
        let list = vec![quad(0.0), tilted]
            .into_iter()
            .enumerate()
            .map(|(piece, points)| BspPolygon {
                piece,
                plane: Plane3::from_polygon(&points),
                points,
                half_planes: Vec::new(),
            })
            .collect();
        let mut out = Vec::new();
        traverse(&build(list, 0), &mut out);
        let tilted_pieces: Vec<_> = out.iter().filter(|(piece, _)| *piece == 1).collect();
        assert_eq!(tilted_pieces.len(), 2);
        assert!(tilted_pieces.iter().all(|(_, half)| half.len() == 1));
        // Back half (x < 5) paints before the flat plane, front half after.
        assert_eq!(out.iter().map(|(p, _)| *p).collect::<Vec<_>>(), vec![1, 0, 1]);
    }
}
