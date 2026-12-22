use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use aries_ipc::Wire;

use crate::animation::*;
use crate::frame::{BuildParams, Dynamic, Geometry, QuadSource, build_frame};
use crate::geometry::*;
use crate::layer::*;
use crate::raster::*;
use crate::scroll::*;
use crate::thread::{Compositor, CompositorEvent, Config};
use crate::tiles::TileManager;

fn scroller(id: u64, parent: Option<u64>, bounds: Rect, content: Size, max_y: f32) -> Layer {
    let mut layer = Layer::new(LayerId(id), parent.map(LayerId), bounds);
    layer.content_size = content;
    layer.clips_children = true;
    layer.content = Content::Display { version: 1, invalidation: None };
    layer.scroll = Some(ScrollProps {
        offset: Point::ZERO,
        min: Point::ZERO,
        max: Point::new(0.0, max_y),
        allow_x: false,
        allow_y: true,
        chain_x: true,
        chain_y: true,
        smooth: false,
        main_thread: MainThreadReasons::NONE,
        request: None,
        snap: None,
        anchor: None,
    });
    layer
}

fn tree(layers: Vec<Layer>) -> LayerTree {
    LayerTree {
        epoch: 1,
        document: 1,
        viewport: Size::new(800.0, 600.0),
        device_scale: 1.0,
        background: Color::WHITE,
        keyboard_target: None,
        keyboard_scroll: true,
        scroll_locked: false,
        layers,
    }
}

fn geometry(tree: &LayerTree, scroll: &ScrollController) -> Geometry {
    let animated = HashMap::new();
    let scroll_of = |id: LayerId| scroll.offset(id);
    let max_scale = |_: LayerId| None;
    let overscroll_of = |id: LayerId| scroll.overscroll(id);
    Geometry::compute(tree, &Dynamic { scroll: &scroll_of, overscroll: &overscroll_of, animated: &animated, animation_max_scale: &max_scale })
}

#[test]
fn easing_hits_endpoints_and_is_monotonic() {
    for easing in [Easing::Linear, Easing::EASE, Easing::CubicBezier { x1: 0.42, y1: 0.0, x2: 0.58, y2: 1.0 }] {
        assert_eq!(easing.apply(0.0), 0.0);
        assert_eq!(easing.apply(1.0), 1.0);
        let mut last = 0.0;
        for i in 1..=20 {
            let v = easing.apply(f64::from(i) / 20.0);
            assert!(v >= last - 1e-9);
            last = v;
        }
    }
    let steps = Easing::Steps { count: 4, jump: StepJump::End };
    assert_eq!(steps.apply(0.30), 0.25);
    assert_eq!(steps.apply(0.99), 0.75);
}

fn opacity_spec(id: u64, layer: u64) -> AnimationSpec {
    AnimationSpec {
        id,
        layer: LayerId(layer),
        property: Property::Opacity,
        keyframes: vec![
            Keyframe { offset: 0.0, value: Value::Opacity(0.0), easing: Easing::Linear },
            Keyframe { offset: 1.0, value: Value::Opacity(1.0), easing: Easing::Linear },
        ],
        duration: 1.0,
        delay: 0.5,
        end_delay: 0.0,
        iterations: 1.0,
        iteration_start: 0.0,
        direction: Direction::Normal,
        fill: Fill::None,
        playback_rate: 1.0,
        easing: Easing::Linear,
        current_time: 0.0,
        paused: false,
        composite: Composite::Replace,
        order: 0,
        timeline: None,
    }
}

#[test]
fn effect_stack_folds_in_composite_order() {
    let mut host = AnimationHost::default();
    let mut events = Vec::new();
    // Replace 0 -> 1 over one second, then an add effect of 0.25 (constant) above it.
    let mut base = opacity_spec(1, 7);
    base.delay = 0.0;
    base.fill = Fill::Both;
    let mut add = opacity_spec(2, 7);
    add.delay = 0.0;
    add.fill = Fill::Both;
    add.composite = Composite::Add;
    add.order = 1;
    add.keyframes = vec![
        Keyframe { offset: 0.0, value: Value::Opacity(0.25), easing: Easing::Linear },
        Keyframe { offset: 1.0, value: Value::Opacity(0.25), easing: Easing::Linear },
    ];
    // Sent in the wrong order on purpose: `order` decides.
    host.apply(AnimationCommand::Sync(vec![add, base]), 10.0, &mut events);
    let mut state = std::collections::HashMap::new();
    host.tick_with_base(10.5, &|_| None, &|_| (Transform::IDENTITY, 1.0), &mut state, &mut events);
    let opacity = state[&LayerId(7)].opacity.unwrap();
    assert!((opacity - 0.75).abs() < 1e-3, "{opacity}");
}

#[test]
fn animation_delay_fill_and_finish() {
    let spec = opacity_spec(1, 1);
    assert!(spec.sample(0.25).is_none(), "no backwards fill: no effect during the delay");
    let mid = spec.sample(1.0).unwrap();
    assert!((mid.progress - 0.5).abs() < 1e-9);
    assert!(spec.sample(2.0).is_none(), "no forwards fill: no effect after the end");
    let mut both = spec.clone();
    both.fill = Fill::Both;
    assert_eq!(both.value_at(both.sample(0.0).unwrap().progress), Some(Animated::Opacity(0.0)));
    assert_eq!(both.value_at(both.sample(5.0).unwrap().progress), Some(Animated::Opacity(1.0)));
}

#[test]
fn alternate_direction_and_iterations() {
    let mut spec = opacity_spec(1, 1);
    spec.delay = 0.0;
    spec.iterations = 2.0;
    spec.direction = Direction::Alternate;
    let first = spec.sample(0.25).unwrap().progress;
    let second = spec.sample(1.25).unwrap().progress;
    assert!((first - 0.25).abs() < 1e-9);
    assert!((second - 0.75).abs() < 1e-9, "second iteration runs backwards");
}

#[test]
fn host_reports_start_and_finish_once_and_drops_the_effect() {
    let mut host = AnimationHost::default();
    let mut events = Vec::new();
    let mut spec = opacity_spec(7, 3);
    spec.delay = 0.0;
    host.apply(AnimationCommand::Start(spec), 10.0, &mut events);
    let mut state = HashMap::new();
    host.tick(10.5, &mut state, &mut events);
    assert_eq!(state[&LayerId(3)].opacity, Some(0.5));
    host.tick(11.5, &mut state, &mut events);
    assert!(state.get(&LayerId(3)).is_none_or(|s| s.opacity.is_none()));
    let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, vec![AnimationEventKind::Started, AnimationEventKind::Finished]);
    assert!(host.is_empty());
}

#[test]
fn transform_lists_interpolate_per_operation_and_by_matrix() {
    let a = TransformList(vec![TransformOp::Translate(0.0, 0.0), TransformOp::Scale(1.0, 1.0)]);
    let b = TransformList(vec![TransformOp::Translate(100.0, 0.0), TransformOp::Scale(2.0, 2.0)]);
    let mid = a.interpolate(&b, 0.5);
    assert!((mid.e - 50.0).abs() < 1e-4 && (mid.a - 1.5).abs() < 1e-4);
    let rotate = TransformList(vec![TransformOp::Rotate(std::f32::consts::FRAC_PI_2)]);
    let translate = TransformList(vec![TransformOp::Translate(10.0, 0.0)]);
    let m = translate.interpolate(&rotate, 1.0);
    assert!((m.b - 1.0).abs() < 1e-4, "different shapes go through decomposition and end at the target");
}

#[test]
fn layer_tree_and_animation_round_trip_on_the_wire() {
    let mut root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 4000.0), 3400.0);
    root.scrollbars = Some(Scrollbars {
        vertical: true,
        horizontal: false,
        thickness: 10.0,
        min_thumb: 24.0,
        thumb: Color(0x80000000),
        track: Color::TRANSPARENT,
    });
    root.blocking_wheel = vec![Rect::new(0.0, 0.0, 10.0, 10.0)];
    let mut child = Layer::new(LayerId(2), Some(LayerId(1)), Rect::new(0.0, 100.0, 200.0, 50.0));
    child.position = Position::Sticky(Sticky { top: Some(0.0), right: None, bottom: None, left: None, container: Rect::new(0.0, 0.0, 800.0, 4000.0) });
    let original = tree(vec![root, child]);
    let bytes = original.to_bytes();
    assert_eq!(LayerTree::from_bytes(&bytes).unwrap(), original);
    let command = AnimationCommand::Start(opacity_spec(9, 2));
    assert_eq!(AnimationCommand::from_bytes(&command.to_bytes()).unwrap(), command);
    // A truncated message is an error, not a panic.
    assert!(LayerTree::from_bytes(&bytes[..bytes.len() - 3]).is_err());
}

#[test]
fn validate_rejects_forward_parents_duplicates_and_non_finite() {
    let a = Layer::new(LayerId(1), None, Rect::new(0.0, 0.0, 10.0, 10.0));
    let child_first = Layer::new(LayerId(2), Some(LayerId(3)), Rect::new(0.0, 0.0, 1.0, 1.0));
    let c = Layer::new(LayerId(3), None, Rect::new(0.0, 0.0, 1.0, 1.0));
    assert_eq!(tree(vec![a.clone(), child_first, c]).validate(), Err(TreeError::ParentMissing(LayerId(3))));
    assert_eq!(tree(vec![a.clone(), a.clone()]).validate(), Err(TreeError::DuplicateId(LayerId(1))));
    let mut bad = a.clone();
    bad.bounds.width = f32::NAN;
    assert_eq!(tree(vec![bad]).validate(), Err(TreeError::NotFinite));
    assert_eq!(tree(vec![]).validate(), Err(TreeError::Empty));
}

#[test]
fn wheel_scrolls_inner_then_chains_to_the_root() {
    let root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    let inner = scroller(2, Some(1), Rect::new(100.0, 100.0, 300.0, 200.0), Size::new(300.0, 500.0), 300.0);
    let tree = tree(vec![root, inner]);
    let mut controller = ScrollController::default();
    controller.sync(&tree, 0.0);
    let wheel = |y: f32, phase| InputEvent::Wheel {
        position: Point::new(150.0, 150.0),
        delta: Point::new(0.0, y),
        precise: true,
        phase,
        modifiers: 0,
    };
    let geo = geometry(&tree, &controller);
    let outcome = controller.handle(&tree, &geo, &wheel(200.0, WheelPhase::None), 0.0);
    assert!(outcome.scrolled);
    assert_eq!(controller.offset(LayerId(2)), Some(Point::new(0.0, 200.0)));
    assert_eq!(controller.offset(LayerId(1)), Some(Point::ZERO));
    // 200 more: the inner scroller takes 100, the root the rest.
    let geo = geometry(&tree, &controller);
    controller.handle(&tree, &geo, &wheel(200.0, WheelPhase::None), 1.0);
    assert_eq!(controller.offset(LayerId(2)), Some(Point::new(0.0, 300.0)));
    assert_eq!(controller.offset(LayerId(1)), Some(Point::new(0.0, 100.0)));
    let reports = controller.take_reports();
    assert_eq!(reports.len(), 2);
    assert!(reports.iter().all(|r| r.user_input_count == 2 || r.layer == LayerId(1)));
}

#[test]
fn blocking_listener_and_scroll_snap_go_to_the_page() {
    let mut root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    root.blocking_wheel = vec![Rect::new(0.0, 0.0, 100.0, 100.0)];
    let layers = vec![root];
    let tree1 = tree(layers.clone());
    let mut controller = ScrollController::default();
    controller.sync(&tree1, 0.0);
    let event = |x: f32| InputEvent::Wheel {
        position: Point::new(x, 50.0),
        delta: Point::new(0.0, 100.0),
        precise: true,
        phase: WheelPhase::None,
        modifiers: 0,
    };
    let geo = geometry(&tree1, &controller);
    let inside = controller.handle(&tree1, &geo, &event(10.0), 0.0);
    assert_eq!(inside.forward, Some(Forward::Full));
    assert_eq!(controller.offset(LayerId(1)), Some(Point::ZERO));
    let outside = controller.handle(&tree1, &geo, &event(500.0), 0.1);
    assert_eq!(outside.forward, Some(Forward::DispatchOnly));
    assert!(outside.scrolled);

    let mut snapped = layers;
    snapped[0].blocking_wheel.clear();
    snapped[0].scroll.as_mut().unwrap().main_thread = MainThreadReasons::SCROLL_SNAP;
    let tree2 = tree(snapped);
    let mut controller = ScrollController::default();
    controller.sync(&tree2, 0.0);
    let geo = geometry(&tree2, &controller);
    let outcome = controller.handle(&tree2, &geo, &event(500.0), 0.0);
    assert_eq!(outcome.forward, Some(Forward::Full));
    assert_eq!(controller.offset(LayerId(1)), Some(Point::ZERO));
}

#[test]
fn page_scroll_request_applies_once_and_user_scroll_survives_a_commit() {
    let mut layers = vec![scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0)];
    let mut controller = ScrollController::default();
    controller.sync(&tree(layers.clone()), 0.0);
    let geo = geometry(&tree(layers.clone()), &controller);
    controller.handle(
        &tree(layers.clone()),
        &geo,
        &InputEvent::Wheel {
            position: Point::new(1.0, 1.0),
            delta: Point::new(0.0, 300.0),
            precise: true,
            phase: WheelPhase::None,
            modifiers: 0,
        },
        0.0,
    );
    // A commit that still says offset 0 does not undo the user's scroll.
    layers[0].scroll.as_mut().unwrap().offset = Point::ZERO;
    controller.sync(&tree(layers.clone()), 1.0);
    assert_eq!(controller.offset(LayerId(1)), Some(Point::new(0.0, 300.0)));
    // A page request with a new id moves it, once.
    layers[0].scroll.as_mut().unwrap().request =
        Some(ScrollRequest { id: 5, offset: Point::new(0.0, 1000.0), smooth: false });
    controller.sync(&tree(layers.clone()), 2.0);
    assert_eq!(controller.offset(LayerId(1)), Some(Point::new(0.0, 1000.0)));
    controller.take_reports();
    controller.sync(&tree(layers), 3.0);
    assert!(controller.take_reports().is_empty(), "an applied request id is not applied again");
}

#[test]
fn scrollbar_thumb_drag_moves_the_scroller() {
    let mut root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    root.scrollbars = Some(Scrollbars {
        vertical: true,
        horizontal: false,
        thickness: 10.0,
        min_thumb: 20.0,
        thumb: Color(0xff000000),
        track: Color::TRANSPARENT,
    });
    let tree = tree(vec![root]);
    let mut controller = ScrollController::default();
    controller.sync(&tree, 0.0);
    let geo = geometry(&tree, &controller);
    let down = controller.handle(
        &tree,
        &geo,
        &InputEvent::Pointer { phase: PointerPhase::Down, position: Point::new(795.0, 5.0), button: 0 },
        0.0,
    );
    assert_eq!(down.forward, None, "the compositor keeps the drag");
    let thumb_len = 600.0 * 600.0 / 3000.0;
    let travel = 600.0 - thumb_len;
    controller.handle(
        &tree,
        &geo,
        &InputEvent::Pointer { phase: PointerPhase::Move, position: Point::new(795.0, 5.0 + travel / 2.0), button: 0 },
        0.1,
    );
    let at = controller.offset(LayerId(1)).unwrap().y;
    assert!((at - 1200.0).abs() < 2.0, "half way down the track is half the range, got {at}");
    controller.handle(&tree, &geo, &InputEvent::Pointer { phase: PointerPhase::Up, position: Point::ZERO, button: 0 }, 0.2);
}

#[test]
fn fixed_layers_ignore_scrolling_and_sticky_layers_stick() {
    let root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    let mut fixed = Layer::new(LayerId(2), Some(LayerId(1)), Rect::new(700.0, 10.0, 80.0, 40.0));
    fixed.position = Position::Fixed;
    let mut sticky = Layer::new(LayerId(3), Some(LayerId(1)), Rect::new(0.0, 100.0, 200.0, 30.0));
    sticky.position = Position::Sticky(Sticky {
        top: Some(0.0),
        right: None,
        bottom: None,
        left: None,
        container: Rect::new(0.0, 0.0, 800.0, 1000.0),
    });
    let tree = tree(vec![root, fixed, sticky]);
    let mut controller = ScrollController::default();
    controller.sync(&tree, 0.0);
    let geo = geometry(&tree, &controller);
    controller.handle(
        &tree,
        &geo,
        &InputEvent::Wheel {
            position: Point::new(1.0, 1.0),
            delta: Point::new(0.0, 500.0),
            precise: true,
            phase: WheelPhase::None,
            modifiers: 0,
        },
        0.0,
    );
    let geo = geometry(&tree, &controller);
    let fixed_at = geo.world[1].map_point(Point::ZERO);
    assert_eq!((fixed_at.x, fixed_at.y), (700.0, 10.0));
    // Nominal y 100 minus the scroll 500 would be -400: sticky keeps it at the top edge.
    let sticky_at = geo.world[2].map_point(Point::ZERO).y;
    assert!(sticky_at.abs() < 1e-3, "sticky stays at the top, got {sticky_at}");
}

struct FakeRaster {
    calls: AtomicUsize,
}

impl TileRaster for FakeRaster {
    fn raster(&self, job: &TileJob) -> Result<TileBuffer, RasterError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(TileBuffer {
            width: job.width,
            height: job.height,
            pixels: TilePixels::Bgra(vec![0x40; job.width as usize * job.height as usize * 4]),
        })
    }
}

#[test]
fn tiles_fall_back_to_low_resolution_then_raster_what_is_missing() {
    let layer = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 6000.0), 5400.0);
    let tree = tree(vec![layer.clone()]);
    let mut tiles = TileManager::new(64 * 1024 * 1024);
    tiles.sync_tree(&tree);
    tiles.begin_frame();
    let mut draws = Vec::new();
    let incomplete = tiles.layer_draws(&layer, Rect::new(0.0, 0.0, 800.0, 600.0), 1.0, false, Point::ZERO, &mut draws);
    assert!(incomplete, "nothing is rastered yet");
    let jobs = tiles.end_frame(1, 32);
    assert!(!jobs.is_empty());
    assert!(jobs.iter().any(|job| job.key.level == 1), "low resolution tiles are requested");
    for job in &jobs {
        assert!(job.width <= TILE_PX_FOR_TEST && job.height <= TILE_PX_FOR_TEST);
        let buffer = TileBuffer {
            width: job.width,
            height: job.height,
            pixels: TilePixels::Bgra(vec![1; job.width as usize * job.height as usize * 4]),
        };
        tiles.complete(job, Ok(buffer));
    }
    tiles.begin_frame();
    let mut draws = Vec::new();
    tiles.layer_draws(&layer, Rect::new(0.0, 0.0, 800.0, 600.0), 1.0, false, Point::ZERO, &mut draws);
    assert!(draws.iter().any(|d| matches!(d, crate::tiles::TileDraw::Tile { .. })));
    assert_eq!(tiles.in_flight(), 0);
}

const TILE_PX_FOR_TEST: u32 = crate::tiles::TILE_PX;

#[test]
fn invalidation_only_reraster_touched_tiles() {
    let mut layer = scroller(1, None, Rect::new(0.0, 0.0, 1024.0, 1024.0), Size::new(1024.0, 1024.0), 0.0);
    let mut tiles = TileManager::new(64 * 1024 * 1024);
    tiles.sync_tree(&tree(vec![layer.clone()]));
    let visible = Rect::new(0.0, 0.0, 1024.0, 1024.0);
    for _ in 0..3 {
        tiles.begin_frame();
        let mut draws = Vec::new();
        tiles.layer_draws(&layer, visible, 1.0, false, Point::ZERO, &mut draws);
        for job in tiles.end_frame(1, 64) {
            let buffer = TileBuffer {
                width: job.width,
                height: job.height,
                pixels: TilePixels::Bgra(vec![1; job.width as usize * job.height as usize * 4]),
            };
            tiles.complete(&job, Ok(buffer));
        }
    }
    layer.content = Content::Display { version: 2, invalidation: Some(vec![Rect::new(10.0, 10.0, 20.0, 20.0)]) };
    tiles.sync_tree(&tree(vec![layer.clone()]));
    tiles.begin_frame();
    let mut draws = Vec::new();
    tiles.layer_draws(&layer, visible, 1.0, false, Point::ZERO, &mut draws);
    let jobs = tiles.end_frame(1, 64);
    let high: Vec<_> = jobs.iter().filter(|j| j.key.level == 0).collect();
    assert_eq!(high.len(), 1, "only the tile under the damaged rectangle is rastered again");
    assert_eq!((high[0].key.ix, high[0].key.iy), (0, 0));
}

#[test]
fn frame_draws_tiles_shifted_by_the_scroll_offset() {
    let layer = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    let tree = tree(vec![layer.clone()]);
    let mut controller = ScrollController::default();
    controller.sync(&tree, 0.0);
    let mut tiles = TileManager::new(64 * 1024 * 1024);
    tiles.sync_tree(&tree);
    let geo = geometry(&tree, &controller);
    let scroll_of = |id: LayerId| controller.offset(id);
    let velocity = |_: LayerId| Point::ZERO;
    let params = BuildParams { sequence: 1, viewport: tree.viewport, scroll_velocity: &velocity, fast_scroll_speed: 2400.0, arbitrary_scale: false, scrollbar_alpha: &|_| 1.0 };
    let frame = build_frame(&tree, &geo, &scroll_of, &mut tiles, &params);
    assert!(frame.checkerboard);
    assert!(frame.quads.iter().all(|q| !matches!(q.source, QuadSource::Tile { .. })));
}

#[test]
fn thread_scrolls_before_the_page_answers_and_reports_afterwards() {
    let raster = Arc::new(FakeRaster { calls: AtomicUsize::new(0) });
    let woken = Arc::new(AtomicUsize::new(0));
    let wake = {
        let woken = woken.clone();
        Arc::new(move || {
            woken.fetch_add(1, Ordering::SeqCst);
        })
    };
    let (compositor, events) = Compositor::spawn(Config::default(), raster.clone(), wake).unwrap();
    let handle = compositor.handle();
    let root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    handle.commit(tree(vec![root]));
    handle.input(InputEvent::Wheel {
        position: Point::new(10.0, 10.0),
        delta: Point::new(0.0, 250.0),
        precise: true,
        phase: WheelPhase::None,
        modifiers: 0,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut reported = None;
    let mut committed = false;
    while Instant::now() < deadline && reported.is_none() {
        if let Ok(event) = events.recv_timeout(Duration::from_millis(50)) {
            match event {
                CompositorEvent::Scroll(report) => reported = Some(report),
                CompositorEvent::Committed { .. } => committed = true,
                _ => {}
            }
        }
    }
    assert!(committed);
    let report = reported.expect("the scroll is reported to the page");
    assert_eq!(report.offset, Point::new(0.0, 250.0));
    assert_eq!(report.user_input_count, 1);
    // Frames keep coming while tiles are rastered, and the newest shows the scrolled root.
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until && raster.calls.load(Ordering::SeqCst) == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(raster.calls.load(Ordering::SeqCst) > 0, "workers rastered tiles");
    let frame = handle.latest_frame().expect("a frame was published");
    assert_eq!(frame.root_scroll, Point::new(0.0, 250.0));
    assert!(woken.load(Ordering::SeqCst) > 0);
}

#[test]
fn touchpad_past_the_edge_stretches_and_springs_back() {
    let root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    let mut root = root;
    root.scroll.as_mut().unwrap().chain_y = false;
    root.scroll.as_mut().unwrap().chain_x = false;
    let tree = tree(vec![root]);
    let mut controller = ScrollController::default();
    controller.sync(&tree, 0.0);
    let geo = geometry(&tree, &controller);
    controller.handle(
        &tree,
        &geo,
        &InputEvent::Wheel {
            position: Point::new(10.0, 10.0),
            delta: Point::new(0.0, -200.0),
            precise: true,
            phase: WheelPhase::Changed,
            modifiers: 0,
        },
        0.0,
    );
    let stretched = controller.overscroll(LayerId(1)).y;
    assert!(stretched < 0.0 && stretched > -200.0, "rubber band shows less than was pushed: {stretched}");
    let mut t = 0.1;
    while t < 2.0 && controller.tick(t) {
        t += 1.0 / 60.0;
    }
    assert_eq!(controller.overscroll(LayerId(1)), Point::ZERO);
}

#[test]
fn overlay_scrollbars_fade_after_scrolling() {
    let root = scroller(1, None, Rect::new(0.0, 0.0, 800.0, 600.0), Size::new(800.0, 3000.0), 2400.0);
    let tree = tree(vec![root]);
    let mut controller = ScrollController::default();
    controller.sync(&tree, 0.0);
    assert_eq!(controller.scrollbar_alpha(LayerId(1), 0.0), 0.0);
    let geo = geometry(&tree, &controller);
    controller.handle(
        &tree,
        &geo,
        &InputEvent::Wheel { position: Point::new(10.0, 10.0), delta: Point::new(0.0, 50.0), precise: true, phase: WheelPhase::None, modifiers: 0 },
        1.0,
    );
    assert_eq!(controller.scrollbar_alpha(LayerId(1), 1.5), 1.0);
    let fading = controller.scrollbar_alpha(LayerId(1), 2.15);
    assert!(fading > 0.0 && fading < 1.0);
    assert_eq!(controller.scrollbar_alpha(LayerId(1), 3.0), 0.0);
}

#[test]
fn sync_keeps_unchanged_animations_and_cancels_missing_ones() {
    let mut host = AnimationHost::default();
    let mut events = Vec::new();
    let a = opacity_spec(1, 1);
    let b = opacity_spec(2, 1);
    host.apply(AnimationCommand::Sync(vec![a.clone(), b.clone()]), 0.0, &mut events);
    let mut later = a.clone();
    later.current_time = 0.7;
    host.apply(AnimationCommand::Sync(vec![later]), 0.5, &mut events);
    assert!(events.iter().any(|e| e.id == 2 && e.kind == AnimationEventKind::Canceled));
    assert!(host.animates(LayerId(1)));
}
