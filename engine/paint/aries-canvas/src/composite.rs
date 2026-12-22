//! `globalCompositeOperation` values and their rasterizer blend modes.
//!
//! The blending itself runs in the rasterizer's pipelines (8-bit `div255` integer math for the
//! Porter-Duff and simple separable modes, float math for dodge, burn, soft-light and the
//! non-separable modes), which follow the reference 2D library stage by stage.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompositeOp {
    #[default]
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl CompositeOp {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "source-over" => Self::SourceOver,
            "source-in" => Self::SourceIn,
            "source-out" => Self::SourceOut,
            "source-atop" => Self::SourceAtop,
            "destination-over" => Self::DestinationOver,
            "destination-in" => Self::DestinationIn,
            "destination-out" => Self::DestinationOut,
            "destination-atop" => Self::DestinationAtop,
            "lighter" => Self::Lighter,
            "copy" => Self::Copy,
            "xor" => Self::Xor,
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "color-dodge" => Self::ColorDodge,
            "color-burn" => Self::ColorBurn,
            "hard-light" => Self::HardLight,
            "soft-light" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            _ => return None,
        })
    }

    /// Operators that change pixels the source does not cover. These draw the source into a
    /// transparent layer first and composite the whole layer, as the specification requires.
    pub fn affects_outside_source(self) -> bool {
        matches!(
            self,
            Self::SourceIn
                | Self::DestinationIn
                | Self::DestinationAtop
                | Self::Copy
                | Self::SourceOut
        )
    }

    /// The equivalent blend mode of the rasterizer (same names as the reference library).
    pub fn blend_mode(self) -> tiny_skia::BlendMode {
        use tiny_skia::BlendMode as B;
        match self {
            Self::SourceOver => B::SourceOver,
            Self::SourceIn => B::SourceIn,
            Self::SourceOut => B::SourceOut,
            Self::SourceAtop => B::SourceAtop,
            Self::DestinationOver => B::DestinationOver,
            Self::DestinationIn => B::DestinationIn,
            Self::DestinationOut => B::DestinationOut,
            Self::DestinationAtop => B::DestinationAtop,
            Self::Lighter => B::Plus,
            Self::Copy => B::Source,
            Self::Xor => B::Xor,
            Self::Multiply => B::Multiply,
            Self::Screen => B::Screen,
            Self::Overlay => B::Overlay,
            Self::Darken => B::Darken,
            Self::Lighten => B::Lighten,
            Self::ColorDodge => B::ColorDodge,
            Self::ColorBurn => B::ColorBurn,
            Self::HardLight => B::HardLight,
            Self::SoftLight => B::SoftLight,
            Self::Difference => B::Difference,
            Self::Exclusion => B::Exclusion,
            Self::Hue => B::Hue,
            Self::Saturation => B::Saturation,
            Self::Color => B::Color,
            Self::Luminosity => B::Luminosity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_mode_and_rejects_unknown() {
        for name in [
            "source-over", "source-in", "source-out", "source-atop", "destination-over",
            "destination-in", "destination-out", "destination-atop", "lighter", "copy", "xor",
            "multiply", "screen", "overlay", "darken", "lighten", "color-dodge", "color-burn",
            "hard-light", "soft-light", "difference", "exclusion", "hue", "saturation", "color",
            "luminosity",
        ] {
            assert!(CompositeOp::parse(name).is_some(), "{name}");
        }
        assert!(CompositeOp::parse("darker").is_none());
    }

    #[test]
    fn maps_lighter_and_copy() {
        assert_eq!(CompositeOp::Lighter.blend_mode(), tiny_skia::BlendMode::Plus);
        assert_eq!(CompositeOp::Copy.blend_mode(), tiny_skia::BlendMode::Source);
        assert!(CompositeOp::Copy.affects_outside_source());
        assert!(!CompositeOp::Multiply.affects_outside_source());
    }
}
