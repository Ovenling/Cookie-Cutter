//! Keep the UI's text fonts without embedding egui's emoji fallback fonts.
use egui::{Context, FontData, FontDefinitions, FontFamily};

fn definitions() -> FontDefinitions {
    let mut fonts = FontDefinitions::empty();
    fonts.font_data.insert(
        "Ubuntu-Light".into(),
        FontData::from_static(epaint_default_fonts::UBUNTU_LIGHT).into(),
    );
    fonts.font_data.insert(
        "Hack".into(),
        FontData::from_static(epaint_default_fonts::HACK_REGULAR).into(),
    );
    fonts.font_data.insert(
        crate::icons::FONT_NAME.into(),
        FontData::from_static(crate::icons::FONT_DATA).into(),
    );
    fonts.families.insert(
        FontFamily::Name(crate::icons::FONT_NAME.into()),
        vec![crate::icons::FONT_NAME.into()],
    );
    fonts
        .families
        .insert(FontFamily::Proportional, vec!["Ubuntu-Light".into()]);
    fonts.families.insert(
        FontFamily::Monospace,
        vec!["Hack".into(), "Ubuntu-Light".into()],
    );
    fonts
}

pub fn context() -> Context {
    let ctx = Context::default();
    ctx.set_fonts(definitions());
    ctx
}

pub fn settings_context() -> Context {
    let mut fonts = definitions();
    fonts.font_data.insert(
        "Settings Inter".into(),
        FontData::from_static(include_bytes!("../assets/settings/Inter-Regular.ttf")).into(),
    );
    fonts.font_data.insert(
        "Settings Inter Bold".into(),
        FontData::from_static(include_bytes!("../assets/settings/Inter-Bold.ttf")).into(),
    );
    fonts
        .families
        .get_mut(&FontFamily::Proportional)
        .unwrap()
        .insert(0, "Settings Inter".into());
    fonts.families.insert(
        FontFamily::Name("Settings heading".into()),
        vec!["Settings Inter Bold".into(), "Settings Inter".into()],
    );
    ovenling_ui::register_section_font(
        &mut fonts,
        FontData::from_static(include_bytes!("../assets/settings/Inter-SemiBold.ttf")),
    );
    let ctx = Context::default();
    ctx.set_fonts(fonts);
    ctx
}
