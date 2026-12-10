// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! The system region new documents follow (#838): the paper File › New starts on, the default
//! measurement unit and the decimal separator.
//!
//! `LANTERN_WORD_REGION` names a region outright; otherwise it is the system's regional format,
//! read once for desktop and web by [`lantern_word_ui_egui::i18n::system_region`].

/// The system region.
pub fn system() -> lantern_word_engine::Region {
    let named = std::env::var("LANTERN_WORD_REGION").ok().filter(|v| !v.trim().is_empty());
    // Runs without preferences (agents' and screenshot runs) behave the same on every machine:
    // en-US unless `LANTERN_WORD_REGION` says otherwise.
    if std::env::var_os("LANTERN_WORD_NO_PREFS").is_some() && named.is_none() {
        return lantern_word_engine::Region::default();
    }
    if let Some(tag) = named {
        return lantern_word_engine::Region::from_tag(&tag);
    }
    lantern_word_ui_egui::i18n::system_region()
}
