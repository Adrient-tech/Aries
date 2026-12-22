//! CSS mask projection.
//!
//! The isolation, `DestIn`, layer order, cyclic mask longhands, and
//! `mask-composite` mapping are a DOM-neutral port of
//! `blitz-paint/src/render/mask.rs` at the reference engine d788124a. Direct URL layers consume
//! the same immutable raster/SVG resources as CSS backgrounds.

use std::{fmt::Debug, hash::Hash};

use style::{
    properties::generated::longhands::{
        mask_composite::single_value::computed_value::T as AriesStyleMaskComposite,
        mask_mode::single_value::computed_value::T as AriesStyleMaskMode,
    },
    values::generics::image::GenericImage,
};

use super::{
    PaintSpace,
    background::{
        CssImageLayerKind, ImageLayerStyles, ImageLeaf, begin_image_leaf, begin_image_leaves,
        get_cyclic, gradient_tiles, image_leaves, paint_color_leaf, project_url_image_layer,
    },
    geometry::BoxAreas,
};
use crate::{
    LayoutBox, PaintBlendMode, PaintCompositeMode, PaintFragment, PaintSnapshot,
    ResolvedLayoutStyle,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CssMaskPlan {
    None,
    Supported { luminance_fallback: bool },
    ResourceDeferred,
}

pub(super) fn inspect_css_mask(style: &ResolvedLayoutStyle) -> CssMaskPlan {
    let Some(computed) = style.aries_style_computed_values() else {
        return CssMaskPlan::None;
    };
    let svg = computed.get_svg();
    let mut has_image = false;
    for image in &svg.mask_image.0 {
        match image {
            GenericImage::None => {}
            GenericImage::Gradient(_)
            | GenericImage::Url(_)
            | GenericImage::PaintWorklet(_)
            | GenericImage::CrossFade(_)
            | GenericImage::Image(_)
            | GenericImage::ImageSet(_) => has_image = true,
            // Computed values never hold light-dark() images.
            GenericImage::LightDark(_) => return CssMaskPlan::ResourceDeferred,
        }
    }
    if !has_image {
        return CssMaskPlan::None;
    }
    let luminance_fallback = (0..svg.mask_image.0.len()).any(|index| {
        matches!(
            get_cyclic(&svg.mask_mode.0, index),
            AriesStyleMaskMode::Luminance
        )
    });
    CssMaskPlan::Supported { luminance_fallback }
}

pub(super) fn project_css_mask<N>(
    layout_box: &LayoutBox<N>,
    areas: BoxAreas,
    paint_space: PaintSpace,
    css_images: &crate::source::CssImageLookup<'_>,
    snapshot: &mut PaintSnapshot,
) where
    N: Copy + Debug + Eq + Hash,
{
    let grid = snapshot.pixel_grid();
    let clip_transform = paint_space.property_transform();
    let Some(computed) = layout_box.style.aries_style_computed_values() else {
        return;
    };
    let svg = computed.get_svg();
    let current_color = computed.clone_color();
    let layer_count = svg.mask_image.0.len();

    // CSS lists the front-most mask first. As in the reference engine, paint from the
    // bottom-most mask to the front and composite each layer with the mask
    // already accumulated below it.
    for index in (0..layer_count).rev() {
        let layer = ImageLayerStyles::from_mask(svg, index);
        let composite = if index == layer_count - 1 {
            PaintCompositeMode::SrcOver
        } else {
            match get_cyclic(&svg.mask_composite.0, index) {
                AriesStyleMaskComposite::Add => PaintCompositeMode::SrcOver,
                AriesStyleMaskComposite::Subtract => PaintCompositeMode::SrcOut,
                AriesStyleMaskComposite::Intersect => PaintCompositeMode::SrcIn,
                AriesStyleMaskComposite::Exclude => PaintCompositeMode::Xor,
            }
        };
        let clip = paint_space.pixel_snapped_box_clip(areas.shape(layer.clip), grid);
        snapshot.push_fragment(PaintFragment::PushLayer {
            opacity: 1.0,
            blend_mode: PaintBlendMode::Normal,
            composite,
            clip: clip.clone(),
            transform: clip_transform,
            // `mask-mode: luminance` converts the layer's luminance times
            // alpha into the mask alpha before it is composited.
            filter: matches!(
                get_cyclic(&svg.mask_mode.0, index),
                AriesStyleMaskMode::Luminance
            )
            .then_some(crate::PaintFilter::LuminanceToAlpha { linear_rgb: false }),
        });

        // image-set(), image(<color>) and cross-fade() expand into weighted
        // leaves composited as one mask image.
        let mut leaves = Vec::new();
        image_leaves(layer.image, 1.0, &mut leaves);
        let weighted = begin_image_leaves(&leaves, clip.clone(), clip_transform, snapshot);
        for (leaf, weight) in leaves {
            begin_image_leaf(weighted, weight, clip.clone(), clip_transform, snapshot);
            let mut leaf_layer = layer;
            match leaf {
                ImageLeaf::Color(color) => paint_color_leaf(
                    color,
                    &current_color,
                    clip.clone(),
                    clip_transform,
                    snapshot,
                ),
                ImageLeaf::Image(image) => {
                    leaf_layer.image = image;
                    match leaf_layer.image {
                        GenericImage::None => {}
                        GenericImage::Gradient(gradient) => {
                            if let Some(tiles) = gradient_tiles(
                                gradient,
                                &current_color,
                                areas.rect(layer.origin),
                                clip.bounds(),
                                &leaf_layer,
                                paint_space,
                                grid,
                            ) {
                                snapshot.push_fragment(PaintFragment::Tiles(Box::new(tiles)));
                            }
                        }
                        GenericImage::Url(_) => {
                            let resource = crate::source::css_image_url(leaf_layer.image)
                                .map_or_else(crate::LayoutCssImageState::default, css_images);
                            project_url_image_layer(
                                layout_box,
                                &leaf_layer,
                                resource.ready(),
                                areas.rect(layer.origin),
                                clip.clone(),
                                paint_space,
                                snapshot,
                                CssImageLayerKind::Mask,
                            );
                        }
                        GenericImage::PaintWorklet(worklet) => {
                            super::background::project_paint_worklet_layer(
                                layout_box,
                                &leaf_layer,
                                worklet,
                                areas.rect(layer.origin),
                                clip.clone(),
                                paint_space,
                                snapshot,
                                CssImageLayerKind::Mask,
                            );
                        }
                        GenericImage::LightDark(_)
                        | GenericImage::CrossFade(_)
                        | GenericImage::Image(_)
                        | GenericImage::ImageSet(_) => {}
                    }
                }
            }
            if weighted {
                snapshot.push_fragment(PaintFragment::PopLayer);
            }
        }
        if weighted {
            snapshot.push_fragment(PaintFragment::PopLayer);
        }
        snapshot.push_fragment(PaintFragment::PopLayer);
    }
}
