//! The emulation state of one DevTools session (device mode and the Rendering
//! drawer), kept as the person changes it.
//!
//! The window applies the whole state at once (`TabDelegate::emulate`), so
//! this module only collects the `Emulation.*` commands. Commands for
//! something the engine cannot do return an error that names it; nothing is
//! accepted and then ignored.

use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default)]
pub(crate) struct Emulation {
    metrics: Option<Value>,
    touch_points: Option<u64>,
    user_agent: Option<Value>,
    media: Map<String, Value>,
}

fn number(params: &Value, key: &str) -> f64 {
    params.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

impl Emulation {
    pub(crate) fn set_device_metrics(&mut self, params: &Value) -> Result<(), String> {
        let (width, height) = (number(params, "width"), number(params, "height"));
        let scale = number(params, "deviceScaleFactor");
        if width == 0.0 && height == 0.0 && scale == 0.0 {
            self.metrics = None;
            return Ok(());
        }
        if width < 1.0 || height < 1.0 {
            return Err("width and height must both be set".to_owned());
        }
        let mut metrics = json!({
            "width": width, "height": height, "deviceScaleFactor": scale,
            "mobile": params.get("mobile").and_then(Value::as_bool).unwrap_or(false),
        });
        let (screen_width, screen_height) = (number(params, "screenWidth"), number(params, "screenHeight"));
        if screen_width >= 1.0 && screen_height >= 1.0 {
            metrics["screenWidth"] = json!(screen_width);
            metrics["screenHeight"] = json!(screen_height);
        }
        self.metrics = Some(metrics);
        Ok(())
    }

    pub(crate) fn clear_device_metrics(&mut self) {
        self.metrics = None;
    }

    pub(crate) fn set_touch(&mut self, params: &Value) {
        let enabled = params.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        self.touch_points = enabled.then(|| params.get("maxTouchPoints").and_then(Value::as_u64).unwrap_or(1).clamp(1, 16));
    }

    pub(crate) fn set_user_agent(&mut self, params: &Value) {
        let agent = params.get("userAgent").and_then(Value::as_str).unwrap_or_default();
        self.user_agent = (!agent.is_empty()).then(|| {
            json!({"userAgent": agent, "platform": params.get("platform").and_then(Value::as_str).unwrap_or_default()})
        });
    }

    /// `Emulation.setEmulatedMedia`. The features the engine can emulate are
    /// applied; naming any other is an error after the rest was applied.
    pub(crate) fn set_media(&mut self, params: &Value) -> Result<(), String> {
        let vision = self.media.get("visionDeficiency").cloned();
        self.media.clear();
        if let Some(vision) = vision {
            self.media.insert("visionDeficiency".to_owned(), vision);
        }
        if let Some(media) = params.get("media").and_then(Value::as_str).filter(|media| !media.is_empty()) {
            self.media.insert("media".to_owned(), json!(media));
        }
        let mut unsupported = Vec::new();
        for feature in params.get("features").and_then(Value::as_array).into_iter().flatten() {
            let name = feature.get("name").and_then(Value::as_str).unwrap_or_default();
            let value = feature.get("value").and_then(Value::as_str).unwrap_or_default();
            let key = match name {
                "prefers-color-scheme" => "colorScheme",
                "prefers-reduced-motion" => "reducedMotion",
                "prefers-reduced-transparency" => "reducedTransparency",
                "forced-colors" => "forcedColors",
                "prefers-contrast" => "contrast",
                other => {
                    unsupported.push(other.to_owned());
                    continue;
                }
            };
            if !value.is_empty() {
                self.media.insert(key.to_owned(), json!(value));
            }
        }
        if unsupported.is_empty() {
            Ok(())
        } else {
            Err(format!("this engine cannot emulate the media feature(s): {}", unsupported.join(", ")))
        }
    }

    pub(crate) fn set_vision_deficiency(&mut self, kind: &str) {
        if kind.is_empty() || kind == "none" {
            self.media.remove("visionDeficiency");
        } else {
            self.media.insert("visionDeficiency".to_owned(), json!(kind));
        }
    }

    /// The user agent the page agent reports, if one is emulated.
    pub(crate) fn user_agent(&self) -> Option<&Value> {
        self.user_agent.as_ref()
    }

    /// The state in the form the window reads (`host_emulation.rs`).
    pub(crate) fn window_state(&self) -> String {
        let mut state = Map::new();
        if let Some(metrics) = &self.metrics {
            state.insert("metrics".to_owned(), metrics.clone());
        }
        if let Some(points) = self.touch_points {
            state.insert("touch".to_owned(), json!({"maxTouchPoints": points}));
        }
        if !self.media.is_empty() {
            state.insert("media".to_owned(), Value::Object(self.media.clone()));
        }
        Value::Object(state).to_string()
    }

    /// The viewport size the screencast reports.
    pub(crate) fn viewport(&self) -> Option<(f64, f64)> {
        let metrics = self.metrics.as_ref()?;
        Some((metrics["width"].as_f64()?, metrics["height"].as_f64()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_device_mode_commands() {
        let mut emulation = Emulation::default();
        emulation
            .set_device_metrics(&json!({"width": 390, "height": 844, "deviceScaleFactor": 3, "mobile": true}))
            .unwrap();
        emulation.set_touch(&json!({"enabled": true, "maxTouchPoints": 5}));
        let state: Value = serde_json::from_str(&emulation.window_state()).unwrap();
        assert_eq!(state["metrics"]["width"], 390.0);
        assert_eq!(state["touch"]["maxTouchPoints"], 5);
        assert_eq!(emulation.viewport(), Some((390.0, 844.0)));
        emulation.clear_device_metrics();
        emulation.set_touch(&json!({"enabled": false}));
        assert_eq!(emulation.window_state(), "{}");
    }

    #[test]
    fn media_features_the_engine_lacks_are_reported() {
        let mut emulation = Emulation::default();
        let result = emulation.set_media(&json!({"features": [
            {"name": "prefers-color-scheme", "value": "dark"},
            {"name": "color-gamut", "value": "p3"},
        ]}));
        assert!(result.unwrap_err().contains("color-gamut"));
        let state: Value = serde_json::from_str(&emulation.window_state()).unwrap();
        assert_eq!(state["media"]["colorScheme"], "dark");
        assert!(emulation.set_device_metrics(&json!({"width": 100, "height": 0, "deviceScaleFactor": 2})).is_err());
    }
}
