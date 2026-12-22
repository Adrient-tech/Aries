use std::sync::Once;

/// Install the AriesStyle preferences shared by browser style and CSSOM parsing.
pub fn ensure_aries_style_browser_compat_prefs() {
    static ENABLE: Once = Once::new();
    ENABLE.call_once(|| {
        aries_style_static_prefs::set_pref!("layout.container-queries.enabled", true);
        // Layout resolves anchor(), anchor-size(), position-area and
        // position-try-fallbacks after numeric layout (taffy_tree/anchor.rs).
        aries_style_static_prefs::set_pref!("layout.css.anchor-positioning.enabled", true);
        // `grid-template-rows/columns: masonry` is packed by
        // taffy_tree/masonry.rs, as is `display: grid-lanes`.
        aries_style_static_prefs::set_pref!("layout.css.grid-template-masonry-value.enabled", true);
        aries_style_static_prefs::set_pref!("layout.columns.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.at-scope.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.content.alt-text.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.custom-media.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.font-palette.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.light-dark.images.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.margin-rules.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.progress-function.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.scroll-driven-animations.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.starting-style-at-rules.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.style-queries.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.tree-counting-functions.enabled", true);
        aries_style_static_prefs::set_pref!("layout.css.zoom.enabled", true);
        aries_style_static_prefs::set_pref!("layout.grid.enabled", true);
        aries_style_static_prefs::set_pref!("layout.variable_fonts.enabled", true);
        // `fit-content(<length>)` as a width/height value is rejected by the
        // mainstream browsers while the bare `fit-content` keyword and the
        // grid track `fit-content()` are accepted. Keep declaration parsing,
        // CSSOM and CSS.supports on that surface; the grid parser is separate.
        aries_style_static_prefs::set_pref!("layout.css.fit-content-function.enabled", false);
        // `display` takes part in transitions and keyframes (`transition-behavior:
        // allow-discrete`, `@keyframes { to { display: none } }`), which pages use
        // for fade-out and popover/dialog exit animations.
        aries_style_static_prefs::set_pref!("layout.css.display-animations.enabled", true);
        // CSS masking is implemented but grouped behind this gate, so paint
        // cannot receive the computed mask longhands without it.
        aries_style_static_prefs::set_pref!("layout.unimplemented", true);
        aries_style_static_prefs::set_pref!("layout.writing-mode.enabled", true);
    });
}
