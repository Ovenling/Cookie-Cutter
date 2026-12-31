//! Layer-shell overlays with ordinary fullscreen xdg-shell as a fallback.
use crate::App;
use smithay_client_toolkit::{
    compositor::CompositorState,
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerSurface},
        xdg::{
            XdgShell,
            window::{Window, WindowDecorations},
        },
    },
};
use wayland_client::{
    QueueHandle,
    globals::GlobalList,
    protocol::{wl_output, wl_surface},
};

pub enum Shell {
    Layer(LayerShell),
    Xdg(XdgShell),
}

impl Shell {
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<App>) -> crate::Result<Self> {
        if let Ok(shell) = LayerShell::bind(globals, qh) {
            Ok(Self::Layer(shell))
        } else {
            Ok(Self::Xdg(XdgShell::bind(globals, qh)?))
        }
    }

    pub fn canvas(
        &self,
        compositor: &CompositorState,
        qh: &QueueHandle<App>,
        output: &wl_output::WlOutput,
    ) -> Surface {
        let surface = compositor.create_surface(qh);
        match self {
            Self::Layer(shell) => {
                let layer = shell.create_layer_surface(
                    qh,
                    surface,
                    Layer::Overlay,
                    Some("cookie-cutter-egui-canvas"),
                    Some(output),
                );
                layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
                layer.set_size(0, 0);
                layer.set_exclusive_zone(-1);
                // Taking focus lets the compositor release a game's pointer lock.
                layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                Surface::Layer(layer)
            }
            Self::Xdg(shell) => {
                let window = shell.create_window(surface, WindowDecorations::ClientOnly, qh);
                window.set_title("Cookie Cutter");
                window.set_app_id("ing.ovenl.cookie_cutter");
                window.set_fullscreen(Some(output));
                Surface::Xdg {
                    window,
                    output: output.clone(),
                }
            }
        }
    }
}

// Keep ownership of the shell role until after EGL teardown, just as for overlays.
pub enum Surface {
    X11(ovenling_x11::Surface),
    Layer(LayerSurface),
    Xdg {
        window: Window,
        output: wl_output::WlOutput,
    },
}

impl Surface {
    pub fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Self::X11(_) => unreachable!("Wayland handler on X11"),
            Self::Layer(layer) => layer.wl_surface(),
            Self::Xdg { window, .. } => window.wl_surface(),
        }
    }

    pub fn commit(&self) {
        self.wl_surface().commit();
    }

    /// Return whether rendering must wait for a new fullscreen configure.
    pub fn yield_for_dialog(&self, active: bool) -> bool {
        match self {
            Self::X11(_) => false, // Unmapped and released as a group by the native host.
            Self::Layer(layer) => {
                layer.set_layer(if active {
                    Layer::Bottom
                } else {
                    Layer::Overlay
                });
                layer.set_keyboard_interactivity(if active {
                    KeyboardInteractivity::None
                } else {
                    KeyboardInteractivity::Exclusive
                });
                self.commit();
                false
            }
            Self::Xdg { window, output } => {
                if active {
                    window.unset_fullscreen();
                } else {
                    window.set_fullscreen(Some(output));
                }
                self.commit();
                true
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Configure {
    Wait,
    Ready,
    Reject,
}

pub fn configure_state(
    expected: [u32; 2],
    suggested: [u32; 2],
    fullscreen: bool,
    yielded: bool,
) -> Configure {
    // Normal-window sizes while a portal is open (or a restore is pending) must
    // never change the frozen capture's coordinate system. A zero dimension is
    // explicitly left to the client by xdg-shell; keep that capture dimension.
    if yielded || !fullscreen {
        Configure::Wait
    } else if suggested
        .into_iter()
        .zip(expected)
        .all(|(size, expected)| size == 0 || size == expected)
    {
        Configure::Ready
    } else {
        Configure::Reject
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_requires_exact_output_size_but_zero_dimensions_choose_capture_size() {
        let expected = [1920, 1080];
        assert_eq!(
            configure_state(expected, [1920, 1080], true, false),
            Configure::Ready
        );
        assert_eq!(
            configure_state(expected, [0, 0], true, false),
            Configure::Ready
        );
        assert_eq!(
            configure_state(expected, [1920, 0], true, false),
            Configure::Ready
        );
        assert_eq!(
            configure_state(expected, [0, 1080], true, false),
            Configure::Ready
        );
        assert_eq!(
            configure_state(expected, [1280, 1080], true, false),
            Configure::Reject
        );
        assert_eq!(
            configure_state(expected, [1920, 720], true, false),
            Configure::Reject
        );
    }

    #[test]
    fn dialog_and_restore_transitions_never_resize_or_render_the_capture() {
        let expected = [1920, 1080];
        assert_eq!(
            configure_state(expected, [800, 600], false, true),
            Configure::Wait
        );
        assert_eq!(
            configure_state(expected, [1920, 1080], true, true),
            Configure::Wait
        );
        assert_eq!(
            configure_state(expected, [800, 600], false, false),
            Configure::Wait
        );
        assert_eq!(
            configure_state(expected, [1920, 1080], true, false),
            Configure::Ready
        );
    }
}
