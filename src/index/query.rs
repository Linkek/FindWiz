//! Search syntax. See docs/search-syntax.md for the user guide.
//!
//! A query is a list of terms separated by spaces. Every term must match
//! (AND). Terms joined with `|` form a group where any one may match (OR),
//! which binds tighter than AND, as in Everything. `!` before a term excludes
//! matches. Double quotes keep spaces and operator characters literal.
//!
//! Plain words match anywhere in the file name. A term with `*` or `?` is a
//! wildcard pattern that has to match the whole name. A term that contains a
//! path separator matches the full path instead. Modifiers such as `ext:`,
//! `path:`, `case:`, `regex:`, `size:` and `dm:` refine a term.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::bytes::{Regex, RegexBuilder};

use super::search_key;

const MAX_TERMS: usize = 32;
const MAX_REGEX_BYTES: usize = 4 << 20;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueryError(pub String);

impl fmt::Display for QueryError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for QueryError {}

fn error<T>(message: impl Into<String>) -> Result<T, QueryError> {
    Err(QueryError(message.into()))
}

/// What a test reads: the case-folded name, the full path, or file metadata.
#[derive(Clone, Debug)]
pub(super) enum Test {
    Name(Matcher),
    /// Requires the original spelling of the name.
    CaseName(Matcher, CaseMatcher),
    Path(Matcher),
    CasePath(Matcher, CaseMatcher),
    Kind(KindFilter),
    Size(Bounds),
    Modified(Bounds),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum KindFilter {
    Files,
    Folders,
}

/// Inclusive bounds. Sizes are bytes, times are seconds since the epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Bounds {
    pub low: Option<i64>,
    pub high: Option<i64>,
}

impl Bounds {
    pub(super) fn contains(&self, value: i64) -> bool {
        self.low.is_none_or(|low| value >= low) && self.high.is_none_or(|high| value <= high)
    }
}

/// Matches the case-folded text of a name or path.
#[derive(Clone, Debug)]
pub(super) enum Matcher {
    Contains(Vec<u8>),
    Exact(Vec<u8>),
    Regex(Regex),
    Fuzzy(Vec<char>),
}

impl Matcher {
    pub(super) fn is_match(&self, text: &[u8]) -> bool {
        match self {
            Self::Contains(needle) => memchr::memmem::find(text, needle).is_some(),
            Self::Exact(needle) => text == needle.as_slice(),
            Self::Regex(regex) => regex.is_match(text),
            Self::Fuzzy(letters) => {
                let Ok(text) = std::str::from_utf8(text) else {
                    return false;
                };
                let mut wanted = letters.iter().peekable();
                for ch in text.chars() {
                    if wanted.peek() == Some(&&ch) {
                        wanted.next();
                    }
                }
                wanted.peek().is_none()
            }
        }
    }

    /// The regular expression that finds this matcher in a `\0`-separated
    /// buffer of names. `None` when it cannot be expressed that way.
    fn scan_pattern(&self) -> Option<String> {
        match self {
            Self::Contains(needle) => Some(regex::escape(std::str::from_utf8(needle).ok()?)),
            Self::Exact(needle) => Some(format!(
                "^{}$",
                regex::escape(std::str::from_utf8(needle).ok()?)
            )),
            Self::Regex(regex) => Some(format!("(?:{})", regex.as_str())),
            Self::Fuzzy(_) => None,
        }
    }
}

/// Checks the original spelling once the folded test has passed.
#[derive(Clone, Debug)]
pub(super) enum CaseMatcher {
    Contains(Vec<u8>),
    Exact(Vec<u8>),
    Regex(Regex),
}

impl CaseMatcher {
    pub(super) fn is_match(&self, text: &[u8]) -> bool {
        match self {
            Self::Contains(needle) => memchr::memmem::find(text, needle).is_some(),
            Self::Exact(needle) => text == needle.as_slice(),
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Term {
    pub negated: bool,
    pub test: Test,
}

/// Terms combined as an AND of OR groups.
#[derive(Clone, Debug)]
pub struct Query {
    pub(super) groups: Vec<Vec<Term>>,
    /// Literal that ranks exact names first and then names starting with it.
    pub(super) rank: Option<Vec<u8>>,
    /// The fastest way to find candidates in a buffer of folded names.
    pub(super) driver: Driver,
}

#[derive(Clone, Debug)]
pub(super) enum Driver {
    /// A literal every match contains.
    Literal(Vec<u8>),
    /// A pattern one of whose matches every result has.
    Regex(Regex),
    /// Visit every entry.
    All,
}

impl Query {
    pub fn parse(text: &str) -> Result<Self, QueryError> {
        let tokens = tokenize(text)?;
        let mut groups: Vec<Vec<Term>> = Vec::new();
        let mut join = false;
        for token in tokens {
            if token.bar_only {
                join = !groups.is_empty();
                continue;
            }
            let mut alternatives = Vec::new();
            for part in token.split_bars() {
                if part.text.is_empty() && !part.quoted_any {
                    continue;
                }
                alternatives.push(parse_term(&part)?);
            }
            if alternatives.is_empty() {
                continue;
            }
            if join && let Some(last) = groups.last_mut() {
                last.extend(alternatives);
            } else {
                groups.push(alternatives);
            }
            join = token.trailing_bar;
        }
        if groups.iter().map(Vec::len).sum::<usize>() > MAX_TERMS {
            return error(format!("Use at most {MAX_TERMS} search terms"));
        }
        let rank =
            groups.iter().find_map(|group| match group.as_slice() {
                [
                    Term {
                        negated: false,
                        test:
                            Test::Name(Matcher::Contains(text))
                            | Test::CaseName(Matcher::Contains(text), _),
                    },
                ] => Some(text.clone()),
                _ => None,
            });
        let driver = choose_driver(&groups)?;
        Ok(Self {
            groups,
            rank,
            driver,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// True when a test needs more than the folded name and entry kind.
    pub(super) fn needs_details(&self) -> bool {
        self.groups
            .iter()
            .flatten()
            .any(|term| !matches!(term.test, Test::Name(_) | Test::Kind(_)))
    }

    pub(super) fn needs_metadata(&self) -> bool {
        self.groups
            .iter()
            .flatten()
            .any(|term| matches!(term.test, Test::Size(_) | Test::Modified(_)))
    }

    /// Evaluate the tests that only need the folded name and the kind.
    /// Other tests are treated as passing here and checked later.
    pub(super) fn quick_match(&self, key: &[u8], is_dir: bool) -> bool {
        self.groups.iter().all(|group| {
            group.iter().any(|term| {
                let result = match &term.test {
                    Test::Name(matcher) => matcher.is_match(key),
                    Test::CaseName(matcher, _) => matcher.is_match(key),
                    Test::Kind(KindFilter::Files) => !is_dir,
                    Test::Kind(KindFilter::Folders) => is_dir,
                    _ => return true,
                };
                result != term.negated
            })
        })
    }
}

fn choose_driver(groups: &[Vec<Term>]) -> Result<Driver, QueryError> {
    // Prefer the longest literal from a group that must match.
    let literal =
        groups
            .iter()
            .filter_map(|group| match group.as_slice() {
                [
                    Term {
                        negated: false,
                        test:
                            Test::Name(Matcher::Contains(text))
                            | Test::CaseName(Matcher::Contains(text), _),
                    },
                ] => Some(text),
                _ => None,
            })
            .max_by_key(|text| text.len());
    if let Some(literal) = literal {
        return Ok(Driver::Literal(literal.clone()));
    }
    for group in groups {
        if group.iter().any(|term| term.negated) {
            continue;
        }
        let patterns: Option<Vec<String>> = group
            .iter()
            .map(|term| match &term.test {
                Test::Name(matcher) | Test::CaseName(matcher, _) => matcher.scan_pattern(),
                _ => None,
            })
            .collect();
        if let Some(patterns) = patterns {
            return Ok(Driver::Regex(buffer_regex(&patterns.join("|"))?));
        }
    }
    Ok(Driver::All)
}

/// Compile a pattern for a `\0`-separated buffer, where `^` and `$` match at
/// the edges of each name and `.` never crosses into the next name.
pub(super) fn buffer_regex(pattern: &str) -> Result<Regex, QueryError> {
    RegexBuilder::new(pattern)
        .multi_line(true)
        .line_terminator(b'\0')
        .size_limit(MAX_REGEX_BYTES)
        .build()
        .or_else(|_| error("This search pattern is too complex"))
}

fn text_regex(pattern: &str, case_insensitive: bool) -> Result<Regex, QueryError> {
    RegexBuilder::new(pattern)
        .case_insensitive(case_insensitive)
        .size_limit(MAX_REGEX_BYTES)
        .build()
        .or_else(|error| match error {
            regex::Error::CompiledTooBig(_) => {
                self::error("This regular expression is too complex")
            }
            other => self::error(format!("Invalid regular expression: {other}")),
        })
}

struct Token {
    /// Characters with a flag that says whether they were quoted.
    chars: Vec<(char, bool)>,
    text: String,
    quoted_any: bool,
    bar_only: bool,
    trailing_bar: bool,
}

impl Token {
    fn new(chars: Vec<(char, bool)>) -> Self {
        let text = chars.iter().map(|(ch, _)| ch).collect();
        let quoted_any = chars.iter().any(|(_, quoted)| *quoted);
        let bar_only = chars.iter().all(|&(ch, quoted)| ch == '|' && !quoted);
        let trailing_bar = matches!(chars.last(), Some(('|', false)));
        Self {
            chars,
            text,
            quoted_any,
            bar_only,
            trailing_bar,
        }
    }

    fn split_bars(&self) -> Vec<Token> {
        let mut parts = Vec::new();
        let mut current = Vec::new();
        for &(ch, quoted) in &self.chars {
            if ch == '|' && !quoted {
                parts.push(Token::new(std::mem::take(&mut current)));
            } else {
                current.push((ch, quoted));
            }
        }
        parts.push(Token::new(current));
        parts
    }
}

fn tokenize(text: &str) -> Result<Vec<Token>, QueryError> {
    if text.contains('\0') {
        return error("Search text cannot contain a NUL character");
    }
    let mut tokens = Vec::new();
    let mut current: Vec<(char, bool)> = Vec::new();
    let mut quoted = false;
    let mut had_quote = false;
    for ch in text.chars() {
        if ch == '"' {
            quoted = !quoted;
            had_quote = true;
            continue;
        }
        if ch.is_whitespace() && !quoted {
            if !current.is_empty() || had_quote {
                tokens.push(Token::new(std::mem::take(&mut current)).mark_quoted(had_quote));
            }
            had_quote = false;
            continue;
        }
        current.push((ch, quoted));
    }
    if !current.is_empty() || had_quote {
        tokens.push(Token::new(current).mark_quoted(had_quote));
    }
    Ok(tokens)
}

impl Token {
    fn mark_quoted(mut self, quoted: bool) -> Self {
        self.quoted_any |= quoted;
        if quoted {
            self.bar_only = false;
        }
        self
    }
}

#[derive(Default)]
struct Modifiers {
    case: bool,
    path: bool,
    whole: bool,
    regex: bool,
    fuzzy: bool,
}

fn parse_term(token: &Token) -> Result<Term, QueryError> {
    let mut chars = token.chars.as_slice();
    let mut negated = false;
    while let [('!', false), rest @ ..] = chars
        && !rest.is_empty()
    {
        negated = !negated;
        chars = rest;
    }
    let mut modifiers = Modifiers::default();
    while let Some(colon) = chars.iter().position(|&(ch, quoted)| ch == ':' && !quoted) {
        if chars[..colon].iter().any(|(_, quoted)| *quoted) {
            break;
        }
        let name: String = chars[..colon]
            .iter()
            .map(|(ch, _)| ch.to_ascii_lowercase())
            .collect();
        let rest = &chars[colon + 1..];
        let value = || rest.iter().map(|(ch, _)| ch).collect::<String>();
        match name.as_str() {
            "case" => modifiers.case = true,
            "path" => modifiers.path = true,
            "whole" | "wfn" | "wholefilename" => modifiers.whole = true,
            "regex" => modifiers.regex = true,
            "fuzzy" => modifiers.fuzzy = true,
            "ext" => {
                return Ok(Term {
                    negated,
                    test: extensions(&value())?,
                });
            }
            "file" | "files" if rest.is_empty() => {
                return Ok(Term {
                    negated,
                    test: Test::Kind(KindFilter::Files),
                });
            }
            "folder" | "folders" | "dir" | "dirs" if rest.is_empty() => {
                return Ok(Term {
                    negated,
                    test: Test::Kind(KindFilter::Folders),
                });
            }
            "size" => {
                return Ok(Term {
                    negated,
                    test: Test::Size(size_bounds(&value())?),
                });
            }
            "dm" | "modified" | "datemodified" => {
                return Ok(Term {
                    negated,
                    test: Test::Modified(date_bounds(&value(), SystemTime::now())?),
                });
            }
            _ => break,
        }
        chars = rest;
    }
    let raw: String = chars.iter().map(|(ch, _)| ch).collect();
    let wildcard = !modifiers.regex && chars.iter().any(|&(ch, _)| ch == '*' || ch == '?');
    let path = modifiers.path || (!modifiers.regex && is_path_text(&raw));
    if raw.is_empty() {
        return error("Add text after the modifier, for example ext:pdf or path:projects");
    }
    let raw = if path { native_separators(&raw) } else { raw };
    let folded = search_key(&raw).into_bytes();
    let matcher = if modifiers.regex {
        Matcher::Regex(text_regex(&format!("(?i:{raw})"), false)?)
    } else if modifiers.fuzzy {
        Matcher::Fuzzy(
            search_key(&raw)
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect(),
        )
    } else if wildcard {
        Matcher::Regex(text_regex(&glob_regex(&search_key(&raw)), false)?)
    } else if modifiers.whole {
        Matcher::Exact(folded)
    } else {
        Matcher::Contains(folded)
    };
    let test = if modifiers.case {
        let exact = if modifiers.regex {
            CaseMatcher::Regex(text_regex(&raw, false)?)
        } else if wildcard {
            CaseMatcher::Regex(text_regex(&glob_regex(&raw), false)?)
        } else if modifiers.whole {
            CaseMatcher::Exact(raw.into_bytes())
        } else if modifiers.fuzzy {
            return error("case: cannot be combined with fuzzy:");
        } else {
            CaseMatcher::Contains(raw.into_bytes())
        };
        if path {
            Test::CasePath(matcher, exact)
        } else {
            Test::CaseName(matcher, exact)
        }
    } else if path {
        Test::Path(matcher)
    } else {
        Test::Name(matcher)
    };
    Ok(Term { negated, test })
}

#[cfg(windows)]
fn is_path_text(text: &str) -> bool {
    text.contains(['\\', '/'])
}

#[cfg(not(windows))]
fn is_path_text(text: &str) -> bool {
    text.contains('/')
}

#[cfg(windows)]
fn native_separators(text: &str) -> String {
    text.replace('/', "\\")
}

#[cfg(not(windows))]
fn native_separators(text: &str) -> String {
    text.to_owned()
}

/// `*` matches any run of characters and `?` one character. The pattern
/// has to match the whole text. Names never contain NUL, so `[^\x00]` is
/// "any character" inside one name and never crosses into the next.
fn glob_regex(glob: &str) -> String {
    format!("^{}$", glob_body(glob))
}

fn glob_body(glob: &str) -> String {
    let mut pattern = String::new();
    let mut literal = String::new();
    for ch in glob.chars() {
        if ch == '*' || ch == '?' {
            pattern.push_str(&regex::escape(&literal));
            literal.clear();
            pattern.push_str(if ch == '*' { r"[^\x00]*" } else { r"[^\x00]" });
        } else {
            literal.push(ch);
        }
    }
    pattern.push_str(&regex::escape(&literal));
    pattern
}

fn extensions(value: &str) -> Result<Test, QueryError> {
    let list: Vec<String> = value
        .split([';', ','])
        .map(|ext| search_key(ext.trim().trim_start_matches('.')))
        .filter(|ext| !ext.is_empty())
        .collect();
    if list.is_empty() {
        return error("List extensions after ext:, for example ext:jpg;png");
    }
    let alternatives: Vec<String> = list
        .iter()
        .map(|ext| {
            if ext.contains(['*', '?']) {
                glob_body(ext)
            } else {
                regex::escape(ext)
            }
        })
        .collect();
    let pattern = format!(r"\.(?:{})$", alternatives.join("|"));
    Ok(Test::Name(Matcher::Regex(text_regex(&pattern, false)?)))
}

fn size_bounds(value: &str) -> Result<Bounds, QueryError> {
    let value = value.trim().to_ascii_lowercase();
    if value == "empty" {
        return Ok(Bounds {
            low: Some(0),
            high: Some(0),
        });
    }
    parse_bounds(&value, |text| parse_size(text).map(|size| (size, size))).ok_or_else(|| {
        QueryError(format!(
            "Could not read the size \"{value}\". Try size:>10mb, size:<1kb or size:1mb..1gb"
        ))
    })
}

fn parse_size(text: &str) -> Option<i64> {
    let digits = text
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: f64 = number.parse().ok()?;
    let scale: f64 = match unit.trim() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = number * scale;
    (bytes.is_finite() && bytes >= 0.0 && bytes < i64::MAX as f64).then_some(bytes as i64)
}

/// Read `>x`, `>=x`, `<x`, `<=x`, `x..y`, `x..`, `..y` or a plain `x`, where
/// each value parses to an inclusive range of its own.
fn parse_bounds(value: &str, parse: impl Fn(&str) -> Option<(i64, i64)>) -> Option<Bounds> {
    if let Some((low, high)) = value.split_once("..") {
        let low = if low.is_empty() {
            None
        } else {
            Some(parse(low)?.0)
        };
        let high = if high.is_empty() {
            None
        } else {
            Some(parse(high)?.1)
        };
        return (low.is_some() || high.is_some()).then_some(Bounds { low, high });
    }
    for (operator, build) in [
        (
            ">=",
            (|(low, _): (i64, i64)| Bounds {
                low: Some(low),
                high: None,
            }) as fn((i64, i64)) -> Bounds,
        ),
        ("<=", |(_, high)| Bounds {
            low: None,
            high: Some(high),
        }),
        (">", |(_, high)| Bounds {
            low: high.checked_add(1),
            high: None,
        }),
        ("<", |(low, _)| Bounds {
            low: None,
            high: low.checked_sub(1),
        }),
        ("=", |(low, high)| Bounds {
            low: Some(low),
            high: Some(high),
        }),
    ] {
        if let Some(rest) = value.strip_prefix(operator) {
            return parse(rest).map(build);
        }
    }
    parse(value).map(|(low, high)| Bounds {
        low: Some(low),
        high: Some(high),
    })
}

fn date_bounds(value: &str, now: SystemTime) -> Result<Bounds, QueryError> {
    let value = value.trim().to_ascii_lowercase();
    let now_secs = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64;
    let offset = local_offset_seconds();
    let today = (now_secs + offset).div_euclid(86_400);
    let day_start = |day: i64| day * 86_400 - offset;
    let relative = |unit: char, count: i64| -> Option<i64> {
        let seconds = match unit {
            'h' => 3_600,
            'd' => 86_400,
            'w' => 7 * 86_400,
            'y' => 365 * 86_400,
            _ => return None,
        };
        Some(now_secs - count.checked_mul(seconds)?)
    };
    match value.as_str() {
        "today" => {
            return Ok(Bounds {
                low: Some(day_start(today)),
                high: None,
            });
        }
        "yesterday" => {
            return Ok(Bounds {
                low: Some(day_start(today - 1)),
                high: Some(day_start(today) - 1),
            });
        }
        _ => {}
    }
    if let Some(unit) = value.chars().last()
        && let Ok(count) = value[..value.len() - unit.len_utf8()].parse::<i64>()
        && let Some(start) = relative(unit, count)
    {
        return Ok(Bounds {
            low: Some(start),
            high: None,
        });
    }
    let parse = |text: &str| -> Option<(i64, i64)> {
        let (first, last) = date_range(text)?;
        Some((day_start(first), day_start(last + 1) - 1))
    };
    parse_bounds(&value, parse).ok_or_else(|| {
        QueryError(format!(
            "Could not read the date \"{value}\". Try dm:today, dm:7d, dm:2024, dm:2024-05 or dm:>2024-05-01"
        ))
    })
}

/// First and last day number of `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
fn date_range(text: &str) -> Option<(i64, i64)> {
    let parts: Vec<&str> = text.split(['-', '/', '.']).collect();
    let number = |part: &str| part.parse::<i64>().ok();
    match parts.as_slice() {
        [year] if year.len() == 4 => {
            let year = number(year)?;
            Some((
                days_from_civil(year, 1, 1)?,
                days_from_civil(year + 1, 1, 1)? - 1,
            ))
        }
        [year, month] if year.len() == 4 => {
            let (year, month) = (number(year)?, number(month)?);
            let next = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            Some((
                days_from_civil(year, month, 1)?,
                days_from_civil(next.0, next.1, 1)? - 1,
            ))
        }
        [year, month, day] if year.len() == 4 => {
            let day = days_from_civil(number(year)?, number(month)?, number(day)?)?;
            Some((day, day))
        }
        _ => None,
    }
}

/// Days since 1970-01-01 in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

#[cfg(windows)]
fn local_offset_seconds() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut info: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the structure is a valid, writable output buffer.
    let state = unsafe { GetTimeZoneInformation(&mut info) };
    let bias = match state {
        2 => info.Bias + info.DaylightBias,
        1 => info.Bias + info.StandardBias,
        _ => info.Bias,
    };
    -i64::from(bias) * 60
}

#[cfg(unix)]
fn local_offset_seconds() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs() as libc::time_t);
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: localtime_r writes into the provided structure only.
    if unsafe { libc::localtime_r(&now, &mut local) }.is_null() {
        return 0;
    }
    local.tm_gmtoff as i64
}

#[cfg(not(any(windows, unix)))]
fn local_offset_seconds() -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(query: &str, name: &str) -> bool {
        let query = Query::parse(query).unwrap();
        query.quick_match(search_key(name).as_bytes(), false)
    }

    #[test]
    fn words_wildcards_quotes_or_and_not() {
        assert!(matches("report 2024", "2024 Annual Report.pdf"));
        assert!(!matches("report 2025", "2024 Annual Report.pdf"));
        assert!(matches("*.pdf", "Report.PDF"));
        assert!(!matches("*.pdf", "report.pdf.txt"));
        assert!(matches("\"karta*.jpg\"", "Karta_Stockholm.JPG"));
        assert!(!matches("karta*.jpg", "gammal karta.jpg"));
        assert!(matches("IMG_????.jpg", "img_0042.jpg"));
        assert!(!matches("IMG_????.jpg", "img_00420.jpg"));
        assert!(matches("\"annual report\"", "the annual report.doc"));
        assert!(!matches("\"annual report\"", "annual-report.doc"));
        assert!(matches("jpg|png", "photo.png"));
        assert!(matches("jpg | png", "photo.png"));
        assert!(!matches("jpg|png kitten", "photo.png"));
        assert!(matches("photo !*.tmp", "photo.png"));
        assert!(!matches("photo !*.tmp", "photo.tmp"));
        assert!(matches("!", "x+todo!mail.txt"));
        assert!(matches("\"!important\"", "!important.txt"));
    }

    #[test]
    fn modifiers_and_filters() {
        assert!(matches("ext:pdf;JPG", "scan.jpg"));
        assert!(matches("ext:.pdf", "scan.pdf"));
        assert!(!matches("ext:pdf", "scan.pdfx"));
        assert!(matches("regex:^img_\\d+\\.jpe?g$", "IMG_123.jpeg"));
        assert!(matches("whole:readme", "README"));
        assert!(!matches("whole:readme", "README.md"));
        assert!(matches("fuzzy:qkrta", "quick-report-a.txt"));
        let folders = Query::parse("folder: src").unwrap();
        assert!(folders.quick_match(b"src", true));
        assert!(!folders.quick_match(b"src", false));
        assert!(Query::parse("regex:(").is_err());
        assert!(Query::parse("ext:").is_err());
        assert!(Query::parse("size:big").is_err());
        assert!(matches("unknown:text", "an unknown:text file"));
        #[cfg(windows)]
        assert!(matches("c:", "c:"));
    }

    #[test]
    fn path_terms_are_recognized() {
        let query = Query::parse("projects/karta").unwrap();
        assert!(matches!(query.groups[0][0].test, Test::Path(_)));
        assert!(query.needs_details());
        let query = Query::parse("path:karta").unwrap();
        assert!(matches!(query.groups[0][0].test, Test::Path(_)));
        let query = Query::parse("case:Report").unwrap();
        let Test::CaseName(_, exact) = &query.groups[0][0].test else {
            panic!()
        };
        assert!(exact.is_match(b"Report.txt"));
        assert!(!exact.is_match(b"report.txt"));
    }

    #[test]
    fn sizes_and_dates() {
        assert_eq!(
            size_bounds(">10mb").unwrap(),
            Bounds {
                low: Some(10 * 1024 * 1024 + 1),
                high: None
            }
        );
        assert_eq!(
            size_bounds("1kb..2kb").unwrap(),
            Bounds {
                low: Some(1024),
                high: Some(2048)
            }
        );
        assert_eq!(
            size_bounds("empty").unwrap(),
            Bounds {
                low: Some(0),
                high: Some(0)
            }
        );
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(2000, 3, 1), Some(11_017));
        assert_eq!(date_range("2024-02"), Some((19_754, 19_782)));
        let now = UNIX_EPOCH + Duration::from_secs(20_000 * 86_400);
        let week = date_bounds("7d", now).unwrap();
        assert_eq!(week.low, Some(20_000 * 86_400 - 7 * 86_400));
        let year = date_bounds("2024", now).unwrap();
        let offset = local_offset_seconds();
        assert_eq!(year.low, Some(19_723 * 86_400 - offset));
        assert!(date_bounds("soon", now).is_err());
    }

    #[test]
    fn drivers_prefer_long_literals_then_patterns() {
        assert!(matches!(
            Query::parse("a report").unwrap().driver,
            Driver::Literal(ref text) if text == b"report"
        ));
        assert!(matches!(
            Query::parse("*.pdf").unwrap().driver,
            Driver::Regex(_)
        ));
        assert!(matches!(
            Query::parse("jpg|png").unwrap().driver,
            Driver::Regex(_)
        ));
        assert!(matches!(Query::parse("!tmp").unwrap().driver, Driver::All));
        assert_eq!(Query::parse("Report").unwrap().rank.unwrap(), b"report");
    }
}
