//! Non-blocking GitHub Releases update check and semver comparison.

use std::io::Read;
use std::time::Duration;

use serde::Deserialize;

use crate::http::{HttpTimeouts, build_http_agent};
use crate::{APP_NAME, APP_VERSION, RELEASES_URL};

const LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/PavluntiyJ/swarmplay/releases/latest";
const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RELEASE_JSON_BYTES: u64 = 1024 * 1024;

/// Notification returned when a newer GitHub release is available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateNotice {
    pub latest_version: String,
    pub release_url: String,
}

#[derive(Debug, Deserialize)]
struct LatestReleaseResponse {
    tag_name: String,
    html_url: String,
}

/// Returns `true` when `latest` represents a strictly newer semantic version than `current`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let Some(cur) = parse_semver(current) else {
        return false;
    };
    let Some(lat) = parse_semver(latest) else {
        return false;
    };

    if lat.core != cur.core {
        return lat.core > cur.core;
    }

    // Same core version: stable release is newer than a pre-release of the same core.
    cur.is_prerelease && !lat.is_prerelease
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedSemver {
    core: (u64, u64, u64),
    is_prerelease: bool,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let trimmed = raw.trim();
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);

    let without_build = without_v
        .split_once('+')
        .map(|(before, _)| before)
        .unwrap_or(without_v);

    let (core_str, is_prerelease) = match without_build.split_once('-') {
        Some((core, pre)) => (core, !pre.is_empty()),
        None => (without_build, false),
    };

    let mut parts = core_str.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = match parts.next() {
        Some(p) => p.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }

    Some(ParsedSemver {
        core: (major, minor, patch),
        is_prerelease,
    })
}

/// Queries the GitHub Releases API with a 3-second timeout and returns `Some(UpdateNotice)`
/// only when a newer release exists. Returns `None` silently on any network or parse failure.
pub fn check_for_update_non_blocking(current_version: &str) -> Option<UpdateNotice> {
    check_for_update(current_version).ok().flatten()
}

/// Like [`check_for_update_non_blocking`], but reports why a check failed, so the player
/// menu's "Check for updates" never claims "up to date" after a network error.
pub fn check_for_update(current_version: &str) -> Result<Option<UpdateNotice>, String> {
    let agent = build_http_agent(HttpTimeouts::total(UPDATE_CHECK_TIMEOUT));
    let user_agent = format!("{APP_NAME}/{APP_VERSION}");

    let response = agent
        .get(LATEST_RELEASE_API_URL)
        .set("User-Agent", &user_agent)
        .set("Accept", "application/vnd.github+json")
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(code, _) => format!("HTTP {code}"),
            ureq::Error::Transport(t) => t.to_string(),
        })?;

    if response.status() != 200 {
        return Err(format!("HTTP {}", response.status()));
    }

    // The release JSON is a few kilobytes; never read an unbounded body.
    let payload: LatestReleaseResponse =
        serde_json::from_reader(response.into_reader().take(MAX_RELEASE_JSON_BYTES))
            .map_err(|err| format!("invalid release JSON: {err}"))?;
    // The tag is shown in the player: plain printable text only.
    if payload.tag_name.len() > 64 || payload.tag_name.chars().any(char::is_control) {
        return Err("invalid release tag".to_owned());
    }
    if !is_newer_version(current_version, &payload.tag_name) {
        return Ok(None);
    }

    // Only a page under our own releases (`<RELEASES_URL>/...`, plain characters) is shown.
    let release_url = if payload
        .html_url
        .strip_prefix(RELEASES_URL)
        .is_some_and(|rest| {
            (rest.is_empty() || rest.starts_with('/'))
                && !rest.contains("..")
                && rest.bytes().all(|b| b.is_ascii_graphic())
        }) {
        payload.html_url
    } else {
        RELEASES_URL.to_owned()
    };

    Ok(Some(UpdateNotice {
        latest_version: payload
            .tag_name
            .trim()
            .strip_prefix('v')
            .or_else(|| payload.tag_name.trim().strip_prefix('V'))
            .unwrap_or(payload.tag_name.trim())
            .to_owned(),
        release_url,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.9", "1.0.0"));
        assert!(is_newer_version("0.1.0-alpha.1", "0.1.0"));
        assert!(is_newer_version("0.1.0-rc1", "v0.1.0+build42"));

        assert!(!is_newer_version("0.1.0", "0.1.0"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0-rc1"));
        assert!(!is_newer_version("0.1.0", "not-a-version"));
        assert!(!is_newer_version("invalid", "0.2.0"));
    }
}
