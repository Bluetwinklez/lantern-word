// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
use std::time::Duration;

use ureq::http::Uri;

/// An explicit destination without embedded credentials, query parameters or fragments.
pub(crate) fn destination(text: &str) -> Option<Uri> {
    let uri: Uri = text.trim().parse().ok()?;
    let allowed = uri.scheme_str() == Some("https")
        && uri.authority().is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
        && uri.query().is_none()
        && !text.contains('#');
    allowed.then_some(uri)
}

/// Use the exact destination the user authorized. A redirect must not send content elsewhere.
pub(crate) fn direct_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(60)))
        .build();
    ureq::Agent::new_with_config(config)
}
