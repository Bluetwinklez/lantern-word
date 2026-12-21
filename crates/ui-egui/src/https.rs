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

/// Whether `uri` names this computer or a private network (loopback, private and link-local
/// addresses, `localhost`, `.local`): a destination a user typed there reaches their own machine
/// or network, not a public server (L20).
pub(crate) fn is_private_host(uri: &Uri) -> bool {
    let host = uri.host().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host.ends_with(".internal") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unspecified() || (ip.segments()[0] & 0xfe00) == 0xfc00 || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Logs a warning when the destination is on this computer or a private network (L20).
pub(crate) fn warn_if_private(uri: &Uri) {
    if is_private_host(uri) {
        log::warn!("the address points at this computer or a private network: {}", uri.host().unwrap_or(""));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_loopback_hosts_are_recognized() {
        for url in [
            "https://localhost/x",
            "https://127.0.0.1/x",
            "https://[::1]/x",
            "https://10.0.0.5/x",
            "https://192.168.1.2/x",
            "https://172.16.0.1/x",
            "https://169.254.1.1/x",
            "https://printer.local/x",
            "https://[fd00::1]/x",
        ] {
            assert!(is_private_host(&destination(url).unwrap()), "{url}");
        }
        for url in ["https://example.com/x", "https://8.8.8.8/x", "https://docs.example.test/x"] {
            assert!(!is_private_host(&destination(url).unwrap()), "{url}");
        }
    }
}
