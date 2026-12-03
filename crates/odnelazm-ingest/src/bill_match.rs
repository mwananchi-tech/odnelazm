//! Lining the bill tracker's rows up with the bills discovered from Hansard.
//!
//! The two sources name the same bill differently: Hansard gives "Kenya
//! Revenue Authority Bill", the tracker gives "The Kenya Revenue Authority
//! Bill, 2026". The printed bill number is the strongest signal when both
//! sides have one, so it wins; otherwise the normalized name and year decide.

use std::collections::HashMap;

use odnelazm::BillTrackerEntry;
use uuid::Uuid;

/// Identity fields of a stored bill: enough to recognise it again on the
/// tracker, and nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillIdentity {
    pub id: Uuid,
    pub name: String,
    pub bill_number: Option<String>,
    pub year: Option<i32>,
}

/// A stored bill as the name index holds it.
#[derive(Debug, Clone, Copy)]
struct NameEntry {
    id: Uuid,
    year: Option<i32>,
    /// Whether the stored row states a printed number. A stated number that
    /// disagrees with the tracker's is proof of a different bill.
    numbered: bool,
}

/// Stored bills indexed by printed number and by normalized name.
#[derive(Debug, Default)]
pub struct BillMatcher {
    /// Number key to the bill's id and its normalized name length, used to
    /// prefer the bill's own title over a Hansard section that quotes it.
    by_number: HashMap<String, (Uuid, usize)>,
    by_name_year: HashMap<String, NameEntry>,
    by_name: HashMap<String, NameEntry>,
    count: usize,
}

impl BillMatcher {
    /// Index the stored bills. Input is sorted newest year first so a name
    /// shared across years resolves to the most recent bill.
    pub fn new(mut bills: Vec<BillIdentity>) -> Self {
        bills.sort_by_key(|bill| std::cmp::Reverse(bill.year));
        let mut matcher = Self {
            count: bills.len(),
            ..Default::default()
        };
        for bill in bills {
            let key = name_key(&bill.name);
            if let Some(number) = bill.bill_number.as_deref() {
                let number = number_key(number);
                // Several rows can share a printed number, because Hansard
                // section titles ("Message Passage Of The Sugar Bill") carry
                // the number of the bill they quote. The bill's own title is
                // the shortest, so it wins the slot.
                if !number.is_empty()
                    && matcher
                        .by_number
                        .get(&number)
                        .is_none_or(|(_, length)| key.len() < *length)
                {
                    matcher.by_number.insert(number, (bill.id, key.len()));
                }
            }
            if key.is_empty() {
                continue;
            }
            let entry = NameEntry {
                id: bill.id,
                year: bill.year,
                numbered: bill
                    .bill_number
                    .as_deref()
                    .is_some_and(|n| !number_key(n).is_empty()),
            };
            if let Some(year) = bill.year {
                matcher
                    .by_name_year
                    .entry(format!("{key}|{year}"))
                    .or_insert(entry);
            }
            matcher.by_name.entry(key).or_insert(entry);
        }
        matcher
    }

    /// How many bills were indexed.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Whether no bills were indexed at all.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Find the stored bill a tracker row describes, if we have one.
    pub fn find(&self, bill_number: Option<&str>, name: &str, year: Option<i32>) -> Option<Uuid> {
        let stated = bill_number.map(number_key).filter(|key| !key.is_empty());
        if let Some(key) = &stated
            && let Some((id, _)) = self.by_number.get(key)
        {
            return Some(*id);
        }

        let key = name_key(name);
        if key.is_empty() {
            return None;
        }
        let candidate = match year.and_then(|year| self.by_name_year.get(&format!("{key}|{year}")))
        {
            Some(candidate) => *candidate,
            None => {
                let candidate = *self.by_name.get(&key)?;
                // Years must not contradict each other when both are known.
                if year.is_some() && candidate.year.is_some() && candidate.year != year {
                    return None;
                }
                candidate
            }
        };
        // A stored row that states a different number is a different bill.
        if stated.is_some() && candidate.numbered {
            return None;
        }
        Some(candidate.id)
    }
}

/// Drop tracker rows that landed on a bill another row also landed on.
///
/// Two rows claim the same bill when our stored row has no printed number and
/// no year, so it cannot tell two years' namesakes apart. Neither row can be
/// trusted then: the caller records both as unmatched and the bill keeps the
/// stage it already had.
pub fn drop_ambiguous(
    matched: Vec<(Uuid, BillTrackerEntry)>,
) -> (Vec<(Uuid, BillTrackerEntry)>, Vec<BillTrackerEntry>) {
    let mut claims: HashMap<Uuid, usize> = HashMap::new();
    for (bill_id, _) in &matched {
        *claims.entry(*bill_id).or_default() += 1;
    }
    let mut kept = Vec::with_capacity(matched.len());
    let mut ambiguous = Vec::new();
    for (bill_id, entry) in matched {
        if claims.get(&bill_id).is_some_and(|count| *count > 1) {
            ambiguous.push(entry);
        } else {
            kept.push((bill_id, entry));
        }
    }
    (kept, ambiguous)
}

/// "National Assembly Bill No. 63 of 2026" -> "nationalassemblybillno63of2026".
/// Spacing and punctuation vary between the sources; letters and digits do not.
fn number_key(number: &str) -> String {
    number
        .to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// Strip a leading "The" and a trailing year, then keep letters and digits.
fn name_key(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let stem = lower.strip_prefix("the ").unwrap_or(&lower);
    strip_trailing_year(stem)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn strip_trailing_year(text: &str) -> String {
    let mut parts: Vec<&str> = text.split_whitespace().collect();
    if let Some(last) = parts.last().copied() {
        let digits = last.trim_matches(|c: char| !c.is_ascii_digit());
        if digits.len() == 4 && digits.chars().all(|c| c.is_ascii_digit()) {
            parts.pop();
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bill(id: u16, name: &str, number: Option<&str>, year: Option<i32>) -> BillIdentity {
        BillIdentity {
            id: Uuid::from_u128(id as u128),
            name: name.to_string(),
            bill_number: number.map(str::to_string),
            year,
        }
    }

    fn entry(name: &str, year: Option<i32>) -> BillTrackerEntry {
        BillTrackerEntry {
            tracker_url: "https://mzalendo.com/legislative-trends/bills/na/1/".to_string(),
            name: name.to_string(),
            year,
            house: None,
            bill_number: None,
            parliament: None,
            stage: None,
            stage_kind: odnelazm::BillStageKind::Unrecorded,
            stage_date: None,
            history: Vec::new(),
            document: None,
        }
    }

    #[test]
    fn matches_by_printed_number_across_spellings() {
        let matcher = BillMatcher::new(vec![bill(
            1,
            "Air Passenger Service Charge (Amendment) Bill",
            Some("National Assembly Bill No.8 of 2024"),
            Some(2024),
        )]);

        let found = matcher.find(
            Some("National Assembly Bill No. 8 of 2024"),
            "The air passenger service charge (amendment) bill, 2024",
            Some(2024),
        );

        assert_eq!(found, Some(Uuid::from_u128(1)));
    }

    #[test]
    fn matches_by_name_and_year_without_a_number() {
        let matcher = BillMatcher::new(vec![bill(
            2,
            "Kenya Revenue Authority Bill",
            None,
            Some(2026),
        )]);

        let found = matcher.find(None, "The Kenya Revenue Authority Bill, 2026", Some(2026));

        assert_eq!(found, Some(Uuid::from_u128(2)));
    }

    #[test]
    fn a_name_shared_across_years_resolves_to_the_newer_bill() {
        let matcher = BillMatcher::new(vec![
            bill(3, "Finance Bill", None, Some(2023)),
            bill(4, "Finance Bill", None, Some(2024)),
        ]);

        assert_eq!(
            matcher.find(None, "The Finance Bill, 2024", Some(2024)),
            Some(Uuid::from_u128(4))
        );
        assert_eq!(
            matcher.find(None, "The Finance Bill, 2023", Some(2023)),
            Some(Uuid::from_u128(3))
        );
    }

    #[test]
    fn the_bills_own_title_wins_when_a_hansard_section_shares_its_number() {
        let matcher = BillMatcher::new(vec![
            bill(
                6,
                "Message Passage Of The County Governments Additional Allocations Bill",
                Some("Senate Bill No. 8 of 2026"),
                Some(2026),
            ),
            bill(
                7,
                "County Governments Additional Allocations Bill",
                Some("Senate Bill No. 8 of 2026"),
                Some(2026),
            ),
        ]);

        let found = matcher.find(
            Some("Senate Bill No. 8 of 2026"),
            "The County Governments Additional Allocations Bill, 2026",
            Some(2026),
        );

        assert_eq!(found, Some(Uuid::from_u128(7)));
    }

    #[test]
    fn a_stated_number_we_do_not_hold_means_we_do_not_hold_the_bill() {
        let matcher = BillMatcher::new(vec![bill(
            9,
            "Parliamentary Pensions (Amendment) Bill",
            Some("National Assembly Bill No. 5 of 2023"),
            Some(2023),
        )]);

        // Same title, same year, different printed number: a separate bill.
        assert_eq!(
            matcher.find(
                Some("National Assembly Bill No. 15 of 2023"),
                "The Parliamentary Pensions (Amendment) Bill, 2023",
                Some(2023)
            ),
            None
        );
        // Without a number the name and year are all we have.
        assert_eq!(
            matcher.find(
                None,
                "The Parliamentary Pensions (Amendment) Bill, 2023",
                Some(2023)
            ),
            Some(Uuid::from_u128(9))
        );
    }

    #[test]
    fn a_stored_bill_without_a_number_still_matches_by_name_and_year() {
        let matcher = BillMatcher::new(vec![bill(
            10,
            "Kenya Economic Zones Bill",
            None,
            Some(2026),
        )]);

        // Hansard never captured the printed number, so there is nothing to
        // contradict the tracker's.
        assert_eq!(
            matcher.find(
                Some("National Assembly Bill No. 46 of 2026"),
                "The Kenya Economic Zones Bill, 2026",
                Some(2026)
            ),
            Some(Uuid::from_u128(10))
        );
    }

    #[test]
    fn a_namesake_from_another_year_is_not_mistaken_for_the_same_bill() {
        let matcher = BillMatcher::new(vec![bill(
            8,
            "Penal Code (Amendment) Bill",
            Some("National Assembly Bill No. 12 of 2026"),
            Some(2026),
        )]);

        // The tracker's 2022 bill has a number we never saw, and its year
        // contradicts ours, so it must not inherit the 2026 bill's stage.
        assert_eq!(
            matcher.find(
                Some("National Assembly Bill No. 56 of 2022"),
                "The Penal Code (Amendment) Bill, 2022",
                Some(2022)
            ),
            None
        );
    }

    #[test]
    fn a_stored_bill_with_no_year_still_matches_a_dated_tracker_row() {
        // Hansard gave us the title but neither the number nor the year. One
        // tracker row can still claim it; when two do, drop_ambiguous rejects
        // both.
        let matcher = BillMatcher::new(vec![bill(11, "Tribunals Bill", None, None)]);

        assert_eq!(
            matcher.find(
                Some("National Assembly Bill No. 45 of 2023"),
                "The Tribunals Bill",
                Some(2023)
            ),
            Some(Uuid::from_u128(11))
        );
        assert_eq!(
            matcher.find(None, "The Tribunals Bill, 2025", Some(2025)),
            Some(Uuid::from_u128(11))
        );
    }

    #[test]
    fn a_bill_claimed_by_two_tracker_rows_keeps_no_stage() {
        let matcher = BillMatcher::new(vec![
            bill(11, "Tribunals Bill", None, None),
            bill(12, "Finance Bill", None, Some(2024)),
        ]);
        let rows = vec![
            (
                matcher
                    .find(None, "The Tribunals Bill", Some(2023))
                    .unwrap(),
                entry("The Tribunals Bill", Some(2023)),
            ),
            (
                matcher
                    .find(None, "The Tribunals Bill, 2025", Some(2025))
                    .unwrap(),
                entry("The Tribunals Bill, 2025", Some(2025)),
            ),
            (
                matcher
                    .find(None, "The Finance Bill, 2024", Some(2024))
                    .unwrap(),
                entry("The Finance Bill, 2024", Some(2024)),
            ),
        ];

        let (kept, ambiguous) = drop_ambiguous(rows);

        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0, Uuid::from_u128(12));
        assert_eq!(ambiguous.len(), 2);
        assert!(ambiguous.iter().all(|e| e.name.contains("Tribunals")));
    }

    #[test]
    fn a_tracker_bill_we_never_debated_does_not_match() {
        let matcher = BillMatcher::new(vec![bill(5, "Finance Bill", None, Some(2024))]);

        assert_eq!(
            matcher.find(None, "The Sugar (Amendment) Bill, 2026", Some(2026)),
            None
        );
    }
}
