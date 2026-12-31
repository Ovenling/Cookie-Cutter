use std::fmt;

use serde::{Deserialize, Serialize};
use wayland_client::{
    Proxy,
    protocol::{
        wl_compositor::WlCompositor, wl_data_device_manager::WlDataDeviceManager,
        wl_output::WlOutput, wl_seat::WlSeat, wl_shm::WlShm,
    },
};
use wayland_protocols::{
    ext::{
        data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1,
        image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    },
    wp::{
        color_management::v1::client::wp_color_manager_v1::WpColorManagerV1,
        fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        viewporter::client::wp_viewporter::WpViewporter,
    },
    xdg::{
        shell::client::xdg_wm_base::XdgWmBase,
        xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1,
    },
};
use wayland_protocols_wlr::{
    data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1,
    screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::SeatInfo;

/// A raw registry announcement retained for diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdvertisedGlobal {
    pub registry_name: u32,
    pub interface: String,
    pub advertised_version: u32,
}

/// Protocols `Cookie Cutter` understands well enough to report explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KnownProtocol {
    Compositor,
    SharedMemory,
    Seat,
    Output,
    LayerShell,
    XdgShell,
    Viewporter,
    ExtOutputImageCaptureSource,
    ExtImageCopyCapture,
    WlrScreencopy,
    FractionalScale,
    XdgOutput,
    ExtDataControl,
    WlrDataControl,
    CoreDataDevice,
    LinuxDmabuf,
    ColorManagement,
}

impl KnownProtocol {
    pub const ALL: [Self; 17] = [
        Self::Compositor,
        Self::SharedMemory,
        Self::Seat,
        Self::Output,
        Self::LayerShell,
        Self::XdgShell,
        Self::Viewporter,
        Self::ExtOutputImageCaptureSource,
        Self::ExtImageCopyCapture,
        Self::WlrScreencopy,
        Self::FractionalScale,
        Self::XdgOutput,
        Self::ExtDataControl,
        Self::WlrDataControl,
        Self::CoreDataDevice,
        Self::LinuxDmabuf,
        Self::ColorManagement,
    ];

    #[must_use]
    pub const fn interface_name(self) -> &'static str {
        match self {
            Self::Compositor => "wl_compositor",
            Self::SharedMemory => "wl_shm",
            Self::Seat => "wl_seat",
            Self::Output => "wl_output",
            Self::LayerShell => "zwlr_layer_shell_v1",
            Self::XdgShell => "xdg_wm_base",
            Self::Viewporter => "wp_viewporter",
            Self::ExtOutputImageCaptureSource => "ext_output_image_capture_source_manager_v1",
            Self::ExtImageCopyCapture => "ext_image_copy_capture_manager_v1",
            Self::WlrScreencopy => "zwlr_screencopy_manager_v1",
            Self::FractionalScale => "wp_fractional_scale_manager_v1",
            Self::XdgOutput => "zxdg_output_manager_v1",
            Self::ExtDataControl => "ext_data_control_manager_v1",
            Self::WlrDataControl => "zwlr_data_control_manager_v1",
            Self::CoreDataDevice => "wl_data_device_manager",
            Self::LinuxDmabuf => "zwp_linux_dmabuf_v1",
            Self::ColorManagement => "wp_color_manager_v1",
        }
    }

    /// Highest version represented by the protocol bindings compiled into this crate.
    #[must_use]
    pub fn client_max_version(self) -> u32 {
        match self {
            Self::Compositor => proxy_max_version::<WlCompositor>(),
            Self::SharedMemory => proxy_max_version::<WlShm>(),
            Self::Seat => proxy_max_version::<WlSeat>(),
            Self::Output => proxy_max_version::<WlOutput>(),
            Self::LayerShell => proxy_max_version::<ZwlrLayerShellV1>(),
            Self::XdgShell => proxy_max_version::<XdgWmBase>(),
            Self::Viewporter => proxy_max_version::<WpViewporter>(),
            Self::ExtOutputImageCaptureSource => {
                proxy_max_version::<ExtOutputImageCaptureSourceManagerV1>()
            }
            Self::ExtImageCopyCapture => proxy_max_version::<ExtImageCopyCaptureManagerV1>(),
            Self::WlrScreencopy => proxy_max_version::<ZwlrScreencopyManagerV1>(),
            Self::FractionalScale => proxy_max_version::<WpFractionalScaleManagerV1>(),
            Self::XdgOutput => proxy_max_version::<ZxdgOutputManagerV1>(),
            Self::ExtDataControl => proxy_max_version::<ExtDataControlManagerV1>(),
            Self::WlrDataControl => proxy_max_version::<ZwlrDataControlManagerV1>(),
            Self::CoreDataDevice => proxy_max_version::<WlDataDeviceManager>(),
            Self::LinuxDmabuf => proxy_max_version::<ZwpLinuxDmabufV1>(),
            Self::ColorManagement => proxy_max_version::<WpColorManagerV1>(),
        }
    }

    #[must_use]
    pub fn from_interface_name(interface: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|protocol| protocol.interface_name() == interface)
    }
}

fn proxy_max_version<I: Proxy>() -> u32 {
    I::interface().version
}

/// One registry instance of a known protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalInstance {
    pub registry_name: u32,
    pub advertised_version: u32,
    pub negotiated_version: u32,
}

/// Advertised and client-supported versions for one known interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolSupport {
    pub protocol: KnownProtocol,
    pub interface: String,
    pub client_max_version: u32,
    pub instances: Vec<GlobalInstance>,
}

impl ProtocolSupport {
    #[must_use]
    pub fn is_advertised(&self) -> bool {
        !self.instances.is_empty()
    }

    #[must_use]
    pub fn highest_negotiated_version(&self) -> Option<u32> {
        self.instances
            .iter()
            .map(|instance| instance.negotiated_version)
            .max()
    }
}

/// Mandatory discovery-level requirements for an interactive session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MandatoryCapability {
    Compositor,
    SharedMemory,
    SeatWithPointerAndKeyboard,
    Output,
    XdgOutput,
    LayerShell,
    Viewporter,
    CaptureBackend,
}

/// A missing mandatory capability with a status-ready diagnostic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingMandatoryCapability {
    pub capability: MandatoryCapability,
    pub diagnostic: String,
}

/// Typed snapshot of registry announcements and input capability events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityReport {
    pub protocols: Vec<ProtocolSupport>,
    pub globals: Vec<AdvertisedGlobal>,
    pub seat_count: usize,
    pub seats_with_pointer_and_keyboard: usize,
}

impl CapabilityReport {
    #[must_use]
    pub fn from_advertised(globals: &[AdvertisedGlobal], seats: &[SeatInfo]) -> Self {
        let mut sorted_globals = globals.to_vec();
        sorted_globals.sort_by(|left, right| {
            left.interface
                .cmp(&right.interface)
                .then(left.registry_name.cmp(&right.registry_name))
        });

        let protocols = KnownProtocol::ALL
            .into_iter()
            .map(|protocol| {
                let client_max_version = protocol.client_max_version();
                let instances = sorted_globals
                    .iter()
                    .filter(|global| global.interface == protocol.interface_name())
                    .map(|global| GlobalInstance {
                        registry_name: global.registry_name,
                        advertised_version: global.advertised_version,
                        negotiated_version: global.advertised_version.min(client_max_version),
                    })
                    .collect();
                ProtocolSupport {
                    protocol,
                    interface: protocol.interface_name().to_owned(),
                    client_max_version,
                    instances,
                }
            })
            .collect();

        Self {
            protocols,
            globals: sorted_globals,
            seat_count: seats.len(),
            seats_with_pointer_and_keyboard: seats
                .iter()
                .filter(|seat| seat.has_pointer && seat.has_keyboard)
                .count(),
        }
    }

    #[must_use]
    pub fn support(&self, protocol: KnownProtocol) -> Option<&ProtocolSupport> {
        self.protocols
            .iter()
            .find(|support| support.protocol == protocol)
    }

    #[must_use]
    pub fn supports(&self, protocol: KnownProtocol) -> bool {
        self.support(protocol)
            .is_some_and(ProtocolSupport::is_advertised)
    }

    /// Reports registry/input requirements only. It does not prove a capture transaction works.
    #[must_use]
    pub fn missing_mandatory(&self) -> Vec<MissingMandatoryCapability> {
        let mut missing = Vec::new();
        self.require_protocol(
            KnownProtocol::Compositor,
            MandatoryCapability::Compositor,
            &mut missing,
        );
        self.require_protocol(
            KnownProtocol::SharedMemory,
            MandatoryCapability::SharedMemory,
            &mut missing,
        );
        if self.seats_with_pointer_and_keyboard == 0 {
            missing.push(MissingMandatoryCapability {
                capability: MandatoryCapability::SeatWithPointerAndKeyboard,
                diagnostic: if self.seat_count == 0 {
                    "no wl_seat global advertised".to_owned()
                } else {
                    format!(
                        "{} wl_seat instance(s) advertised, but none reported both pointer and keyboard",
                        self.seat_count
                    )
                },
            });
        }
        self.require_protocol(
            KnownProtocol::Output,
            MandatoryCapability::Output,
            &mut missing,
        );
        self.require_protocol(
            KnownProtocol::XdgOutput,
            MandatoryCapability::XdgOutput,
            &mut missing,
        );
        if !self.supports(KnownProtocol::LayerShell) && !self.supports(KnownProtocol::XdgShell) {
            missing.push(MissingMandatoryCapability {
                capability: MandatoryCapability::LayerShell,
                diagnostic: "neither zwlr_layer_shell_v1 nor xdg_wm_base is advertised".to_owned(),
            });
        }
        self.require_protocol(
            KnownProtocol::Viewporter,
            MandatoryCapability::Viewporter,
            &mut missing,
        );
        let ext_pair = self.supports(KnownProtocol::ExtOutputImageCaptureSource)
            && self.supports(KnownProtocol::ExtImageCopyCapture);
        if !ext_pair && !self.supports(KnownProtocol::WlrScreencopy) {
            missing.push(MissingMandatoryCapability {
                capability: MandatoryCapability::CaptureBackend,
                diagnostic: format!(
                    "no complete capture backend advertised: ext requires both {} and {}; fallback {} is absent",
                    KnownProtocol::ExtOutputImageCaptureSource.interface_name(),
                    KnownProtocol::ExtImageCopyCapture.interface_name(),
                    KnownProtocol::WlrScreencopy.interface_name()
                ),
            });
        }
        missing
    }

    fn require_protocol(
        &self,
        protocol: KnownProtocol,
        capability: MandatoryCapability,
        missing: &mut Vec<MissingMandatoryCapability>,
    ) {
        if !self.supports(protocol) {
            missing.push(MissingMandatoryCapability {
                capability,
                diagnostic: format!("{} is not advertised", protocol.interface_name()),
            });
        }
    }

    #[must_use]
    pub fn backend_candidates(&self, health: &BackendHealth) -> [BackendCandidate; 2] {
        [
            self.ext_candidate(&health.ext_image_copy),
            self.wlr_candidate(&health.wlr_screencopy),
        ]
    }

    /// Applies the configured preference to advertised protocols and circuit-breaker health.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureBackendSelectionError`] when the requested policy has no
    /// selectable backend. An explicit preference never silently selects the
    /// other backend.
    pub fn select_capture_backend(
        &self,
        preference: BackendPreference,
        health: &BackendHealth,
    ) -> Result<CaptureBackendSelection, CaptureBackendSelectionError> {
        let [ext, wlr] = self.backend_candidates(health);
        // Portals are a session-bus service, not a Wayland global. Selection is
        // tentative until the daemon completes a request with the user's desktop.
        if preference == BackendPreference::Portal
            || (preference == BackendPreference::Auto
                && !self.supports(KnownProtocol::WlrScreencopy)
                && !(self.supports(KnownProtocol::ExtOutputImageCaptureSource)
                    && self.supports(KnownProtocol::ExtImageCopyCapture)))
        {
            return Ok(CaptureBackendSelection {
                backend: CaptureBackend::Portal,
                negotiated_versions: Vec::new(),
                reason: "desktop Screenshot portal selected; the desktop may request permission"
                    .to_owned(),
            });
        }
        let selected = match preference {
            BackendPreference::Auto => {
                if ext.is_ready() {
                    Some((&ext, "preferred ext image-copy capture pair is usable"))
                } else if wlr.is_ready() {
                    Some((
                        &wlr,
                        "wlr screencopy selected because the preferred ext pair is unavailable",
                    ))
                } else {
                    None
                }
            }
            BackendPreference::ExtImageCopy => ext
                .is_ready()
                .then_some((&ext, "explicit ext image-copy preference")),
            BackendPreference::WlrScreencopy => wlr
                .is_ready()
                .then_some((&wlr, "explicit wlr screencopy preference")),
            BackendPreference::Portal => unreachable!("portal selection handled above"),
        };

        if let Some((candidate, reason)) = selected {
            return Ok(CaptureBackendSelection {
                backend: candidate.backend,
                negotiated_versions: candidate.negotiated_versions.clone(),
                reason: reason.to_owned(),
            });
        }

        Err(CaptureBackendSelectionError {
            preference,
            ext_image_copy: Box::new(ext),
            wlr_screencopy: Box::new(wlr),
        })
    }

    fn ext_candidate(&self, health: &BackendHealthState) -> BackendCandidate {
        let required = [
            KnownProtocol::ExtOutputImageCaptureSource,
            KnownProtocol::ExtImageCopyCapture,
        ];
        self.candidate(CaptureBackend::ExtImageCopy, &required, health)
    }

    fn wlr_candidate(&self, health: &BackendHealthState) -> BackendCandidate {
        self.candidate(
            CaptureBackend::WlrScreencopy,
            &[KnownProtocol::WlrScreencopy],
            health,
        )
    }

    fn candidate(
        &self,
        backend: CaptureBackend,
        required: &[KnownProtocol],
        health: &BackendHealthState,
    ) -> BackendCandidate {
        let missing: Vec<_> = required
            .iter()
            .copied()
            .filter(|protocol| !self.supports(*protocol))
            .collect();
        let rejection = if missing.is_empty() {
            match health {
                BackendHealthState::Unhealthy { reason } => Some(BackendRejection::Unhealthy {
                    reason: reason.clone(),
                }),
                BackendHealthState::Untested | BackendHealthState::Healthy => None,
            }
        } else {
            Some(BackendRejection::MissingGlobals { protocols: missing })
        };
        let negotiated_versions = required
            .iter()
            .filter_map(|protocol| {
                self.support(*protocol)
                    .and_then(ProtocolSupport::highest_negotiated_version)
                    .map(|version| (*protocol, version))
            })
            .collect();
        BackendCandidate {
            backend,
            health: health.clone(),
            negotiated_versions,
            rejection,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureBackend {
    X11,
    ExtImageCopy,
    WlrScreencopy,
    Portal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum BackendPreference {
    #[default]
    Auto,
    ExtImageCopy,
    WlrScreencopy,
    Portal,
}

/// Circuit-breaker state. `Untested` means selectable, not proven healthy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", content = "reason", rename_all = "snake_case")]
pub enum BackendHealthState {
    #[default]
    Untested,
    Healthy,
    Unhealthy {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct BackendHealth {
    pub x11: BackendHealthState,
    pub ext_image_copy: BackendHealthState,
    pub wlr_screencopy: BackendHealthState,
    pub portal: BackendHealthState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackendRejection {
    MissingGlobals { protocols: Vec<KnownProtocol> },
    Unhealthy { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendCandidate {
    pub backend: CaptureBackend,
    pub health: BackendHealthState,
    pub negotiated_versions: Vec<(KnownProtocol, u32)>,
    pub rejection: Option<BackendRejection>,
}

impl BackendCandidate {
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.rejection.is_none()
    }

    #[must_use]
    pub fn diagnostic(&self) -> String {
        match &self.rejection {
            None => match self.health {
                BackendHealthState::Untested => {
                    "advertised and not circuit-broken; no capture has been attempted".to_owned()
                }
                BackendHealthState::Healthy => "advertised and healthy".to_owned(),
                BackendHealthState::Unhealthy { .. } => {
                    unreachable!("an unhealthy backend always carries a rejection")
                }
            },
            Some(BackendRejection::MissingGlobals { protocols }) => format!(
                "missing {}",
                protocols
                    .iter()
                    .map(|protocol| protocol.interface_name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Some(BackendRejection::Unhealthy { reason }) => {
                format!("circuit-broken after runtime failure: {reason}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureBackendSelection {
    pub backend: CaptureBackend,
    pub negotiated_versions: Vec<(KnownProtocol, u32)>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureBackendSelectionError {
    pub preference: BackendPreference,
    pub ext_image_copy: Box<BackendCandidate>,
    pub wlr_screencopy: Box<BackendCandidate>,
}

impl fmt::Display for CaptureBackendSelectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "no capture backend satisfies {:?}: ext image-copy {}; wlr screencopy {}",
            self.preference,
            self.ext_image_copy.diagnostic(),
            self.wlr_screencopy.diagnostic()
        )
    }
}

impl std::error::Error for CaptureBackendSelectionError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn global(name: u32, protocol: KnownProtocol, version: u32) -> AdvertisedGlobal {
        AdvertisedGlobal {
            registry_name: name,
            interface: protocol.interface_name().to_owned(),
            advertised_version: version,
        }
    }

    fn required_globals() -> Vec<AdvertisedGlobal> {
        [
            KnownProtocol::Compositor,
            KnownProtocol::SharedMemory,
            KnownProtocol::Seat,
            KnownProtocol::Output,
            KnownProtocol::XdgOutput,
            KnownProtocol::LayerShell,
            KnownProtocol::Viewporter,
        ]
        .into_iter()
        .zip(1_u32..)
        .map(|(protocol, registry_name)| global(registry_name, protocol, 99))
        .collect()
    }

    fn ready_seat() -> SeatInfo {
        SeatInfo {
            registry_name: 3,
            advertised_version: 9,
            name: Some("seat0".to_owned()),
            has_pointer: true,
            has_keyboard: true,
            has_touch: false,
        }
    }

    #[test]
    fn reports_client_limited_negotiated_versions() {
        let report =
            CapabilityReport::from_advertised(&[global(1, KnownProtocol::Compositor, 99)], &[]);
        let support = report.support(KnownProtocol::Compositor).unwrap();
        assert_eq!(support.instances.len(), 1);
        assert_eq!(
            support.instances[0].negotiated_version,
            KnownProtocol::Compositor.client_max_version()
        );
        assert_eq!(support.instances[0].advertised_version, 99);
    }

    #[test]
    fn mandatory_logic_requires_input_capabilities_and_capture_pair() {
        let globals = required_globals();
        let incomplete_seat = SeatInfo {
            has_keyboard: false,
            ..ready_seat()
        };
        let report = CapabilityReport::from_advertised(&globals, &[incomplete_seat]);
        let missing = report.missing_mandatory();
        assert_eq!(missing.len(), 2);
        assert!(
            missing
                .iter()
                .any(|item| { item.capability == MandatoryCapability::SeatWithPointerAndKeyboard })
        );
        assert!(
            missing
                .iter()
                .any(|item| { item.capability == MandatoryCapability::CaptureBackend })
        );
    }

    #[test]
    fn either_complete_ext_pair_or_wlr_satisfies_capture_requirement() {
        let mut globals = required_globals();
        globals.push(global(20, KnownProtocol::ExtOutputImageCaptureSource, 1));
        let incomplete = CapabilityReport::from_advertised(&globals, &[ready_seat()]);
        assert!(
            incomplete
                .missing_mandatory()
                .iter()
                .any(|item| { item.capability == MandatoryCapability::CaptureBackend })
        );

        globals.push(global(21, KnownProtocol::ExtImageCopyCapture, 1));
        let complete = CapabilityReport::from_advertised(&globals, &[ready_seat()]);
        assert!(complete.missing_mandatory().is_empty());
    }

    #[test]
    fn auto_prefers_ext_and_falls_back_after_circuit_breaker() {
        let mut globals = required_globals();
        globals.extend([
            global(20, KnownProtocol::ExtOutputImageCaptureSource, 1),
            global(21, KnownProtocol::ExtImageCopyCapture, 1),
            global(22, KnownProtocol::WlrScreencopy, 3),
        ]);
        let report = CapabilityReport::from_advertised(&globals, &[ready_seat()]);
        let selected = report
            .select_capture_backend(BackendPreference::Auto, &BackendHealth::default())
            .unwrap();
        assert_eq!(selected.backend, CaptureBackend::ExtImageCopy);

        let health = BackendHealth {
            ext_image_copy: BackendHealthState::Unhealthy {
                reason: "frame failed".to_owned(),
            },
            wlr_screencopy: BackendHealthState::Healthy,
            ..BackendHealth::default()
        };
        let selected = report
            .select_capture_backend(BackendPreference::Auto, &health)
            .unwrap();
        assert_eq!(selected.backend, CaptureBackend::WlrScreencopy);
        assert!(selected.reason.contains("ext pair is unavailable"));
    }

    #[test]
    fn explicit_preference_does_not_silently_choose_another_backend() {
        let mut globals = required_globals();
        globals.push(global(22, KnownProtocol::WlrScreencopy, 3));
        let report = CapabilityReport::from_advertised(&globals, &[ready_seat()]);
        let error = report
            .select_capture_backend(BackendPreference::ExtImageCopy, &BackendHealth::default())
            .unwrap_err();
        assert_eq!(error.preference, BackendPreference::ExtImageCopy);
        assert!(error.to_string().contains("missing"));
    }
}
