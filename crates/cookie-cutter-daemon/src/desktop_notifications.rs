use std::{
    collections::HashMap,
    sync::mpsc::{self, SyncSender, TrySendError},
    thread,
};

use cookie_cutter_core::config::{NotificationActionConfig, NotificationConfig};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::OwnedValue,
};

const NOTIFICATION_QUEUE_CAPACITY: usize = 8;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopNotificationKind {
    Copied,
    Saved,
}

impl DesktopNotificationKind {
    const fn defaults(self) -> (&'static str, &'static str) {
        match self {
            Self::Copied => ("Image copied", "The image was copied to the clipboard."),
            Self::Saved => ("Image saved", "The image was saved successfully."),
        }
    }

    const fn action(self) -> &'static str {
        match self {
            Self::Copied => "copied",
            Self::Saved => "saved",
        }
    }

    const fn message(self) -> &'static str {
        self.defaults().1
    }

    const fn config(self, config: &NotificationConfig) -> &NotificationActionConfig {
        match self {
            Self::Copied => &config.copy,
            Self::Saved => &config.save,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DesktopNotification {
    title: String,
    body: String,
    timeout_ms: i32,
}

impl DesktopNotification {
    fn from_config(kind: DesktopNotificationKind, config: &NotificationConfig) -> Option<Self> {
        let action = kind.config(config);
        (config.enabled && action.enabled.unwrap_or(true)).then(|| Self {
            title: render_template(action.title.as_deref().unwrap_or(kind.defaults().0), kind),
            body: render_template(action.body.as_deref().unwrap_or(kind.defaults().1), kind),
            timeout_ms: i32::try_from(action.timeout_ms.unwrap_or(config.timeout_ms))
                .expect("validated notification timeout fits in i32"),
        })
    }
}

fn render_template(template: &str, kind: DesktopNotificationKind) -> String {
    template
        .replace("{action}", kind.action())
        .replace("{message}", kind.message())
}

#[derive(Debug)]
pub(crate) struct DesktopNotificationService {
    sender: Option<SyncSender<DesktopNotification>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl DesktopNotificationService {
    fn spawn() -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(NOTIFICATION_QUEUE_CAPACITY);
        let worker = thread::Builder::new()
            .name("cookie-cutter-notifications".to_owned())
            .spawn(move || {
                while let Ok(notification) = receiver.recv() {
                    if send_notification(&notification).is_err() {
                        eprintln!("cookie-cutterd: desktop notification service is unavailable");
                    }
                }
            })?;
        Ok(Self {
            sender: Some(sender),
            worker: Some(worker),
        })
    }

    pub(crate) fn try_show(
        service: &mut Option<Self>,
        kind: DesktopNotificationKind,
        config: &NotificationConfig,
    ) {
        let Some(notification) = DesktopNotification::from_config(kind, config) else {
            return;
        };
        // Check the effective per-capture policy before creating a thread.
        // A failed spawn leaves the next enabled notification free to retry.
        if service.is_none() {
            let Ok(worker) = Self::spawn() else {
                eprintln!("cookie-cutterd: desktop notifications are unavailable");
                return;
            };
            *service = Some(worker);
        }
        let Some(sender) = service.as_ref().and_then(|worker| worker.sender.as_ref()) else {
            return;
        };
        match sender.try_send(notification) {
            Ok(()) | Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {}
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.sender.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for DesktopNotificationService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn send_notification(notification: &DesktopNotification) -> zbus::Result<()> {
    let connection = Connection::session()?;
    let proxy = Proxy::new(
        &connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )?;
    let actions = Vec::<String>::new();
    let hints = HashMap::<String, OwnedValue>::new();
    proxy.call_noreply(
        "Notify",
        &(
            "Cookie Cutter",
            0_u32,
            "cookie-cutter",
            notification.title.as_str(),
            notification.body.as_str(),
            actions,
            hints,
            notification.timeout_ms,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_templates_render_for_each_action() {
        let config = NotificationConfig {
            enabled: true,
            copy: NotificationActionConfig {
                title: Some("Cookie Cutter: {action}".to_owned()),
                body: Some("{message} ({action})".to_owned()),
                timeout_ms: Some(7_500),
                ..NotificationActionConfig::default()
            },
            ..NotificationConfig::default()
        };
        assert_eq!(
            DesktopNotification::from_config(DesktopNotificationKind::Copied, &config),
            Some(DesktopNotification {
                title: "Cookie Cutter: copied".to_owned(),
                body: "The image was copied to the clipboard. (copied)".to_owned(),
                timeout_ms: 7_500,
            })
        );
    }

    #[test]
    fn disabled_notifications_do_not_enter_the_worker_queue() {
        let config = NotificationConfig {
            enabled: false,
            ..NotificationConfig::default()
        };
        let mut service = None;
        DesktopNotificationService::try_show(&mut service, DesktopNotificationKind::Saved, &config);
        assert!(service.is_none());
    }

    #[test]
    fn global_opt_in_enables_both_actions_by_default() {
        let defaults = NotificationConfig::default();
        for kind in [
            DesktopNotificationKind::Copied,
            DesktopNotificationKind::Saved,
        ] {
            assert_eq!(DesktopNotification::from_config(kind, &defaults), None);
        }

        let globally_enabled = NotificationConfig {
            enabled: true,
            ..defaults.clone()
        };
        for kind in [
            DesktopNotificationKind::Copied,
            DesktopNotificationKind::Saved,
        ] {
            assert!(DesktopNotification::from_config(kind, &globally_enabled).is_some());
        }

        let save_disabled = NotificationConfig {
            save: NotificationActionConfig {
                enabled: Some(false),
                ..NotificationActionConfig::default()
            },
            ..globally_enabled
        };
        assert!(
            DesktopNotification::from_config(DesktopNotificationKind::Copied, &save_disabled)
                .is_some()
        );
        assert_eq!(
            DesktopNotification::from_config(DesktopNotificationKind::Saved, &save_disabled),
            None
        );
    }

    #[test]
    fn per_action_values_override_defaults_and_allow_empty_text() {
        let config = NotificationConfig {
            enabled: true,
            timeout_ms: 3_000,
            copy: NotificationActionConfig {
                enabled: Some(true),
                title: Some(String::new()),
                body: Some(String::new()),
                timeout_ms: Some(0),
            },
            save: NotificationActionConfig {
                enabled: Some(false),
                ..NotificationActionConfig::default()
            },
        };
        assert_eq!(
            DesktopNotification::from_config(DesktopNotificationKind::Copied, &config),
            Some(DesktopNotification {
                title: String::new(),
                body: String::new(),
                timeout_ms: 0,
            })
        );
        assert_eq!(
            DesktopNotification::from_config(DesktopNotificationKind::Saved, &config),
            None
        );
    }

    #[test]
    fn global_disable_is_a_master_switch() {
        let config = NotificationConfig {
            enabled: false,
            copy: NotificationActionConfig {
                enabled: Some(true),
                ..NotificationActionConfig::default()
            },
            ..NotificationConfig::default()
        };
        assert_eq!(
            DesktopNotification::from_config(DesktopNotificationKind::Copied, &config),
            None
        );
    }
}
