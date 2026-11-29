//! Fetches a stream's auto-generated transcript via yt-dlp.
//!
//! YouTube's `timedtext` endpoint is `pot`-gated — it answers scraping
//! contexts with HTTP 200 and an empty body (verified live) — so captions
//! are fetched through yt-dlp, the same approach bunge-bits' `stream_pulse`
//! took for this channel. yt-dlp writes the `json3` subtitle directly, which
//! this module flattens into plain text.
//!
//! yt-dlp must be on `PATH` (CI installs it per run; locally
//! `brew install yt-dlp`). A missing binary degrades the target to
//! link-only mode: the sitting still gets its stream URL, and the
//! transcript is retried on a later run. An optional cookies file for
//! bot-walled contexts can be provided via `YTDLP_COOKIES`.

use std::path::PathBuf;

use serde::Deserialize;
use uuid::Uuid;

use crate::{IngestError, Result};

/// One timestamped caption line from the stream's auto-generated
/// transcript: the moment in the stream it starts (milliseconds from the
/// stream's beginning) and the caption text for that moment. Bunge Hub
/// uses `start_ms` to seek the embedded stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSegment {
    pub start_ms: i64,
    pub text: String,
}

/// Derive the flattened reading text stored in
/// `sittings.youtube_transcript` from the canonical segments.
pub fn segments_text(segments: &[TranscriptSegment]) -> String {
    let text = segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    text.trim().to_owned()
}

/// Fetch the auto-generated English transcript for a stream, or `None` when
/// the video has no auto-captions (or yt-dlp is unavailable — link-only
/// mode, retried on a later run).
pub async fn fetch_transcript(video_url: &str) -> Result<Option<Vec<TranscriptSegment>>> {
    let output_dir = std::env::temp_dir().join(format!("odnelazm-ytdlp-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&output_dir)
        .map_err(|e| IngestError::Embed(format!("failed to create temp dir: {e}")))?;
    let result = fetch_into(&output_dir, video_url).await;
    let _ = std::fs::remove_dir_all(&output_dir);
    result
}

async fn fetch_into(
    output_dir: &PathBuf,
    video_url: &str,
) -> Result<Option<Vec<TranscriptSegment>>> {
    let output_template = output_dir
        .join("%(id)s")
        .to_str()
        .ok_or_else(|| IngestError::Embed("temp path is not valid UTF-8".into()))?
        .to_owned();

    let mut command = tokio::process::Command::new("yt-dlp");
    command
        .args([
            "--skip-download",
            "--write-auto-sub",
            "--sub-format",
            "json3",
            "--sub-langs",
            "en.*",
            "--output",
            &output_template,
            video_url,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Ok(cookies) = std::env::var("YTDLP_COOKIES")
        && !cookies.trim().is_empty()
    {
        command.args(["--cookies", cookies.trim()]);
    }

    let output =
        match tokio::time::timeout(std::time::Duration::from_secs(300), command.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                // Link-only mode: report no transcript; retried next run.
                return Ok(None);
            }
            Ok(Err(error)) => return Err(IngestError::Embed(error.to_string())),
            Err(_) => {
                return Err(IngestError::Embed(
                    "yt-dlp transcript fetch timed out after 300s".into(),
                ));
            }
        };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.trim().lines().last().unwrap_or_default();
        return Err(IngestError::Embed(format!("yt-dlp failed: {tail}")));
    }

    let json3 = std::fs::read_dir(output_dir)
        .map_err(|e| IngestError::Embed(e.to_string()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json3"));
    let Some(json3) = json3 else {
        // yt-dlp succeeded but produced no subtitle: the video has no
        // auto-captions.
        return Ok(None);
    };
    let body = std::fs::read_to_string(&json3).map_err(|e| IngestError::Embed(e.to_string()))?;
    Ok(parse_json3(&body))
}

/// Parse a `json3` subtitle document into timestamped segments. Events
/// without a start time or without segments (formatting markers) are
/// skipped; segments whose text is empty after trimming are dropped.
pub fn parse_json3(body: &str) -> Option<Vec<TranscriptSegment>> {
    #[derive(Deserialize)]
    struct Json3 {
        #[serde(default)]
        events: Vec<Event>,
    }
    #[derive(Deserialize)]
    struct Event {
        #[serde(rename = "tStartMs", default)]
        start_ms: Option<i64>,
        #[serde(default)]
        segs: Option<Vec<Seg>>,
    }
    #[derive(Deserialize)]
    struct Seg {
        #[serde(rename = "utf8", default)]
        utf8: Option<String>,
    }

    let parsed: Json3 = serde_json::from_str(body).ok()?;
    let mut segments = Vec::new();
    for event in parsed.events {
        let Some(start_ms) = event.start_ms else {
            continue;
        };
        let Some(segs) = event.segs else {
            continue;
        };
        let text = segs
            .iter()
            .filter_map(|seg| seg.utf8.as_deref())
            .collect::<String>()
            .trim()
            .to_owned();
        if text.is_empty() {
            continue;
        }
        segments.push(TranscriptSegment { start_ms, text });
    }
    (!segments.is_empty()).then_some(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timestamped_segments_and_derives_text() {
        let body = r#"{"events":[
            {"tStartMs": 0, "segs": [{"utf8": "The House met at "}, {"utf8": "2.30 p.m."}]},
            {"tStartMs": 5000, "segs": [{"utf8": "Prayers.\n"}]},
            {"segs": [{"utf8": "formatting marker without a start"}]},
            {"tStartMs": 9000, "segs": [{"utf8": "   "}]}
        ]}"#;
        let segments = parse_json3(body).unwrap();
        assert_eq!(
            segments,
            vec![
                TranscriptSegment {
                    start_ms: 0,
                    text: "The House met at 2.30 p.m.".to_owned()
                },
                TranscriptSegment {
                    start_ms: 5000,
                    text: "Prayers.".to_owned()
                },
            ]
        );
        let text = segments_text(&segments);
        assert_eq!(text, "The House met at 2.30 p.m.\nPrayers.");
        assert!(parse_json3(r#"{"events":[]}"#).is_none());
    }

    #[test]
    fn json3_with_no_segments_still_yields_nothing() {
        let body = r#"{"events":[{"tStartMs": 0}, {"tStartMs": 1000, "segs": null}]}"#;
        assert!(parse_json3(body).is_none());
    }
}
