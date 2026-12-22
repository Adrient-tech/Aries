use super::store::*;
use aries_layout::{
    CssWorkletHost, LayoutWorkletChildConstraints, LayoutWorkletChildFragment, LayoutWorkletChildren,
    LayoutWorkletConstraints, LayoutWorkletDefinition, LayoutWorkletIntrinsicSizes,
    LayoutWorkletRequest, PaintWorkletDefinition, PaintWorkletImage, PaintWorkletRequest,
};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

fn paint_request(name: &str, color: &str) -> PaintWorkletRequest {
    PaintWorkletRequest {
        name: name.to_owned(),
        width: 10.0,
        height: 5.0,
        device_scale_factor: 2.0,
        properties: vec![("--color".to_owned(), color.to_owned())],
        arguments: Vec::new(),
    }
}

/// The key text a worklet thread echoes back, read from the task JSON.
fn key_of(task: &Task) -> String {
    let value: serde_json::Value = serde_json::from_str(&task.to_json()).unwrap();
    value["key"].as_str().unwrap().to_owned()
}

/// A worklet thread that renders one paint task as a single byte value.
fn serve_paint_once(store: &CssWorkletStore, document: u64, fill: u8) {
    let task = store
        .next_task(document, WorkletKind::Paint, Duration::from_secs(2))
        .expect("a paint task is queued");
    let key = key_of(&task);
    let Task::Paint { id, request, .. } = task else {
        panic!("expected a paint task");
    };
    let w = (request.width * request.device_scale_factor) as u32;
    let h = (request.height * request.device_scale_factor) as u32;
    store.paint_done(document, id, &key, (w, h), Some(vec![fill; (w * h * 4) as usize]));
}

#[test]
fn paint_image_is_pending_then_ready_and_invalidates() {
    let store = CssWorkletStore::global().clone();
    let document = store.open_document();
    let invalidations = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = invalidations.clone();
    store.set_invalidation_hook(Some(Arc::new(move |_, _| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })));
    assert!(store.register_paint(
        document,
        "dots".into(),
        PaintWorkletDefinition { input_properties: vec!["--color".into()], ..Default::default() }
    ));
    assert!(!store.register_paint(document, "dots".into(), PaintWorkletDefinition::default()));

    let _guard = ActiveDocumentGuard::new(document);
    assert!(store.paint_definition("dots").is_some());
    assert!(store.paint_definition("missing").is_none());

    let red = paint_request("dots", "red");
    assert!(matches!(store.paint_image(&red), PaintWorkletImage::Pending));
    // The same request does not queue a second render.
    assert!(matches!(store.paint_image(&red), PaintWorkletImage::Pending));
    serve_paint_once(&store, document, 7);
    let PaintWorkletImage::Ready(image) = store.paint_image(&red) else {
        panic!("the image should be ready");
    };
    assert_eq!((image.width, image.height), (20, 10));
    assert!(image.rgba.iter().all(|byte| *byte == 7));

    // A changed custom property renders again; the previous image of the same
    // size keeps showing meanwhile.
    let blue = paint_request("dots", "blue");
    assert!(matches!(store.paint_image(&blue), PaintWorkletImage::Ready(_)));
    serve_paint_once(&store, document, 9);
    let PaintWorkletImage::Ready(image) = store.paint_image(&blue) else {
        panic!("the new image should be ready");
    };
    assert!(image.rgba.iter().all(|byte| *byte == 9));
    assert!(invalidations.load(std::sync::atomic::Ordering::SeqCst) >= 3);

    store.set_invalidation_hook(None);
    store.close_document(document);
}

#[test]
fn paint_failure_is_cached_as_failed() {
    let store = CssWorkletStore::global().clone();
    let document = store.open_document();
    let _guard = ActiveDocumentGuard::new(document);
    assert!(store.register_paint(document, "broken".into(), PaintWorkletDefinition::default()));
    let request = paint_request("broken", "red");
    assert!(matches!(store.paint_image(&request), PaintWorkletImage::Pending));
    let task = store.next_task(document, WorkletKind::Paint, Duration::from_secs(2)).unwrap();
    let key = key_of(&task);
    let Task::Paint { id, .. } = task else { panic!("expected a paint task") };
    store.paint_done(document, id, &key, (0, 0), None);
    assert!(matches!(store.paint_image(&request), PaintWorkletImage::Failed));
    store.close_document(document);
}

#[test]
fn oversized_paint_image_fails_without_queueing() {
    let store = CssWorkletStore::global().clone();
    let document = store.open_document();
    let _guard = ActiveDocumentGuard::new(document);
    let mut request = paint_request("huge", "red");
    request.width = 100_000.0;
    assert!(matches!(store.paint_image(&request), PaintWorkletImage::Failed));
    assert!(store.next_task(document, WorkletKind::Paint, Duration::from_millis(5)).is_none());
    store.close_document(document);
}

struct FixedChildren;

impl LayoutWorkletChildren for FixedChildren {
    fn layout_child(
        &mut self,
        index: usize,
        constraints: &LayoutWorkletChildConstraints,
    ) -> LayoutWorkletChildFragment {
        LayoutWorkletChildFragment {
            inline_size: constraints.fixed_inline_size.unwrap_or(10.0 * (index as f32 + 1.0)),
            block_size: 4.0,
            baseline: None,
        }
    }

    fn child_intrinsic_sizes(&mut self, index: usize) -> LayoutWorkletIntrinsicSizes {
        LayoutWorkletIntrinsicSizes { min_content_size: 1.0 + index as f32, max_content_size: 9.0 }
    }
}

#[test]
fn layout_round_trip_answers_child_calls() {
    let store = CssWorkletStore::global().clone();
    let document = store.open_document();
    assert!(store.register_layout(
        document,
        "stack".into(),
        LayoutWorkletDefinition {
            input_properties: vec!["--gap".into()],
            child_input_properties: vec!["--weight".into()],
            has_intrinsic_sizes: true,
        }
    ));
    assert!(!store.register_layout(document, "stack".into(), LayoutWorkletDefinition::default()));

    let worker_store = store.clone();
    let worker = std::thread::spawn(move || {
        let task = worker_store
            .next_task(document, WorkletKind::Layout, Duration::from_secs(2))
            .expect("a layout task is queued");
        let Task::Layout { session, request, .. } = task else { panic!("expected a layout task") };
        assert_eq!(request.child_properties.len(), 2);
        let mut offset = 0.0;
        let mut placements = Vec::new();
        for child in 0..2 {
            let reply = worker_store.child_call(
                document,
                session,
                child,
                &json!({ "call": "layoutNextFragment", "fixedInlineSize": 30.0 }),
            );
            let fragment: serde_json::Value = serde_json::from_str(&reply).unwrap();
            let size = fragment["blockSize"].as_f64().unwrap();
            placements.push(json!({
                "child": child, "inlineOffset": 0.0, "blockOffset": offset,
                "inlineSize": fragment["inlineSize"], "blockSize": size,
            }));
            offset += size;
        }
        let reply = worker_store.child_call(document, session, 0, &json!({ "call": "intrinsicSizes" }));
        let sizes: serde_json::Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(sizes["maxContentSize"], json!(9.0));
        worker_store.layout_done(
            document,
            session,
            Some(json!({ "inlineSize": 30.0, "blockSize": offset, "baseline": 3.0, "children": placements })),
        );
    });

    let _guard = ActiveDocumentGuard::new(document);
    let request = LayoutWorkletRequest {
        name: "stack".into(),
        constraints: LayoutWorkletConstraints::default(),
        child_properties: vec![Vec::new(), Vec::new()],
        ..Default::default()
    };
    let result = store.run_layout(&request, &mut FixedChildren).expect("the worklet answers");
    worker.join().unwrap();
    assert_eq!(result.block_size, 8.0);
    assert_eq!(result.baseline, Some(3.0));
    assert_eq!(result.placements.len(), 2);
    assert_eq!(result.placements[1].block_offset, 4.0);
    assert_eq!(result.placements[0].inline_size, 30.0);
    assert_eq!(store.layout_child_input_properties(), vec!["--weight".to_owned()]);
    store.close_document(document);
}

#[test]
fn modules_are_queued_and_reported() {
    let store = CssWorkletStore::global().clone();
    let document = store.open_document();
    assert!(store.queue_module(document, WorkletKind::Paint, 7, "https://example.test/p.js".into()));
    let task = store.next_task(document, WorkletKind::Paint, Duration::from_secs(1)).unwrap();
    assert!(task.to_json().contains("\"module\""));
    store.module_loaded(document, 7, false, "boom".into());
    assert_eq!(store.take_module_results(document), vec![(7, false, "boom".to_owned())]);
    assert!(store.take_module_results(document).is_empty());
    store.close_document(document);
    assert!(!store.queue_module(document, WorkletKind::Paint, 8, "x".into()));
}
