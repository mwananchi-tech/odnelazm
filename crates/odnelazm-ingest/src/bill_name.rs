//! Correcting bill names that were derived from Hansard section headings.
//!
//! Hansard names a bill by whatever the day's agenda called it ("Message
//! Passage Of The County Governments Additional Allocations Bill"), so one
//! bill arrives under several names and the same debate is recorded twice.
//! This module strips the procedural wording, prefers the tracker's official
//! title when it is safe to, and plans the renames and merges that bring the
//! stored rows into line.
//!
//! The rules are deterministic: no model decides a name, so the same rows
//! and tracker pages always produce the same plan.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use uuid::Uuid;

/// Where a corrected name came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    /// The stored name is already right.
    Unchanged,
    /// The stored name was a transcript artifact; the cleaned form replaces it.
    Transcript,
    /// The tracker's official title replaces the stored name.
    Tracker,
    /// The stored name already is the tracker's official title.
    Confirmed,
}

impl NameSource {
    /// The value stored in `bills.name_source`.
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            Self::Unchanged => None,
            Self::Transcript => Some("transcript"),
            Self::Tracker | Self::Confirmed => Some("tracker"),
        }
    }
}

/// A stored bill as the naming target sees it.
#[derive(Debug, Clone)]
pub struct BillNamingState {
    pub id: Uuid,
    pub name: String,
    pub bill_number: Option<String>,
    pub year: Option<i32>,
    /// The year of the bill's earliest recorded debate. Used only when the
    /// row states no year of its own.
    pub debated_year: Option<i32>,
    pub tracker_url: Option<String>,
    pub mention_count: i64,
    /// When the tracker page was last read for this bill's name.
    pub name_checked_at: Option<DateTime<Utc>>,
}

impl BillNamingState {
    /// The year this bill belongs to: the row's own year, or the year of its
    /// first debate when the row states none.
    pub fn effective_year(&self) -> Option<i32> {
        self.year.or(self.debated_year)
    }
}

/// The tracker page's own account of a bill.
#[derive(Debug, Clone)]
pub struct OfficialTitle {
    pub name: String,
    pub number: Option<String>,
}

/// A bill whose name changes.
#[derive(Debug, Clone)]
pub struct BillRename {
    pub bill_id: Uuid,
    pub name: String,
    pub source: NameSource,
}

/// A duplicate bill absorbed into its survivor.
#[derive(Debug, Clone)]
pub struct BillMerge {
    pub duplicate: Uuid,
    pub survivor: Uuid,
}

/// The work one naming run performs.
#[derive(Debug, Clone, Default)]
pub struct BillNamePlan {
    pub renames: Vec<BillRename>,
    pub merges: Vec<BillMerge>,
    /// Renames that could not be made because the wanted name is taken.
    pub unresolved: Vec<(String, String)>,
}

/// One bill's naming state as a pure function sees it.
#[derive(Debug, Clone, Copy)]
pub struct BillNaming<'a> {
    pub name: &'a str,
    pub bill_number: Option<&'a str>,
    pub official_name: Option<&'a str>,
    pub official_number: Option<&'a str>,
}

/// A name and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectedName {
    pub name: String,
    pub source: NameSource,
}

/// Procedural wording Hansard puts before a bill's name. Applied repeatedly,
/// longest first, so "Report Of The Committee Of The Whole House On The X
/// Bill" loses the whole wrapper.
const PREFIXES: &[&str] = &[
    "MESSAGES FROM THE NATIONAL ASSEMBLY PASSAGE OF",
    "MESSAGE APPOINTMENT OF SENATORS TO THE MEDIATION COMMITTEE ON",
    "MESSAGE APPOINTMENT OF SENATORS TO MEDIATION COMMITTEE ON",
    "REPORT OF THE COMMITTEE OF THE WHOLE HOUSE ON CONSIDERATION OF THE SENATE AMENDMENTS TO",
    "REPORT OF THE COMMITTEE OF THE WHOLE HOUSE ON",
    "COMMITTEE OF THE WHOLE HOUSE PRESIDENT'S RESERVATIONS ON",
    "COMMITTEE OF THE WHOLE HOUSE PRESIDENT\u{2019}S RESERVATIONS ON",
    "MESSAGE DECISION OF THE SENATE ON THE NATIONAL ASSEMBLY AMENDMENTS TO",
    "MESSAGE APPOINTMENT OF A CO-SPONSOR FOR",
    "MESSAGE APPOINTMENT OF A CO-SPONSOR OF",
    "MESSAGE APPROVAL OF THE MEDIATED VERSION OF",
    "MESSAGE NOMINATION OF A CO-SPONSOR FOR",
    "MESSAGE REFERRAL BY THE PRESIDENT OF",
    "CONSIDERATION OF THE PRESIDENT'S RESERVATIONS ON",
    "CONSIDERATION OF THE PRESIDENT\u{2019}S RESERVATIONS ON",
    "PROGRESS REPORT ON THE WORK OF THE MEDIATION COMMITTEE ON",
    "REDUCTION OF THE PUBLICATION PERIOD OF A SPECIFIED BILL",
    "PROCEDURE FOR DISPOSAL OF PRESIDENTIAL MEMORANDA ON",
    "ADOPTION OF REPORT ON PETITION TO AMEND",
    "ADOPTION OF MEDIATION COMMITTEE REPORT ON",
    "PASSAGE OF THE MEDIATED VERSION OF",
    "APPROVAL OF THE MEDIATED VERSION OF",
    "REDUCTION OF PUBLICATION PERIOD FOR A BILL",
    "REDUCTION OF PUBLICATION PERIOD OF A BILL",
    "REDUCTION OF PUBLICATION PERIOD OF",
    "REDUCTION OF THE PUBLICATION PERIOD OF",
    "REDUCTION OF PUBLICATION OFA SPECIFIED BILL",
    "AMENDMENTS RECOMMENDED BY H. E. THE PRESIDENT TO",
    "CONSIDERATION OF REPORT ON SENATE AMENDMENTS TO",
    "CONSIDERATION OF SENATE AMENDMENTS TO",
    "MESSAGE CO-SPONSOR FOR",
    "MESSAGE PASSAGE OF",
    "PASSAGE OF MEDIATED VERSION OF",
    "COMMITTEE OF THE WHOLE HOUSE ON",
    "COMMITTEE OF THE WHOLE HOUSE THE",
    "COMMITTEE OF THE WHOLE HOUSE",
    "COMMITTEE OF THE WHOLE ON",
    "COMMITTEE OF THE WHOLE THE",
    "COMMITTEE OF THE WHOLE",
    "WORK OF THE MEDIATION COMMITTEE ON",
    "PRESIDENT'S RESERVATIONS ON",
    "PRESIDENT'S RESERVATIONS TO",
    "PRESIDENT\u{2019}S RESERVATIONS ON",
    "PRESIDENT\u{2019}S RESERVATIONS TO",
    "CONSIDERATION OF THE REPORT ON",
    "CONSIDERATION OF REPORT OF",
    "CONSIDERATION OF REPORT ON",
    "CONSIDERATION OF THE",
    "CONSIDERATION OF",
    "ADOPTION OF REPORT ON",
    "WITHDRAWAL OF SPECIFIC PROVISIONS IN",
    "WITHDRAWAL OF PROVISIONS IN",
    "WITHDRAWAL OF THE",
    "WITHDRAWAL OF",
    "CONSTITUTIONALITY OF THE",
    "CONSTITUTIONALITY OF",
    "SENATE AMENDMENTS TO",
    "REPORT AND THIRD READING",
    "REPORT OF THE WHOLE HOUSE ON",
    "REPORT OF THE COMMITTEE ON",
    "PROGRESS REPORT ON CONSIDERATION OF",
    "PROGRESS REPORT ON THE",
    "PROGRESS REPORT ON",
    "REPORT OF ON THE",
    "REPORT OF THE",
    "REPORT OF",
    "REPORT ON THE",
    "REPORT ON",
    "PASSAGE OF THE",
    "PASSAGE OF",
    "SECOND READING OF THE",
    "THIRD READING OF THE",
    "FIRST READING OF THE",
    "ADJOURNMENT OF DEBATE ON THE",
    "MESSAGES FROM THE NATIONAL ASSEMBLY",
    "AND THE",
    "REQUEST TO DEFER PUTTING OF QUESTION ON CONSIDERATION OF REPORT ON",
    "ADOPTION OF REPORT OF THE MEDIATION COMMITTEE ON",
    "APPOINTMENT OF MEMBERS TO THE MEDIATION COMMITTEE ON",
    "APPOINTMENT OF MEMBERS TO A MEDIATION COMMITTEE ON",
    "APPOINTMENT OF SENATORS TO THE MEDIATION COMMITTEE ON",
    "APPOINTMENT OF SENATORS TO MEDIATION COMMITTEE ON",
    "REDUCTION OF PUBLICATION PERIOD FOR A SPECIFIED BILL",
    "REDUCTION OF PUBLICATION PERIOD OF A SPECIFIED BILL",
    "REDUCTION OF PUBLICATION PERIOD FOR",
    "GUIDANCE ON CONSIDERATION OF",
    "HARMONISATION OF",
    "APPROVAL OF MEDIATED VERSION OF",
    "APPROVAL OF MEDIATE VERSION OF",
    "MEDIATED VERSION OF",
    "PRESIDENT'S RESERVATION ON",
    "PRESIDENT\u{2019}S RESERVATION ON",
    "PRESIDENTS RESERVATION ON",
    "PROPOSED AMENDMENTS TO",
    "SENATE AMENDMENT TO",
    "THIRD READING",
    "SECOND READING",
    "PROCESSING OF",
    "DRAFT",
];

/// One alternation over every prefix, longest first.
static RE_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    let mut prefixes: Vec<&str> = PREFIXES.to_vec();
    prefixes.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
    let alternation = prefixes
        .iter()
        .map(|prefix| regex::escape(prefix))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!("(?i)^(?:{alternation})(?:\\s+|$)"))
        .expect("invalid procedural prefix regex")
});

/// A trailing printed number such as "(Senate Bill No. 39 of 2023)".
static RE_OFFICIAL_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*\(?\s*(?:national assembly|senate)\s+bills?\s+no\.?\s*\d+(?:\s+of\s+\d{4})?\s*\)?\s*$",
    )
    .expect("invalid official bill number regex")
});

/// A trailing year such as ", 2025.".
static RE_TRAILING_YEAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[,\s]+\d{4}\s*\.?\s*$").expect("invalid trailing year regex")
});

/// "No.2" -> "No. 2".
static RE_BILL_NO_SPACING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bno\.?\s*(\d)").expect("invalid bill number spacing regex"));

/// A hyphen that was split from its word by a stray space: "Anti- Corruption".
static RE_SPLIT_HYPHEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\w)-\s+(\w)").expect("invalid split hyphen regex"));

/// Join a hyphen torn apart by a stray space.
fn join_split_hyphens(text: &str) -> String {
    let mut current = text.to_string();
    loop {
        let next = RE_SPLIT_HYPHEN.replace_all(&current, "$1-$2").to_string();
        if next == current {
            return current;
        }
        current = next;
    }
}

/// Names that carry no information on their own.
fn is_generic(name: &str) -> bool {
    matches!(
        name.trim()
            .trim_end_matches(['.', ' '])
            .to_lowercase()
            .as_str(),
        "a bill" | "bill" | "the bill" | "a specified bill" | "specified bill"
    )
}

/// Strip the leading "The" from a bill name.
fn strip_leading_the(name: &str) -> &str {
    let trimmed = name.trim_start();
    match trimmed.get(..4) {
        Some(head) if head.eq_ignore_ascii_case("the ") => &trimmed[4..],
        _ => trimmed,
    }
}

/// Strip every procedural prefix Hansard put before the bill's name, and the
/// "The" that usually follows it.
pub fn strip_procedural_prefixes(name: &str) -> &str {
    let mut current = name.trim();
    loop {
        // "On The Senate Amendments To" chains through a "The".
        current = strip_leading_the(current);
        let Some(found) = RE_PREFIX.find(current) else {
            return current;
        };
        current = current[found.end()..].trim_start();
        if current.is_empty() {
            return current;
        }
    }
}

/// Clean a name already stored in the database. Case and punctuation are only
/// rewritten when a prefix was actually removed, so an untouched name never
/// changes just from being looked at.
pub fn clean_derived_name(name: &str) -> String {
    let trimmed = name.trim();
    let stripped = strip_procedural_prefixes(trimmed);
    if stripped.len() == trimmed.len() {
        trimmed.to_string()
    } else {
        title_case(&join_split_hyphens(stripped))
    }
}

/// Clean a tracker title into the form we store.
pub fn official_bill_name(raw: &str) -> Option<String> {
    let mut name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return None;
    }
    // "Anti- Corruption" -> "Anti-Corruption"
    name = join_split_hyphens(&name);
    // "Bill , 2024" -> "Bill, 2024"
    name = name.replace(" ,", ",").replace(" .", ".");
    // "( \" -> "(\"" and "\" )" -> "\")"
    name = name.replace("( ", "(").replace(" )", ")");
    // ")(No. 2)" -> ") (No. 2)"
    name = name.replace(")(", ") (");
    name = name.trim().trim_end_matches(['.', ' ']).to_string();

    name = RE_OFFICIAL_NUMBER.replace(&name, "").to_string();
    name = RE_TRAILING_YEAR.replace(&name, "").to_string();
    name = strip_leading_the(&name).to_string();
    if name.is_empty() {
        return None;
    }
    // "no.2" -> "No. 2"
    name = RE_BILL_NO_SPACING.replace_all(&name, "No. $1").to_string();
    Some(title_case(&name))
}

/// Capitalise each word the way the rest of the bill names are stored.
pub fn title_case(text: &str) -> String {
    text.split_whitespace()
        .map(|word| {
            let (prefix, rest) =
                word.split_at(word.find(|c: char| c.is_alphabetic()).unwrap_or(word.len()));
            let mut chars = rest.chars();
            match chars.next() {
                None => prefix.to_string(),
                Some(first) => format!(
                    "{}{}{}",
                    prefix,
                    first.to_uppercase(),
                    chars.as_str().to_lowercase()
                ),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether a name is specific enough to store as a bill's title.
pub fn is_valid_bill_name(name: &str) -> bool {
    let name = name.trim();
    if name.len() < 8 || is_generic(name) {
        return false;
    }
    if !name.starts_with(|c: char| c.is_alphabetic()) {
        return false;
    }
    if name.matches('(').count() != name.matches(')').count() {
        return false;
    }
    let lower = name.to_lowercase();
    lower.ends_with("bill") || lower.ends_with("act")
}

/// Letters and digits only, lowercased. Two names that differ only in casing,
/// spacing, or punctuation share a key.
pub fn alnum_key(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// Words that say nothing about which bill is meant.
const FILLERS: &[&str] = &[
    "the",
    "of",
    "and",
    "a",
    "an",
    "no",
    "bill",
    "act",
    "amendment",
    "amendments",
    "amended",
    "for",
    "in",
    "on",
    "to",
    "specified",
];

/// Compare names by their content words, ignoring procedural and grammatical
/// filler and plural endings.
fn content_words(name: &str) -> Vec<String> {
    let cleaned = strip_leading_the(strip_procedural_prefixes(name)).to_lowercase();
    // "co-ordination" and "coordination" are the same word.
    let cleaned = join_split_hyphens(&cleaned).replace('-', "");
    cleaned
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && !FILLERS.contains(word))
        .map(|word| {
            if word.len() > 3 && word.ends_with('s') {
                word[..word.len() - 1].to_string()
            } else {
                word.to_string()
            }
        })
        .collect()
}

/// Whether two names say the same thing, allowing for plural endings and odd
/// casing. Used to avoid "fixing" a name into a cosmetic variant of itself.
pub fn same_wording(a: &str, b: &str) -> bool {
    // An amending bill is not the bill it amends.
    let amends = |name: &str| name.to_lowercase().contains("amendment");
    // Joined, so "Anti Corruption" and "Anticorruption" also agree.
    let (words_a, words_b) = (content_words(a).concat(), content_words(b).concat());
    !words_a.is_empty() && words_a == words_b && amends(a) == amends(b)
}

/// Whether two names describe the same bill. Loose enough to survive a typo
/// or a reworded tracker title, strict enough that unrelated bills differ.
pub fn similar_bill_names(a: &str, b: &str) -> bool {
    let (a, b): (HashSet<String>, HashSet<String>) = (
        content_words(a).into_iter().collect(),
        content_words(b).into_iter().collect(),
    );
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let shared = a.intersection(&b).count();
    let smaller = a.len().min(b.len());
    shared * 10 >= smaller * 6
}

/// A bill's printed number reduced to letters and digits, for comparison.
fn number_key(number: &str) -> Option<String> {
    let key = number
        .to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>();
    // "no.", "bill", "of" alone carry no bill identity.
    (key.len() > 8).then_some(key)
}

/// Whether the stored and tracker numbers can describe the same bill.
fn numbers_agree(stored: Option<&str>, official: Option<&str>) -> bool {
    match (stored.and_then(number_key), official.and_then(number_key)) {
        (Some(stored), Some(official)) => stored == official,
        _ => true,
    }
}

/// Whether `current` is `official` with our own year suffix on the end, such
/// as "Division Of Revenue Bill, 2025". Renaming those back would make the
/// target undo itself on every run.
fn is_qualified_variant(current: &str, official: &str) -> bool {
    let Some(rest) = current.trim().strip_prefix(official) else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix(',') else {
        return false;
    };
    let rest = rest.trim_start();
    if !rest.chars().take(4).all(|c| c.is_ascii_digit()) || rest.len() < 4 {
        return false;
    }
    let tail = rest[4..].trim();
    tail.is_empty() || (tail.starts_with('(') && tail.ends_with(')'))
}

/// Decide what a bill should be called.
pub fn correct_name(bill: &BillNaming<'_>) -> CorrectedName {
    let current = bill.name.trim();
    let cleaned = clean_derived_name(current);
    let unchanged = CorrectedName {
        name: current.to_string(),
        source: NameSource::Unchanged,
    };

    let official = bill
        .official_name
        .and_then(official_bill_name)
        .filter(|name| is_valid_bill_name(name))
        .filter(|_| numbers_agree(bill.bill_number, bill.official_number));

    if let Some(official) = &official
        && (alnum_key(official) == alnum_key(current) || is_qualified_variant(current, official))
    {
        return CorrectedName {
            name: current.to_string(),
            source: NameSource::Confirmed,
        };
    }

    let artifact = cleaned != current;
    if artifact {
        if !is_valid_bill_name(&cleaned) {
            return match official {
                Some(official) => CorrectedName {
                    name: official,
                    source: NameSource::Tracker,
                },
                None => unchanged,
            };
        }
        if let Some(official) = &official
            && similar_bill_names(&cleaned, official)
            && !same_wording(&cleaned, official)
        {
            return CorrectedName {
                name: official.clone(),
                source: NameSource::Tracker,
            };
        }
        return CorrectedName {
            name: cleaned,
            source: NameSource::Transcript,
        };
    }

    match official {
        Some(official)
            if similar_bill_names(current, &official) && !same_wording(current, &official) =>
        {
            CorrectedName {
                name: official,
                source: NameSource::Tracker,
            }
        }
        _ => unchanged,
    }
}

/// The row kept when several describe one bill: the most complete record.
fn survivor_rank(bill: &BillNamingState, corrected: &str) -> (u8, u8, u8, i64, Uuid) {
    (
        u8::from(bill.bill_number.is_none()),
        u8::from(bill.tracker_url.is_none()),
        u8::from(bill.name != corrected),
        -bill.mention_count,
        bill.id,
    )
}

/// The corrected spelling a group of cosmetic variants should share. The
/// tracker's title comes first, then a name already stored, so a newly
/// cleaned heading never overwrites a spelling that was settled.
fn name_rank(bill: &BillNamingState, corrected: &CorrectedName) -> (u8, u8, i64, Uuid) {
    let source = match corrected.source {
        NameSource::Tracker | NameSource::Confirmed => 0,
        NameSource::Unchanged => 1,
        NameSource::Transcript => 2,
    };
    (
        source,
        u8::from(bill.tracker_url.is_none()),
        -bill.mention_count,
        bill.id,
    )
}

/// Whether a row states a printed number or a year of its own.
fn states_identity(bill: &BillNamingState) -> bool {
    bill.year.is_some() || bill.bill_number.as_deref().and_then(number_key).is_some()
}

/// Whether two rows can be the same bill. A printed number, when both rows
/// state one, is proof; a stated year, when both rows state one, is proof;
/// anything else is unknown and does not rule a merge out. The year of debate
/// is not used: one bill is often debated across two years.
fn same_bill_number(a: &BillNamingState, b: &BillNamingState) -> bool {
    if let (Some(a), Some(b)) = (
        a.bill_number.as_deref().and_then(number_key),
        b.bill_number.as_deref().and_then(number_key),
    ) {
        return a == b;
    }
    match (a.year, b.year) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The names a distinct bill can take when its plain name belongs to another
/// bill: the year first, then the year with the printed number.
fn qualified_names(name: &str, bill: &BillNamingState) -> Vec<String> {
    let Some(year) = bill.effective_year() else {
        return Vec::new();
    };
    let mut names = vec![format!("{name}, {year}")];
    if let Some(number) = bill.bill_number.as_deref() {
        names.push(format!("{name}, {year} ({number})"));
    }
    names
}

/// A year this target added to tell recurring bills apart: ", 2025" or
/// ", 2025 (National Assembly Bill No. 10 of 2025)".
static RE_QUALIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r",\s*\d{4}(?:\s*\([^()]*\))?\s*$").expect("invalid name qualifier regex")
});

/// A name without the year qualifier this target adds.
fn base_name(name: &str) -> &str {
    match RE_QUALIFIER.find(name) {
        Some(found) => &name[..found.start()],
        None => name,
    }
}

/// One bill as the plan sees it: its rows, best first, and the name the
/// rows' best spelling gives it.
struct Cluster {
    members: Vec<usize>,
    display: String,
    /// The row whose spelling `display` is.
    owner: usize,
}

/// Turn the stored bills and the fetched tracker titles into one plan.
pub fn plan_names(
    bills: &[BillNamingState],
    official: &HashMap<Uuid, OfficialTitle>,
) -> BillNamePlan {
    let corrected: Vec<CorrectedName> = bills
        .iter()
        .map(|bill| {
            let title = official.get(&bill.id);
            correct_name(&BillNaming {
                name: &bill.name,
                bill_number: bill.bill_number.as_deref(),
                official_name: title.map(|title| title.name.as_str()),
                official_number: title.and_then(|title| title.number.as_deref()),
            })
        })
        .collect();

    // Names that differ only in punctuation, or by a year this target added,
    // are one name.
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, name) in corrected.iter().enumerate() {
        groups
            .entry(alnum_key(base_name(&name.name)))
            .or_default()
            .push(index);
    }

    let mut clusters: Vec<Cluster> = Vec::new();
    for (_, mut members) in groups {
        members.sort_by_key(|&index| survivor_rank(&bills[index], &corrected[index].name));
        let Some(owner) = members
            .iter()
            .copied()
            .min_by_key(|&index| name_rank(&bills[index], &corrected[index]))
        else {
            continue;
        };
        let display = base_name(&corrected[owner].name).to_string();

        // Rows that state a number or year form the clusters. A row is only
        // added when it agrees with every member, so two rows that contradict
        // each other never meet through a third.
        let (stated, unstated): (Vec<usize>, Vec<usize>) = members
            .iter()
            .partition(|&&index| states_identity(&bills[index]));
        let mut group_clusters: Vec<Vec<usize>> = Vec::new();
        for index in stated {
            match group_clusters.iter_mut().find(|cluster| {
                cluster
                    .iter()
                    .all(|&member| same_bill_number(&bills[member], &bills[index]))
            }) {
                Some(cluster) => cluster.push(index),
                None => group_clusters.push(vec![index]),
            }
        }
        // A row with nothing stated joins the bill of the year it was
        // debated, or the most complete bill when no year matches.
        for index in unstated {
            let debated = bills[index].debated_year;
            let target = group_clusters
                .iter()
                .position(|cluster| debated.is_some() && bills[cluster[0]].year == debated)
                .or((!group_clusters.is_empty()).then_some(0));
            match target {
                Some(position) => group_clusters[position].push(index),
                None => group_clusters.push(vec![index]),
            }
        }

        clusters.extend(group_clusters.into_iter().map(|members| Cluster {
            members,
            display: display.clone(),
            owner,
        }));
    }

    // Spellings too far apart to share a key ("Allocation" and
    // "Allocations") are still one bill when the printed number is the same
    // and the names describe the same bill. Unrelated bills do share printed
    // numbers in Hansard, but never similar names.
    let mut by_number: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, cluster) in clusters.iter().enumerate() {
        if let Some(key) = bills[cluster.members[0]]
            .bill_number
            .as_deref()
            .and_then(number_key)
        {
            by_number.entry(key).or_default().push(position);
        }
    }
    let mut absorbed: HashSet<usize> = HashSet::new();
    let mut by_number: Vec<Vec<usize>> = by_number.into_values().collect();
    by_number.sort();
    for positions in by_number {
        for (i, &keep) in positions.iter().enumerate() {
            if absorbed.contains(&keep) {
                continue;
            }
            for &other in &positions[i + 1..] {
                if absorbed.contains(&other)
                    || !similar_bill_names(&clusters[keep].display, &clusters[other].display)
                {
                    continue;
                }
                absorbed.insert(other);
                let taken = std::mem::take(&mut clusters[other].members);
                let other_owner = clusters[other].owner;
                let other_display = clusters[other].display.clone();
                let rank = |index: usize| survivor_rank(&bills[index], &corrected[index].name);
                let cluster = &mut clusters[keep];
                if rank(taken[0]) < rank(cluster.members[0]) {
                    let mut members = taken;
                    members.append(&mut cluster.members);
                    cluster.members = members;
                } else {
                    cluster.members.extend(taken);
                }
                if name_rank(&bills[other_owner], &corrected[other_owner])
                    < name_rank(&bills[cluster.owner], &corrected[cluster.owner])
                {
                    cluster.owner = other_owner;
                    cluster.display = other_display;
                }
            }
        }
    }
    let clusters: Vec<Cluster> = clusters
        .into_iter()
        .enumerate()
        .filter(|(position, _)| !absorbed.contains(position))
        .map(|(_, cluster)| cluster)
        .collect();

    let mut plan = BillNamePlan::default();
    for cluster in &clusters {
        let survivor = bills[cluster.members[0]].id;
        for &member in &cluster.members[1..] {
            plan.merges.push(BillMerge {
                duplicate: bills[member].id,
                survivor,
            });
        }
    }

    // A bill keeps its name when that name is already one it may have: the
    // shared name, or its year-qualified form. Reserving those first means a
    // later run never hands the name to another bill and back again.
    let mut taken: HashSet<String> = HashSet::new();
    let mut pending: Vec<&Cluster> = Vec::new();
    for cluster in &clusters {
        let bill = &bills[cluster.members[0]];
        let current = bill.name.as_str();
        if current == cluster.display
            || qualified_names(&cluster.display, bill)
                .iter()
                .any(|name| name == current)
        {
            taken.insert(current.to_string());
        } else {
            pending.push(cluster);
        }
    }

    // Several distinct bills can want one name; the most debated keeps it
    // and the rest are told apart by year. Sorting makes it repeatable.
    let debates = |cluster: &Cluster| -> i64 {
        cluster
            .members
            .iter()
            .map(|&index| bills[index].mention_count)
            .sum()
    };
    pending.sort_by(|a, b| {
        a.display
            .cmp(&b.display)
            .then(debates(b).cmp(&debates(a)))
            .then(bills[a.members[0]].id.cmp(&bills[b.members[0]].id))
    });
    for cluster in pending {
        let bill = &bills[cluster.members[0]];
        let wanted = std::iter::once(cluster.display.clone())
            .chain(qualified_names(&cluster.display, bill))
            .find(|name| !taken.contains(name));
        let Some(wanted) = wanted else {
            plan.unresolved
                .push((bill.name.clone(), cluster.display.clone()));
            continue;
        };
        taken.insert(wanted.clone());
        plan.renames.push(BillRename {
            bill_id: bill.id,
            name: wanted,
            source: match corrected[cluster.owner].source {
                NameSource::Confirmed => NameSource::Tracker,
                source => source,
            },
        });
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bill(id: u128, name: &str, number: Option<&str>, year: Option<i32>) -> BillNamingState {
        BillNamingState {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            bill_number: number.map(str::to_string),
            year,
            debated_year: year,
            tracker_url: None,
            mention_count: 1,
            name_checked_at: None,
        }
    }

    fn numbered(name: &str, number: &str) -> BillNamingState {
        bill(name.len() as u128 + 1, name, Some(number), None)
    }

    fn official(name: &str, number: Option<&str>) -> OfficialTitle {
        OfficialTitle {
            name: name.to_string(),
            number: number.map(str::to_string),
        }
    }

    fn correct(
        name: &str,
        official_name: Option<&str>,
        official_number: Option<&str>,
    ) -> CorrectedName {
        correct_name(&BillNaming {
            name,
            bill_number: None,
            official_name,
            official_number,
        })
    }

    #[test]
    fn strips_procedural_prefixes() {
        assert_eq!(
            strip_procedural_prefixes(
                "Message Passage Of The County Governments Additional Allocations Bill"
            ),
            "County Governments Additional Allocations Bill"
        );
        assert_eq!(
            strip_procedural_prefixes(
                "Report Of The Committee Of The Whole House On Consideration Of The Senate Amendments To The Sugar Bill"
            ),
            "Sugar Bill"
        );
        assert_eq!(
            strip_procedural_prefixes("Committee Of The Whole House On The Coffee Bill"),
            "Coffee Bill"
        );
        assert_eq!(
            strip_procedural_prefixes(
                "Appointment Of Members To The Mediation Committee On The Senate Amendments To The Gambling Control Bill"
            ),
            "Gambling Control Bill"
        );
        assert_eq!(
            strip_procedural_prefixes("Third Reading The Supplementary Appropriation (No. 2) Bill"),
            "Supplementary Appropriation (No. 2) Bill"
        );
        assert_eq!(strip_procedural_prefixes("Finance Bill"), "Finance Bill");
        // Part of a real name, not a heading.
        assert_eq!(
            strip_procedural_prefixes("Preservation Of Public Security (Amendment) Bill"),
            "Preservation Of Public Security (Amendment) Bill"
        );
        // A proposal against an Act is not a bill debate.
        assert_eq!(
            strip_procedural_prefixes(
                "Proposed Amendment To The Kenya Information And Communications Act"
            ),
            "Proposed Amendment To The Kenya Information And Communications Act"
        );
    }

    #[test]
    fn normalises_official_titles() {
        assert_eq!(
            official_bill_name(
                "The County Public Finance Laws (amendment) Bill (senate Bill No. 39 Of 2023)"
            ),
            Some("County Public Finance Laws (Amendment) Bill".into())
        );
        assert_eq!(
            official_bill_name("The Forest Conservation and Management (Amendment) Bill, 2025."),
            Some("Forest Conservation And Management (Amendment) Bill".into())
        );
        assert_eq!(
            official_bill_name("The Anti- Corruption and Economic Crimes (Amendment) (No. 2) Bill"),
            Some("Anti-corruption And Economic Crimes (Amendment) (No. 2) Bill".into())
        );
        assert_eq!(
            official_bill_name("The Public Finance Management (Amendment)(No. 2) Bill , 2024"),
            Some("Public Finance Management (Amendment) (No. 2) Bill".into())
        );
        assert_eq!(official_bill_name("   "), None);
    }

    #[test]
    fn cleans_a_transcript_artifact() {
        let result = correct("Message Passage Of The Coffee Bill", None, None);
        assert_eq!(result.name, "Coffee Bill");
        assert_eq!(result.source, NameSource::Transcript);
    }

    #[test]
    fn keeps_an_already_clean_name() {
        let result = correct("Finance Bill", None, None);
        assert_eq!(result.name, "Finance Bill");
        assert_eq!(result.source, NameSource::Unchanged);
    }

    #[test]
    fn prefers_the_tracker_title_when_the_wording_differs() {
        let result = correct(
            "Health Amendment Bill",
            Some("The Health (Amendment) (No. 2) Bill"),
            Some("National Assembly Bill No. 56 of 2024"),
        );
        assert_eq!(result.name, "Health (Amendment) (No. 2) Bill");
        assert_eq!(result.source, NameSource::Tracker);
    }

    #[test]
    fn ignores_a_tracker_title_from_another_bill() {
        let result = correct_name(&BillNaming {
            name: "Senate Amendments To The Statutory Instruments (Amendment) Bill",
            bill_number: Some("National Assembly Bill No. 2 of 2024"),
            official_name: Some("The Public Finance Management (Amendment) Bill"),
            official_number: Some("National Assembly Bill No. 2 of 2023"),
        });
        assert_eq!(
            result.name, "Statutory Instruments (Amendment) Bill",
            "the cleaner still runs, but the stranger's title does not"
        );
    }

    #[test]
    fn keeps_the_transcript_name_when_the_tracker_only_rewords_it() {
        let result = correct(
            "County Licensing (Uniform Procedure) Bill",
            Some("The County Licensing (Uniform Procedures) Bill"),
            Some("Senate Bill No. 9 of 2022"),
        );
        assert_eq!(result.name, "County Licensing (Uniform Procedure) Bill");
        assert_eq!(result.source, NameSource::Unchanged);
    }

    #[test]
    fn keeps_a_year_qualified_name() {
        let result = correct(
            "Division Of Revenue Bill, 2025",
            Some("The Division Of Revenue Bill, 2025"),
            None,
        );
        assert_eq!(result.name, "Division Of Revenue Bill, 2025");
        assert_eq!(result.source, NameSource::Confirmed);
    }

    #[test]
    fn falls_back_to_the_tracker_when_the_cleaner_leaves_a_stub() {
        let result = correct(
            "Reduction Of The Publication Period Of A Specified Bill",
            Some("The Division Of Revenue Bill, 2025"),
            None,
        );
        assert_eq!(result.name, "Division Of Revenue Bill");
        assert_eq!(result.source, NameSource::Tracker);
    }

    #[test]
    fn merges_rows_with_the_same_cleaned_name() {
        let bills = vec![
            bill(
                1,
                "Coffee Bill",
                Some("Senate Bill No. 10 of 2023"),
                Some(2023),
            ),
            bill(
                2,
                "Committee Of The Whole House On The Coffee Bill",
                None,
                None,
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.renames.len(), 0);
        assert_eq!(plan.merges.len(), 1);
        assert_eq!(plan.merges[0].duplicate, Uuid::from_u128(2));
        assert_eq!(plan.merges[0].survivor, Uuid::from_u128(1));
    }

    #[test]
    fn tells_recurring_bills_apart_by_year() {
        let bills = vec![
            bill(
                1,
                "Division Of Revenue Bill",
                Some("National Assembly Bill No. 14 of 2024"),
                Some(2024),
            ),
            bill(
                2,
                "Reduction Of The Publication Period Of A Specified Bill",
                Some("National Assembly Bill No. 10 of 2025"),
                Some(2025),
            ),
        ];
        // The tracker names the second bill; the transcript heading alone says
        // nothing about which bill it is.
        let official: HashMap<Uuid, OfficialTitle> = [(
            Uuid::from_u128(2),
            official(
                "The Division Of Revenue Bill, 2025",
                Some("National Assembly Bill No. 10 of 2025"),
            ),
        )]
        .into_iter()
        .collect();
        let plan = plan_names(&bills, &official);
        assert!(plan.merges.is_empty());
        assert_eq!(plan.renames.len(), 1);
        assert_eq!(plan.renames[0].name, "Division Of Revenue Bill, 2025");
        assert_eq!(plan.renames[0].source, NameSource::Tracker);
    }

    #[test]
    fn never_merges_two_printed_numbers_into_one() {
        let bills = vec![
            bill(
                1,
                "Health (Amendment) (No. 2) Bill",
                Some("National Assembly Bill No. 42 of 2022"),
                Some(2022),
            ),
            bill(
                2,
                "Health Amendment Bill",
                Some("National Assembly Bill No. 56 of 2024"),
                Some(2024),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert!(plan.merges.is_empty());
    }

    #[test]
    fn never_joins_two_years_through_an_undated_row() {
        let mut undated = bill(1, "Finance Bill", None, None);
        undated.mention_count = 9;
        let bills = vec![
            undated,
            bill(2, "Message Passage Of The Finance Bill", None, Some(2023)),
            bill(
                3,
                "Committee Of The Whole House Finance Bill",
                None,
                Some(2024),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.merges.len(), 1);
    }

    #[test]
    fn an_unnumbered_row_joins_the_bill_of_its_debate_year() {
        let bills = vec![
            bill(
                1,
                "Finance Bill",
                Some("National Assembly Bill No. 26 of 2026"),
                Some(2026),
            ),
            bill(
                2,
                "President's Reservations On The Finance Bill",
                Some("National Assembly Bill No. 30 of 2024"),
                Some(2024),
            ),
            {
                let mut report = bill(3, "Report Of On The Finance Bill", None, None);
                report.debated_year = Some(2024);
                report
            },
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.merges.len(), 1);
        assert_eq!(plan.merges[0].duplicate, Uuid::from_u128(3));
        assert_eq!(plan.merges[0].survivor, Uuid::from_u128(2));
    }

    #[test]
    fn merges_a_bill_debated_across_two_years() {
        let numbered = bill(
            1,
            "Conflict Of Interest Bill",
            Some("National Assembly Bill No. 12 of 2023"),
            Some(2023),
        );
        let mut later = bill(2, "Passage Of The Conflict Of Interest Bill", None, None);
        later.debated_year = Some(2024);
        let plan = plan_names(&[numbered, later], &HashMap::new());
        assert_eq!(plan.merges.len(), 1);
        assert_eq!(plan.merges[0].survivor, Uuid::from_u128(1));
        assert!(plan.renames.is_empty());
    }

    #[test]
    fn a_qualified_name_stays_with_its_bill() {
        // The second run after "Passage Of ..." became "..., 2023".
        let bills = vec![
            bill(
                1,
                "County Governments Additional Allocations Bill",
                Some("Senate Bill No. 8 of 2026"),
                Some(2026),
            ),
            bill(
                2,
                "County Governments Additional Allocations Bill, 2023",
                Some("National Assembly Bill No.23 of 2023"),
                Some(2023),
            ),
            bill(
                3,
                "Appointment Of Senators To The Mediation Committee On The County Governments Additional Allocations Bill",
                Some("National Assembly Bill No.23 of 2023"),
                Some(2023),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.merges.len(), 1);
        assert_eq!(plan.merges[0].duplicate, Uuid::from_u128(3));
        assert_eq!(plan.merges[0].survivor, Uuid::from_u128(2));
        assert!(plan.renames.is_empty());
    }

    #[test]
    fn a_settled_spelling_beats_a_cleaned_heading() {
        let mut settled = bill(1, "Cooperatives Bill", None, None);
        settled.tracker_url = Some("https://example.test/bill".to_string());
        let bills = vec![
            settled,
            bill(
                2,
                "Appointment Of Senators To Mediation Committee On The Co-operatives Bill",
                None,
                None,
            ),
        ];
        let titles = HashMap::from([(Uuid::from_u128(1), official("Cooperatives Bill", None))]);
        let plan = plan_names(&bills, &titles);
        assert_eq!(plan.merges.len(), 1);
        assert!(plan.renames.is_empty());
    }

    #[test]
    fn merges_plural_variants_that_share_a_printed_number() {
        let bills = vec![
            bill(
                1,
                "County Governments Additional Allocation Bill",
                Some("National Assembly Bill No.23 of 2023"),
                Some(2023),
            ),
            bill(
                2,
                "Passage Of The County Governments Additional Allocations Bill",
                Some("National Assembly Bill No.23 of 2023"),
                Some(2023),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.merges.len(), 1);
    }

    #[test]
    fn hyphens_do_not_split_a_bill() {
        let bills = vec![
            bill(
                1,
                "Environmental Management And Coordination Bill",
                Some("National Assembly Bill No.66 of 2023"),
                Some(2023),
            ),
            bill(
                2,
                "Report Of The Environmental Management And Co-ordination (Amendment) Bill",
                Some("National Assembly Bill No.66 of 2023"),
                Some(2023),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.merges.len(), 1);
    }

    #[test]
    fn keeps_different_bills_that_share_a_printed_number_apart() {
        let bills = vec![
            bill(
                1,
                "Local Content Bill",
                Some("Senate Bill No. 50 of 2022"),
                Some(2022),
            ),
            bill(
                2,
                "Cancer Prevention And Control (Amendment) Bill",
                Some("Senate Bill No. 50 of 2022"),
                Some(2022),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert!(plan.merges.is_empty());
    }

    #[test]
    fn qualifies_a_distinct_bill_whose_name_is_taken() {
        let bills = vec![
            bill(
                1,
                "Appropriation Bill",
                Some("National Assembly Bill No. 36 of 2026"),
                Some(2026),
            ),
            bill(
                2,
                "Message Passage Of The Appropriation Bill",
                Some("National Assembly Bill No. 23 of 2025"),
                Some(2025),
            ),
            bill(
                3,
                "Committee Of The Whole House On The Appropriation Bill",
                None,
                Some(2022),
            ),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert!(plan.merges.is_empty(), "separate years are separate bills");
        assert!(
            plan.renames
                .iter()
                .any(|rename| rename.name == "Appropriation Bill, 2025")
        );
        assert!(
            plan.renames
                .iter()
                .any(|rename| rename.name == "Appropriation Bill, 2022")
        );
    }

    #[test]
    fn never_renames_onto_a_name_another_bill_keeps() {
        let bills = vec![
            bill(1, "Report On The Coffee Bill", None, Some(2023)),
            bill(2, "Coffee Bill", None, Some(2020)),
        ];
        let plan = plan_names(&bills, &HashMap::new());
        assert_eq!(plan.renames.len(), 1);
        assert_eq!(plan.renames[0].name, "Coffee Bill, 2023");
    }

    #[test]
    fn number_keys_ignore_spacing() {
        assert_eq!(
            number_key("National Assembly Bill No. 8 of 2024"),
            number_key("National Assembly Bill No.8 of 2024")
        );
        assert_ne!(
            number_key("National Assembly Bill No. 8 of 2024"),
            number_key("Senate Bill No. 8 of 2024")
        );
    }

    #[test]
    fn numbered_helper_builds_a_row() {
        let row = numbered("Coffee Bill", "Senate Bill No. 10 of 2023");
        assert_eq!(
            row.bill_number.as_deref(),
            Some("Senate Bill No. 10 of 2023")
        );
    }
}
