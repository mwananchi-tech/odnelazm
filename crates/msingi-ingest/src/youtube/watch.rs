//! Watch-page metadata: the deterministic half of the stream ↔ sitting join.
//!
//! The channel scrape and title matching only *propose* candidates — a link
//! is stored only after this module confirms the stream's exact live start
//! timestamp agrees with the sitting's date and morning/afternoon session.
//! A drifted title can therefore miss a candidate, but can never produce a
//! wrong link.

use chrono::{DateTime, FixedOffset};
use serde_json::Value;

use crate::{IngestError, Result};

const WATCH_URL: &str = "https://www.youtube.com/watch";

/// The exact start of the stream's live session, or `None` when the video
/// exposes no live broadcast details (a plain upload, an upcoming event).
pub async fn live_broadcast_start(
    client: &reqwest::Client,
    video_id: &str,
) -> Result<Option<DateTime<FixedOffset>>> {
    let html = client
        .get(format!("{WATCH_URL}?v={video_id}"))
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await
        .map_err(|e| IngestError::Embed(e.to_string()))?
        .error_for_status()
        .map_err(|e| IngestError::Embed(e.to_string()))?
        .text()
        .await
        .map_err(|e| IngestError::Embed(e.to_string()))?;

    let player = extract_player_response(&html)?;
    let start = player["microformat"]["playerMicroformatRenderer"]["liveBroadcastDetails"]
        ["startTimestamp"]
        .as_str()
        .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok());
    Ok(start)
}

/// Extract `ytInitialPlayerResponse` from watch-page HTML.
///
/// Unlike `ytInitialData` this assignment is not the last statement of its
/// script tag, so a regex bounded by `</script>` will not work. Walk to the
/// first `{` after the marker and balance braces, honouring string escapes.
pub fn extract_player_response(html: &str) -> Result<Value> {
    const MARKER: &str = "ytInitialPlayerResponse";
    let marker_at = html
        .find(MARKER)
        .ok_or_else(|| IngestError::Embed("no ytInitialPlayerResponse in the watch page".into()))?;
    let after_marker = &html[marker_at + MARKER.len()..];
    let brace_start = after_marker
        .find('{')
        .ok_or_else(|| IngestError::Embed("no JSON after ytInitialPlayerResponse".into()))?;
    let scan = after_marker.as_bytes();
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, &byte) in scan.iter().enumerate().skip(brace_start) {
        let character = byte as char;
        if escaped {
            escaped = false;
        } else if in_string {
            match character {
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else {
            match character {
                '"' => in_string = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return serde_json::from_str(&after_marker[brace_start..=offset])
                            .map_err(|e| IngestError::Embed(e.to_string()));
                    }
                }
                _ => {}
            }
        }
    }
    Err(IngestError::Embed(
        "unbalanced JSON after ytInitialPlayerResponse".into(),
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn extracts_player_response_with_braces_inside_strings() {
        let html = r#"<script>var ytInitialPlayerResponse = {"microformat": {"note": "a } b { c"}, "videoDetails": {"title": "THE } ASSEMBLY"}}; afterwards(); more();</script>"#;
        let player = extract_player_response(html).unwrap();
        assert_eq!(player["microformat"]["note"], "a } b { c");
        assert_eq!(player["videoDetails"]["title"], "THE } ASSEMBLY");
    }

    #[test]
    fn extract_errors_on_missing_or_unbalanced() {
        assert!(extract_player_response("<html></html>").is_err());
        assert!(extract_player_response("ytInitialPlayerResponse = {\"a\": 1").is_err());
    }

    #[test]
    fn reads_live_broadcast_start_from_player_response() {
        let player = json!({
            "microformat": {"playerMicroformatRenderer": {"liveBroadcastDetails": {
                "isLiveNow": false,
                "startTimestamp": "2026-11-12T11:28:20+00:00",
                "endTimestamp": "2026-11-12T15:54:51+00:00"
            }}}
        });
        let start = player["microformat"]["playerMicroformatRenderer"]
            ["liveBroadcastDetails"]["startTimestamp"]
            .as_str()
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
            .unwrap();
        assert_eq!(start.to_rfc3339(), "2026-11-12T11:28:20+00:00");
        assert_eq!(
            start.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-11-12 11:28:20"
        );

        let none = json!({"microformat": {}});
        let missing = none["microformat"]["playerMicroformatRenderer"]
            ["liveBroadcastDetails"]["startTimestamp"]
            .as_str()
            .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok());
        assert!(missing.is_none());
    }
}
