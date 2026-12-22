//! Shared CSS parsing primitives used by aries renderer and CDP layers.
//!
//! Centralises shared declaration / `@font-face` / top-level-rule parsers and
//! the small set of string helpers around them.

mod color;
mod counter_style;
mod cssom_block;
mod cssom_property;
mod declaration;
mod font_face;
mod font_palette;
mod font_selection;
mod math;
mod media;
pub use media::MediaQueryNotFound;
mod root_margin;
mod stylesheet_imports;
mod aries_style_prefs;
mod aries_style_stylesheet;
mod transform;
mod util;
mod value;

pub use color::{
    css_system_color_srgb, parse_absolute_css_color, parse_css_color_scheme_flags,
    parse_css_color_to_opaque_srgb_hex, parse_css_color_to_srgb_bytes,
};
pub use counter_style::CssCounterStyleProperty;
pub use cssom_block::{CssDeclarationBlock, parse_declaration_block};
pub use cssom_property::{parse_cssom_property, parse_cssom_property_without_document};
pub use declaration::{
    CssDeclaration, DeclarationParseOptions, parse_declaration_list,
    parse_declaration_list_with_source_check,
};
pub use font_face::{
    CssFontFace, CssFontFamily, CssFontShorthand, CssFontSource, font_family_name_key,
    font_load_query_contains_css_wide_keyword, font_load_query_family, font_load_query_is_valid,
    normalize_font_face_src, parse_font_face_sources, parse_font_faces, parse_font_shorthand,
};
pub use font_palette::{
    CssFontPaletteValuesProperty, parse_font_palette_values_property_with_aries_style,
};
pub use font_selection::{FontSelectionCapabilities, FontSelectionRange};
pub use math::{
    ContainerQueryLengthContext, CssNumericContext, CssNumericKind, CssNumericValue, UnitlessAngle,
    UnitlessLength, balanced_function_len, css_number_value_is_supported,
    css_numeric_value_is_supported, css_time_value_is_supported, number_len, parse_angle_degrees,
    parse_number, parse_px_length, resolve_css_number, resolve_css_numeric,
    resolve_length_percentage, resolve_time_seconds, starts_with_supported_math_function,
};
pub use media::{
    CssCustomMediaQuery, CssCustomMediaRuleView, append_media_query_list_medium,
    create_media_query_device, delete_media_query_list_medium, evaluate_media_query_list,
    media_query_list_items, normalize_media_query_list, parse_media_query_list_with_context,
    screen_media_query_matches,
};
pub use root_margin::{normalize_root_margin, root_margin_components};
pub use style::aries_declaration_block::{
    CssDeclarationEntry, CssMutationProjection, CssRemoveResult, CssSetResult, ParsedCssomProperty,
};
pub use stylesheet_imports::{
    StylesheetImportPlaceholderLoader, StylesheetImports,
    clone_detached_stylesheet_contents_with_aries_style, native_stylesheet_import_rules,
    parse_detached_author_stylesheet_with_aries_style, stylesheet_import_urls_with_aries_style,
    stylesheet_imports_from_native_with_aries_style,
};
pub use aries_style_prefs::ensure_aries_style_browser_compat_prefs;
pub use aries_style_stylesheet::parse_stylesheet_without_import_loader;
pub use aries_style_stylesheet::{
    CssConditionRuleView, CssDetachedRuleListMutation, CssFontFaceDescriptorEntryView,
    CssFontFaceRuleView, CssFontFeatureValueEntryView, CssFontFeatureValuesRuleView,
    CssImportRuleView, CssKeyframesRuleView, CssLayerRuleView, CssMarginRuleView,
    CssNamespaceRuleView, CssNativeStylesheet, CssPageDescriptorEntryView, CssPageRuleView,
    CssParsedRuleText, CssPropertyRuleView, CssRuleInsertError, CssRuleSnapshot,
    css_rule_snapshot_from_native_with_aries_style, delete_detached_keyframe_rule_with_aries_style,
    delete_detached_nested_rule_with_aries_style, font_face_descriptor_property_names_with_aries_style,
    insert_detached_keyframe_rule_with_aries_style, insert_detached_nested_rule_with_aries_style,
    keyframe_rule_snapshot_from_native_with_aries_style, keyframe_selector_texts_match_with_aries_style,
    native_stylesheet_css_text_with_aries_style, native_stylesheet_font_face_rule_read_with_aries_style,
    native_stylesheet_font_feature_values_rule_read_with_aries_style,
    native_stylesheet_import_rule_read_with_aries_style, native_stylesheet_margin_rule_read_with_aries_style,
    native_stylesheet_namespace_rule_read_with_aries_style,
    native_stylesheet_property_rule_read_with_aries_style, normalize_keyframe_selector_text_with_aries_style,
    normalize_page_selector_text_with_aries_style, page_descriptor_property_names_with_aries_style,
    parse_condition_rule_view_with_aries_style, parse_constructed_stylesheet_rule_snapshots_with_aries_style,
    parse_font_face_cssom_rule_with_aries_style_context, parse_font_face_descriptor_block_with_aries_style,
    parse_font_face_descriptor_entry_with_aries_style, parse_font_face_rule_view_with_aries_style,
    parse_font_feature_values_rule_view_with_aries_style, parse_import_rule_view_with_aries_style,
    parse_keyframes_rule_view_with_aries_style, parse_layer_rule_view_with_aries_style,
    parse_namespace_rule_view_with_aries_style, parse_nested_rule_block_snapshots_with_aries_style,
    parse_page_descriptor_block_with_aries_style, parse_page_descriptor_entries_with_aries_style,
    parse_page_margin_descriptor_block_with_aries_style, parse_page_margin_rule_view_with_aries_style,
    parse_page_rule_view_with_aries_style, parse_page_selectors_with_aries_style_context,
    parse_property_rule_view_with_aries_style, parse_stylesheet_rule_snapshot_for_insert_with_aries_style,
    parse_stylesheet_rule_snapshots_with_aries_style, parse_stylesheet_rule_texts_with_aries_style,
    refresh_native_stylesheet_namespaces_after_cssom_mutation,
};
pub use transform::{CssTransformFunction, parse_transform_function_list};
pub use util::{
    camel_case_style_property_name, camel_to_kebab, canonical_style_property_identifier,
    canonical_style_property_name, decapitalize_ascii_head, escape_top_level_semicolons,
    is_cssom_custom_property_name, serialize_style_property_name, split_important_priority,
    unescape_top_level_semicolons, unquote_css_string,
};
pub use value::{
    css_declaration_value_has_valid_env_functions, css_value_may_contain_env_function,
    css_value_may_contain_var_function, normalize_css_variable_specified_value,
    normalize_cssom_component_value_serialization, normalize_custom_property_specified_value,
    serialize_component_values_single_line,
};

/// Returns the non-custom CSS properties that the pinned AriesStyle world currently
/// enables in an ordinary author style rule. Callers must install their AriesStyle
/// preferences before taking this snapshot.
pub fn aries_style_enabled_style_rule_property_names() -> Vec<&'static str> {
    use style::stylesheets::{CssRuleType, CssRuleTypes};

    style::properties::NonCustomPropertyId::iter()
        .filter(|property| {
            property.to_property_id().enabled_for_all_content()
                && property.allowed_in_rule(CssRuleTypes::from(CssRuleType::Style))
        })
        .map(style::properties::NonCustomPropertyId::name)
        .collect()
}

/// Whether the pinned AriesStyle world currently enables this exact CSS name in an
/// ordinary author style rule.
pub fn aries_style_style_rule_property_name_is_enabled(name: &str) -> bool {
    use style::{
        properties::PropertyId,
        stylesheets::{CssRuleType, CssRuleTypes},
    };

    let Ok(PropertyId::NonCustom(property)) = PropertyId::parse_enabled_for_all_content(name)
    else {
        return false;
    };
    property.allowed_in_rule(CssRuleTypes::from(CssRuleType::Style))
}

pub use util::style_sheet_text_end_position;

pub use util::functional_pseudo_name;

pub use aries_style_stylesheet::{
    CssContainerConditionView, container_conditions_from_native,
    parse_container_conditions_with_aries_style, parse_container_rule_condition_snapshot_with_aries_style,
};

/// The common browser user-agent style sheet for HTML and SVG Documents.
pub const BROWSER_UA_STYLESHEET: &str = include_str!("browser_ua.css");

#[cfg(test)]
mod property_surface_tests {
    use super::{
        aries_style_enabled_style_rule_property_names, aries_style_style_rule_property_name_is_enabled,
    };

    #[test]
    fn style_rule_property_surface_excludes_page_only_descriptors() {
        let names = aries_style_enabled_style_rule_property_names();

        assert!(names.contains(&"color"));
        assert!(names.contains(&"margin"));
        assert!(!names.contains(&"size"));
        assert!(!names.contains(&"page-orientation"));
        assert!(aries_style_style_rule_property_name_is_enabled("color"));
        assert!(!aries_style_style_rule_property_name_is_enabled("size"));
        assert!(!aries_style_style_rule_property_name_is_enabled(
            "aries-not-a-property"
        ));
    }
}
