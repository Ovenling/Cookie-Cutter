//! Fractional buffer scale changes are separate from normalized capture transforms.
use crate::*;
pub use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1 as FractionalManager,
        wp_fractional_scale_v1::{Event, WpFractionalScaleV1 as Fractional},
    },
    viewporter::client::{
        wp_viewport::WpViewport as Viewport, wp_viewporter::WpViewporter as Viewporter,
    },
};
wayland_client::delegate_noop!(App: ignore Viewporter);
wayland_client::delegate_noop!(App: ignore Viewport);
wayland_client::delegate_noop!(App: ignore FractionalManager);
impl wayland_client::Dispatch<Fractional, usize> for App {
    fn event(
        state: &mut Self,
        _: &Fractional,
        event: Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::PreferredScale { scale } = event {
            let Some(canvas) = state.canvases.get_mut(*index) else {
                return;
            };
            let scale = scale as f32 / 120.0;
            if !(0.25..=8.0).contains(&scale) || (state.initialized && canvas.scale != scale) {
                state.exit = true;
            } else {
                canvas.scale = scale;
            }
        }
    }
}
