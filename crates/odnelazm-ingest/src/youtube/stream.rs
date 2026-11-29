//! Scrapes the Parliament of Kenya channel's archived streams.
//!
//! Ported from bunge-bits' `stream_pulse` scraper: the channel's `/streams`
//! page embeds a `ytInitialData` JSON object in a script tag; the archived
//! videos live in `richGridRenderer` grids across the page tabs. Scraping
//! needs no API key.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::{IngestError, Result};

use super::ArchivedStream;

pub const CHANNEL_STREAMS_URL: &str = "https://www.youtube.com/@ParliamentofKenyaChannel/streams";

static YT_INITIAL_DATA_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<script[^>]*>\s*var\s+ytInitialData\s*=\s*(\{.*?\});\s*</script>")
        .expect("invalid ytInitialData regex")
});

/// Sits-in-all-tabs variant of bunge-bits' parser: instead of assuming the
/// streams live at a fixed tab index, walk every tab's grid and collect all
/// video entries — page layouts shift, and the parse is cheap.
///
/// Two item shapes are supported, because the channel page changed in 2026:
/// the legacy `richItemRenderer.content.videoRenderer` (bunge-bits' era) and
/// the current `richItemRenderer.content.lockupViewModel` redesign.
pub fn parse_streams(json: &Value) -> Vec<ArchivedStream> {
    let mut streams = Vec::new();
    let Some(tabs) = json["contents"]["twoColumnBrowseResultsRenderer"]["tabs"].as_array() else {
        return streams;
    };
    for tab in tabs {
        let Some(contents) = tab["tabRenderer"]["content"]["richGridRenderer"]["contents"]
            .as_array()
            .map(|contents| {
                // Keep the Value, not the Map: indexing a Map panics on a
                // missing key, while indexing a Value yields Null.
                contents
                    .iter()
                    .map(|item| &item["richItemRenderer"]["content"])
            })
        else {
            continue;
        };
        for content in contents {
            if let Ok(renderer) =
                serde_json::from_value::<VideoRenderer>(content["videoRenderer"].clone())
                && let Some(stream) = archived_stream_from_video_renderer(renderer)
            {
                streams.push(stream);
            } else if let Some(stream) = archived_stream_from_lockup(&content["lockupViewModel"]) {
                streams.push(stream);
            }
        }
    }
    streams
}

/// Legacy page shape (bunge-bits' era): live events carry `upcomingEventData`
/// and no duration; short clips are filtered like every other shape.
fn archived_stream_from_video_renderer(renderer: VideoRenderer) -> Option<ArchivedStream> {
    if renderer.upcoming_event_data.is_some() {
        return None;
    }
    let title = renderer.title.runs.first().map(|run| run.text.clone())?;
    let duration_text = renderer.length_text.map(|text| text.simple_text)?;
    let duration_secs = parse_duration_to_seconds(&duration_text)?;
    (duration_secs >= 600).then_some(ArchivedStream {
        video_id: renderer.video_id,
        title,
        duration_secs,
    })
}

/// Current page shape: `lockupViewModel` with `contentId` as the video id,
/// the title under the metadata view model, and the duration in a thumbnail
/// badge. Live/upcoming items expose no duration badge and are skipped.
fn archived_stream_from_lockup(lockup: &Value) -> Option<ArchivedStream> {
    if !lockup["contentType"].as_str()?.ends_with("VIDEO") {
        return None;
    }
    let video_id = lockup["contentId"].as_str()?.to_owned();
    let title = lockup["metadata"]["lockupMetadataViewModel"]["title"]["content"]
        .as_str()?
        .to_owned();
    let duration_text = find_duration_badge(&lockup["contentImage"])?;
    let duration_secs = parse_duration_to_seconds(&duration_text)?;
    (duration_secs >= 600).then_some(ArchivedStream {
        video_id,
        title,
        duration_secs,
    })
}

/// Recursively find a `thumbnailBadgeViewModel` whose text looks like a
/// duration (`H:MM:SS` or `M:SS`).
fn find_duration_badge(node: &Value) -> Option<String> {
    static DURATION_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\d+:\d{2}(:\d{2})?$").expect("valid duration badge regex"));
    let badge = node
        .get("thumbnailBadgeViewModel")
        .filter(|badge| DURATION_RE.is_match(badge["text"].as_str().unwrap_or_default()))
        .map(|badge| badge["text"].as_str().unwrap_or_default().to_owned());
    if badge.is_some() {
        return badge;
    }
    if let Some(array) = node.as_array() {
        for element in array {
            if let Some(found) = find_duration_badge(element) {
                return Some(found);
            }
        }
    }
    if let Some(object) = node.as_object() {
        for value in object.values() {
            if let Some(found) = find_duration_badge(value) {
                return Some(found);
            }
        }
    }
    None
}

fn parse_duration_to_seconds(duration: &str) -> Option<u64> {
    let parts: Vec<u64> = duration
        .split(':')
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();
    match parts[..] {
        [h, m, s] => Some(h * 3600 + m * 60 + s),
        [m, s] => Some(m * 60 + s),
        [s] => Some(s),
        _ => None,
    }
}

/// Extract the `ytInitialData` JSON from a channel page's HTML.
pub fn extract_initial_data(html: &str) -> Result<Value> {
    YT_INITIAL_DATA_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .and_then(|matched| serde_json::from_str(matched.as_str()).ok())
        .ok_or_else(|| {
            IngestError::Embed("failed to extract ytInitialData from the channel page".into())
        })
}

/// Scrape the channel's archived streams over HTTP.
pub async fn scrape_channel(client: &reqwest::Client) -> Result<Vec<ArchivedStream>> {
    let html = client
        .get(CHANNEL_STREAMS_URL)
        .header("Accept-Language", "en-US,en;q=0.9")
        .header(
            "User-Agent",
            "odnelazm-pipeline (https://github.com/mwananchi-tech/odnelazm)",
        )
        .send()
        .await
        .map_err(|e| IngestError::Embed(e.to_string()))?
        .error_for_status()
        .map_err(|e| IngestError::Embed(e.to_string()))?
        .text()
        .await
        .map_err(|e| IngestError::Embed(e.to_string()))?;
    let json = extract_initial_data(&html)?;
    Ok(parse_streams(&json))
}

#[derive(Deserialize)]
struct VideoRenderer {
    #[serde(rename = "videoId")]
    video_id: String,
    title: TextRuns,
    #[serde(rename = "lengthText")]
    length_text: Option<SimpleText>,
    #[serde(rename = "upcomingEventData")]
    upcoming_event_data: Option<Value>,
}

#[derive(Deserialize)]
struct TextRuns {
    runs: Vec<TextRun>,
}

#[derive(Deserialize)]
struct TextRun {
    text: String,
}

#[derive(Deserialize)]
struct SimpleText {
    #[serde(rename = "simpleText")]
    simple_text: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn grid_item(video_id: &str, title: &str, duration: Option<&str>, live: bool) -> Value {
        let mut renderer = json!({
            "videoId": video_id,
            "title": {"runs": [{"text": title}]},
        });
        if let Some(duration) = duration {
            renderer["lengthText"] = json!({"simpleText": duration});
        }
        if live {
            renderer["upcomingEventData"] = json!({"startTime": "123"});
        }
        json!({
            "richItemRenderer": {"content": {"videoRenderer": renderer}}
        })
    }

    fn lockup_item(video_id: &str, title: &str, duration: Option<&str>) -> Value {
        let mut lockup = json!({
            "contentId": video_id,
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "metadata": {"lockupMetadataViewModel": {"title": {"content": title}}},
            "contentImage": {"thumbnailViewModel": {"overlays": []}},
        });
        if let Some(duration) = duration {
            lockup["contentImage"]["thumbnailViewModel"]["overlays"] = json!([{
                "thumbnailBottomOverlayViewModel": {"badges": [
                    {"thumbnailBadgeViewModel": {"text": duration}}
                ]}
            }]);
        }
        json!({
            "richItemRenderer": {"content": {"lockupViewModel": lockup}}
        })
    }

    fn page(items: Vec<Value>) -> Value {
        json!({
            "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [
                {"tabRenderer": {"content": {"richGridRenderer": {"contents": items}}}}
            ]}}
        })
    }

    #[test]
    fn parses_current_lockup_shape_and_skips_live_and_short_clips() {
        // The late-2026 channel redesign: verbatim title from the live page,
        // live events expose no duration badge, tiny fragments stay noise.
        let page = page(vec![
            lockup_item(
                "lock-1",
                "THE NATIONAL ASSEMBLY PROCEEDINGS, THURSDAY,  NOVEMBER 26TH,  2026,  AFTERNOON.",
                Some("4:19:41"),
            ),
            lockup_item("lock-live", "UPCOMING", None),
            lockup_item("lock-tiny", "SOME FRAGMENT", Some("0:34")),
            lockup_item(
                "lock-2",
                "The Senate Plenary, Thursday  26th November 2026. Afternoon Session",
                Some("4:03:30"),
            ),
        ]);

        let streams = parse_streams(&page);
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].video_id, "lock-1");
        assert_eq!(streams[0].duration_secs, 4 * 3600 + 19 * 60 + 41);
        assert!(streams[0].title.contains("NOVEMBER 26TH"));
        assert_eq!(streams[1].video_id, "lock-2");
    }

    #[test]
    fn parses_archived_streams_and_skips_live_and_short_clips() {
        let page = page(vec![
            grid_item(
                "na-1",
                "THE NATIONAL ASSEMBLY PROCEEDING WEDNESDAY, FEBRUARY 18, 2026 MORNING",
                Some("4:37:08"),
                false,
            ),
            grid_item("live-1", "UPCOMING", None, true),
            grid_item("short-1", "SOME CLIP", Some("3:59"), false),
            grid_item(
                "senate-1",
                "The Senate Plenary || Wednesday 18th February 2026|| Morning Session",
                Some("2:12:26"),
                false,
            ),
        ]);

        let streams = parse_streams(&page);
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].video_id, "na-1");
        assert_eq!(streams[0].duration_secs, 4 * 3600 + 37 * 60 + 8);
        assert_eq!(streams[1].video_id, "senate-1");
        assert_eq!(
            streams[0].watch_url(),
            "https://www.youtube.com/watch?v=na-1"
        );
    }

    #[test]
    fn walks_every_tab_not_just_a_fixed_index() {
        let page = json!({
            "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [
                {"tabRenderer": {"content": {}}},
                {"tabRenderer": {"content": {"richGridRenderer": {"contents": [
                    grid_nested("vid-a", "TAB TWO STREAM", "1:00:00")
                ]}}}},
                {"tabRenderer": {"content": {"richGridRenderer": {"contents": [
                    grid_nested("vid-b", "TAB THREE STREAM", "2:00:00")
                ]}}}}
            ]}}
        });

        fn grid_nested(video_id: &str, title: &str, duration: &str) -> Value {
            grid_item(video_id, title, Some(duration), false)
        }

        let streams = parse_streams(&page);
        assert_eq!(streams.len(), 2);
        assert!(streams.iter().any(|s| s.video_id == "vid-b"));
    }

    #[test]
    fn extracts_initial_data_from_html() {
        let html = r#"
            <html><head><script nonce="abc">
                var ytInitialData = {"contents": {"twoColumnBrowseResultsRenderer": {}}};
            </script></head><body></body></html>
        "#;
        let json = extract_initial_data(html).unwrap();
        assert!(json["contents"]["twoColumnBrowseResultsRenderer"].is_object());

        assert!(extract_initial_data("<html><body>nothing</body></html>").is_err());
    }
}
