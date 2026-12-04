//! YouTube enrichment: links archived Parliament of Kenya live streams to
//! ingested sittings and stores their auto-generated transcripts.
//!
//! The channel page (`@ParliamentofKenyaChannel/streams`) is scraped the
//! same way bunge-bits' `stream_pulse` did it: plain HTML plus the
//! `ytInitialData` JSON embedded in a script tag. Title parsing only
//! *proposes* candidates; every stored link is verified against the
//! stream's exact live-start timestamp from the watch page, so title drift
//! can miss a candidate but can never produce a wrong link. Transcripts are
//! the auto-generated caption tracks, fetched through yt-dlp (YouTube's
//! timedtext endpoint is pot-gated against scraping contexts).

pub mod align;
pub mod matcher;
pub mod stream;
pub mod transcript;
pub mod watch;

pub use align::SectionAnchor;
pub use transcript::TranscriptSegment;

/// A parsed archived stream from the channel's streams page.
#[derive(Debug, Clone)]
pub struct ArchivedStream {
    pub video_id: String,
    pub title: String,
    /// Duration in seconds; 0 when the page did not report one.
    pub duration_secs: u64,
}

impl ArchivedStream {
    /// Canonical watch URL for the stream.
    pub fn watch_url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.video_id)
    }
}
