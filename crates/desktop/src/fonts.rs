//! The app's typeface: Allo by Josh Puckett (<https://allo.joshpuckett.me>),
//! version 1.2.5, bundled under the SIL Open Font License
//! (`assets/fonts/allo/OFL.txt`).

use std::borrow::Cow;

use gpui_kit::App;
use gpui_kit::component::Theme;

const FAMILY: &str = "Allo";

/// The weights the app uses. Text in any other weight is drawn in the nearest
/// of these, so add the file here when using a new one.
const FILES: [&[u8]; 4] = [
    include_bytes!("../assets/fonts/allo/Allo-Regular.otf"),
    include_bytes!("../assets/fonts/allo/Allo-Medium.otf"),
    include_bytes!("../assets/fonts/allo/Allo-SemiBold.otf"),
    include_bytes!("../assets/fonts/allo/Allo-Bold.otf"),
];

/// Load the typeface and make it the theme's. Call it after `gpui_kit::init`,
/// which sets the theme up; switching between light and dark keeps it.
pub fn init(cx: &mut App) {
    match cx.text_system().add_fonts(FILES.map(Cow::Borrowed).into()) {
        Ok(()) => Theme::update(cx, |theme| theme.font_family = FAMILY.into()),
        // The system's font still works.
        Err(e) => eprintln!("can't load the {FAMILY} typeface: {e}"),
    }
}
