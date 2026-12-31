use cookie_cutter_core::config::CaptureBackendPreference;
use cookie_cutter_ipc::{
    BackendHealth as ApiBackendHealth, BackendStatus, Capability, CapabilityName,
    CaptureBackend as ApiCaptureBackend,
};
use cookie_cutter_wayland::{
    BackendHealth, BackendHealthState, BackendPreference, CapabilityReport, CaptureBackend,
    KnownProtocol, MandatoryCapability,
};

/// Content-free projection of discovery data onto the stable control API.
#[derive(Debug, Clone)]
pub struct WaylandStatus {
    pub capabilities: Vec<Capability>,
    pub backend: BackendStatus,
    pub missing_mandatory: Vec<String>,
}

impl WaylandStatus {
    #[must_use]
    pub fn x11() -> Self {
        Self {
            capabilities: vec![Capability {
                name: CapabilityName::X11,
                mandatory: true,
                available: true,
                advertised_version: None,
                diagnostic: None,
            }],
            backend: BackendStatus {
                selected: Some(ApiCaptureBackend::X11),
                health: ApiBackendHealth::Healthy,
                protocol_version: None,
                diagnostic: Some("Native X11 root capture".into()),
            },
            missing_mandatory: vec![],
        }
    }
    pub fn from_report(report: &CapabilityReport, preference: CaptureBackendPreference) -> Self {
        Self::from_report_with_health(report, preference, &BackendHealth::default())
    }

    pub fn from_report_with_health(
        report: &CapabilityReport,
        preference: CaptureBackendPreference,
        health: &BackendHealth,
    ) -> Self {
        let capabilities = capability_rows(report);
        let preference = match preference {
            CaptureBackendPreference::Auto => BackendPreference::Auto,
            CaptureBackendPreference::ExtImageCopy => BackendPreference::ExtImageCopy,
            CaptureBackendPreference::WlrScreencopy => BackendPreference::WlrScreencopy,
            CaptureBackendPreference::Portal => BackendPreference::Portal,
        };
        let backend = match report.select_capture_backend(preference, health) {
            Ok(selection) => {
                let runtime_health = match selection.backend {
                    CaptureBackend::ExtImageCopy => &health.ext_image_copy,
                    CaptureBackend::WlrScreencopy => &health.wlr_screencopy,
                    CaptureBackend::X11 => &health.x11,
                    CaptureBackend::Portal => &health.portal,
                };
                let selected = match selection.backend {
                    CaptureBackend::ExtImageCopy => ApiCaptureBackend::ExtImageCopy,
                    CaptureBackend::WlrScreencopy => ApiCaptureBackend::WlrScreencopy,
                    CaptureBackend::X11 => ApiCaptureBackend::X11,
                    CaptureBackend::Portal => ApiCaptureBackend::Portal,
                };
                let (health, diagnostic) = match runtime_health {
                    BackendHealthState::Untested => (
                        ApiBackendHealth::Degraded,
                        format!(
                            "{}; not live-tested on this compositor connection",
                            selection.reason
                        ),
                    ),
                    BackendHealthState::Healthy => (
                        ApiBackendHealth::Healthy,
                        format!(
                            "{}; the last transaction on this compositor connection succeeded",
                            selection.reason
                        ),
                    ),
                    BackendHealthState::Unhealthy { reason } => (
                        ApiBackendHealth::Unhealthy,
                        format!("{}; backend is unhealthy: {reason}", selection.reason),
                    ),
                };
                BackendStatus {
                    selected: Some(selected),
                    health,
                    protocol_version: selection
                        .negotiated_versions
                        .iter()
                        .map(|(_protocol, version)| *version)
                        .min(),
                    diagnostic: Some(diagnostic),
                }
            }
            Err(error) => BackendStatus {
                selected: None,
                health: ApiBackendHealth::Unavailable,
                protocol_version: None,
                diagnostic: Some(error.to_string()),
            },
        };
        let missing_mandatory = report
            .missing_mandatory()
            .into_iter()
            .filter(|missing| {
                backend.selected != Some(ApiCaptureBackend::Portal)
                    || missing.capability != MandatoryCapability::CaptureBackend
            })
            .map(|missing| missing.diagnostic)
            .collect();
        Self {
            capabilities,
            backend,
            missing_mandatory,
        }
    }

    pub fn disconnected(message: impl Into<String>) -> Self {
        Self {
            capabilities: Vec::new(),
            backend: BackendStatus {
                selected: None,
                health: ApiBackendHealth::Unavailable,
                protocol_version: None,
                diagnostic: Some(message.into()),
            },
            missing_mandatory: vec!["could not connect to the Wayland display".into()],
        }
    }

    pub fn capture_registry_ready(&self) -> bool {
        self.missing_mandatory.is_empty() && self.backend.selected.is_some()
    }
}

fn capability_rows(report: &CapabilityReport) -> Vec<Capability> {
    let mut rows = vec![
        row(
            report,
            KnownProtocol::Compositor,
            CapabilityName::WlCompositor,
            true,
        ),
        row(
            report,
            KnownProtocol::SharedMemory,
            CapabilityName::WlShm,
            true,
        ),
        Capability {
            name: CapabilityName::SeatPointer,
            mandatory: true,
            available: report.seats_with_pointer_and_keyboard > 0,
            advertised_version: report
                .support(KnownProtocol::Seat)
                .and_then(cookie_cutter_wayland::ProtocolSupport::highest_negotiated_version),
            diagnostic: (report.seats_with_pointer_and_keyboard == 0)
                .then(|| "no seat reported both pointer and keyboard".into()),
        },
        Capability {
            name: CapabilityName::SeatKeyboard,
            mandatory: true,
            available: report.seats_with_pointer_and_keyboard > 0,
            advertised_version: report
                .support(KnownProtocol::Seat)
                .and_then(cookie_cutter_wayland::ProtocolSupport::highest_negotiated_version),
            diagnostic: (report.seats_with_pointer_and_keyboard == 0)
                .then(|| "no seat reported both pointer and keyboard".into()),
        },
        row(report, KnownProtocol::Output, CapabilityName::Output, true),
        row(
            report,
            KnownProtocol::XdgOutput,
            CapabilityName::XdgOutput,
            true,
        ),
        row(
            report,
            KnownProtocol::LayerShell,
            CapabilityName::WlrLayerShell,
            !report.supports(KnownProtocol::XdgShell),
        ),
        row(
            report,
            KnownProtocol::XdgShell,
            CapabilityName::XdgShell,
            !report.supports(KnownProtocol::LayerShell),
        ),
        row(
            report,
            KnownProtocol::Viewporter,
            CapabilityName::Viewporter,
            true,
        ),
        row(
            report,
            KnownProtocol::ExtOutputImageCaptureSource,
            CapabilityName::ExtImageCaptureSource,
            false,
        ),
        row(
            report,
            KnownProtocol::ExtImageCopyCapture,
            CapabilityName::ExtImageCopyCapture,
            false,
        ),
        row(
            report,
            KnownProtocol::WlrScreencopy,
            CapabilityName::WlrScreencopy,
            false,
        ),
        row(
            report,
            KnownProtocol::FractionalScale,
            CapabilityName::FractionalScale,
            false,
        ),
        row(
            report,
            KnownProtocol::ExtDataControl,
            CapabilityName::ExtDataControl,
            false,
        ),
        row(
            report,
            KnownProtocol::WlrDataControl,
            CapabilityName::WlrDataControl,
            false,
        ),
        row(
            report,
            KnownProtocol::LinuxDmabuf,
            CapabilityName::LinuxDmabuf,
            false,
        ),
        row(
            report,
            KnownProtocol::ColorManagement,
            CapabilityName::ColorManagement,
            false,
        ),
    ];
    rows.sort_by_key(|row| row.name as u8);
    rows
}

fn row(
    report: &CapabilityReport,
    protocol: KnownProtocol,
    name: CapabilityName,
    mandatory: bool,
) -> Capability {
    let support = report.support(protocol);
    let available = support.is_some_and(cookie_cutter_wayland::ProtocolSupport::is_advertised);
    Capability {
        name,
        mandatory,
        available,
        advertised_version: support
            .and_then(cookie_cutter_wayland::ProtocolSupport::highest_negotiated_version),
        diagnostic: (!available)
            .then(|| format!("{} is not advertised", protocol.interface_name())),
    }
}

#[cfg(test)]
mod tests {
    use cookie_cutter_wayland::{AdvertisedGlobal, SeatInfo};

    use super::*;

    fn global(name: u32, protocol: KnownProtocol) -> AdvertisedGlobal {
        AdvertisedGlobal {
            registry_name: name,
            interface: protocol.interface_name().into(),
            advertised_version: protocol.client_max_version(),
        }
    }

    fn report_with(protocols: &[KnownProtocol]) -> CapabilityReport {
        let globals = protocols
            .iter()
            .copied()
            .enumerate()
            .map(|(index, protocol)| {
                global(
                    u32::try_from(index).expect("test protocol count fits u32") + 1,
                    protocol,
                )
            })
            .collect::<Vec<_>>();
        CapabilityReport::from_advertised(
            &globals,
            &[SeatInfo {
                registry_name: 3,
                advertised_version: 9,
                name: Some("seat0".into()),
                has_pointer: true,
                has_keyboard: true,
                has_touch: false,
            }],
        )
    }

    #[test]
    fn status_never_calls_advertisement_runtime_proof() {
        let report = report_with(&[
            KnownProtocol::Compositor,
            KnownProtocol::SharedMemory,
            KnownProtocol::Seat,
            KnownProtocol::Output,
            KnownProtocol::XdgOutput,
            KnownProtocol::LayerShell,
            KnownProtocol::Viewporter,
            KnownProtocol::ExtOutputImageCaptureSource,
            KnownProtocol::ExtImageCopyCapture,
        ]);
        let status = WaylandStatus::from_report(&report, CaptureBackendPreference::Auto);
        assert!(status.capture_registry_ready());
        assert_eq!(
            status.backend.selected,
            Some(ApiCaptureBackend::ExtImageCopy)
        );
        assert_eq!(status.backend.health, ApiBackendHealth::Degraded);
        assert!(
            status
                .backend
                .diagnostic
                .as_deref()
                .is_some_and(|message| message.contains("not live-tested"))
        );
    }

    #[test]
    fn explicit_missing_capture_backend_is_precise_and_unavailable() {
        let report = report_with(&[
            KnownProtocol::Compositor,
            KnownProtocol::SharedMemory,
            KnownProtocol::Seat,
            KnownProtocol::Output,
            KnownProtocol::XdgOutput,
            KnownProtocol::LayerShell,
            KnownProtocol::Viewporter,
        ]);
        let status = WaylandStatus::from_report(&report, CaptureBackendPreference::ExtImageCopy);
        assert!(!status.capture_registry_ready());
        assert_eq!(status.backend.selected, None);
        assert_eq!(status.backend.health, ApiBackendHealth::Unavailable);
        assert!(
            status
                .missing_mandatory
                .iter()
                .any(|message| message.contains("no complete capture backend"))
        );
    }

    #[test]
    fn desktop_without_native_capture_uses_unverified_portal_fallback() {
        let report = report_with(&[
            KnownProtocol::Compositor,
            KnownProtocol::SharedMemory,
            KnownProtocol::Seat,
            KnownProtocol::Output,
            KnownProtocol::XdgOutput,
            KnownProtocol::LayerShell,
            KnownProtocol::Viewporter,
        ]);
        let status = WaylandStatus::from_report(&report, CaptureBackendPreference::Auto);
        assert_eq!(
            serde_json::to_value(status.backend.selected).unwrap(),
            "portal"
        );
        assert!(status.capture_registry_ready());
        assert_eq!(status.backend.health, ApiBackendHealth::Degraded);
    }

    #[test]
    fn xdg_shell_is_an_alternative_editor_presentation_protocol() {
        let mut globals = report_with(&[
            KnownProtocol::Compositor,
            KnownProtocol::SharedMemory,
            KnownProtocol::Seat,
            KnownProtocol::Output,
            KnownProtocol::XdgOutput,
            KnownProtocol::Viewporter,
            KnownProtocol::WlrScreencopy,
        ])
        .globals;
        globals.push(AdvertisedGlobal {
            registry_name: 99,
            interface: "xdg_wm_base".into(),
            advertised_version: 6,
        });
        let report = CapabilityReport::from_advertised(
            &globals,
            &[SeatInfo {
                registry_name: 3,
                advertised_version: 9,
                name: Some("seat0".into()),
                has_pointer: true,
                has_keyboard: true,
                has_touch: false,
            }],
        );
        let status = WaylandStatus::from_report(&report, CaptureBackendPreference::Auto);
        assert!(
            status.capture_registry_ready(),
            "{:?}",
            status.missing_mandatory
        );
    }

    #[test]
    fn successful_runtime_health_is_distinct_from_advertisement() {
        let report = report_with(&[
            KnownProtocol::Compositor,
            KnownProtocol::SharedMemory,
            KnownProtocol::Seat,
            KnownProtocol::Output,
            KnownProtocol::XdgOutput,
            KnownProtocol::LayerShell,
            KnownProtocol::Viewporter,
            KnownProtocol::WlrScreencopy,
        ]);
        let health = BackendHealth {
            wlr_screencopy: BackendHealthState::Healthy,
            ..BackendHealth::default()
        };
        let status = WaylandStatus::from_report_with_health(
            &report,
            CaptureBackendPreference::Auto,
            &health,
        );
        assert_eq!(status.backend.health, ApiBackendHealth::Healthy);
        assert!(
            status
                .backend
                .diagnostic
                .as_deref()
                .is_some_and(|message| message.contains("last transaction"))
        );
    }
}
