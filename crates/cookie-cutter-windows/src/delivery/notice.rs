//! Opt-in, silent Windows notifications for confirmed saves and copies.
use cookie_cutter_core::config::NotificationConfig;
use windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{HSTRING, Result, h},
};

pub(super) fn show(config: &NotificationConfig, copied: bool) {
    let (settings, action, message) = if copied {
        (
            &config.copy,
            "copied",
            "The image was copied to the clipboard.",
        )
    } else {
        (&config.save, "saved", "The image was saved successfully.")
    };
    if !config.enabled || settings.enabled == Some(false) {
        return;
    }
    let expand = |s: &str| s.replace("{action}", action).replace("{message}", message);
    let title = expand(settings.title.as_deref().unwrap_or("Image {action}"));
    let body = expand(settings.body.as_deref().unwrap_or(message));
    // Windows controls the final display duration. Choose its longer template
    // only for longer user-requested timeouts.
    let long = settings.timeout_ms.unwrap_or(config.timeout_ms) > 7_000;
    // Keep WinRT initialization off the editor's existing COM apartment.
    // Wait for posting before the short-lived editor process can exit.
    if let Ok(thread) = std::thread::Builder::new()
        .name("notification".into())
        .spawn(move || {
            // SAFETY: balance successful initialization after all WinRT objects drop.
            if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok() {
                let _ = post(&title, &body, long);
                unsafe { RoUninitialize() };
            }
        })
    {
        let _ = thread.join();
    }
}

fn post(title: &str, body: &str, long: bool) -> Result<()> {
    let xml = XmlDocument::new()?;
    xml.LoadXml(h!(r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual><audio silent="true"/></toast>"#))?;
    if long {
        xml.DocumentElement()?
            .SetAttribute(h!("duration"), h!("long"))?;
    }
    let text = xml.GetElementsByTagName(h!("text"))?;
    text.Item(0)?.SetInnerText(&HSTRING::from(title))?;
    text.Item(1)?.SetInnerText(&HSTRING::from(body))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    ToastNotificationManager::CreateToastNotifierWithId(h!("ing.ovenl.cookie_cutter"))?.Show(&toast)
}
