//! Aligns the official transcript's section boundaries against the stream's
//! auto-generated caption timeline, producing per-section start timestamps
//! that Bunge Hub renders as tap-to-seek chips.
//!
//! The official transcript and the video cover the same sitting in the same
//! order, so alignment walks both streams forward: every boundary is probed
//! with (a) the opening words of its first substantive contribution and
//! (b) its title — presiding officers regularly announce the next order
//! aloud. A probe matches when its normalised form appears verbatim in the
//! normalised caption corpus at or after the previous boundary's timestamp
//! (occurrences earlier in the stream — a sitting summary that enumerates
//! the day's orders, for instance — are skipped). Unmatched boundaries are
//! simply omitted: a missing chip, never a wrong jump.

use odnelazm::HansardSitting;

use super::transcript::TranscriptSegment;

/// A confidently aligned boundary: where in the stream a section (or
/// subsection) begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionAnchor {
    pub section_type: String,
    pub subsection_title: Option<String>,
    pub start_ms: i64,
}

/// Normalise text for matching: lowercase, non-alphanumerics to spaces,
/// collapsed. Smart quotes, honorific periods, and caption artefacts all
/// fall away on both sides, so "Hon. Wetang'ula" and "hon wetang ula"
/// normalise identically.
fn normalize_text(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The caption corpus: the normalised caption text — space-padded so
/// probes always match on token boundaries — with a parallel timeline
/// giving the source segment's timestamp for every byte.
struct CaptionCorpus {
    text: String,
    position_ms: Vec<i64>,
}

impl CaptionCorpus {
    fn from_segments(segments: &[TranscriptSegment]) -> Self {
        let mut text = String::new();
        let mut position_ms = Vec::new();
        for segment in segments {
            let normalized = normalize_text(&segment.text);
            if normalized.is_empty() {
                continue;
            }
            text.push(' ');
            position_ms.push(segment.start_ms);
            for _ in 0..normalized.len() {
                position_ms.push(segment.start_ms);
            }
            text.push_str(&normalized);
        }
        if !text.is_empty() {
            text.push(' ');
            position_ms.push(position_ms.last().copied().unwrap_or(0));
        }
        Self { text, position_ms }
    }

    /// The timestamp of the first occurrence of `probe` whose caption is at
    /// or after `not_before_ms`, walking past earlier occurrences (which
    /// are typically a sitting summary enumerating the day's orders).
    fn find_from(&self, probe: &str, not_before_ms: i64) -> Option<i64> {
        if probe.is_empty() || self.text.is_empty() {
            return None;
        }
        let needle = format!(" {probe} ");
        let mut from = 0;
        while let Some(offset) = self.text[from..].find(&needle) {
            // The byte after the needle's leading space is the first probe
            // character; position_ms covers the padded text exactly.
            let first_char = from + offset + 1;
            let ms = *self.position_ms.get(first_char)?;
            if ms >= not_before_ms {
                return Some(ms);
            }
            from = first_char;
        }
        None
    }
}

/// Caption positions this early in the stream are the opening preamble:
/// dead air, the sitting summary that enumerates the day's orders, and
/// prayers. A title announced there is almost always the enumeration, not
/// the section itself, so title probes search from beyond it. Opener probes
/// quote 12 words of debate and cannot appear in a summary, so they search
/// from the cursor.
const PREAMBLE_MS: i64 = 120_000;

/// A probe and where it is allowed to match.
struct Probe {
    text: String,
    skip_preamble: bool,
}

/// The distinctive probe strings for one boundary, in preference order.
fn probes_for(title: &str, opening_contribution: Option<&str>) -> Vec<Probe> {
    let mut probes = Vec::new();

    // The opening words of the boundary's first substantive contribution:
    // generic-looking, but a 12-word run of debate text appears at most
    // once in the sitting.
    if let Some(content) = opening_contribution {
        let normalized = normalize_text(content);
        let tokens: Vec<&str> = normalized.split(' ').take(12).collect();
        if tokens.len() >= 6 {
            probes.push(Probe {
                text: tokens.join(" "),
                skip_preamble: false,
            });
        }
    }

    // The title itself, when it is distinctive enough that announcing it
    // aloud would match exactly once; one-word titles like "PAPERS" match
    // everywhere and are skipped. Title matches are excluded from the
    // opening preamble, where the sitting summary enumerates every order.
    let title_probe = normalize_text(title);
    if title_probe.split(' ').count() >= 3 && title_probe.len() >= 15 {
        probes.push(Probe {
            text: title_probe,
            skip_preamble: true,
        });
    }

    probes
}

/// The first contribution text worth probing: enough normalised words to
/// form a distinctive run.
fn opening_contribution(contribution_texts: &[String]) -> Option<&str> {
    contribution_texts
        .iter()
        .map(String::as_str)
        .find(|content| normalize_text(content).split(' ').count() >= 6)
}

struct Aligner {
    corpus: CaptionCorpus,
    anchors: Vec<SectionAnchor>,
    cursor_ms: i64,
}

impl Aligner {
    fn boundary(
        &mut self,
        section_type: &str,
        subsection_title: Option<&str>,
        title: &str,
        contribution_texts: &[String],
    ) {
        // A sitting can repeat a section type (a second ADJOURNMENT, say),
        // and the identity (section_type, subsection_title) is unique in
        // the store. Keep the earliest occurrence and skip the rest.
        if self.anchors.iter().any(|anchor| {
            anchor.section_type == section_type
                && anchor.subsection_title.as_deref() == subsection_title
        }) {
            return;
        }
        let opening = opening_contribution(contribution_texts);
        for probe in probes_for(title, opening) {
            let not_before_ms = if probe.skip_preamble {
                self.cursor_ms.max(PREAMBLE_MS)
            } else {
                self.cursor_ms
            };
            if let Some(start_ms) = self.corpus.find_from(&probe.text, not_before_ms) {
                self.anchors.push(SectionAnchor {
                    section_type: section_type.to_owned(),
                    subsection_title: subsection_title.map(str::to_owned),
                    start_ms,
                });
                self.cursor_ms = start_ms;
                return;
            }
        }
    }
}

/// Align a sitting's official sections against its caption segments.
/// Boundaries are processed in transcript order and matches must be
/// monotonically increasing in the video timeline, so the two streams
/// never cross.
pub fn align_sitting(
    sitting: &HansardSitting,
    segments: &[TranscriptSegment],
) -> Vec<SectionAnchor> {
    let mut aligner = Aligner {
        corpus: CaptionCorpus::from_segments(segments),
        anchors: Vec::new(),
        cursor_ms: 0,
    };
    for section in &sitting.sections {
        let section_openings: Vec<String> = section
            .contributions
            .iter()
            .map(|contribution| contribution.content.clone())
            .collect();
        aligner.boundary(
            &section.section_type,
            None,
            &section.section_type,
            &section_openings,
        );
        for subsection in &section.subsections {
            let openings: Vec<String> = subsection
                .contributions
                .iter()
                .map(|contribution| contribution.content.clone())
                .collect();
            aligner.boundary(
                &section.section_type,
                Some(&subsection.title),
                &subsection.title,
                &openings,
            );
        }
    }
    aligner.anchors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start_ms: i64, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            start_ms,
            text: text.to_owned(),
        }
    }

    fn contribution(speaker: &str, content: &str) -> odnelazm::Contribution {
        odnelazm::Contribution {
            speaker_name: speaker.to_owned(),
            speaker_role: None,
            speaker_url: None,
            content: content.to_owned(),
            procedural_notes: Vec::new(),
        }
    }

    fn section(
        section_type: &str,
        subsections: Vec<(&str, Vec<odnelazm::Contribution>)>,
    ) -> odnelazm::HansardSection {
        odnelazm::HansardSection {
            section_type: section_type.to_owned(),
            subsections: subsections
                .into_iter()
                .map(|(title, contributions)| odnelazm::HansardSubsection {
                    title: title.to_owned(),
                    contributions,
                })
                .collect(),
            contributions: Vec::new(),
        }
    }

    fn sitting_with(sections: Vec<odnelazm::HansardSection>) -> HansardSitting {
        HansardSitting {
            house: odnelazm::House::NationalAssembly,
            date: chrono::NaiveDate::from_ymd_opt(2026, 11, 19).unwrap(),
            url: "https://mzalendo.com/democracy-tools/hansard/document/test/".to_owned(),
            session_type: "Afternoon Sitting".to_owned(),
            sections,
            source: odnelazm::DataSource::Current,
            day_of_week: Some("Thursday".to_owned()),
            start_time: None,
            end_time: None,
            parliament_number: None,
            session_number: None,
            speaker_in_chair: None,
            summary: None,
            sentiment: None,
            pdf_url: None,
        }
    }

    #[test]
    fn normalisation_collapses_punctuation_and_case() {
        assert_eq!(
            normalize_text("Hon. Wetang'ula rose — “Next Order!”"),
            "hon wetang ula rose next order"
        );
        assert_eq!(
            normalize_text("Gakoe–Kinale road, 40km"),
            "gakoe kinale road 40km"
        );
    }

    #[test]
    fn aligns_opening_lines_in_order() {
        // Caption stream with deliberate ASR mangling: punctuation gone,
        // honorifics merged — exactly what normalization must absorb.
        let segments = vec![
            segment(0, "the House met at 2.30 p.m. prayers were said"),
            segment(
                60_000,
                "thank you hon deputy speaker i rise to seek a statement regarding the delayed upgrading of the gakoe kinale road",
            ),
            segment(
                3_600_000,
                "i beg to move that the online safety bill national assembly bill number 69 of 2026 be now read a second time",
            ),
        ];
        let sitting = sitting_with(vec![
            section(
                "QUESTIONS AND STATEMENTS",
                vec![(
                    "Status of the Upgrading of the Gakoe-Kinale Road in Kiambu County",
                    vec![contribution(
                        "Hon. (Eng.) Karanja Mwangi",
                        "Thank you, Hon. Deputy Speaker. I rise to seek a statement regarding the delayed upgrading of the Gakoe–Kinale road",
                    )],
                )],
            ),
            section(
                "BILLS",
                vec![(
                    "Second Reading of the Online Safety Bill",
                    vec![contribution(
                        "Hon. Majority Leader",
                        "I beg to move that the Online Safety Bill, National Assembly Bill Number 69 of 2026, be now read a Second Time",
                    )],
                )],
            ),
        ]);

        let anchors = align_sitting(&sitting, &segments);
        assert_eq!(anchors.len(), 2, "both subsections align: {anchors:?}");
        assert_eq!(anchors[0].start_ms, 60_000);
        assert_eq!(
            anchors[0].subsection_title.as_deref(),
            Some("Status of the Upgrading of the Gakoe-Kinale Road in Kiambu County")
        );
        assert_eq!(anchors[1].start_ms, 3_600_000);
        assert_eq!(anchors[1].section_type, "BILLS");
    }

    #[test]
    fn skips_title_occurrences_in_the_sitting_summary() {
        // The stream opens with an announcer enumerating the day's orders
        // — every title appears at 0s — before the real sections happen.
        let segments = vec![
            segment(
                0,
                "this afternoon the house will consider questions and statements followed by the adoption of the committee report",
            ),
            segment(300_000, "we now move to questions and statements"),
            segment(
                1_800_000,
                "the next order is adoption of the committee report",
            ),
        ];
        let sitting = sitting_with(vec![
            section(
                "QUESTIONS AND STATEMENTS",
                vec![(
                    "Status of a Road",
                    vec![contribution(
                        "Hon. Member",
                        "Thank you Hon Speaker I rise to ask about the status of a road in my constituency",
                    )],
                )],
            ),
            section(
                "MOTIONS",
                vec![(
                    "Adoption of the Committee Report",
                    vec![contribution(
                        "Hon. Chairperson",
                        "Thank you Hon Speaker I beg to move the adoption of the committee report",
                    )],
                )],
            ),
        ]);

        let anchors = align_sitting(&sitting, &segments);
        assert_eq!(anchors.len(), 2, "{anchors:?}");
        // First section: the opening contribution probe does not appear in
        // the captions (they only contain the announcement), but the title
        // "questions and statements" matches its real announcement at 300s,
        // not the summary enumeration at 0s.
        assert_eq!(anchors[0].start_ms, 300_000);
        // Second section: title probe matches at 1,800s.
        assert_eq!(anchors[1].start_ms, 1_800_000);
    }

    #[test]
    fn repeated_section_types_keep_only_the_earliest_anchor() {
        // Real sittings repeat section types (adjournment notices, a second
        // motions block); the store identity is unique per (section, title),
        // so only the earliest occurrence survives.
        let segments = vec![
            segment(0, "prayers"),
            segment(
                300_000,
                "i beg to move that this house do adjourn to a day to be fixed",
            ),
            segment(
                2_400_000,
                "i beg to move that this house do adjourn again at this hour",
            ),
        ];
        let sitting = sitting_with(vec![
            section(
                "MOTIONS",
                vec![(
                    "Adjournment of the House",
                    vec![contribution(
                        "Hon. Leader",
                        "I beg to move that this House do adjourn to a day to be fixed.",
                    )],
                )],
            ),
            section(
                "MOTIONS",
                vec![(
                    "Adjournment of the House",
                    vec![contribution(
                        "Hon. Leader",
                        "I beg to move that this House do adjourn again at this hour.",
                    )],
                )],
            ),
        ]);

        let anchors = align_sitting(&sitting, &segments);
        assert_eq!(anchors.len(), 1, "{anchors:?}");
        assert_eq!(anchors[0].start_ms, 300_000);
    }

    #[test]
    fn unmatchable_boundaries_are_omitted_not_misplaced() {
        let segments = vec![
            segment(0, "the House met and prayers were said"),
            segment(
                500_000,
                "some unrelated debate that matches nothing in the transcript",
            ),
        ];
        let sitting = sitting_with(vec![section(
            "ADJOURNMENT",
            vec![(
                "The House stands adjourned",
                vec![contribution(
                    "Hon. Speaker",
                    "The House stands adjourned until tomorrow",
                )],
            )],
        )]);

        let anchors = align_sitting(&sitting, &segments);
        assert!(anchors.is_empty(), "nothing matched: {anchors:?}");
    }

    #[test]
    fn generic_openers_still_match_via_long_probes() {
        // "Thank you, Hon. Speaker" opens many contributions; the 12-word
        // probe is distinctive enough to hit only the right moment.
        let segments = vec![
            segment(0, "prayers"),
            segment(
                120_000,
                "thank you hon speaker i rise to support this amendment on behalf of the committee",
            ),
            segment(
                400_000,
                "thank you hon speaker my second point concerns the funding shortfall",
            ),
        ];
        let sitting = sitting_with(vec![section(
            "MOTIONS",
            vec![(
                "Adoption of the Committee Report",
                vec![contribution(
                    "Hon. Chairperson",
                    "Thank you, Hon. Speaker. I rise to support this amendment on behalf of the Committee.",
                )],
            )],
        )]);

        let anchors = align_sitting(&sitting, &segments);
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].start_ms, 120_000);
    }
}
