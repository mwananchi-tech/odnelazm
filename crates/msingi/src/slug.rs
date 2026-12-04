//! Short, source-neutral identifiers for sittings and member profiles.
//!
//! Slugs are what users type; the scrapers still fetch URLs. Every function
//! here also accepts a full URL or a site path and passes it through, so
//! callers never need to know which form they were given.
//!
//! | Thing | Slug | Example |
//! |---|---|---|
//! | Sitting, 2013-03-28 onwards | document id, or the older named slug | `3409`, `thursday-12th-february-2026-afternoon-sitting-2438` |
//! | Sitting, before 2013-03-28 | `<house>/<date>[-<HH-MM-SS>]` | `senate/2020-12-29-14-30-00` |
//! | Member profile | `<house>/<parliament>/<member>` | `national-assembly/13th-parliament/boss-gladys-jepkosgei` |

use std::sync::LazyLock;

use regex::Regex;

use crate::unified::types::DataSource;

const ARCHIVE_BASE: &str = "https://info.mzalendo.com";
const CURRENT_BASE: &str = "https://mzalendo.com";
const CURRENT_HANSARD_PATH: &str = "/democracy-tools/hansard/";
const ARCHIVE_SITTING_PATH: &str = "/hansard/sitting/";
const MEMBER_PROFILE_PATH: &str = "/mps-performance/";

/// An archive sitting slug: `<house>/<date>` or `<house>/<date>-<HH-MM-SS>`.
static ARCHIVE_SITTING_SLUG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(national_assembly|senate)/\d{4}-\d{2}-\d{2}(-\d{2}-\d{2}-\d{2})?$")
        .expect("invalid archive sitting slug regex")
});

/// A current sitting's document id.
static CURRENT_DOCUMENT_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+$").expect("invalid document id regex"));

/// A current sitting's named slug, e.g. `thursday-12th-february-2026-afternoon-sitting-2438`.
static CURRENT_NAMED_SLUG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)+$").expect("invalid sitting slug regex"));

/// A member profile slug: `<house>/<parliament>/<member>`.
static MEMBER_PROFILE_SLUG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(national-assembly|senate)/[a-z0-9-]+-parliament/[a-z0-9-]+$")
        .expect("invalid member profile slug regex")
});

/// Strip a known host from a URL, leaving the site path. Other inputs are returned unchanged.
fn site_path(url: &str) -> &str {
    url.strip_prefix(ARCHIVE_BASE)
        .or_else(|| url.strip_prefix(CURRENT_BASE))
        .or_else(|| url.strip_prefix("https://www.mzalendo.com"))
        .or_else(|| url.strip_prefix("http://www.mzalendo.com"))
        .or_else(|| url.strip_prefix("http://mzalendo.com"))
        .unwrap_or(url)
}

/// The slug for a sitting URL or path. Inputs that are not a recognised
/// sitting page (for example a direct Parliament PDF link) are returned unchanged.
pub fn sitting_slug(url: &str) -> String {
    let path = site_path(url);
    if let Some(rest) = path.strip_prefix(ARCHIVE_SITTING_PATH) {
        let slug = rest.trim_end_matches('/');
        if ARCHIVE_SITTING_SLUG.is_match(slug) {
            return slug.to_string();
        }
    }
    if let Some(rest) = path.strip_prefix(CURRENT_HANSARD_PATH) {
        let rest = rest.trim_end_matches('/');
        if let Some(id) = rest.strip_prefix("document/")
            && CURRENT_DOCUMENT_ID.is_match(id)
        {
            return id.to_string();
        }
        if CURRENT_NAMED_SLUG.is_match(rest) {
            return rest.to_string();
        }
    }
    url.to_string()
}

/// The slug for a member profile URL or path. Unrecognised inputs are returned unchanged.
pub fn member_slug(url: &str) -> String {
    let path = site_path(url);
    if let Some(rest) = path.strip_prefix(MEMBER_PROFILE_PATH) {
        let slug = rest.trim_end_matches('/');
        if MEMBER_PROFILE_SLUG.is_match(slug) {
            return slug.to_string();
        }
    }
    url.to_string()
}

/// Which source serves a sitting given as a slug, URL, or path.
pub(crate) fn sitting_source(input: &str) -> DataSource {
    if input.contains("info.mzalendo.com")
        || input.contains(ARCHIVE_SITTING_PATH)
        || ARCHIVE_SITTING_SLUG.is_match(input.trim_matches('/'))
    {
        DataSource::Archive
    } else {
        DataSource::Current
    }
}

/// The URL to fetch for a sitting given as a slug, URL, or path.
pub(crate) fn sitting_url(source: DataSource, input: &str) -> String {
    if input.starts_with("http") {
        return input.to_string();
    }
    match source {
        DataSource::Archive if input.starts_with('/') => format!("{ARCHIVE_BASE}{input}"),
        DataSource::Archive => format!(
            "{ARCHIVE_BASE}{ARCHIVE_SITTING_PATH}{}",
            input.trim_matches('/')
        ),
        DataSource::Current if input.starts_with('/') => {
            format!("{CURRENT_BASE}{}", input.trim_end_matches('/'))
        }
        DataSource::Current if CURRENT_DOCUMENT_ID.is_match(input.trim_matches('/')) => format!(
            "{CURRENT_BASE}{CURRENT_HANSARD_PATH}document/{}",
            input.trim_matches('/')
        ),
        DataSource::Current => format!(
            "{CURRENT_BASE}{CURRENT_HANSARD_PATH}{}",
            input.trim_matches('/')
        ),
    }
}

/// What the current scraper should fetch for a member profile given as a
/// slug, URL, or path: URLs and paths pass through, slugs become paths.
pub(crate) fn member_profile_target(input: &str) -> String {
    let trimmed = input.trim_matches('/');
    if !input.starts_with("http") && MEMBER_PROFILE_SLUG.is_match(trimmed) {
        format!("{MEMBER_PROFILE_PATH}{trimmed}/")
    } else {
        input.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(input: &str) -> (DataSource, String) {
        let source = sitting_source(input);
        (source, sitting_url(source, input))
    }

    #[test]
    fn current_document_id_resolves_to_document_page() {
        assert_eq!(
            resolve("3409"),
            (
                DataSource::Current,
                "https://mzalendo.com/democracy-tools/hansard/document/3409".to_string()
            )
        );
    }

    #[test]
    fn current_named_slug_resolves_to_hansard_page() {
        assert_eq!(
            resolve("thursday-12th-february-2026-afternoon-sitting-2438"),
            (
                DataSource::Current,
                "https://mzalendo.com/democracy-tools/hansard/thursday-12th-february-2026-afternoon-sitting-2438".to_string()
            )
        );
    }

    #[test]
    fn archive_slug_resolves_to_archive_page() {
        assert_eq!(
            resolve("national_assembly/2006-03-22-14-30-00"),
            (
                DataSource::Archive,
                "https://info.mzalendo.com/hansard/sitting/national_assembly/2006-03-22-14-30-00"
                    .to_string()
            )
        );
        assert_eq!(resolve("senate/2006-03-21").0, DataSource::Archive);
    }

    #[test]
    fn sitting_urls_and_paths_still_resolve() {
        let current = "https://mzalendo.com/democracy-tools/hansard/document/3409/";
        assert_eq!(resolve(current), (DataSource::Current, current.to_string()));

        let archive = "https://info.mzalendo.com/hansard/sitting/senate/2020-12-29-14-30-00";
        assert_eq!(resolve(archive), (DataSource::Archive, archive.to_string()));
        assert_eq!(
            resolve("/hansard/sitting/senate/2020-12-29-14-30-00"),
            (DataSource::Archive, archive.to_string())
        );
        assert_eq!(
            resolve("/democracy-tools/hansard/document/3409/"),
            (
                DataSource::Current,
                current.trim_end_matches('/').to_string()
            )
        );
    }

    #[test]
    fn sitting_slug_round_trips_through_resolution() {
        for url in [
            "/democracy-tools/hansard/document/3409/",
            "https://mzalendo.com/democracy-tools/hansard/thursday-12th-february-2026-afternoon-sitting-2438/",
            "/hansard/sitting/national_assembly/2006-03-22-14-30-00",
            "https://info.mzalendo.com/hansard/sitting/senate/2006-03-21",
        ] {
            let slug = sitting_slug(url);
            assert!(!slug.contains('.') && !slug.starts_with('/'), "{slug}");
            let (_, resolved) = resolve(&slug);
            assert_eq!(
                site_path(&resolved).trim_end_matches('/'),
                site_path(url).trim_end_matches('/')
            );
        }
    }

    #[test]
    fn unrecognised_sitting_urls_are_kept() {
        let pdf = "https://www.parliament.go.ke/sites/default/files/hansard.pdf";
        assert_eq!(sitting_slug(pdf), pdf);
    }

    #[test]
    fn member_slug_round_trips_through_resolution() {
        let url = "https://mzalendo.com/mps-performance/national-assembly/13th-parliament/boss-gladys-jepkosgei/";
        let slug = member_slug(url);
        assert_eq!(
            slug,
            "national-assembly/13th-parliament/boss-gladys-jepkosgei"
        );
        assert_eq!(
            member_profile_target(&slug),
            "/mps-performance/national-assembly/13th-parliament/boss-gladys-jepkosgei/"
        );
        assert_eq!(
            member_slug("/mps-performance/senate/12th-parliament/some-senator/"),
            "senate/12th-parliament/some-senator"
        );
    }

    #[test]
    fn member_profile_urls_and_paths_pass_through() {
        let url = "https://mzalendo.com/mps-performance/national-assembly/13th-parliament/boss-gladys-jepkosgei/";
        assert_eq!(member_profile_target(url), url);
        let path = "/mps-performance/national-assembly/13th-parliament/boss-gladys-jepkosgei/";
        assert_eq!(member_profile_target(path), path);
    }
}
