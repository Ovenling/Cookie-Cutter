//! Numbered tool presets. Partial configuration overlays each built-in preset.
use super::{ArrowHead, HexColor, ToolDefaults};
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ToolProfiles(BTreeMap<String, ToolDefaults>);

impl Default for ToolProfiles {
    fn default() -> Self {
        Self(
            (1..=9)
                .map(|index| (index.to_string(), preset(index)))
                .collect(),
        )
    }
}

impl ToolProfiles {
    pub fn tools(&self) -> Vec<ToolDefaults> {
        (1..=9)
            .map(|index| self.0[&index.to_string()].clone())
            .collect()
    }
    pub(super) fn validate(&self) -> Result<(), crate::CoreError> {
        for tools in self.0.values() {
            tools.validate()?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for ToolProfiles {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let overrides = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
        let mut profiles = Self::default();
        for (key, value) in overrides {
            let defaults = profiles
                .0
                .get_mut(&key)
                .ok_or_else(|| D::Error::custom("profile keys must be 1 through 9"))?;
            let mut base = serde_json::to_value(&*defaults).map_err(D::Error::custom)?;
            merge(&mut base, value);
            *defaults = serde_json::from_value(base).map_err(D::Error::custom)?;
        }
        Ok(profiles)
    }
}

fn merge(base: &mut serde_json::Value, value: serde_json::Value) {
    if let (Some(base), Some(value)) = (base.as_object_mut(), value.as_object()) {
        for (key, value) in value {
            if let Some(existing) = base.get_mut(key) {
                merge(existing, value.clone());
            } else {
                base.insert(key.clone(), value.clone());
            }
        }
    } else {
        *base = value;
    }
}

fn preset(index: usize) -> ToolDefaults {
    let colors = [
        "#3b82f6", "#22c55e", "#facc15", "#a855f7", "#f97316", "#ec4899", "#ffffff", "#1f2937",
        "#06b6d4",
    ];
    let color = HexColor(colors[index - 1].into());
    let mut t = ToolDefaults::default();
    let width = [3., 3., 8., 3., 6., 2., 4., 3., 2.][index - 1];
    let opacity = if index == 3 { 0.45 } else { 1. };
    t.pencil.color = color.clone();
    t.pencil.width = width;
    t.pencil.opacity = opacity;
    t.brush.color = color.clone();
    t.brush.size = if index == 3 { 28. } else { 16. };
    t.brush.opacity = opacity;
    for shape in [&mut t.rectangle, &mut t.ellipse] {
        shape.stroke_color = color.clone();
        shape.fill_color = color.clone();
        shape.stroke_width = width;
        shape.stroke_opacity = opacity;
        shape.corner_radius = [0., 12., 6., 16., 0., 24., 8., 4., 12.][index - 1];
        shape.fill_opacity = [0., 0.18, 0.3, 0.25, 0., 0.12, 0., 0.85, 0.15][index - 1];
    }
    t.arrow.color = color.clone();
    t.arrow.stroke_width = width;
    t.arrow.end_stroke_width = width;
    t.arrow.opacity = opacity;
    t.arrow.head_style = match index {
        2 | 7 => ArrowHead::Open,
        4 => ArrowHead::Diamond,
        6 => ArrowHead::Circle,
        9 => ArrowHead::Bar,
        _ => ArrowHead::Filled,
    };
    if index == 1 {
        t.arrow.stroke_width = 2.;
        t.arrow.end_stroke_width = 12.;
        t.arrow.end_head_size = Some(36.);
    }
    if index == 5 {
        t.arrow.start_head_style = ArrowHead::Filled;
    }
    t.step.fill_color = color.clone();
    t.step.text_color = HexColor(
        if matches!(index, 2 | 3 | 7 | 9) {
            "#111827"
        } else {
            "#ffffff"
        }
        .into(),
    );
    t.text.color = color;
    t.text.opacity = opacity;
    t
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    #[test]
    fn blue_arrow_is_opaque_and_tapers_into_a_large_filled_head() {
        let arrow = Config::default().profiles.tools().remove(0).arrow;
        assert_eq!(arrow.stroke_width.to_bits(), 2_f64.to_bits());
        assert_eq!(arrow.end_stroke_width.to_bits(), 12_f64.to_bits());
        assert_eq!(
            arrow.end_head_size.unwrap_or(arrow.head_size).to_bits(),
            36_f64.to_bits()
        );
        assert_eq!(arrow.opacity.to_bits(), 1_f64.to_bits());
        assert_eq!(
            arrow.end_opacity.unwrap_or(arrow.opacity).to_bits(),
            1_f64.to_bits()
        );
        assert_eq!(arrow.start_head_style, super::ArrowHead::None);
        assert_eq!(arrow.head_style, super::ArrowHead::Filled);
    }

    #[test]
    fn partial_profiles_preserve_their_presets_and_round_trip() {
        let defaults = Config::default();
        let configured = Config::from_toml(
            "[profiles.1.pencil]\nwidth = 7\n[profiles.9.arrow]\nhead_style = 'circle'",
        )
        .unwrap();
        assert_eq!(
            configured.profiles.tools()[0].pencil.width.to_bits(),
            7_f64.to_bits()
        );
        assert_eq!(
            configured.profiles.tools()[0].pencil.color,
            defaults.profiles.tools()[0].pencil.color
        );
        assert_eq!(configured.tools, defaults.tools);
        assert_eq!(configured.profiles.tools()[1], defaults.profiles.tools()[1]);
        assert_eq!(
            Config::from_toml(&configured.to_toml().unwrap()).unwrap(),
            configured
        );
        for tools in defaults.profiles.tools() {
            tools.validate().unwrap();
        }
        for source in [
            "[profiles.0]",
            "[profiles.10]",
            "[profiles.01]",
            "[profiles.1.pencil]\nwidth = -1",
            "[profiles.1]\nunknown = 1",
            "[tools.strong_blur]\npalette = 'dark'",
            "[tools.strong_blur]\nfield_frequency = 0.1",
        ] {
            assert!(Config::from_toml(source).is_err(), "{source}");
        }
    }
}
