//! Text faces for the Soft machine window.

use egui::{Context, FontData, FontDefinitions, FontFamily};

use super::icon;

const SANS: &str = "DM Sans";
const MONO: &str = "DM Mono Regular";
const MONO_MEDIUM: &str = "DM Mono Medium";

pub fn numeric_medium() -> FontFamily {
    FontFamily::Name(MONO_MEDIUM.into())
}

/// Put the bundled faces ahead of egui's symbol and emoji fallbacks.
pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let sans = include_bytes!("../../../../assets/fonts/dmsans/DMSans[opsz,wght].ttf");
    let mono = include_bytes!("../../../../assets/fonts/dmmono/DMMono-Regular.ttf");
    let medium = include_bytes!("../../../../assets/fonts/dmmono/DMMono-Medium.ttf");
    for (name, data) in [
        (SANS, sans.as_slice()),
        (MONO, mono.as_slice()),
        (MONO_MEDIUM, medium.as_slice()),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), FontData::from_static(data).into());
    }
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, SANS.into());
    let mono = fonts.families.entry(FontFamily::Monospace).or_default();
    mono.insert(0, MONO.into());
    let mut medium = mono.clone();
    medium.insert(0, MONO_MEDIUM.into());
    fonts.families.insert(numeric_medium(), medium);
    ctx.set_fonts(fonts);
    icon::install(ctx);
}
