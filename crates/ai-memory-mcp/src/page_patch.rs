use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ai_memory_core::lower_hex;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub(crate) const MAX_EDITS: usize = 32;
pub(crate) const MAX_EDIT_CHARS: usize = 64 * 1024;
pub(crate) const MAX_CHANGED_CHARS: usize = 256 * 1024;
pub(crate) const MAX_SECTION_HASHES: usize = 100;

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub(crate) struct SectionHash {
    pub anchor: String,
    pub level: u8,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AppendTarget {
    Section,
    EndOfPage,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum PagePatchEdit {
    Append {
        target: AppendTarget,
        #[serde(default)]
        anchor: Option<String>,
        content: String,
    },
    AddSection {
        anchor: String,
        content: String,
    },
    ReplaceSection {
        anchor: String,
        section_sha256: String,
        content: String,
    },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum PatchError {
    #[error("at least one edit is required")]
    Empty,
    #[error("too many edits (maximum {MAX_EDITS})")]
    TooMany,
    #[error("edit content is too large")]
    ContentTooLarge,
    #[error("combined edit content is too large")]
    BatchTooLarge,
    #[error("append target section requires an anchor")]
    MissingAnchor,
    #[error("append target end_of_page cannot have an anchor")]
    UnexpectedAnchor,
    #[error("anchor not found: {0}")]
    AnchorNotFound(String),
    #[error("anchor is ambiguous: {0}")]
    AmbiguousAnchor(String),
    #[error("more than one edit targets anchor: {0}")]
    DuplicateTarget(String),
    #[error("add_section anchor must be one ATX level 2-6 heading")]
    InvalidNewHeading,
    #[error("patch would hide a heading inside an unclosed code fence or HTML comment")]
    HiddenHeading,
    #[error("heading already exists: {0}")]
    HeadingExists(String),
    #[error(
        "replace_section cannot target the level 1 title, whose section is the whole page: {0}"
    )]
    TitleSection(String),
    #[error("replace_section content must not repeat the section heading: {0}")]
    SectionContentRepeatsHeading(String),
    #[error("section precondition failed: {0}")]
    SectionPreconditionFailed(String),
    #[error("edits overlap")]
    Overlapping,
}

#[derive(Debug, Clone)]
struct Section {
    anchor: String,
    normalized: String,
    level: u8,
    whole: Range<usize>,
    content: Range<usize>,
}

/// Where an insertion goes among others at the same offset. Every edit
/// resolves against the captured body, so text for an existing section comes
/// first, then an `end_of_page` append (the end of the page that was read),
/// then new headings. Text after a new heading belongs to that section, so a
/// caller who wants it there puts it in the `add_section` content. Request order alone
/// would put a section append that follows an `add_section` under the new
/// heading whenever both land at the end of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Placement {
    Section,
    EndOfPage,
}

#[derive(Debug)]
struct Change {
    range: Range<usize>,
    replacement: String,
    placement: Placement,
    /// Where the heading of the existing section this edit writes into
    /// starts; `None` for an `end_of_page` append.
    heading: Option<usize>,
}

pub(crate) fn section_hashes(body: &str) -> (Vec<SectionHash>, bool) {
    let mut sections = parse_sections(body);
    // Empty headings bound a section but have no anchor to expose or target.
    sections.retain(|section| !section.anchor.is_empty());
    let truncated = sections.len() > MAX_SECTION_HASHES;
    let hashes = sections
        .into_iter()
        .take(MAX_SECTION_HASHES)
        .map(|section| SectionHash {
            anchor: section.anchor,
            level: section.level,
            sha256: hash(&body.as_bytes()[section.whole]),
        })
        .collect();
    (hashes, truncated)
}

pub(crate) fn apply(body: &str, edits: &[PagePatchEdit]) -> Result<String, PatchError> {
    validate_bounds(edits)?;
    // #2290: the boundaries the append and add-section builders insert follow
    // the page's dominant line ending, so a CRLF page stays CRLF instead of
    // gaining lone `\n` boundaries. #2281 made the replace-section path
    // symmetric this way.
    let newline = page_line_ending(body);
    let page_crlf = newline == "\r\n";
    let sections = parse_sections(body);
    let mut by_anchor: HashMap<&str, Vec<&Section>> = HashMap::new();
    for section in sections.iter().filter(|s| !s.anchor.is_empty()) {
        by_anchor
            .entry(section.normalized.as_str())
            .or_default()
            .push(section);
    }

    let mut targets = HashSet::new();
    let mut added = HashSet::new();
    let mut new_sections = Vec::new();
    let mut changes = Vec::with_capacity(edits.len());
    let mut repaired_unterminated_heading = false;
    for edit in edits {
        let mut change = match edit {
            PagePatchEdit::Append {
                target: AppendTarget::EndOfPage,
                anchor,
                content,
            } => {
                if anchor
                    .as_deref()
                    .is_some_and(|value| !value.trim().is_empty())
                {
                    return Err(PatchError::UnexpectedAnchor);
                }
                if !targets.insert("\0eof".to_string()) {
                    return Err(PatchError::DuplicateTarget("end_of_page".into()));
                }
                Change {
                    range: body.len()..body.len(),
                    replacement: appended(body, content, newline),
                    placement: Placement::EndOfPage,
                    heading: None,
                }
            }
            PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor,
                content,
            } => {
                let raw = anchor.as_deref().ok_or(PatchError::MissingAnchor)?;
                let section = find_section(&by_anchor, raw)?;
                if !targets.insert(section.normalized.clone()) {
                    return Err(PatchError::DuplicateTarget(section.anchor.clone()));
                }
                Change {
                    range: section.whole.end..section.whole.end,
                    replacement: appended(&body[section.whole.clone()], content, newline),
                    placement: Placement::Section,
                    heading: Some(section.whole.start),
                }
            }
            PagePatchEdit::AddSection { anchor, content } => {
                let (level, title) = parse_single_heading(anchor)?;
                let normalized = normalize_anchor(&title);
                if by_anchor.contains_key(normalized.as_str()) || !added.insert(normalized) {
                    return Err(PatchError::HeadingExists(title));
                }
                let heading = format!("{} {}", "#".repeat(level as usize), title);
                new_sections.push(new_section(&heading, content, newline));
                continue;
            }
            PagePatchEdit::ReplaceSection {
                anchor,
                section_sha256,
                content,
            } => {
                let section = find_section(&by_anchor, anchor)?;
                // The title's section runs to the end of the page, so
                // replacing it would delete every section below it.
                if section.level == 1 {
                    return Err(PatchError::TitleSection(section.anchor.clone()));
                }
                if !targets.insert(section.normalized.clone()) {
                    return Err(PatchError::DuplicateTarget(section.anchor.clone()));
                }
                if !constant_time_eq(
                    section_sha256.trim(),
                    &hash(&body.as_bytes()[section.whole.clone()]),
                ) {
                    return Err(PatchError::SectionPreconditionFailed(
                        section.anchor.clone(),
                    ));
                }
                // The content replaces the body under an existing heading; a
                // copy of that heading inside it would reparse as a second
                // section with the same anchor, which no later edit can target
                // unambiguously. Refuse instead of writing the duplicate.
                if content_repeats_heading(content, &section.normalized) {
                    return Err(PatchError::SectionContentRepeatsHeading(
                        section.anchor.clone(),
                    ));
                }
                Change {
                    range: section.content.clone(),
                    replacement: section_content(
                        &body[section.content.clone()],
                        content,
                        body[..section.content.start].ends_with("\r\n"),
                    ),
                    placement: Placement::Section,
                    heading: Some(section.whole.start),
                }
            }
        };
        // An unterminated heading at EOF has an empty content range directly
        // after the heading text. Separate an inserted body from that heading.
        if matches!(edit, PagePatchEdit::ReplaceSection { .. })
            && change.range.start == body.len()
            && !body.ends_with('\n')
            && !change.replacement.is_empty()
        {
            let newline = if change
                .heading
                .is_some_and(|start| body[..start].ends_with("\r\n"))
            {
                "\r\n"
            } else {
                "\n"
            };
            if newline == "\r\n"
                && change.replacement.ends_with('\n')
                && !change.replacement.ends_with("\r\n")
            {
                change.replacement.pop();
                change.replacement.push_str(newline);
            }
            change.replacement.insert_str(0, newline);
            repaired_unterminated_heading = true;
        }
        changes.push(change);
    }

    // Two section insertions at an unterminated heading's EOF have no
    // unambiguous order: an ancestor append and the new section body resolve
    // to the same byte, regardless of the request order. Refuse the batch.
    if repaired_unterminated_heading
        && changes
            .iter()
            .filter(|change| {
                change.placement == Placement::Section
                    && change.range.start == body.len()
                    && change.range.is_empty()
            })
            .count()
            > 1
    {
        return Err(PatchError::Overlapping);
    }

    // A replacement deletes every section nested in it, so no other edit may
    // write into one of those. An append to the last nested section inserts
    // exactly where the replaced range ends, which the range check below lets
    // through.
    if changes.iter().any(|replaced| {
        changes
            .iter()
            .filter_map(|change| change.heading)
            .any(|heading| replaced.range.contains(&heading))
    }) {
        return Err(PatchError::Overlapping);
    }

    changes.sort_by_key(|change| (change.range.start, change.range.end, change.placement));
    let mut merged: Vec<Change> = Vec::with_capacity(changes.len());
    for mut change in changes {
        let joins_previous = merged
            .last()
            .is_some_and(|previous| previous.range.is_empty() && change.range == previous.range);
        if joins_previous && let Some(previous) = merged.last_mut() {
            // The section insertion now supplies the missing EOF separator;
            // an end-of-page append computed against the old body must not
            // add it a second time. The separator is CRLF on a CRLF page.
            if change.placement == Placement::EndOfPage
                && previous.placement == Placement::Section
                && repaired_unterminated_heading
                && !body.ends_with('\n')
                && previous.replacement.ends_with('\n')
            {
                if let Some(rest) = change.replacement.strip_prefix("\r\n") {
                    change.replacement = rest.to_owned();
                } else if let Some(rest) = change.replacement.strip_prefix('\n') {
                    change.replacement = rest.to_owned();
                }
            }
            previous.replacement.push_str(&change.replacement);
            continue;
        }
        if merged
            .last()
            .is_some_and(|previous| previous.range.end > change.range.start)
        {
            return Err(PatchError::Overlapping);
        }
        merged.push(change);
    }
    // Track the output position of each heading we copy. An edit can repeat a
    // heading and then open a fence that hides the original, leaving the same
    // number of visible headings with that name.
    let mut required = HashSet::new();
    let mut starts = sections.iter().map(|s| s.whole.start).peekable();
    let mut copy = |result: &mut String, range: Range<usize>| {
        while let Some(start) = starts.next_if(|start| *start < range.end) {
            if start >= range.start {
                required.insert(result.len() + (start - range.start));
            }
        }
        result.push_str(&body[range]);
    };
    let mut result = String::with_capacity(body.len());
    let mut cursor = 0;
    for change in merged {
        copy(&mut result, cursor..change.range.start);
        result.push_str(&change.replacement);
        cursor = change.range.end;
    }
    copy(&mut result, cursor..body.len());
    for section in new_sections {
        result.push_str(blank_line_before(&result, page_crlf));
        required.insert(result.len());
        result.push_str(&section);
    }

    // Content can introduce headings too, including a collision between
    // separate edits. Check the merged Markdown so fences and comments are
    // interpreted in context. Leave pre-existing duplicates alone.
    let mut counts = HashMap::<String, usize>::new();
    for (start, _, _, anchor) in headings(&result) {
        required.remove(&start);
        if anchor.is_empty() {
            continue;
        }
        let normalized = normalize_anchor(&anchor);
        let allowed = by_anchor.get(normalized.as_str()).map_or(1, Vec::len);
        let count = counts.entry(normalized).or_default();
        *count += 1;
        if *count > allowed {
            return Err(PatchError::HeadingExists(anchor));
        }
    }
    if !required.is_empty() {
        return Err(PatchError::HiddenHeading);
    }
    Ok(result)
}

fn validate_bounds(edits: &[PagePatchEdit]) -> Result<(), PatchError> {
    if edits.is_empty() {
        return Err(PatchError::Empty);
    }
    if edits.len() > MAX_EDITS {
        return Err(PatchError::TooMany);
    }
    let sizes = edits.iter().map(|edit| match edit {
        PagePatchEdit::Append { content, .. }
        | PagePatchEdit::AddSection { content, .. }
        | PagePatchEdit::ReplaceSection { content, .. } => content.chars().count(),
    });
    let mut total = 0usize;
    for size in sizes {
        if size > MAX_EDIT_CHARS {
            return Err(PatchError::ContentTooLarge);
        }
        total = total.saturating_add(size);
    }
    if total > MAX_CHANGED_CHARS {
        return Err(PatchError::BatchTooLarge);
    }
    Ok(())
}

fn find_section<'a>(
    sections: &'a HashMap<&str, Vec<&Section>>,
    anchor: &str,
) -> Result<&'a Section, PatchError> {
    let normalized = normalize_anchor(anchor);
    match sections.get(normalized.as_str()).map(Vec::as_slice) {
        None | Some([]) => Err(PatchError::AnchorNotFound(anchor.to_owned())),
        Some([section]) => Ok(section),
        Some(_) => Err(PatchError::AmbiguousAnchor(anchor.to_owned())),
    }
}

fn headings(body: &str) -> impl Iterator<Item = (usize, usize, u8, String)> {
    let mut offset = 0;
    let mut scanner = HeadingScanner::default();
    body.split_inclusive('\n').filter_map(move |line| {
        let start = offset;
        offset += line.len();
        let (level, anchor) = scanner.scan_line(line.strip_suffix('\n').unwrap_or(line))?;
        Some((start, offset, level, anchor))
    })
}

fn parse_sections(body: &str) -> Vec<Section> {
    let headings: Vec<_> = headings(body).collect();
    headings
        .iter()
        .enumerate()
        .map(|(index, (start, content_start, level, anchor))| {
            let end = headings[index + 1..]
                .iter()
                .find(|(_, _, next_level, _)| next_level <= level)
                .map(|(next_start, _, _, _)| *next_start)
                .unwrap_or(body.len());
            Section {
                anchor: anchor.clone(),
                normalized: normalize_anchor(anchor),
                level: *level,
                whole: *start..end,
                content: *content_start..end,
            }
        })
        .collect()
}

#[derive(Default)]
enum HeadingScanner {
    #[default]
    Body,
    Fence(char, usize),
    Comment,
}

impl HeadingScanner {
    fn scan_line(&mut self, line: &str) -> Option<(u8, String)> {
        match *self {
            Self::Fence(marker, width) => {
                if closes_fence(line, marker, width) {
                    *self = Self::Body;
                }
            }
            Self::Comment => {
                if line.contains("-->") {
                    *self = Self::Body;
                }
            }
            Self::Body => {
                let trimmed = line.trim_start_matches(' ');
                // Comment blocks can contain headings or fences that should
                // not change the structure of the surrounding sections.
                if line.len() - trimmed.len() <= 3 && trimmed.starts_with("<!--") {
                    if !trimmed.contains("-->") {
                        *self = Self::Comment;
                    }
                } else if let Some((marker, width)) = fence_marker(line) {
                    *self = Self::Fence(marker, width);
                } else {
                    return heading(line);
                }
            }
        }
        None
    }
}

fn heading(line: &str) -> Option<(u8, String)> {
    let trimmed = line
        .strip_prefix("   ")
        .unwrap_or(line.trim_start_matches(' '));
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|byte| *byte == b'#').count();
    if !(1..=6).contains(&hashes)
        || !trimmed
            .as_bytes()
            .get(hashes)
            .is_none_or(u8::is_ascii_whitespace)
    {
        return None;
    }
    let mut title = trimmed[hashes..].trim().to_owned();
    // A trailing `#` run closes the heading only after a space or tab
    // (CommonMark), so `## C#` keeps its `#`.
    let without_closing = title.trim_end_matches('#');
    if without_closing.is_empty() || without_closing.ends_with([' ', '\t']) {
        title = without_closing.trim_end().to_owned();
    }
    Some((hashes as u8, title))
}

fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let width = trimmed.chars().take_while(|c| *c == marker).count();
    // A backtick fence's info string cannot contain a backtick, so
    // ```` ```code``` text ```` is a paragraph with an inline span, not a
    // fence that would hide every heading after it.
    if marker == '`' && trimmed[width..].contains('`') {
        return None;
    }
    (width >= 3).then_some((marker, width))
}

fn closes_fence(line: &str, marker: char, width: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return false;
    }
    let count = trimmed
        .chars()
        .take_while(|candidate| *candidate == marker)
        .count();
    count >= width && trimmed[count..].trim().is_empty()
}

fn parse_single_heading(raw: &str) -> Result<(u8, String), PatchError> {
    if raw.contains('\n') {
        return Err(PatchError::InvalidNewHeading);
    }
    let (level, title) = heading(raw).ok_or(PatchError::InvalidNewHeading)?;
    if level == 1 || title.is_empty() {
        return Err(PatchError::InvalidNewHeading);
    }
    Ok((level, title))
}

fn normalize_anchor(raw: &str) -> String {
    let title = heading(raw)
        .map(|(_, title)| title)
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| raw.to_owned());
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The page's dominant line ending, used for the boundaries the append and
/// add-section builders insert. A page that uses CRLF for at least half of
/// its line breaks is CRLF; a pure-LF or newline-free page stays LF.
fn page_line_ending(body: &str) -> &'static str {
    let crlf = body.matches("\r\n").count();
    let lf = body.matches('\n').count() - crlf;
    if crlf > 0 && crlf >= lf { "\r\n" } else { "\n" }
}

fn appended(existing: &str, content: &str, newline: &str) -> String {
    let prefix = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        newline
    };
    let suffix = if content.ends_with('\n') { "" } else { newline };
    format!("{prefix}{content}{suffix}")
}

/// A new section's heading, a blank line, then its text (MD022). The blank
/// line before it depends on the preceding text and is added at insertion
/// time. `newline` is the page's dominant line ending.
fn new_section(heading: &str, content: &str, newline: &str) -> String {
    let content = content.trim_start_matches(['\r', '\n']);
    if content.is_empty() {
        return format!("{heading}{newline}");
    }
    let suffix = if content.ends_with('\n') { "" } else { newline };
    format!("{heading}{newline}{newline}{content}{suffix}")
}

fn blank_line_before(preceding: &str, crlf: bool) -> &'static str {
    if preceding.is_empty() || preceding.ends_with("\n\n") || preceding.ends_with("\r\n\r\n") {
        ""
    } else if preceding.ends_with('\n') {
        if crlf { "\r\n" } else { "\n" }
    } else if crlf {
        "\r\n\r\n"
    } else {
        "\n\n"
    }
}

/// The replacement for a section's body range (everything after the heading
/// line up to the next heading). The `original` region's blank-line padding is
/// preserved: the blank line after the heading and the blank line(s) before the
/// next heading survive, so a replace no longer collapses `## One\n\nnew\n\n`
/// into `## One\nnew\n`. A body-less original keeps its padding too.
fn section_content(original: &str, content: &str, heading_crlf: bool) -> String {
    fn trim_start(mut text: &str) -> &str {
        while let Some(rest) = text
            .strip_prefix("\r\n")
            .or_else(|| text.strip_prefix('\n'))
        {
            text = rest;
        }
        text
    }
    fn trim_end(mut text: &str) -> &str {
        while let Some(rest) = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
        {
            text = rest;
        }
        text
    }
    let leading = &original[..original.len() - trim_start(original).len()];
    let trailing = &original[trim_end(original).len()..];
    let (line_ending, trailing_blanks) = if let Some(rest) = trailing.strip_prefix("\r\n") {
        ("\r\n", rest)
    } else if let Some(rest) = trailing.strip_prefix('\n') {
        ("\n", rest)
    } else if heading_crlf {
        ("\r\n", "")
    } else {
        ("\n", "")
    };
    let body = trim_end(trim_start(content));
    if body.is_empty() {
        return format!("{leading}{trailing_blanks}");
    }
    format!("{leading}{body}{line_ending}{trailing_blanks}")
}

/// True when `content` contains a parsed heading with the section's own anchor.
fn content_repeats_heading(content: &str, normalized_anchor: &str) -> bool {
    let mut scanner = HeadingScanner::default();
    content
        .lines()
        .filter_map(|line| scanner.scan_line(line))
        .any(|(_, anchor)| normalize_anchor(&anchor) == normalized_anchor)
}

fn hash(bytes: &[u8]) -> String {
    lower_hex(Sha256::digest(bytes))
}

fn constant_time_eq(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0u8, |different, (a, b)| different | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_section_keeps_crlf_blank_lines() {
        let body = "# T\r\n\r\n## One\r\n\r\nold\r\n\r\n## Two\r\n\r\nother\r\n";
        let section = section_hashes(body)
            .0
            .into_iter()
            .find(|s| s.anchor == "One")
            .unwrap();
        let edit = PagePatchEdit::ReplaceSection {
            anchor: "One".into(),
            section_sha256: section.sha256,
            content: "new".into(),
        };
        assert_eq!(
            apply(body, &[edit]).unwrap(),
            "# T\r\n\r\n## One\r\n\r\nnew\r\n\r\n## Two\r\n\r\nother\r\n"
        );
    }

    #[test]
    fn replace_section_keeps_line_endings_and_padding_at_boundaries() {
        for (body, content, expected) in [
            (
                "# T\n## One\n\nold\n\n## Two\nend",
                "\nnew\n",
                "# T\n## One\n\nnew\n\n## Two\nend",
            ),
            (
                "# T\r\n## One\r\n\r\nold\r\n\r\n## Two\r\nend",
                "\r\nnew\r\n",
                "# T\r\n## One\r\n\r\nnew\r\n\r\n## Two\r\nend",
            ),
            (
                "# T\r\n## One\r\nold\r\n## Two\r\nend",
                "new\r\n",
                "# T\r\n## One\r\nnew\r\n## Two\r\nend",
            ),
            (
                "# T\r\n## One\r\n## Two\r\nend",
                "new",
                "# T\r\n## One\r\nnew\r\n## Two\r\nend",
            ),
            ("# T\r\n## One\r\nold", "new", "# T\r\n## One\r\nnew\r\n"),
            (
                "# T\r\n## One\r\n\r\nold\n\r\n## Two\nend",
                "new\n",
                "# T\r\n## One\r\n\r\nnew\n\r\n## Two\nend",
            ),
            (
                "# T\r\n## One\r\n\r\nold\r\n\r\n## Two\r\nend",
                "",
                "# T\r\n## One\r\n\r\n\r\n## Two\r\nend",
            ),
        ] {
            let edit = PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one_hash(body),
                content: content.into(),
            };
            let actual = apply(body, &[edit]).unwrap();
            assert_eq!(actual, expected, "body: {body:?}, content: {content:?}");
            assert!(
                !actual
                    .as_bytes()
                    .windows(2)
                    .any(|pair| pair[0] == b'\r' && pair[1] != b'\n')
            );
            assert!(!actual.ends_with('\r'));
        }
    }

    #[test]
    fn hashes_ignore_headings_inside_fences_and_flag_duplicates() {
        let body = "# T\n## Same\na\n```md\n## Hidden\n```\n## Same\nb\n";
        let (sections, truncated) = section_hashes(body);
        assert!(!truncated);
        assert_eq!(sections.iter().filter(|s| s.anchor == "Same").count(), 2);
        assert!(!sections.iter().any(|s| s.anchor == "Hidden"));
        assert_eq!(
            apply(
                body,
                &[PagePatchEdit::Append {
                    target: AppendTarget::Section,
                    anchor: Some("same".into()),
                    content: "x".into(),
                }]
            ),
            Err(PatchError::AmbiguousAnchor("same".into()))
        );
    }

    #[test]
    fn a_backtick_run_with_a_backtick_after_it_does_not_open_a_fence() {
        // CommonMark: a backtick fence's info string cannot contain a
        // backtick, so this line is a paragraph with an inline code span.
        // Read as a fence, it would hide `## Two` and stretch `## One` to
        // the end of the page.
        let body = "# T\n## One\n```npm ci``` installs deps.\n## Two\nother\n";
        let anchors: Vec<_> = section_hashes(body)
            .0
            .into_iter()
            .map(|section| section.anchor)
            .collect();
        assert_eq!(anchors, ["T", "One", "Two"]);

        let patched = apply(
            body,
            &[PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one_hash(body),
                content: "new\n".into(),
            }],
        )
        .unwrap();
        assert_eq!(patched, "# T\n## One\nnew\n## Two\nother\n");
    }

    #[test]
    fn a_tilde_fence_may_carry_backticks_in_its_info_string() {
        let body = "# T\n## One\n~~~ `md`\n## Hidden\n~~~\n## Two\n";
        let anchors: Vec<_> = section_hashes(body)
            .0
            .into_iter()
            .map(|section| section.anchor)
            .collect();
        assert_eq!(anchors, ["T", "One", "Two"]);
    }

    #[test]
    fn replaces_one_section_only_with_its_hash() {
        let body = "# T\n## One\nold\n### Child\nkept in section\n## Two\nother\n";
        let hash = section_hashes(body)
            .0
            .into_iter()
            .find(|section| section.anchor == "One")
            .unwrap()
            .sha256;
        let patched = apply(
            body,
            &[PagePatchEdit::ReplaceSection {
                anchor: "## One".into(),
                section_sha256: hash,
                content: "new".into(),
            }],
        )
        .unwrap();
        assert_eq!(patched, "# T\n## One\nnew\n## Two\nother\n");
    }

    fn one_hash(body: &str) -> String {
        section_hashes(body)
            .0
            .into_iter()
            .find(|section| section.anchor == "One")
            .unwrap()
            .sha256
    }

    #[test]
    fn unnamed_headings_bound_a_patch_without_becoming_targets() {
        for separator in ["##", "  ##  ###  ", "#", "##\r"] {
            let tail = format!("{separator}\nkeep me\n## Next\nlater\n");
            let body = format!("## One\nold\n{tail}");
            let patched = apply(
                &body,
                &[PagePatchEdit::ReplaceSection {
                    anchor: "One".into(),
                    section_sha256: one_hash(&body),
                    content: "new".into(),
                }],
            )
            .unwrap();
            assert_eq!(patched, format!("## One\nnew\n{tail}"));
            assert_eq!(one_hash(&body), hash(b"## One\nold\n"));
            assert_eq!(section_hashes(&body).0.len(), 2);
            assert_eq!(
                parse_single_heading(separator),
                Err(PatchError::InvalidNewHeading)
            );
        }
    }

    #[test]
    fn unnamed_subheadings_and_literal_hashes_stay_in_the_parent_section() {
        let body = "## One\n###\nchild\n```md\n##\n```\n<!--\n##\n-->\n";
        assert_eq!(one_hash(body), hash(body.as_bytes()));
        assert_eq!(section_hashes(body).0.len(), 1);
    }

    #[test]
    fn replace_section_keeps_blank_lines_around_headings() {
        let body = "# T\n\n## One\n\nold\n\n## Two\n\nother\n";
        let patched = apply(
            body,
            &[PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one_hash(body),
                content: "new".into(),
            }],
        )
        .unwrap();
        assert_eq!(patched, "# T\n\n## One\n\nnew\n\n## Two\n\nother\n");
    }

    #[test]
    fn replace_section_preserves_a_last_sections_single_trailing_newline() {
        let body = "# T\n\n## One\n\nold\n";
        let patched = apply(
            body,
            &[PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one_hash(body),
                content: "new".into(),
            }],
        )
        .unwrap();
        assert_eq!(patched, "# T\n\n## One\n\nnew\n");
    }

    #[test]
    fn replace_section_refuses_the_title_heading() {
        let body = "# T\n\nintro\n\n## One\n\nold\n";
        let title = section_hashes(body)
            .0
            .into_iter()
            .find(|section| section.anchor == "T")
            .unwrap();
        assert_eq!(
            apply(
                body,
                &[PagePatchEdit::ReplaceSection {
                    anchor: "T".into(),
                    section_sha256: title.sha256,
                    content: "new intro".into(),
                }]
            ),
            Err(PatchError::TitleSection("T".into()))
        );
    }

    #[test]
    fn replace_section_content_repeating_its_heading_is_refused_but_subheadings_pass() {
        let body = "# T\n\n## One\n\nold\n\n## Two\n\nother\n";
        assert_eq!(
            apply(
                body,
                &[PagePatchEdit::ReplaceSection {
                    anchor: "One".into(),
                    section_sha256: one_hash(body),
                    content: "## One\n\nnew\n".into(),
                }]
            ),
            Err(PatchError::SectionContentRepeatsHeading("One".into()))
        );
        // A genuine sub-heading under the section is not a duplicate and stays.
        let patched = apply(
            body,
            &[PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one_hash(body),
                content: "### Detail\n\nnew\n".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            patched,
            "# T\n\n## One\n\n### Detail\n\nnew\n\n## Two\n\nother\n"
        );
    }

    #[test]
    fn replace_section_inline_backtick_run_does_not_mask_repeated_heading() {
        let body = "# T\n\n## One\n\nold\n\n## Two\n\nother\n";
        assert_eq!(
            apply(
                body,
                &[PagePatchEdit::ReplaceSection {
                    anchor: "One".into(),
                    section_sha256: one_hash(body),
                    content: "```code``` text\n## One\n".into(),
                }]
            ),
            Err(PatchError::SectionContentRepeatsHeading("One".into()))
        );
    }

    #[test]
    fn standalone_html_comments_do_not_change_section_boundaries() {
        let next_comment = "<!--\n## Status\nKeep this note with the next section.\n-->";
        let body = format!(
            "# Notes\n\n## Status\n\nOld status.\n\n<!--\n## Editor note\n```md\n-->\n\n\
             ## Next\n\n{next_comment}\n\nKeep this section.\n\n<!-- End of notes -->\n\n## Later\n"
        );
        let (sections, _) = section_hashes(&body);
        assert_eq!(
            sections
                .iter()
                .map(|section| section.anchor.as_str())
                .collect::<Vec<_>>(),
            ["Notes", "Status", "Next", "Later"]
        );

        let content =
            "Updated status.\n\n   <!--\n## Status\nKeep this comment in the replacement.\n-->";
        let patched = apply(
            &body,
            &[PagePatchEdit::ReplaceSection {
                anchor: "Status".into(),
                section_sha256: sections[1].sha256.clone(),
                content: content.into(),
            }],
        )
        .unwrap();
        assert_eq!(
            patched,
            format!(
                "# Notes\n\n## Status\n\n{content}\n\n## Next\n\n{next_comment}\n\n\
                 Keep this section.\n\n<!-- End of notes -->\n\n## Later\n"
            )
        );
    }

    #[test]
    fn stale_hash_and_conflicting_targets_fail_without_output() {
        let body = "# T\n## One\nold\n";
        assert!(matches!(
            apply(
                body,
                &[PagePatchEdit::ReplaceSection {
                    anchor: "One".into(),
                    section_sha256: "0".repeat(64),
                    content: "new".into(),
                }]
            ),
            Err(PatchError::SectionPreconditionFailed(_))
        ));
        let edits = [
            PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("One".into()),
                content: "a".into(),
            },
            PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("one".into()),
                content: "b".into(),
            },
        ];
        assert!(matches!(
            apply(body, &edits),
            Err(PatchError::DuplicateTarget(_))
        ));
    }

    #[test]
    fn patch_rejects_new_duplicate_headings_across_edit_content() {
        let body = "# Status\n## Log\nold\n";
        let append = |text: &str| PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some("Log".into()),
            content: text.into(),
        };
        let add = |text: &str| PagePatchEdit::AddSection {
            anchor: "## Next steps".into(),
            content: text.into(),
        };
        for edits in [
            vec![PagePatchEdit::Append {
                target: AppendTarget::EndOfPage,
                anchor: None,
                content: "### Log".into(),
            }],
            vec![append("## LOG\nnew")],
            vec![add("## Next   steps\nnew")],
            vec![append("### NEXT steps"), add("new")],
            vec![add("new"), append("### NEXT steps")],
        ] {
            assert!(
                matches!(apply(body, &edits), Err(PatchError::HeadingExists(_))),
                "{edits:?}"
            );
        }

        // Parse the finished Markdown. The heading in the example is literal,
        // and an unrelated duplicate already in the source can stay.
        let original = "# Status\n## Log\n## Day\n## Day\n";
        let result = apply(
            original,
            &[append("~~~\n## LOG\n~~~"), add("<!--\n## Log\n-->")],
        )
        .unwrap();
        assert!(result.contains("~~~\n## LOG\n~~~"));
        assert!(result.contains("## Next steps"));
    }

    #[test]
    fn add_section_requires_its_heading_to_be_visible_in_the_finished_page() {
        let add = |name: &str, content: &str| PagePatchEdit::AddSection {
            anchor: format!("## {name}"),
            content: content.into(),
        };
        let append = |content: &str| PagePatchEdit::Append {
            target: AppendTarget::EndOfPage,
            anchor: None,
            content: content.into(),
        };
        for opening in ["```sh", "~~~", "<!--"] {
            assert!(apply(opening, &[add("Log", "entry")]).is_err());
            assert!(apply("body", &[add("Log", "entry"), append(opening)]).is_err());
            assert!(apply("body", &[add("One", opening), add("Two", "entry")]).is_err());
        }
        // A heading with the same name elsewhere cannot stand in for the hidden one.
        assert!(apply("body", &[append("## Log\n```"), add("Log", "entry")]).is_err());

        // The append closes the block before the heading, even when listed second.
        for (opening, closing) in [("```sh", "```"), ("<!--", "-->")] {
            let result = apply(opening, &[add("Log", "entry"), append(closing)]).unwrap();
            assert_eq!(section_hashes(&result).0[0].anchor, "Log");
        }
    }

    #[test]
    fn edits_cannot_hide_a_later_existing_heading() {
        let body = "## One\nold\n## Two\nother\n";
        let one = |body: &str| {
            section_hashes(body)
                .0
                .into_iter()
                .find(|section| section.anchor == "One")
                .unwrap()
                .sha256
        };
        for opening in ["```sh", "~~~", "<!--"] {
            let append = PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("One".into()),
                content: opening.into(),
            };
            assert!(
                matches!(apply(body, &[append]), Err(PatchError::HiddenHeading)),
                "{opening}"
            );
            let replace = PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one(body),
                content: opening.into(),
            };
            assert!(
                matches!(apply(body, &[replace]), Err(PatchError::HiddenHeading)),
                "{opening}"
            );
        }
        // Controls: a balanced block, a block opened in the last section,
        // and a replacement that deletes the nested heading it would hide.
        let fenced = PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some("One".into()),
            content: "```sh\nls\n```".into(),
        };
        let result = apply(body, &[fenced]).unwrap();
        assert_eq!(section_hashes(&result).0.len(), 2);
        let open_last = PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some("Two".into()),
            content: "```sh".into(),
        };
        assert!(apply(body, &[open_last]).is_ok());
        let nested = "## One\nold\n### Child\nx\n## Two\nother\n";
        let replace = PagePatchEdit::ReplaceSection {
            anchor: "One".into(),
            section_sha256: one(nested),
            content: "```sh\nls\n```".into(),
        };
        let result = apply(nested, &[replace]).unwrap();
        let anchors: Vec<_> = section_hashes(&result)
            .0
            .into_iter()
            .map(|section| section.anchor)
            .collect();
        assert_eq!(anchors, ["One", "Two"]);
    }

    #[test]
    fn a_matching_heading_cannot_stand_in_for_a_hidden_original() {
        let body = "## One\nold\n## Two\nother\n";
        for opening in ["```sh", "~~~", "<!--"] {
            let content = format!("## Two\n{opening}");
            for edit in [
                PagePatchEdit::Append {
                    target: AppendTarget::Section,
                    anchor: Some("One".into()),
                    content: content.clone(),
                },
                PagePatchEdit::ReplaceSection {
                    anchor: "One".into(),
                    section_sha256: one_hash(body),
                    content,
                },
            ] {
                assert_eq!(apply(body, &[edit]), Err(PatchError::HiddenHeading));
            }
        }
    }

    #[test]
    fn an_unnamed_boundary_cannot_be_hidden() {
        let body = "## One\nold\n##\nkeep me\n";
        let edit = PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some("One".into()),
            content: "<!--".into(),
        };
        assert_eq!(apply(body, &[edit]), Err(PatchError::HiddenHeading));
    }

    #[test]
    fn kept_headings_follow_edits_that_move_them() {
        let body = "## One\r\n### Child\r\nold\r\n## Two\r\n## Day\r\n## Day";
        let edits = [
            PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("Two".into()),
                content: "café".into(),
            },
            PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: one_hash(body),
                content: "new".into(),
            },
        ];
        assert_eq!(
            apply(body, &edits).unwrap(),
            "## One\r\nnew\r\n## Two\r\ncafé\r\n## Day\r\n## Day"
        );
    }

    #[test]
    fn patch_can_reuse_a_replaced_subheading_but_not_a_sibling() {
        let body = "## One\n### Child\nold\n## Two\nother\n";
        let replace = |name: &str| PagePatchEdit::ReplaceSection {
            anchor: "One".into(),
            section_sha256: one_hash(body),
            content: format!("### {name}\nnew"),
        };
        assert_eq!(
            apply(body, &[replace("Child")]).unwrap(),
            body.replace("old", "new")
        );
        assert_eq!(
            apply(body, &[replace("Two")]),
            Err(PatchError::HeadingExists("Two".into()))
        );
    }

    #[test]
    fn appends_to_section_or_page_and_adds_a_unique_section() {
        let body = "# T\n## Log\none\n## Tail\ntwo";
        let patched = apply(
            body,
            &[
                PagePatchEdit::Append {
                    target: AppendTarget::Section,
                    anchor: Some("Log".into()),
                    content: "next".into(),
                },
                PagePatchEdit::AddSection {
                    anchor: "## Fresh".into(),
                    content: "new".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            patched,
            "# T\n## Log\none\nnext\n## Tail\ntwo\n\n## Fresh\n\nnew\n"
        );
    }

    /// An append to the last section, an `end_of_page` append and a new
    /// section all insert at the end of the page. Each still lands where its
    /// anchor resolved in the captured body, whatever the request order.
    #[test]
    fn same_offset_edits_land_where_they_resolved_in_any_order() {
        let body = "# Status\n## Log\nold\n";
        let edits = [
            PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("Log".into()),
                content: "entry".into(),
            },
            PagePatchEdit::Append {
                target: AppendTarget::EndOfPage,
                anchor: None,
                content: "footer".into(),
            },
            PagePatchEdit::AddSection {
                anchor: "## Decisions".into(),
                content: "d1".into(),
            },
        ];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let batch = order.map(|index| edits[index].clone());
            assert_eq!(
                apply(body, &batch).unwrap(),
                "# Status\n## Log\nold\nentry\nfooter\n\n## Decisions\n\nd1\n",
                "request order {order:?}"
            );
        }

        // New sections keep the order the request gave them.
        let added = |title: &str| PagePatchEdit::AddSection {
            anchor: format!("## {title}"),
            content: title.to_lowercase(),
        };
        assert_eq!(
            apply(body, &[added("Beta"), added("Alpha")]).unwrap(),
            "# Status\n## Log\nold\n\n## Beta\n\nbeta\n\n## Alpha\n\nalpha\n"
        );
    }

    /// #2015: an added heading gets a blank line on each side (MD022),
    /// whatever precedes it, and `end_of_page` stays the end of the page that
    /// was read, so it lands before the section the same batch adds.
    #[test]
    fn an_added_section_is_separated_by_blank_lines() {
        let body = "# Test\n\n## Section A\n\nline alpha\n";
        let edits = [
            PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("Section A".into()),
                content: "line beta".into(),
            },
            PagePatchEdit::AddSection {
                anchor: "## Section B".into(),
                content: "line gamma".into(),
            },
            PagePatchEdit::Append {
                target: AppendTarget::EndOfPage,
                anchor: None,
                content: "line delta".into(),
            },
        ];
        assert_eq!(
            apply(body, &edits).unwrap(),
            "# Test\n\n## Section A\n\nline alpha\nline beta\nline delta\n\n## Section B\n\nline gamma\n"
        );
        let add = |content: &str| PagePatchEdit::AddSection {
            anchor: "## New".into(),
            content: content.into(),
        };
        // No newline at EOF, an existing blank line, an empty page, an empty
        // section and content that already opens with a blank line.
        assert_eq!(
            apply("# T\nx", &[add("y")]).unwrap(),
            "# T\nx\n\n## New\n\ny\n"
        );
        assert_eq!(
            apply("# T\n\n", &[add("y")]).unwrap(),
            "# T\n\n## New\n\ny\n"
        );
        assert_eq!(apply("", &[add("y")]).unwrap(), "## New\n\ny\n");
        assert_eq!(apply("# T\n", &[add("")]).unwrap(), "# T\n\n## New\n");
        assert_eq!(
            apply("# T\n", &[add("\ny")]).unwrap(),
            "# T\n\n## New\n\ny\n"
        );
    }

    /// Replacing a section deletes the sections nested in it, so an edit to
    /// one of them overlaps the replacement, also when it inserts exactly
    /// where the replaced range ends. Edits outside the replaced section
    /// still apply.
    #[test]
    fn edits_to_sections_inside_a_replaced_one_overlap_it() {
        let replace = |body: &str, anchor: &str, content: &str| PagePatchEdit::ReplaceSection {
            anchor: anchor.into(),
            section_sha256: section_hashes(body)
                .0
                .into_iter()
                .find(|section| section.anchor == anchor)
                .unwrap()
                .sha256,
            content: content.into(),
        };
        let append = |anchor: &str| PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some(anchor.into()),
            content: "x".into(),
        };

        // `### Child` is the last section inside `## One`.
        let body = "# T\n## One\nold\n### Child\nkept\n## Two\nother\n";
        let replace_one = replace(body, "One", "new");
        for batch in [
            [replace_one.clone(), append("Child")],
            [append("Child"), replace_one.clone()],
        ] {
            assert_eq!(apply(body, &batch), Err(PatchError::Overlapping));
        }
        // A nested section with no text of its own is replaced in place too.
        let empty_child = "# T\n## One\nold\n### Child\n## Two\nother\n";
        assert_eq!(
            apply(
                empty_child,
                &[
                    replace(empty_child, "One", "new"),
                    replace(empty_child, "Child", "y"),
                ]
            ),
            Err(PatchError::Overlapping)
        );

        // Controls: the next section and the page title are not inside it.
        assert_eq!(
            apply(body, &[replace_one.clone(), append("Two")]).unwrap(),
            "# T\n## One\nnew\n## Two\nother\nx\n"
        );
        assert_eq!(
            apply(body, &[replace_one, append("T")]).unwrap(),
            "# T\n## One\nnew\n## Two\nother\nx\n"
        );
        // When the replaced section ends the page, the end of the page and a
        // new section still follow it.
        let last = "# T\n## Zero\nz\n## One\nold\n### Child\nkept\n";
        let end_of_page = PagePatchEdit::Append {
            target: AppendTarget::EndOfPage,
            anchor: None,
            content: "footer".into(),
        };
        let next = PagePatchEdit::AddSection {
            anchor: "## Next".into(),
            content: "n".into(),
        };
        assert_eq!(
            apply(last, &[replace(last, "One", "new"), end_of_page, next]).unwrap(),
            "# T\n## Zero\nz\n## One\nnew\nfooter\n\n## Next\n\nn\n"
        );
        assert_eq!(
            apply(last, &[replace(last, "One", "new"), append("Child")]),
            Err(PatchError::Overlapping)
        );
    }

    /// The durable-pages skill tells agents how to write these edits, so every
    /// op it names has to be one the tool accepts. It once named
    /// `append_to_section`, which fails to deserialize.
    #[test]
    fn the_durable_pages_skill_names_only_ops_the_tool_accepts() {
        let skill = ai_memory_core::routing_skills::MANAGED_SKILLS
            .iter()
            .find(|skill| skill.name == "ai-memory-durable-pages")
            .expect("the durable-pages skill is bundled")
            .content;
        let mut named = skill
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| *word == "append" || word.ends_with("_section"))
            .collect::<Vec<_>>();
        named.sort_unstable();
        named.dedup();
        for op in ["append", "add_section", "replace_section"] {
            assert!(named.contains(&op), "the skill never names `{op}`");
        }
        for op in named {
            let edit = serde_json::json!({
                "op": op,
                "target": "section",
                "anchor": "## Notes",
                "section_sha256": "0",
                "content": "x",
            });
            assert!(
                serde_json::from_value::<PagePatchEdit>(edit).is_ok(),
                "the skill names `{op}`, which memory_patch_page rejects"
            );
        }
    }

    #[test]
    fn a_trailing_hash_closes_a_heading_only_after_a_space() {
        let body = "# T\n## Notes on C#\nold\n## Tail ##\nend\n";
        let anchors: Vec<_> = section_hashes(body)
            .0
            .into_iter()
            .map(|section| section.anchor)
            .collect();
        assert_eq!(anchors, ["T", "Notes on C#", "Tail"]);
        let patched = apply(
            body,
            &[
                PagePatchEdit::Append {
                    target: AppendTarget::Section,
                    anchor: Some("Notes on C#".into()),
                    content: "more".into(),
                },
                PagePatchEdit::AddSection {
                    anchor: "## F#".into(),
                    content: "new".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            patched,
            "# T\n## Notes on C#\nold\nmore\n## Tail ##\nend\n\n## F#\n\nnew\n"
        );
    }
    #[test]
    fn replace_section_at_unterminated_heading_adds_a_separator() {
        for (body, content, expected) in [
            ("# T\n## One", "new", "# T\n## One\nnew\n"),
            ("# T\r\n## One", "new", "# T\r\n## One\r\nnew\r\n"),
            ("# T\r\n## One", "new\r\n", "# T\r\n## One\r\nnew\r\n"),
            ("## One", "new\n", "## One\nnew\n"),
            ("# T\n## One", "", "# T\n## One"),
            ("# T\n## One", "\n\n", "# T\n## One"),
        ] {
            let section = section_hashes(body)
                .0
                .into_iter()
                .find(|s| s.anchor == "One")
                .unwrap();
            let edit = PagePatchEdit::ReplaceSection {
                anchor: "One".into(),
                section_sha256: section.sha256,
                content: content.into(),
            };
            assert_eq!(
                apply(body, &[edit]).unwrap(),
                expected,
                "{body:?} {content:?}"
            );
        }
    }

    #[test]
    fn replace_unterminated_heading_and_append_at_eof_are_ordered() {
        let body = "# T\n## One";
        let section = section_hashes(body)
            .0
            .into_iter()
            .find(|s| s.anchor == "One")
            .unwrap();
        let replace = PagePatchEdit::ReplaceSection {
            anchor: "One".into(),
            section_sha256: section.sha256,
            content: "new".into(),
        };
        let append = PagePatchEdit::Append {
            target: AppendTarget::EndOfPage,
            anchor: None,
            content: "footer".into(),
        };
        for edits in [
            vec![replace.clone(), append.clone()],
            vec![append.clone(), replace.clone()],
        ] {
            assert_eq!(apply(body, &edits).unwrap(), "# T\n## One\nnew\nfooter\n");
        }
        let add = PagePatchEdit::AddSection {
            anchor: "## Next".into(),
            content: "end".into(),
        };
        for edits in [
            vec![replace.clone(), append.clone(), add.clone()],
            vec![replace.clone(), add.clone(), append.clone()],
            vec![append.clone(), replace.clone(), add.clone()],
            vec![append.clone(), add.clone(), replace.clone()],
            vec![add.clone(), replace.clone(), append.clone()],
            vec![add, append, replace],
        ] {
            assert_eq!(
                apply(body, &edits).unwrap(),
                "# T\n## One\nnew\nfooter\n\n## Next\n\nend\n"
            );
        }
    }
    #[test]
    fn append_section_and_eof_keep_existing_spacing() {
        for (body, expected) in [
            ("# T\n## One\nold", "# T\n## One\nold\nsection\n\nfooter\n"),
            ("# T\n## One", "# T\n## One\nsection\n\nfooter\n"),
            ("# T\n## One\n", "# T\n## One\nsection\nfooter\n"),
        ] {
            let section = PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("One".into()),
                content: "section".into(),
            };
            let footer = PagePatchEdit::Append {
                target: AppendTarget::EndOfPage,
                anchor: None,
                content: "footer".into(),
            };
            for edits in [
                vec![section.clone(), footer.clone()],
                vec![footer.clone(), section.clone()],
            ] {
                assert_eq!(apply(body, &edits).unwrap(), expected, "{body:?}");
            }
        }
    }

    #[test]
    fn replacing_unterminated_heading_refuses_an_ancestor_append_at_same_eof() {
        let body = "# T\n## Parent\ntext\n### One";
        let section = section_hashes(body)
            .0
            .into_iter()
            .find(|s| s.anchor == "One")
            .unwrap();
        let replace = PagePatchEdit::ReplaceSection {
            anchor: "One".into(),
            section_sha256: section.sha256,
            content: "new".into(),
        };
        let append_parent = PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some("Parent".into()),
            content: "parent".into(),
        };
        let append_eof = PagePatchEdit::Append {
            target: AppendTarget::EndOfPage,
            anchor: None,
            content: "footer".into(),
        };
        for edits in [
            vec![replace.clone(), append_parent.clone(), append_eof.clone()],
            vec![replace.clone(), append_eof.clone(), append_parent.clone()],
            vec![append_parent.clone(), replace.clone(), append_eof.clone()],
            vec![append_parent.clone(), append_eof.clone(), replace.clone()],
            vec![append_eof.clone(), replace.clone(), append_parent.clone()],
            vec![append_eof, append_parent, replace],
        ] {
            assert_eq!(apply(body, &edits), Err(PatchError::Overlapping));
        }
    }

    /// No boundary inserted by any builder may leave a bare `\r` (a `\r` not
    /// followed by `\n`) or a trailing `\r`. #2281 asserts this for
    /// replace_section; #2290 extends it to append and add-section.
    fn assert_no_stray_cr(actual: &str) {
        assert!(
            !actual
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0] == b'\r' && pair[1] != b'\n'),
            "bare \\r in {actual:?}"
        );
        assert!(!actual.ends_with('\r'), "trailing \\r in {actual:?}");
    }

    /// #2290: appending to a section emits `\r\n` boundaries on a CRLF page,
    /// `\n` on an LF page, and never a bare or trailing `\r` on a mixed page.
    #[test]
    fn append_to_section_matches_the_page_line_ending() {
        for (body, expected) in [
            // Pure LF.
            ("# T\n## One\nold\n", Some("# T\n## One\nold\nnew\n")),
            // Pure CRLF.
            (
                "# T\r\n## One\r\nold\r\n",
                Some("# T\r\n## One\r\nold\r\nnew\r\n"),
            ),
            // CRLF with an unterminated section at EOF: the inserted
            // separator and suffix are both CRLF.
            (
                "# T\r\n## One\r\nold",
                Some("# T\r\n## One\r\nold\r\nnew\r\n"),
            ),
            // Mixed (CRLF-dominant): invariant only, asserted below.
            ("# T\r\n## One\r\nold\nmore\r\n", None),
        ] {
            let edit = PagePatchEdit::Append {
                target: AppendTarget::Section,
                anchor: Some("One".into()),
                content: "new".into(),
            };
            let actual = apply(body, &[edit]).unwrap();
            if let Some(expected) = expected {
                assert_eq!(actual, expected, "body: {body:?}");
            }
            assert_no_stray_cr(&actual);
        }
    }

    /// #2290: appending at end of page follows the page's line ending.
    #[test]
    fn append_end_of_page_matches_the_page_line_ending() {
        for (body, expected) in [
            ("# T\n## One\nold\n", Some("# T\n## One\nold\nfoot\n")),
            (
                "# T\r\n## One\r\nold\r\n",
                Some("# T\r\n## One\r\nold\r\nfoot\r\n"),
            ),
            // Unterminated CRLF EOF: the inserted leading separator is CRLF.
            (
                "# T\r\n## One\r\nold",
                Some("# T\r\n## One\r\nold\r\nfoot\r\n"),
            ),
            ("# T\r\n## One\r\nold\nmore\r\n", None),
        ] {
            let edit = PagePatchEdit::Append {
                target: AppendTarget::EndOfPage,
                anchor: None,
                content: "foot".into(),
            };
            let actual = apply(body, &[edit]).unwrap();
            if let Some(expected) = expected {
                assert_eq!(actual, expected, "body: {body:?}");
            }
            assert_no_stray_cr(&actual);
        }
    }

    /// #2290: a new section's heading, its blank separators and its body all
    /// use the page's line ending.
    #[test]
    fn add_section_matches_the_page_line_ending() {
        for (body, expected) in [
            (
                "# T\n\n## One\n\nold\n",
                Some("# T\n\n## One\n\nold\n\n## Two\n\nnew\n"),
            ),
            (
                "# T\r\n\r\n## One\r\n\r\nold\r\n",
                Some("# T\r\n\r\n## One\r\n\r\nold\r\n\r\n## Two\r\n\r\nnew\r\n"),
            ),
            // No trailing newline on a CRLF page: a full CRLF blank line is
            // inserted before the new heading.
            ("# T\r\nx", Some("# T\r\nx\r\n\r\n## Two\r\n\r\nnew\r\n")),
            ("# T\r\n## One\r\nold\nmore\r\n", None),
        ] {
            let edit = PagePatchEdit::AddSection {
                anchor: "## Two".into(),
                content: "new".into(),
            };
            let actual = apply(body, &[edit]).unwrap();
            if let Some(expected) = expected {
                assert_eq!(actual, expected, "body: {body:?}");
            }
            assert_no_stray_cr(&actual);
        }
    }

    /// #2290: an append to a section, an end-of-page append and a new section
    /// in one batch all stay CRLF on a CRLF page, including when the page ends
    /// in an unterminated heading repaired by #2281/#2311.
    #[test]
    fn crlf_append_and_add_section_in_one_batch_stay_crlf() {
        let section = PagePatchEdit::Append {
            target: AppendTarget::Section,
            anchor: Some("Log".into()),
            content: "entry".into(),
        };
        let footer = PagePatchEdit::Append {
            target: AppendTarget::EndOfPage,
            anchor: None,
            content: "footer".into(),
        };
        let add = PagePatchEdit::AddSection {
            anchor: "## Decisions".into(),
            content: "d1".into(),
        };
        let body = "# Status\r\n## Log\r\nold\r\n";
        let actual = apply(body, &[section.clone(), footer.clone(), add.clone()]).unwrap();
        assert_eq!(
            actual,
            "# Status\r\n## Log\r\nold\r\nentry\r\nfooter\r\n\r\n## Decisions\r\n\r\nd1\r\n"
        );
        assert_no_stray_cr(&actual);

        // Unterminated CRLF heading repaired by a replace, then an end-of-page
        // append: the footer follows directly, with a CRLF boundary and no
        // doubled separator.
        let unterminated = "# T\r\n## One";
        let one = section_hashes(unterminated)
            .0
            .into_iter()
            .find(|s| s.anchor == "One")
            .unwrap();
        let replace = PagePatchEdit::ReplaceSection {
            anchor: "One".into(),
            section_sha256: one.sha256,
            content: "new".into(),
        };
        for edits in [
            vec![replace.clone(), footer.clone()],
            vec![footer.clone(), replace.clone()],
        ] {
            let actual = apply(unterminated, &edits).unwrap();
            assert_eq!(actual, "# T\r\n## One\r\nnew\r\nfooter\r\n");
            assert_no_stray_cr(&actual);
        }
    }
}
