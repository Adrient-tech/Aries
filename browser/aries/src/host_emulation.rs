//! Device emulation of DevTools (device mode) for one tab.
//!
//! The DevTools bridge sends the whole emulation state as one JSON object
//! whenever the person changes it (`TabCommand::Emulation`). `{}` ends all
//! emulation. Members, all optional:
//!
//! - `metrics`: `width`, `height`, `deviceScaleFactor`, `mobile`,
//!   `screenWidth`, `screenHeight`. The tab's viewport takes this size.
//! - `touch`: `maxTouchPoints`. `navigator.maxTouchPoints` reports it.
//! - `media`: `media` (`print`/`screen`), `colorScheme`, `reducedMotion`,
//!   `forcedColors`, `contrast`, `reducedTransparency`, `visionDeficiency`.
//!   The bridge refuses media features this engine cannot emulate.
//!
//! The user agent is emulated in the page itself by the bridge's page agent
//! (it reports `navigator.userAgent` and `navigator.platform`), because the
//! engine takes its network identity per process, not per page.

use aries_core::page::EmulatedMediaOverrides;
use aries_core::protocol_types::{EmulatedView, MobileViewport, ScreenOrientation, VisionDeficiency, ViewportSurface};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Metrics {
    width: u32,
    height: u32,
    device_scale_factor: f64,
    mobile: bool,
    screen: Option<(u32, u32)>,
}

/// What DevTools emulates for one tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Emulation {
    metrics: Option<Metrics>,
    touch_points: u32,
    media: Option<EmulatedMediaOverrides>,
}

fn dimension(value: Option<&Value>) -> Option<u32> {
    let number = value?.as_f64()?;
    (number.is_finite() && (1.0..=10_000_000.0).contains(&number)).then(|| number.round() as u32)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned)
}

impl Emulation {
    /// Reads the bridge's description. Anything malformed is an error, never silently ignored.
    pub fn parse(json: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(json).map_err(|error| format!("bad emulation state: {error}"))?;
        let mut emulation = Self::default();
        if let Some(metrics) = value.get("metrics").filter(|metrics| !metrics.is_null()) {
            let width = dimension(metrics.get("width")).ok_or("emulated width must be 1 to 10000000")?;
            let height = dimension(metrics.get("height")).ok_or("emulated height must be 1 to 10000000")?;
            let device_scale_factor = metrics.get("deviceScaleFactor").and_then(Value::as_f64).unwrap_or(0.0);
            if !device_scale_factor.is_finite() || !(0.0..=16.0).contains(&device_scale_factor) {
                return Err("emulated device scale factor must be 0 to 16".to_owned());
            }
            let screen = match (dimension(metrics.get("screenWidth")), dimension(metrics.get("screenHeight"))) {
                (Some(width), Some(height)) => Some((width, height)),
                _ => None,
            };
            emulation.metrics = Some(Metrics {
                width,
                height,
                device_scale_factor,
                mobile: metrics.get("mobile").and_then(Value::as_bool).unwrap_or(false),
                screen,
            });
        }
        if let Some(touch) = value.get("touch").filter(|touch| !touch.is_null()) {
            let points = touch.get("maxTouchPoints").and_then(Value::as_u64).unwrap_or(1);
            emulation.touch_points = u32::try_from(points.clamp(1, 16)).unwrap_or(1);
        }
        if let Some(media) = value.get("media").filter(|media| !media.is_null()) {
            let vision_deficiency = match media.get("visionDeficiency").and_then(Value::as_str).unwrap_or("none") {
                "none" => VisionDeficiency::None,
                "blurredVision" => VisionDeficiency::BlurredVision,
                "reducedContrast" => VisionDeficiency::ReducedContrast,
                "achromatopsia" => VisionDeficiency::Achromatopsia,
                "deuteranopia" => VisionDeficiency::Deuteranopia,
                "protanopia" => VisionDeficiency::Protanopia,
                "tritanopia" => VisionDeficiency::Tritanopia,
                other => return Err(format!("unknown vision deficiency '{other}'")),
            };
            emulation.media = Some(EmulatedMediaOverrides {
                media: text(media, "media"),
                color_scheme: text(media, "colorScheme"),
                reduced_motion: text(media, "reducedMotion"),
                reduced_transparency: text(media, "reducedTransparency"),
                forced_colors: text(media, "forcedColors"),
                contrast: text(media, "contrast"),
                vision_deficiency,
                os_text_scale_percent: None,
            });
        }
        Ok(emulation)
    }

    /// The viewport the tab shows: the window's own, or the emulated device.
    pub fn surface(&self, base: ViewportSurface) -> ViewportSurface {
        let Some(metrics) = self.metrics else { return base };
        let dpr = if metrics.device_scale_factor == 0.0 { base.device_pixel_ratio } else { metrics.device_scale_factor };
        let (screen_width, screen_height) = metrics.screen.unwrap_or(if metrics.mobile {
            (metrics.width, metrics.height)
        } else {
            (base.screen_width, base.screen_height)
        });
        let (outer_width, outer_height) =
            if metrics.mobile { (metrics.width, metrics.height) } else { (base.outer_width, base.outer_height) };
        let kind = if metrics.width > metrics.height { "landscape-primary" } else { "portrait-primary" };
        ViewportSurface {
            inner_width: metrics.width,
            inner_height: metrics.height,
            outer_width,
            outer_height,
            device_pixel_ratio: dpr,
            screen_width,
            screen_height,
            screen_avail_width: screen_width,
            screen_avail_height: screen_height,
            screen_orientation: ScreenOrientation { kind, angle: if metrics.width > metrics.height { 90 } else { 0 } },
            emulated_view: Some(EmulatedView {
                width: metrics.width,
                height: metrics.height,
                device_size: (metrics.width, metrics.height),
                css_layout_size: None,
                scale: 1.0,
                native_device_pixel_ratio: base.device_pixel_ratio,
                viewport: None,
                mobile_viewport: metrics.mobile.then_some(MobileViewport {
                    width: f64::from(metrics.width),
                    height: f64::from(metrics.height),
                    scale: 1.0,
                }),
            }),
            ..base
        }
    }

    /// `navigator.maxTouchPoints` (0 when touch is not emulated).
    pub fn touch_points(&self) -> u32 {
        self.touch_points
    }

    /// The emulated media, if any.
    pub fn media(&self) -> Option<&EmulatedMediaOverrides> {
        self.media.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.metrics.is_some() || self.touch_points != 0 || self.media.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_mode_state() {
        let emulation = Emulation::parse(
            r#"{"metrics":{"width":390,"height":844,"deviceScaleFactor":3,"mobile":true},
                "touch":{"maxTouchPoints":5},
                "media":{"colorScheme":"dark","visionDeficiency":"protanopia"}}"#,
        )
        .unwrap();
        assert!(emulation.is_active());
        assert_eq!(emulation.touch_points(), 5);
        let media = emulation.media().unwrap();
        assert_eq!(media.color_scheme.as_deref(), Some("dark"));
        assert_eq!(media.vision_deficiency, VisionDeficiency::Protanopia);
        assert!(!Emulation::parse("{}").unwrap().is_active());
    }

    #[test]
    fn refuses_bad_state() {
        assert!(Emulation::parse("{\"metrics\":{\"width\":0,\"height\":10}}").is_err());
        assert!(Emulation::parse("{\"media\":{\"visionDeficiency\":\"x\"}}").is_err());
        assert!(Emulation::parse("[").is_err());
    }
}
