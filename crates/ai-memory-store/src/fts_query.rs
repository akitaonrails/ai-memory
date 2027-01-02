//! FTS5 `MATCH` query preparation for user/agent-supplied search text.
//!
//! FTS5 treats `column:term` as a column-qualified search. Natural-language
//! queries that contain bare colons (`pick: handoff`, `memory: bootstrap`) make
//! SQLite error with `no such column: pick` because only `title` and `body`
//! exist on the FTS tables. Unknown bare column syntax is neutralised without
//! discarding deliberate FTS operators such as `OR`.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

/// Built-in English stopwords excluded from bare-query OR-joins when the
/// operator has not configured `[search.fts] stopwords` at all (issue #953).
/// Deliberately small and boring: high-document-frequency function words
/// that carry no retrieval signal but dominate BM25 through term frequency.
/// This is exactly the list `is_stopword` matched against before the
/// filter became configurable, so an install that never touches
/// `[search.fts]` sees byte-identical behaviour.
pub const DEFAULT_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "been", "but", "by", "can", "could", "did", "do",
    "does", "for", "from", "had", "has", "have", "how", "i", "if", "in", "is", "it", "its", "me",
    "my", "of", "on", "or", "our", "she", "should", "so", "that", "the", "their", "them", "they",
    "this", "to", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will",
    "with", "would", "you", "your",
];

/// Normalized stopword set used to filter bare natural-language FTS queries
/// before the OR-join (see [`prepare_fts5_query`]).
///
/// Construction folds every entry to lowercase with [`str::to_lowercase`]
/// (full Unicode case folding, not ASCII-only) so callers never have to
/// pre-normalize a configured list, and comparison at match time folds the
/// query token the same way. This matters specifically for the non-English
/// installs this feature targets: the FTS content index itself is
/// `unicode61 remove_diacritics 2`, so a page body indexes "É"/"é"/"e" as
/// the same posting — an ASCII-only fold would make this filter weaker than
/// the index it feeds, missing a sentence-initial "É" or an all-caps "NÃO"
/// entirely. Folding does NOT strip diacritics, though: "à" and "a" stay
/// distinct tokens here (unlike in the content index), because that would
/// silently change the built-in English default (no accented entries) and
/// because a stopword list should say precisely which spelling to drop.
/// Concretely: what matters for this filter is how a query is actually
/// TYPED, not how wiki content is spelled — content matches through the
/// diacritic-folded index regardless, but a bare query's raw characters are
/// all this filter ever sees. A configured list for an accented language
/// should include both the accented and unaccented forms a user or agent
/// might type (e.g. Portuguese `"e"` and `"é"`, `"nao"` and `"não"`).
///
/// Also note the filter runs on `raw.split_whitespace()` tokens, before any
/// punctuation handling — an entry never matches a token with attached
/// punctuation (`"de,"`, `"que?"`), the same limitation the built-in English
/// list has always had (`"the,"` was never filtered either).
/// The bag-of-words fallback for syntax that does not parse strips quotes
/// and parens first, so `(the` is filtered there, while a word the user put
/// in quotes is always kept.
///
/// Cheap to clone (an `Arc`-shared set) so it can be threaded through a
/// `'static` closure (e.g. `ReaderPool::with_conn`) without re-hashing the
/// list on every search.
#[derive(Debug, PartialEq, Eq)]
struct FtsStopwordsInner {
    words: HashSet<String>,
    turkish_fold: bool,
}

/// Normalized stopword set used to filter bare natural-language FTS queries
/// before the OR-join (see [`prepare_fts5_query`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtsStopwords(Arc<FtsStopwordsInner>);

fn fold_stopword_case(s: &str) -> String {
    // Rust's `str::to_lowercase()` turns Turkish 'İ' (U+0130) into "i\u{0307}"
    // (i + combining dot above), which misses lowercase stopword entries like "için".
    s.to_lowercase().replace("i\u{0307}", "i")
}

impl FtsStopwords {
    /// Build from an explicit list of words, already validated by the
    /// caller (`ai-memory-cli`'s `Config::load` bounds list size and entry
    /// length for `search.fts.stopwords`, issue #953). Entries are folded
    /// to lowercase here (see the struct doc for the exact fold) so this is
    /// the single place normalization happens.
    #[must_use]
    pub fn new<I, S>(words: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self(Arc::new(FtsStopwordsInner {
            words: words
                .into_iter()
                .map(|w| fold_stopword_case(w.as_ref()))
                .collect(),
            turkish_fold: false,
        }))
    }

    /// No filtering at all: every token survives the OR-join. This is what
    /// an explicit `stopwords = []` in `config.toml` selects.
    #[must_use]
    pub fn none() -> Self {
        Self(Arc::new(FtsStopwordsInner {
            words: HashSet::new(),
            turkish_fold: false,
        }))
    }

    /// Enable or disable bounded Turkish `ı` ↔ `i` expansion on bare FTS queries.
    #[must_use]
    pub fn with_turkish_fold(self, enabled: bool) -> Self {
        if self.0.turkish_fold == enabled {
            return self;
        }
        Self(Arc::new(FtsStopwordsInner {
            words: self.0.words.clone(),
            turkish_fold: enabled,
        }))
    }

    /// Whether bounded Turkish `ı` ↔ `i` expansion is enabled for bare queries.
    #[must_use]
    pub fn turkish_fold(&self) -> bool {
        self.0.turkish_fold
    }

    fn contains(&self, lowercased_token: &str) -> bool {
        self.0.words.contains(lowercased_token)
    }
}

impl Default for FtsStopwords {
    /// The built-in English list — an absent `[search.fts] stopwords` key
    /// resolves to this, so behaviour is unchanged for every existing
    /// install.
    fn default() -> Self {
        Self::new(DEFAULT_STOPWORDS.iter().copied())
    }
}

/// Sanitize free-text for use in `WHERE pages_fts MATCH ?`.
///
/// Returns an empty string when `raw` is empty/whitespace-only; callers
/// should skip the SQL query in that case.
///
/// Bare multi-word queries are joined with **`OR`**, not the FTS5 default
/// (`AND`). A natural-language query like "cross project search strategy"
/// otherwise requires every word to co-occur in one page — near-zero recall
/// for anything but single keywords. With `OR` + bm25 ranking (callers
/// `ORDER BY rank`), the best-matching pages still surface first. When the
/// caller supplies explicit FTS5 syntax (`OR` / `AND` / `NOT` / `NEAR` /
/// quoted phrases / parens) we preserve it verbatim instead.
///
/// `stopwords` is the operator-configured set (default: [`FtsStopwords::default`],
/// the built-in English list; `FtsStopwords::none()` disables filtering).
///
/// The input is bounded first: a NUL byte is folded to a space, and anything
/// past the 4 KiB cap is dropped, because FTS5's parser is superlinear in the
/// expression it is handed (see `bounded_query_text`).
#[must_use]
pub fn prepare_fts5_query(raw: &str, stopwords: &FtsStopwords) -> String {
    let bounded = bounded_query_text(raw);
    let raw = bounded.as_ref();
    // Token quoting breaks NEAR and parenthesized column expressions.
    // Let SQLite validate their whole expression first.
    if let Some(query) = prepare_near_query(raw).or_else(|| prepare_grouped_column_query(raw)) {
        return query;
    }
    let explicit_syntax = has_explicit_syntax(raw);
    let turkish_fold = stopwords.turkish_fold() && !explicit_syntax;
    let tokens: Vec<String> = fts5_column_query_tokens(raw)
        // Bare natural-language queries drop stopwords before the
        // OR-join: with no tokenizer-level stopword list, "the/of/a"
        // match nearly every page and BM25 term frequency lets a page
        // with five "the"s outrank the page whose CONTENT matches (seen
        // live: a release-procedure page beaten for a deploy question).
        // Explicit syntax that parses and quoted phrases are untouched, and
        // a query that is ONLY stopwords keeps them all — returning the
        // user's literal terms beats returning nothing. The active list is
        // operator-configured (`[search.fts] stopwords`, issue #953): the
        // built-in English list by default, a custom list for non-English
        // installs, or none at all. Comparison folds Unicode case (matching
        // `FtsStopwords`'s own fold) but never strips diacritics.
        .filter(|t| explicit_syntax || !stopwords.contains(&fold_stopword_case(t)))
        .flat_map(|t| prepare_fts5_token_with_options(&t, turkish_fold))
        .collect();
    let tokens = if tokens.is_empty() && !explicit_syntax {
        raw.split_whitespace()
            .flat_map(|t| prepare_fts5_token_with_options(t, turkish_fold))
            .collect()
    } else {
        tokens
    };
    if tokens.is_empty() {
        return String::new();
    }
    let separator = if explicit_syntax { " " } else { " OR " };
    let candidate = tokens.join(separator);
    // Natural language trips the explicit-syntax path constantly — `(MoMA)`,
    // `'quoted phrases'`, a sentence that happens to contain OR — and a
    // preserved-verbatim mix can be grammatically invalid FTS5 (a quoted
    // OR-group adjacent to a bare term has no implicit AND, for one). The
    // MATCH must never error on user text, so validate the candidate against
    // a real FTS5 parser and degrade to the always-valid quoted bag of words
    // when it does not parse. Deliberate, well-formed operator queries pass
    // validation and are preserved.
    if fts5_query_parses(&candidate) {
        return candidate;
    }
    // Re-tokenize with every operator neutralised: strip quotes and parens,
    // then quote what remains. The result is a bare OR-join, so it drops
    // stopwords like the bare path above, keeping the words the user put in
    // quotes, and keeping every word when nothing else is left.
    let segments: Vec<&str> = raw.split('"').collect();
    // An unclosed quote leaves an even number of segments; the text after
    // it was never quoted, so it is filtered like the rest.
    let unclosed = segments.len().is_multiple_of(2);
    let last = segments.len() - 1;
    let words: Vec<(&str, bool)> = segments
        .into_iter()
        .enumerate()
        .flat_map(|(index, segment)| {
            let quoted = index % 2 == 1 && !(unclosed && index == last);
            segment
                .split(['(', ')'])
                .flat_map(str::split_whitespace)
                .map(move |word| (word, quoted))
        })
        .collect();
    let content: Vec<&str> = words
        .iter()
        .filter(|(word, quoted)| *quoted || !stopwords.contains(&fold_stopword_case(word)))
        .map(|(word, _)| *word)
        .collect();
    let kept = if content.is_empty() {
        words.iter().map(|(word, _)| *word).collect()
    } else {
        content
    };
    kept.into_iter()
        .map(|w| quote_fts5_token_with_options(w, turkish_fold))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn has_explicit_syntax(raw: &str) -> bool {
    raw.contains('"')
        || raw.contains('(')
        || raw.contains(')')
        || raw
            .split_whitespace()
            .any(|t| matches!(t, "OR" | "AND" | "NOT" | "NEAR"))
}

fn prepare_near_query(raw: &str) -> Option<String> {
    if !raw.match_indices("NEAR").any(|(start, operator)| {
        let before = &raw[..start];
        let after = &raw[start + operator.len()..];
        (before.is_empty() || before.ends_with(['(', ':']) || before.ends_with(char::is_whitespace))
            && after.trim_start().starts_with('(')
            && before.matches('"').count().is_multiple_of(2)
    }) {
        return None;
    }

    // Reuse prepare_fts5_token's column sets, and quote operands so one bad
    // term cannot collapse the group to the OR-join.
    let tokens: Vec<_> = fts5_column_query_tokens(raw).collect();
    let mut terms: Vec<(Cow<'_, str>, Cow<'_, str>, Option<usize>)> = Vec::new();
    let mut current: Option<usize> = None;
    let mut depth: i32 = 0;
    let mut next_group: usize = 0;
    for token in &tokens {
        let inner = token.trim_start_matches('(');
        let leading = &token[..token.len() - inner.len()];
        let (prefix, term) = if let Some((column, term)) = inner.split_once(':')
            && let Some((_, columns)) = content_column(column)
        {
            (
                Cow::Owned(format!("{leading}{columns}:")),
                Cow::Borrowed(term),
            )
        } else {
            (Cow::Borrowed(leading), Cow::Borrowed(inner))
        };
        // Track the group's parenthesis balance across tokens: `NEAR(` opens
        // one, and the token that brings it back to zero closes it.
        if term.starts_with("NEAR(") || depth > 0 {
            let delta = term.matches('(').count() as i32 - term.matches(')').count() as i32;
            if term.starts_with("NEAR(") {
                current = Some(next_group);
                next_group += 1;
                depth = delta;
            } else {
                depth += delta;
            }
        }
        terms.push((prefix, term, current));
        if depth <= 0 {
            depth = 0;
            current = None;
        }
    }

    let build = |peel: Peel| -> String {
        let mut query = String::new();
        for (prefix, term, group) in &terms {
            if !query.is_empty() {
                query.push(' ');
            }
            query.push_str(prefix);
            let peel_distance = match peel {
                Peel::All => true,
                Peel::Only(target) => *group != Some(target),
                Peel::None => false,
            };
            query.push_str(&quote_near_term(term, peel_distance));
        }
        query
    };

    let query = build(Peel::All);
    if fts5_query_parses(&query) {
        return Some(query);
    }
    // Peeling a `, K` that was not the group's distance yields invalid syntax,
    // collapsing the group to the OR-join. Retry one group at a time with its
    // distance kept, then fall back to keeping every distance.
    let mut tried = vec![query];
    for group in 0..next_group {
        let kept = build(Peel::Only(group));
        // A group without a `, K` renders a string already tried; skip re-parsing.
        if tried.contains(&kept) {
            continue;
        }
        if fts5_query_parses(&kept) {
            return Some(kept);
        }
        tried.push(kept);
    }
    let kept = build(Peel::None);
    if !tried.contains(&kept) && fts5_query_parses(&kept) {
        return Some(kept);
    }
    None
}

/// Which operands have their `, K` distance peeled off as a group tail.
#[derive(Clone, Copy)]
enum Peel {
    /// Peel every operand.
    All,
    /// Peel every operand except one group's.
    Only(usize),
    /// Peel no operand.
    None,
}

/// Quote a NEAR operand FTS5 would reject bare, keeping the group tail (parens,
/// `, K`) and trailing `*` outside the quotes; `peel_distance` peels a `, K`.
fn quote_near_term(term: &str, peel_distance: bool) -> Cow<'_, str> {
    if term.contains('"') {
        return Cow::Borrowed(term);
    }
    let (lead, rest) = match term.strip_prefix("NEAR(") {
        Some(rest) => ("NEAR(", rest),
        None => ("", term),
    };
    let (body, suffix) = split_near_tail(rest, peel_distance);
    let (core, prefix) = split_prefix_operator(body);
    if needs_phrase_quoting(core) {
        Cow::Owned(format!(
            "{lead}{}{prefix}{suffix}",
            near_operand_phrase(core)
        ))
    } else {
        Cow::Borrowed(term)
    }
}

/// Keep an explicit column filter on every term in the parenthesized expression.
fn prepare_grouped_column_query(raw: &str) -> Option<String> {
    if !raw.contains('(') || !raw.contains(':') {
        return None;
    }
    let mut has_group = false;
    let mut query = String::with_capacity(raw.len());
    for (index, part) in raw.split('"').enumerate() {
        if index > 0 {
            query.push('"');
        }
        if !index.is_multiple_of(2) {
            query.push_str(part);
            continue;
        }
        // FTS5 allows whitespace around the colon. A qualifier can begin a
        // token or sit immediately inside another parenthesized expression.
        let mut rest = part;
        while let Some((before, after)) = rest.split_once(':') {
            let trimmed = before.trim_end();
            let column = trimmed
                .rsplit(|ch: char| ch == '(' || ch.is_whitespace())
                .next()?;
            let (_, columns) = content_column(column)?;
            query.push_str(&before[..trimmed.len() - column.len()]);
            query.push_str(columns);
            query.push(':');
            has_group |= after.trim_start().starts_with('(');
            rest = after;
        }
        query.push_str(rest);
    }
    (has_group && fts5_query_parses(&query)).then_some(query)
}

fn fts5_column_query_tokens(raw: &str) -> impl Iterator<Item = Cow<'_, str>> {
    let tokens: Vec<&str> = fts5_query_tokens(raw).collect();
    let mut index = 0;
    std::iter::from_fn(move || {
        let token = *tokens.get(index)?;
        index += 1;
        let (column, term, consumed) = if let Some(column) = token.strip_suffix(':') {
            (column, tokens.get(index).copied().unwrap_or(""), 1)
        } else if let Some(term) = tokens.get(index).and_then(|t| t.strip_prefix(':')) {
            if term.is_empty() {
                (token, tokens.get(index + 1).copied().unwrap_or(""), 2)
            } else {
                (token, term, 1)
            }
        } else {
            return Some(Cow::Borrowed(token));
        };
        // NEAR followed by '(' starts a group even with a space between them.
        // Keep the existing fallback for lone operators and missing operands.
        if content_column(column.trim_start_matches('(')).is_some()
            && !term.is_empty()
            && !matches!(term, "OR" | "AND" | "NOT")
            && (term != "NEAR"
                || tokens
                    .get(index + consumed)
                    .is_some_and(|next| next.starts_with('(')))
        {
            index += consumed;
            Some(Cow::Owned(format!("{column}:{term}")))
        } else {
            Some(Cow::Borrowed(token))
        }
    })
}

fn fts5_query_tokens(raw: &str) -> impl Iterator<Item = &str> {
    let mut quoted = false;
    let mut quotes_left = raw.bytes().filter(|byte| *byte == b'"').count();
    raw.split(move |ch: char| {
        if ch == '"' {
            // Leave an unclosed quote to the existing invalid-query fallback.
            // Doubled FTS5 quote escapes toggle twice, keeping the phrase open.
            if quoted || quotes_left > 1 {
                quoted = !quoted;
            }
            quotes_left -= 1;
        }
        ch.is_whitespace() && !quoted
    })
    .filter(|token| !token.is_empty())
}

/// Terms stored in the auxiliary CJK/Arabic index.
///
/// Each maximal Han/Kana/Hangul run contributes its scalar values and its
/// overlapping bigrams. Each maximal Arabic-script or Arabic-Indic numeral run
/// contributes its normalized form (tashkeel/tatweel/BiDi stripped, letter
/// variants folded, Arabic-Indic digits mapped to ASCII). Splitting on
/// punctuation and keeping only CJK/Arabic runs keeps Latin text out of the
/// derived index, while the bigrams retain enough adjacency to avoid the very
/// broad matches a character-only index would produce.
#[must_use]
pub(crate) fn cjk_index_terms(raw: &str) -> String {
    let mut terms = Vec::new();
    let mut run = Vec::new();
    for ch in raw.chars() {
        if is_cjk(ch) {
            run.push(ch);
        } else {
            append_cjk_terms(&mut terms, &mut run);
        }
    }
    append_cjk_terms(&mut terms, &mut run);
    append_arabic_terms(raw, &mut terms, None);
    terms.join(" ")
}

/// A MATCH expression for the CJK/Arabic portion of a bounded user query.
///
/// `None` is the important common case: callers then execute the existing SQL
/// byte-for-byte. A two-scalar CJK run becomes its bigram phrase; a run of
/// three or more scalars emits the contiguous bigram phrase alongside up to
/// [`MAX_CJK_BIGRAM_OR_TERMS`] deduplicated overlapping bigram `OR` terms so
/// unspaced natural-language questions still score lexical hits while exact
/// phrases rank ahead of partial matches; a single scalar uses the unigram
/// fallback. Arabic-script and
/// Arabic-Indic numeral runs become normalized terms; ASCII digit runs are also
/// carried alongside an Arabic query so cross-script numeral queries (such as
/// `"ادارة 2026"` against `"٢٠٢٦"`) hit the normalized index without adding
/// sidecar queries on Latin-only searches.
///
/// `None` also covers a query carrying `AND` / `NOT` / `NEAR`. This stream is
/// auxiliary: callers UNION it into the primary stream, so a run-based
/// OR-join of a `東京 NOT 大阪` query fuses the excluded term's own pages back
/// into the result set — the opposite of what the operator asked for, while
/// the primary stream honours it verbatim. Expanding each operand and
/// rebuilding the expression is the real fix; declining the stream meanwhile
/// restores the pre-#1433 answer instead of an inverted one. `OR` stays,
/// because the expander reproduces it faithfully.
/// Quoted queries also stay on the primary stream: extracting each CJK run
/// independently would discard the phrase's order and adjacency constraints.
/// Grouped column filters also stay on the primary stream. Independent runs
/// would lose the group's qualifier after the first term.
///
/// A leading `title:` / `body:` qualifier is carried onto every phrase emitted
/// for the run.
/// This stream is auxiliary — callers UNION it into the primary stream — so a
/// qualifier dropped here searches every column of `pages_cjk_fts`, including
/// `path_search`, and the union widens a query the user deliberately narrowed.
/// The two names are the ones [`prepare_fts5_token`] accepts; any other bare
/// column is left alone, because the primary stream neutralises it too.
#[must_use]
pub(crate) fn prepare_cjk_fts5_query(raw: &str, stopwords: &FtsStopwords) -> Option<String> {
    let bounded = bounded_query_text(raw);
    if bounded.is_ascii()
        || bounded.contains('"')
        || prepare_near_query(&bounded).is_some()
        || prepare_grouped_column_query(&bounded).is_some()
        || bounded
            .split_whitespace()
            .any(|t| matches!(t, "AND" | "NOT" | "NEAR"))
    {
        return None;
    }
    let mut phrases = Vec::new();
    let mut seen_phrases = HashSet::new();
    let mut expanded_bigrams = 0usize;
    let mut arabic_terms = Vec::new();
    let mut ascii_digit_phrases = Vec::new();
    let mut has_arabic_query = false;
    // The auxiliary results are unioned with the primary hits. Filter before
    // expansion so a dropped word cannot come back as bigrams or Arabic terms.
    // A bare query made entirely of stopwords keeps them, as on the main index.
    let filter = !has_explicit_syntax(&bounded)
        && fts5_column_query_tokens(&bounded).any(|t| !stopwords.contains(&t.to_lowercase()));
    for token in fts5_column_query_tokens(&bounded) {
        if filter && stopwords.contains(&token.to_lowercase()) {
            continue;
        }
        // Grouping must not turn `(title:term)` into an unqualified match.
        // Like prepare_fts5_token, peel opening parentheses before the column:
        // https://www.sqlite.org/fts5.html#fts5_column_filters
        let token = token.trim_start_matches('(');
        let (column, text) = if let Some((column, text)) = token.split_once(':')
            && let Some((name, _)) = content_column(column)
        {
            (Some(name), text)
        } else {
            (None, token)
        };
        let mut run = Vec::new();
        for ch in text.chars() {
            if is_cjk(ch) {
                run.push(ch);
            } else {
                append_cjk_query(
                    &mut phrases,
                    &mut seen_phrases,
                    &mut expanded_bigrams,
                    &mut run,
                    column,
                );
            }
        }
        append_cjk_query(
            &mut phrases,
            &mut seen_phrases,
            &mut expanded_bigrams,
            &mut run,
            column,
        );

        let prefix = column.map_or_else(String::new, |c| format!("{c}:"));
        let mut ascii_digits = Vec::new();
        append_arabic_terms(text, &mut arabic_terms, Some(&mut ascii_digits));
        if !arabic_terms.is_empty() {
            has_arabic_query = true;
            for norm in arabic_terms.drain(..) {
                push_unique_cjk_phrase(
                    &mut phrases,
                    &mut seen_phrases,
                    format!("{prefix}\"{norm}\""),
                );
            }
        }
        for digits in ascii_digits {
            ascii_digit_phrases.push(format!("{prefix}\"{digits}\""));
        }
    }
    if has_arabic_query {
        for digit_phrase in ascii_digit_phrases {
            push_unique_cjk_phrase(&mut phrases, &mut seen_phrases, digit_phrase);
        }
    }
    (!phrases.is_empty()).then(|| phrases.join(" OR "))
}

fn is_arabic_block(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

fn is_arabic_ignorable(ch: char) -> bool {
    matches!(
        ch,
        // Arabic Tashkeel (harakat), Tatweel (kashida), and BiDi controls
        '\u{064B}'..='\u{065F}'
            | '\u{0670}'
            | '\u{06D6}'..='\u{06ED}'
            | '\u{0640}'
            | '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

fn is_arabic_or_indic_digit(ch: char) -> bool {
    ch != '\u{0640}' && ch.is_alphanumeric() && is_arabic_block(ch)
}

fn is_arabic_run_char(ch: char) -> bool {
    is_arabic_ignorable(ch) || (ch.is_alphanumeric() && !is_cjk(ch))
}

fn normalize_arabic_char(ch: char) -> Option<char> {
    if is_arabic_ignorable(ch) {
        return None;
    }
    match ch {
        // Normalize Alef variants to bare Alef
        'أ' | 'إ' | 'آ' | 'ٱ' => Some('ا'),
        // Normalize Alef Maksura to Yeh, Teh Marbuta to Heh, Hamza carriers
        'ى' | 'ئ' => Some('ي'),
        'ة' => Some('ه'),
        'ؤ' => Some('و'),
        // Convert Eastern Arabic-Indic (٠-٩) and Extended Arabic-Indic (۰-۹) digits to ASCII
        '\u{0660}'..='\u{0669}' => {
            let d = (ch as u32) - 0x0660;
            Some(char::from_u32(u32::from(b'0') + d).unwrap_or(ch))
        }
        '\u{06F0}'..='\u{06F9}' => {
            let d = (ch as u32) - 0x06F0;
            Some(char::from_u32(u32::from(b'0') + d).unwrap_or(ch))
        }
        c if c.is_alphanumeric() => Some(c),
        _ => None,
    }
}

fn append_arabic_terms(
    text: &str,
    terms: &mut Vec<String>,
    mut ascii_digits: Option<&mut Vec<String>>,
) {
    let mut buf = String::new();
    let mut has_arabic = false;

    let flush = |buf: &mut String,
                 has_arabic: &mut bool,
                 terms: &mut Vec<String>,
                 ascii_digits: &mut Option<&mut Vec<String>>| {
        if !buf.is_empty() {
            if *has_arabic {
                terms.push(std::mem::take(buf));
            } else if let Some(digits) = ascii_digits.as_deref_mut()
                && buf.bytes().all(|b| b.is_ascii_digit())
            {
                digits.push(std::mem::take(buf));
            } else {
                buf.clear();
            }
        }
        *has_arabic = false;
    };

    for ch in text.chars() {
        if is_arabic_run_char(ch) {
            has_arabic |= is_arabic_or_indic_digit(ch);
            if let Some(norm) = normalize_arabic_char(ch) {
                buf.push(norm);
            }
        } else {
            flush(&mut buf, &mut has_arabic, terms, &mut ascii_digits);
        }
    }
    flush(&mut buf, &mut has_arabic, terms, &mut ascii_digits);
}

fn append_cjk_terms(terms: &mut Vec<String>, run: &mut Vec<char>) {
    if run.is_empty() {
        return;
    }
    terms.extend(run.iter().map(char::to_string));
    terms.extend(run.windows(2).map(|pair| pair.iter().collect::<String>()));
    run.clear();
}

/// Cap on individual bigram `OR` terms expanded out of runs of 3+ CJK scalars.
///
/// `fts5Bm25GetData` scans the FTS5 index once per distinct phrase in the MATCH
/// expression to compute document frequency. A 4 KiB all-CJK query can carry
/// ~1,364 overlapping bigrams; capping expanded bigram `OR` terms at 64 keeps
/// multi-sentence CJK questions covered while bounding worst-case BM25 fan-out.
const MAX_CJK_BIGRAM_OR_TERMS: usize = 64;

/// Total phrase ceiling on a single auxiliary CJK/Arabic MATCH expression.
const MAX_CJK_QUERY_PHRASES: usize = 128;

fn push_unique_cjk_phrase(
    phrases: &mut Vec<String>,
    seen: &mut HashSet<String>,
    term: String,
) -> bool {
    if phrases.len() >= MAX_CJK_QUERY_PHRASES || !seen.insert(term.clone()) {
        return false;
    }
    phrases.push(term);
    true
}

fn append_cjk_query(
    phrases: &mut Vec<String>,
    seen: &mut HashSet<String>,
    expanded_bigrams: &mut usize,
    run: &mut Vec<char>,
    column: Option<&str>,
) {
    if run.is_empty() {
        return;
    }
    let prefix = column.map_or_else(String::new, |column| format!("{column}:"));
    if run.len() == 1 {
        push_unique_cjk_phrase(phrases, seen, format!("{prefix}\"{}\"", run[0]));
    } else if run.len() == 2 {
        push_unique_cjk_phrase(phrases, seen, format!("{prefix}\"{}{}\"", run[0], run[1]));
    } else {
        let bigrams = run
            .windows(2)
            .map(|pair| pair.iter().collect::<String>())
            .collect::<Vec<_>>();
        push_unique_cjk_phrase(phrases, seen, format!("{prefix}\"{}\"", bigrams.join(" ")));
        for bigram in bigrams {
            if *expanded_bigrams >= MAX_CJK_BIGRAM_OR_TERMS
                || phrases.len() >= MAX_CJK_QUERY_PHRASES
            {
                break;
            }
            if push_unique_cjk_phrase(phrases, seen, format!("{prefix}\"{bigram}\"")) {
                *expanded_bigrams += 1;
            }
        }
    }
    run.clear();
}

pub(crate) fn is_cjk(ch: char) -> bool {
    ch.is_alphanumeric()
        && matches!(
        ch as u32,
        0x1100..=0x11ff
            | 0x2e80..=0x2fff
            // CJK Symbols and Punctuation holds a handful of LETTERS among its
            // punctuation: the iteration marks 々 〆 〻 and the kana repeat
            // marks. 々 is how 日々, 時々, 人々, 我々 and 様々 are written, so
            // excluding the block split those words into single scalars on both
            // the index and the query side, leaving the character-only match
            // the bigrams exist to prevent. The `is_alphanumeric` guard above
            // keeps the block's actual punctuation (、 。 「) out.
            | 0x3005..=0x3006
            | 0x3031..=0x3035
            | 0x303b
            | 0x3040..=0x30ff
            | 0x3130..=0x318f
            | 0x31f0..=0x31ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xa960..=0xa97f
            | 0xac00..=0xd7af
            | 0xd7b0..=0xd7ff
            | 0xf900..=0xfaff
            | 0xff66..=0xff9f
            | 0x20000..=0x323af
        )
}

/// Upper bound (bytes) on the untrusted search text this module tokenises.
///
/// FTS5's query parser is superlinear in the expression it is handed:
/// measured here, 10k distinct terms spent ~60 ms inside
/// [`prepare_fts5_query`], 40k ~1.9 s and 100k ~17.5 s — before the real
/// `MATCH` ran. Search text is a phrase, not a document, so the tail of
/// anything longer is dropped instead of parsed.
const MAX_FTS_QUERY_BYTES: usize = 4_096;

/// Bound untrusted search text before anything parses it.
///
/// A NUL cannot appear in indexed text, but it used to reach the FTS5 parser,
/// which reads a quoted phrase as a C string: `"\0"` fails as an unterminated
/// string, so `memory_query` surfaced `sqlite: unterminated string` as an
/// internal error instead of a result. Folding NUL to a space keeps the rest
/// of the token searchable. Past [`MAX_FTS_QUERY_BYTES`] the text is cut on a
/// UTF-8 boundary; a cut that lands inside a phrase or paren leaves invalid
/// FTS5 syntax, which [`fts5_query_parses`] already degrades to the quoted
/// bag of words. Operators touching a parenthesis or a quoted phrase
/// are spaced out here too (see [`space_operators`]). Plain text stays borrowed.
fn bounded_query_text(raw: &str) -> Cow<'_, str> {
    let bounded = &raw[..raw.floor_char_boundary(MAX_FTS_QUERY_BYTES)];
    let has_nul = bounded.contains('\0');
    if !has_nul && !bounded.contains(['(', ')', '"']) {
        return Cow::Borrowed(bounded);
    }
    Cow::Owned(space_operators(&bounded.replace('\0', " ")))
}

/// Separate a boolean operator from an adjacent parenthesis or quoted phrase.
///
/// FTS5 reads `alpha NOT(beta)` as `alpha NOT (beta)`, but this module splits
/// on whitespace and would quote `NOT(beta` as a search term, turning the
/// exclusion into an `OR`. Quoted phrases are left alone.
fn space_operators(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut parts = raw.split('"').enumerate().peekable();
    while let Some((index, part)) = parts.next() {
        if index > 0 {
            out.push('"');
        }
        if !index.is_multiple_of(2) {
            out.push_str(part);
            continue;
        }
        for piece in part.split_inclusive(|ch: char| matches!(ch, '(' | ')') || ch.is_whitespace())
        {
            let operator = ["AND", "OR", "NOT"]
                .into_iter()
                .find(|op| piece.trim_end_matches(['(', ')']).trim_end() == *op);
            if let Some(operator) = operator {
                if out.ends_with([')', '"']) {
                    out.push(' ');
                }
                out.push_str(operator);
                // With no trailing delimiter the operator ends this unquoted
                // segment. A following segment starts with an opening quote.
                if piece.ends_with('(') || (piece == operator && parts.peek().is_some()) {
                    out.push(' ');
                }
                out.push_str(&piece[operator.len()..]);
            } else {
                out.push_str(piece);
            }
        }
    }
    out
}

/// Whether FTS5's own parser accepts `query`. Uses a throwaway in-memory
/// table (microseconds; search-path frequency, not ingest-path) so the
/// judgement is the engine's, not a re-implementation of its grammar.
fn fts5_query_parses(query: &str) -> bool {
    thread_local! {
        // One probe connection per thread: opening a fresh in-memory
        // database per search query was measurable overhead on the
        // read-pool hot path (post-audit nit).
        static PROBE: Option<rusqlite::Connection> = {
            let conn = rusqlite::Connection::open_in_memory().ok();
            if let Some(c) = &conn
                && c.execute_batch(
                    "CREATE VIRTUAL TABLE fts_probe \
                     USING fts5(title, body, title_parts, body_parts)",
                )
                    .is_err()
            {
                None
            } else {
                conn
            }
        };
    }
    PROBE.with(|probe| {
        probe.as_ref().is_some_and(|conn| {
            conn.query_row(
                "SELECT count(*) FROM fts_probe WHERE fts_probe MATCH ?1",
                [query],
                |row| row.get::<_, i64>(0),
            )
            .is_ok()
        })
    })
}

fn prepare_fts5_token_with_options(token: &str, turkish_fold: bool) -> Vec<String> {
    // Group parens hug the token (`(title:handoff`, `body:deploy)`), so peel
    // them before the column checks below, which look at the token's start.
    let open = token.len() - token.trim_start_matches('(').len();
    let close = token.len() - token.trim_end_matches(')').len();
    // With spaces inside a group, the parentheses can be tokens of their
    // own. Quoting them as search terms loses the scope of AND and NOT.
    if !token.is_empty() && (open == token.len() || close == token.len()) {
        return vec![token.to_owned()];
    }
    if (open > 0 || close > 0) && open + close < token.len() {
        let mut parts =
            prepare_fts5_token_with_options(&token[open..token.len() - close], turkish_fold);
        if let Some(first) = parts.first_mut() {
            first.insert_str(0, &token[..open]);
        }
        if let Some(last) = parts.last_mut() {
            last.push_str(&token[token.len() - close..]);
        }
        return parts;
    }

    if has_unknown_bare_column(token) {
        return token
            .replace(':', " ")
            .split_whitespace()
            .map(|part| quote_fts5_token_with_options(part, turkish_fold))
            .collect();
    }

    // A known column filter keeps its column when its term needs quoting:
    // `title:ai-memory` becomes `{title title_parts}:("ai-memory" OR "ai
    // memory")`, not a quoted phrase that also searches for the literal word
    // `title`. A second colon in the term (`title:10:30`) needs that same
    // quoting: left bare, FTS5 reads the inner `10` as a column name and
    // rejects the whole expression, so the query degrades to the bag of words
    // — which drops the filter and searches every column for the word `title`.
    if let Some((column, term)) = token.split_once(':')
        && let Some((_, columns)) = content_column(column)
        && !term.is_empty()
    {
        let term = if !token.contains('"') {
            if needs_phrase_quoting(term) {
                quote_fts5_token_with_options(term, turkish_fold)
            } else {
                expand_bare_fts5_token(term, turkish_fold)
            }
        } else {
            term.to_owned()
        };
        return vec![format!("{columns}:{term}")];
    }

    if should_quote_fts5_token(token) {
        vec![quote_fts5_token_with_options(token, turkish_fold)]
    } else {
        vec![expand_bare_fts5_token(token, turkish_fold)]
    }
}

fn fts5_equiv_key(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'I' => 'i',
            'ı' => 'ı',
            _ => c.to_ascii_lowercase(),
        })
        .collect()
}

fn turkish_dotless_i_variants(core: &str, fold_ascii_i: bool) -> Vec<String> {
    if !fold_ascii_i {
        if !core.contains('ı') {
            return vec![core.to_owned()];
        }
        let folded = core.replace('ı', "i");
        return if fts5_equiv_key(&folded) == fts5_equiv_key(core) {
            vec![core.to_owned()]
        } else {
            vec![core.to_owned(), folded]
        };
    }

    let chars: Vec<char> = core.chars().collect();
    let positions: Vec<usize> = chars
        .iter()
        .enumerate()
        .filter_map(|(idx, &c)| matches!(c, 'i' | 'I' | 'ı').then_some(idx))
        .collect();
    if positions.is_empty() {
        return vec![core.to_owned()];
    }

    let mut out = vec![core.to_owned()];
    let mut seen = HashSet::new();
    seen.insert(fts5_equiv_key(core));

    let push_candidate = |out: &mut Vec<String>, seen: &mut HashSet<String>, buf: &[char]| {
        let candidate: String = buf.iter().collect();
        if seen.insert(fts5_equiv_key(&candidate)) {
            out.push(candidate);
        }
    };

    if positions.len() == 1 {
        let mut buf = chars;
        let idx = positions[0];
        buf[idx] = if buf[idx] == 'ı' { 'i' } else { 'ı' };
        push_candidate(&mut out, &mut seen, &buf);
    } else if positions.len() == 2 {
        for mask in 0..4u8 {
            let mut buf = chars.clone();
            buf[positions[0]] = if (mask & 1) == 0 { 'i' } else { 'ı' };
            buf[positions[1]] = if (mask & 2) == 0 { 'i' } else { 'ı' };
            push_candidate(&mut out, &mut seen, &buf);
        }
    } else {
        let mut all_i = chars.clone();
        let mut all_dotless = chars.clone();
        for &idx in &positions {
            all_i[idx] = 'i';
            all_dotless[idx] = 'ı';
        }
        push_candidate(&mut out, &mut seen, &all_i);
        push_candidate(&mut out, &mut seen, &all_dotless);

        if positions.len() <= 5
            && let Some(&last_pos) = positions.last()
            && chars.len().saturating_sub(last_pos) <= 3
        {
            let mut suffix_flip = chars;
            suffix_flip[last_pos] = if suffix_flip[last_pos] == 'ı' {
                'i'
            } else {
                'ı'
            };
            push_candidate(&mut out, &mut seen, &suffix_flip);
        }
    }

    out
}

fn expand_bare_fts5_token(token: &str, turkish_fold: bool) -> String {
    let (core, prefix) = match token.strip_suffix('*') {
        Some(core) if !core.is_empty() => (core, "*"),
        _ => (token, ""),
    };
    let variants = turkish_dotless_i_variants(core, turkish_fold);
    if variants.len() == 1 {
        return token.to_owned();
    }
    let joined = variants
        .into_iter()
        .map(|variant| format!("{variant}{prefix}"))
        .collect::<Vec<_>>()
        .join(" OR ");
    format!("({joined})")
}

/// FTS5 matches column names without regard to ASCII case. Return the name
/// used in the CJK/Arabic index and the column set used in the primary index.
///
/// Since V100 (#2013) each content column has a `_parts` twin that indexes
/// the same text with `-` and `_` turned into spaces. A filter naming only the
/// original column would miss the parts of a hyphenated word there, so
/// `title:gateway` would not find a `my-payment-gateway` title that a bare
/// `gateway` finds. Both `pages_fts` and `observations_fts` carry the twins.
fn content_column(column: &str) -> Option<(&'static str, &'static str)> {
    if column.eq_ignore_ascii_case("title") {
        Some(("title", "{title title_parts}"))
    } else if column.eq_ignore_ascii_case("body") {
        Some(("body", "{body body_parts}"))
    } else {
        None
    }
}

fn has_unknown_bare_column(token: &str) -> bool {
    !token.contains('"')
        && token
            .split_once(':')
            .is_some_and(|(column, _)| content_column(column).is_none())
}

fn should_quote_fts5_token(token: &str) -> bool {
    let phrase = token.strip_suffix('*').unwrap_or(token);
    if phrase.starts_with('"') && phrase.ends_with('"') {
        return false;
    }
    // Quote any token carrying ASCII punctuation so FTS5 treats it as a literal
    // phrase instead of erroring on its query grammar — e.g. a filename like
    // `current.md` otherwise yields `fts5: syntax error near "."`. A trailing
    // `*` (the FTS5 prefix operator) is allowed through bare; accented letters
    // and digits are unicode (not ASCII punctuation) so recall keeps accents.
    let core = token.strip_suffix('*').unwrap_or(token);
    // `:` is column syntax (handled by `has_unknown_bare_column`, or preserved
    // for known `title:`/`body:` columns) — it must not trigger quoting here.
    core.chars().any(|c| c.is_ascii_punctuation() && c != ':')
}

/// Whether a quote-free term must be quoted as one phrase. A `:` counts too:
/// left bare FTS5 reads the text after it as a column name and rejects it.
fn needs_phrase_quoting(term: &str) -> bool {
    let core = term.strip_suffix('*').unwrap_or(term);
    core.chars().any(|c| c.is_ascii_punctuation())
}

/// Quote `token` as one FTS5 phrase, doubling literal `"`.
fn quote_fts5_phrase(token: &str) -> String {
    format!("\"{}\"", token.replace('"', "\"\""))
}

/// The phrase a NEAR operand is quoted with. `-` and `_` stay inside indexed
/// content tokens, so their split form also reaches the `*_parts` twin.
fn near_operand_phrase(token: &str) -> String {
    let split = token.contains(['-', '_']).then(|| punctuation_split(token));
    let body = split.as_deref().filter(|s| !s.is_empty()).unwrap_or(token);
    quote_fts5_phrase(body)
}

/// Peel the group tail: closing parens, and — with `peel_distance` — a trailing
/// `, K`. A comma not followed by digits stays in the operand, and parens are
/// peeled only while the operand's own stay balanced (`foo()` plus the group's `)`).
fn split_near_tail(rest: &str, peel_distance: bool) -> (&str, &str) {
    let mut end = rest.len();
    if rest.ends_with(')') {
        let opens = rest.matches('(').count();
        let mut closes = rest.matches(')').count();
        while end > 0 && rest.as_bytes()[end - 1] == b')' {
            // Stop once the operand's own `(` outnumbers the remaining closers,
            // so the group's `)` is peeled but the operand's own parens are not.
            if opens > closes - 1 {
                break;
            }
            closes -= 1;
            end -= 1;
        }
    }
    let (before_paren, tail) = rest.split_at(end);
    if peel_distance
        && let Some((head, dist)) = before_paren.rsplit_once(',')
        && dist.trim().bytes().all(|b| b.is_ascii_digit())
    {
        return (head, &rest[head.len()..]);
    }
    (before_paren, tail)
}

/// Split a trailing `*` prefix operator off a token; a bare `*` stays intact.
fn split_prefix_operator(token: &str) -> (&str, &str) {
    match token.strip_suffix('*') {
        Some(core) if core.chars().any(char::is_alphanumeric) => (core, "*"),
        _ => (token, ""),
    }
}

/// `token` with every ASCII punctuation character replaced by a space,
/// whitespace-collapsed. Empty when the token is punctuation only.
fn punctuation_split(token: &str) -> String {
    token
        .chars()
        .map(|c| if c.is_ascii_punctuation() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
fn quote_fts5_token(token: &str) -> String {
    quote_fts5_token_with_options(token, false)
}

fn quote_fts5_token_with_options(token: &str, turkish_fold: bool) -> String {
    // FTS5 escapes `"` by doubling it. A token carrying a literal quote is an
    // explicit-phrase fragment — keep the simple escaped form (don't expand it).
    if token.contains('"') {
        return quote_fts5_phrase(token);
    }
    // Otherwise emit BOTH the whole token and a punctuation-stripped sub-token
    // phrase, OR'd, because the content tokenizer and the path index disagree
    // on punctuation:
    //   tokenize = "unicode61 remove_diacritics 2 tokenchars '_-'"
    // keeps `_ -` INSIDE tokens (so a body mention of `ai-memory` indexes as
    // the single token `ai-memory`), while `ops::path_search_text` pre-expands
    // `/ . - _` to spaces in the path index (so a path `ui-refresh-…` indexes
    // the sub-tokens `ui`, `refresh`, …). `/` and `.` are separators either way.
    // Neither form alone matches both: `"ai-memory"` matches the content token
    // but not the split path index; `"ai memory"` matches the path but not the
    // content token. OR-ing the two makes a search for `ai-memory` / `ui-refresh`
    // hit whichever surface indexed it. (Quoting both also neutralises the
    // punctuation that would otherwise be FTS5 query grammar — the original
    // `current.md` → `syntax error` bug.) With no punctuation the two coincide
    // and we emit a single phrase.
    //
    // Since V100 (#2013) the content index carries both surfaces too: the
    // `*_parts` generated columns hold `-`/`_` turned into spaces, so `"ai
    // memory"` also reaches a body that writes `ai-memory`, and a search for
    // one part (`alpha`) reaches `zebrafinch-marker-alpha`. The OR below stays
    // as is — it now hits on either column instead of only on the path index.
    //
    // A trailing `*` is the FTS5 prefix operator. Inside a quoted string it is
    // only a separator, so it moves outside each closing quote instead:
    // `ai-mem*` becomes `("ai-mem"* OR "ai mem"*)`, which FTS5 reads as a
    // prefix match on the phrase's last token.
    let (token, prefix) = split_prefix_operator(token);
    let split = punctuation_split(token);
    let mut candidates = vec![token.to_owned()];
    if !split.is_empty() && split != token {
        candidates.push(split.clone());
    }
    if turkish_fold || token.contains('ı') {
        let base = if split.is_empty() { token } else { &split };
        let all_i = base.replace('ı', "i");
        if !candidates.contains(&all_i) {
            candidates.push(all_i);
        }
        if turkish_fold {
            // Prefer per-word Turkish suffix-aware folding (e.g. `tarim politikasi` ->
            // `tarım politikası`) before brute-force all-dotless (`tarım polıtıkası`).
            let smart_phrase = base
                .split_whitespace()
                .map(|word| {
                    let variants = turkish_dotless_i_variants(word, true);
                    variants.last().cloned().unwrap_or_else(|| word.to_owned())
                })
                .collect::<Vec<_>>()
                .join(" ");
            if !smart_phrase.is_empty() && !candidates.contains(&smart_phrase) {
                candidates.push(smart_phrase);
            }
            let all_dotless = base.replace(['i', 'I'], "ı");
            if !candidates.contains(&all_dotless) {
                candidates.push(all_dotless);
            }
        }
    }
    if candidates.len() == 1 {
        format!("\"{}\"{prefix}", candidates[0])
    } else {
        let joined = candidates
            .into_iter()
            .take(4)
            .map(|phrase| format!("\"{phrase}\"{prefix}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        format!("({joined})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pre-#953 test called `prepare_fts5_query(raw)` against the
    /// built-in English list; this keeps that call shape so the existing
    /// test bodies below are unchanged (default list reproduces current
    /// behaviour exactly).
    fn prepare_fts5_query(raw: &str) -> String {
        super::prepare_fts5_query(raw, &FtsStopwords::default())
    }

    fn prepare_cjk_fts5_query(raw: &str) -> Option<String> {
        super::prepare_cjk_fts5_query(raw, &FtsStopwords::default())
    }

    /// `NOT(beta)` is valid FTS5, so it has to exclude like `NOT (beta)` does.
    #[test]
    fn operators_touching_a_parenthesis_keep_their_meaning() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(title, body, title_parts, body_parts);
             INSERT INTO t(rowid, body) VALUES (1, 'alpha beta'), (2, 'alpha'), (3, 'beta');",
        )
        .unwrap();
        let hits = |raw: &str| -> Vec<i64> {
            conn.prepare("SELECT rowid FROM t WHERE t MATCH ?1 ORDER BY rowid")
                .unwrap()
                .query_map([prepare_fts5_query(raw)], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        for (raw, expected) in [
            ("alpha NOT(beta)", vec![2]),
            ("(alpha)NOT(beta)", vec![2]),
            ("(alpha)NOT beta", vec![2]),
            ("\"alpha\" NOT(beta)", vec![2]),
            ("alpha AND(beta)", vec![1]),
            ("alpha OR(beta)", vec![1, 2, 3]),
            ("alpha NOT ( gamma OR beta )", vec![2]),
            ("alpha NOT ( gamma OR beta)", vec![2]),
            ("alpha NOT (gamma OR beta )", vec![2]),
            ("alpha AND (( body:gamma OR body:beta ))", vec![1]),
        ] {
            assert_eq!(hits(raw), expected, "{raw}");
        }
    }

    #[test]
    fn boolean_operators_can_touch_quoted_phrases() {
        for (raw, spaced) in [
            (r#"alpha NOT"beta""#, r#"alpha NOT "beta""#),
            (r#""alpha"NOT beta"#, r#""alpha" NOT beta"#),
            (r#""alpha"AND"beta gamma""#, r#""alpha" AND "beta gamma""#),
            (r#"alpha OR"be"*"#, r#"alpha OR "be"*"#),
            (r#"body:"alpha"NOT beta"#, r#"body:"alpha" NOT beta"#),
        ] {
            assert_eq!(prepare_fts5_query(raw), prepare_fts5_query(spaced), "{raw}");
        }
        for raw in [
            r#""alpha NOT beta""#,
            r#""alpha ""NOT"" beta""#,
            r#"KNOT"x""#,
        ] {
            assert_eq!(space_operators(raw), raw);
        }
    }

    #[test]
    fn only_whole_operators_outside_phrases_are_spaced() {
        for raw in ["KNOT(x) NOTE(y)", "\"a NOT(b)\"", "a NOT (b) OR c"] {
            assert_eq!(space_operators(raw), raw);
        }
    }

    /// The auxiliary stream is unioned in, so it must not bring back a term
    /// the query excludes.
    #[test]
    fn cjk_stream_declines_operators_touching_a_parenthesis() {
        for raw in [
            "東京 NOT(大阪)",
            "(東京)NOT(大阪)",
            "(東京)NOT 大阪",
            "東京 AND(大阪)",
        ] {
            assert_eq!(prepare_cjk_fts5_query(raw), None, "{raw}");
        }
        assert!(prepare_cjk_fts5_query("東京 OR(大阪)").is_some());
    }

    #[test]
    fn cjk_index_terms_are_bounded_to_cjk_runs() {
        assert_eq!(
            cjk_index_terms("pay 支付服务 now"),
            "支 付 服 务 支付 付服 服务"
        );
        assert_eq!(
            cjk_index_terms("日本語・テスト"),
            "日 本 語 日本 本語 テ ス ト テス スト"
        );
        assert_eq!(cjk_index_terms("plain latin"), "");
        // The iteration mark is a letter in CJK Symbols and Punctuation and
        // must continue a run, or 日々 is indexed as two one-char runs and is
        // unfindable as a unit.
        assert_eq!(
            cjk_index_terms("日々の作業"),
            "日 々 の 作 業 日々 々の の作 作業"
        );
        // Control: the punctuation sharing that block still breaks a run.
        assert_eq!(cjk_index_terms("日、本"), "日 本");
    }

    #[test]
    fn cjk_queries_combine_adjacent_phrase_with_deduped_bigram_terms() {
        assert_eq!(
            prepare_cjk_fts5_query("支付服务 status"),
            Some("\"支付 付服 服务\" OR \"支付\" OR \"付服\" OR \"服务\"".to_string())
        );
        assert_eq!(
            prepare_cjk_fts5_query("二运行"),
            Some("\"二运 运行\" OR \"二运\" OR \"运行\"".to_string())
        );
        assert_eq!(
            prepare_cjk_fts5_query("支付 支付服务"),
            Some("\"支付\" OR \"支付 付服 服务\" OR \"付服\" OR \"服务\"".to_string())
        );
        assert_eq!(
            prepare_cjk_fts5_query("支 / 韓"),
            Some("\"支\" OR \"韓\"".to_string())
        );
        assert_eq!(prepare_cjk_fts5_query("latin only"), None);
    }

    #[test]
    fn near_groups_preserve_valid_fts5_syntax() {
        for query in [
            "NEAR(alpha beta)",
            "NEAR (alpha beta, 2)",
            "NEAR(\"alpha: beta\" gamma, 3)",
            "(NEAR(東京 大阪, 0) OR 京都)",
        ] {
            assert_parses(query);
            assert_eq!(prepare_fts5_query(query), query);
            assert_eq!(prepare_cjk_fts5_query(query), None);
        }
        assert_eq!(
            prepare_fts5_query("(title:gateway OR body:NEAR(\"alpha beta\" gamma, 3))"),
            "({title title_parts}:gateway OR {body body_parts}:NEAR(\"alpha beta\" gamma, 3))"
        );
        for query in [
            "title :NEAR(alpha beta, 0)",
            "title : NEAR(alpha beta, 0)",
            "title : NEAR (alpha beta, 0)",
        ] {
            assert_eq!(
                prepare_fts5_query(query),
                prepare_fts5_query(&query.replace("title :", "title:")),
                "{query}"
            );
            assert_eq!(prepare_cjk_fts5_query(query), None);
        }
        assert_eq!(
            prepare_fts5_query("title : alpha OR body : NEAR(alpha beta, 0)"),
            "{title title_parts}:alpha OR {body body_parts}:NEAR(alpha beta, 0)"
        );
        assert_eq!(
            prepare_fts5_query("BODY:NEAR(alpha beta)"),
            "{body body_parts}:NEAR(alpha beta)"
        );
        assert!(super::prepare_near_query("SUBTITLE:NEAR(alpha beta)").is_none());
        assert_eq!(
            prepare_fts5_query("title:\"a NEAR(b)\""),
            "{title title_parts}:\"a NEAR(b)\""
        );
        assert_eq!(prepare_cjk_fts5_query("NEAR(大阪"), Some("\"大阪\"".into()));
        assert_parses(&prepare_fts5_query("NEAR(大阪"));
    }

    /// Regression: a bare NEAR operand with literal punctuation made FTS5
    /// reject the group, collapsing it to a bag-of-words OR-join.
    #[test]
    fn near_group_with_literal_punctuation_term_keeps_the_near_constraint() {
        for (raw, expected) in [
            ("NEAR(current.md beta)", r#"NEAR("current.md" beta)"#),
            // `-`/`_` stay in indexed tokens; the split form reaches the `*_parts` twin.
            ("NEAR(ui-refresh scroll)", r#"NEAR("ui refresh" scroll)"#),
            ("NEAR(ui_refresh scroll)", r#"NEAR("ui refresh" scroll)"#),
            ("NEAR(a/b c)", r#"NEAR("a/b" c)"#),
            ("NEAR(alpha:beta gamma)", r#"NEAR("alpha:beta" gamma)"#),
            (
                "NEAR(handoff.md deploy, 0)",
                r#"NEAR("handoff.md" deploy, 0)"#,
            ),
            // A glued distance (`b,2)`) stays outside the quotes.
            ("NEAR(a b,2)", "NEAR(a b,2)"),
            (
                "NEAR(ui-refresh scroll,3)",
                r#"NEAR("ui refresh" scroll,3)"#,
            ),
            (
                "title:NEAR(current.md beta)",
                r#"{title title_parts}:NEAR("current.md" beta)"#,
            ),
            // An operand's own parens are not the group's tail; they stay quoted.
            ("NEAR(foo() bar)", r#"NEAR("foo()" bar)"#),
            ("NEAR(foo())", r#"NEAR("foo()")"#),
            // A `, K` that is not the group's distance stays inside the quotes.
            ("NEAR(v1.2,3 beta)", r#"NEAR("v1.2,3" beta)"#),
            // A `, K` wrong in one group must not force the others' genuine
            // distances back inside the quotes: only the ambiguous group is retried.
            (
                "NEAR(a b,2) NEAR(v1.2,3 x)",
                r#"NEAR(a b,2) NEAR("v1.2,3" x)"#,
            ),
            // Every group's `, K` misplaced: no single-group retry parses, so all stay quoted.
            (
                "NEAR(v1.2,3 x) NEAR(w4.5,6 y)",
                r#"NEAR("v1.2,3" x) NEAR("w4.5,6" y)"#,
            ),
        ] {
            let prepared = prepare_fts5_query(raw);
            assert_eq!(prepared, expected, "{raw}");
            assert_parses(&prepared);
        }

        // The production tokenizer keeps `-`/`_` in tokens and indexes the `*_parts`
        // twins, so both spellings match and the proximity constraint holds — only
        // rows holding both terms match, unlike the old OR-join.
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE fts USING fts5(title, body, title_parts, body_parts,
                 tokenize=\"unicode61 remove_diacritics 2 tokenchars '_-'\");
             INSERT INTO fts VALUES ('', 'current.md and beta together', '', 'current md and beta together');
             INSERT INTO fts VALUES ('', 'current.md only', '', 'current md only');
             INSERT INTO fts VALUES ('', 'beta only', '', 'beta only');
             INSERT INTO fts VALUES ('', 'ui refresh scroll', '', 'ui refresh scroll');
             INSERT INTO fts VALUES ('', 'ui-refresh scroll', '', 'ui refresh scroll');
             INSERT INTO fts VALUES ('', 'scroll only', '', 'scroll only');",
        )
        .unwrap();
        let mut stmt = conn
            .prepare("SELECT rowid FROM fts WHERE fts MATCH ?1 ORDER BY rowid")
            .unwrap();
        let mut matches = |query: String| {
            stmt.query_map([query], |row| row.get(0))
                .unwrap()
                .collect::<Result<Vec<i64>, _>>()
                .unwrap()
        };
        assert_eq!(
            matches(prepare_fts5_query("NEAR(current.md beta)")),
            [1],
            "NEAR must keep the proximity constraint"
        );
        assert_eq!(
            matches(prepare_fts5_query("NEAR(ui-refresh scroll)")),
            [4, 5],
            "NEAR must keep the proximity constraint and reach both spellings"
        );
    }

    #[test]
    fn cjk_stream_declines_a_query_the_expander_would_invert() {
        assert_eq!(prepare_cjk_fts5_query("東京 NOT 大阪"), None);
        assert_eq!(prepare_cjk_fts5_query("東京 AND 大阪"), None);
        assert_eq!(prepare_cjk_fts5_query("東京 NEAR 大阪"), None);
        assert_eq!(prepare_cjk_fts5_query("\"東京 大阪\""), None);
        assert_eq!(prepare_cjk_fts5_query("\"设备\" OR \"环境\""), None);
        assert_eq!(prepare_cjk_fts5_query("title:\"東京 大阪\""), None);
        // Control: `OR` is the one operator the run expander reproduces, so
        // the auxiliary stream still runs for it — and a lowercase `not` is
        // not FTS5 syntax, so it must not suppress the stream either.
        let both = Some("\"東京\" OR \"大阪\"".to_string());
        assert_eq!(prepare_cjk_fts5_query("東京 OR 大阪"), both);
        assert_eq!(prepare_cjk_fts5_query("東京 not 大阪"), both);
        assert_parses(&prepare_cjk_fts5_query("東京 OR 大阪").unwrap());
    }

    #[test]
    fn cjk_queries_keep_a_known_column_filter() {
        let title = prepare_cjk_fts5_query("title:支付服务").unwrap();
        assert_eq!(
            title,
            "title:\"支付 付服 服务\" OR title:\"支付\" OR title:\"付服\" OR title:\"服务\""
        );
        assert_parses(&title);
        for query in ["(title:支付服务)", "((title:支付服务))"] {
            let grouped = prepare_cjk_fts5_query(query).unwrap();
            assert_eq!(grouped, title, "query={query}");
            assert_parses(&grouped);
        }
        let body = prepare_cjk_fts5_query("body:支付服务").unwrap();
        assert_eq!(
            body,
            "body:\"支付 付服 服务\" OR body:\"支付\" OR body:\"付服\" OR body:\"服务\""
        );
        assert_parses(&body);
        for query in ["(body:支付服务)", "((body:支付服务))"] {
            let grouped = prepare_cjk_fts5_query(query).unwrap();
            assert_eq!(grouped, body, "query={query}");
            assert_parses(&grouped);
        }
        let alternatives = prepare_cjk_fts5_query("((title:支付服务) OR (body:支付服务))").unwrap();
        assert_eq!(alternatives, format!("{title} OR {body}"));
        assert_parses(&alternatives);
        let single = prepare_cjk_fts5_query("title:支").unwrap();
        assert_eq!(single, "title:\"支\"");
        assert_parses(&single);
        // Control: the bare query is untouched, and a column FTS5 does not
        // know stays unqualified here exactly as the primary stream
        // neutralises it, rather than being emitted as invalid syntax.
        assert_eq!(
            prepare_cjk_fts5_query("支付服务"),
            Some("\"支付 付服 服务\" OR \"支付\" OR \"付服\" OR \"服务\"".to_string())
        );
        let unknown = prepare_cjk_fts5_query("author:支付服务").unwrap();
        assert_eq!(
            unknown,
            "\"支付 付服 服务\" OR \"支付\" OR \"付服\" OR \"服务\""
        );
        assert_parses(&unknown);
    }

    #[test]
    fn cjk_queries_keep_the_japanese_iteration_mark() {
        let query = prepare_cjk_fts5_query("日々").unwrap();
        assert_eq!(query, "\"日々\"");
        assert_parses(&query);
        // Control: the same block's punctuation still separates two runs,
        // so this is a widened letter range and not a widened block.
        assert_eq!(
            prepare_cjk_fts5_query("日、本"),
            Some("\"日\" OR \"本\"".to_string())
        );
    }

    #[test]
    fn cjk_query_input_is_bounded_before_expansion() {
        let query = prepare_cjk_fts5_query(&"日".repeat(10_000)).unwrap();
        assert!(
            query.len() < 12_500,
            "expanded query was {} bytes",
            query.len()
        );
        assert_eq!(query.split(" OR ").count(), 2);
        assert_parses(&query);

        let distinct: String = (0..2_000u32)
            .map(|i| char::from_u32(0x4e00 + i).unwrap())
            .collect();
        let distinct_query = prepare_cjk_fts5_query(&distinct).unwrap();
        assert!(
            distinct_query.len() < 12_500,
            "distinct CJK expanded query was {} bytes",
            distinct_query.len()
        );
        assert_eq!(
            distinct_query.split(" OR ").count(),
            1 + MAX_CJK_BIGRAM_OR_TERMS
        );
        assert_parses(&distinct_query);

        let unigrams: String = (0..2_000u32)
            .map(|i| char::from_u32(0x4e00 + i).unwrap().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let unigram_query = prepare_cjk_fts5_query(&unigrams).unwrap();
        assert_eq!(unigram_query.split(" OR ").count(), MAX_CJK_QUERY_PHRASES);
        assert_parses(&unigram_query);
    }

    #[test]
    fn arabic_index_and_queries_split_on_punctuation_and_preserve_latin_guard() {
        assert_eq!(cjk_index_terms("إدارة/المعرفة"), "اداره المعرفه");
        assert_eq!(cjk_index_terms("العربية،الإنجليزية"), "العربيه الانجليزيه");
        assert_eq!(cjk_index_terms("أحمد-المنصور"), "احمد المنصور");
        assert_eq!(cjk_index_terms("plain latin 2026"), "");
        assert_eq!(cjk_index_terms("hello؟ worldـ"), "");

        let slash = prepare_cjk_fts5_query("إدارة/المعرفة").unwrap();
        assert_eq!(slash, "\"اداره\" OR \"المعرفه\"");
        assert_parses(&slash);

        let comma = prepare_cjk_fts5_query("العربية،الإنجليزية").unwrap();
        assert_eq!(comma, "\"العربيه\" OR \"الانجليزيه\"");
        assert_parses(&comma);

        let hyphen = prepare_cjk_fts5_query("title:أحمد-المنصور").unwrap();
        assert_eq!(hyphen, "title:\"احمد\" OR title:\"المنصور\"");
        assert_parses(&hyphen);

        // Latin/ASCII-only queries (including digits) stay None so no extra
        // sidecar SQL runs on the common path.
        assert_eq!(prepare_cjk_fts5_query("latin 2026"), None);
        assert_eq!(prepare_cjk_fts5_query("2026"), None);

        // Eastern/Extended Arabic-Indic digits normalize to ASCII digits, and
        // ASCII digits alongside an Arabic query are also carried.
        assert_eq!(prepare_cjk_fts5_query("٢٠٢٦"), Some("\"2026\"".to_string()));
        assert_eq!(prepare_cjk_fts5_query("۲۰۲۶"), Some("\"2026\"".to_string()));
        let mixed = prepare_cjk_fts5_query("ادارة 2026").unwrap();
        assert_eq!(mixed, "\"اداره\" OR \"2026\"");
        assert_parses(&mixed);
    }

    /// The engine, not this module, is the judge of validity: every
    /// prepared query must MATCH without error on a real FTS5 table.
    fn assert_parses(prepared: &str) {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(title, body, title_parts, body_parts)",
        )
        .unwrap();
        let res = conn.query_row(
            "SELECT count(*) FROM t WHERE t MATCH ?1",
            [prepared],
            |row| row.get::<_, i64>(0),
        );
        assert!(res.is_ok(), "FTS5 rejected {prepared:?}: {res:?}");
    }

    /// Regression (found by the LongMemEval harness): a natural-language
    /// question containing parens and apostrophe-quotes tripped the
    /// explicit-syntax path and produced invalid FTS5 — `fts5: syntax
    /// error near "OR"` — failing the whole memory_query call.
    #[test]
    fn natural_language_with_parens_and_quotes_never_errors() {
        let raw = "How many days passed between my visit to the Museum of \
                   Modern Art (MoMA) and the 'Ancient Civilizations' exhibit \
                   at the Metropolitan Museum of Art?";
        let prepared = prepare_fts5_query(raw);
        assert_parses(&prepared);
        // and the degraded form still carries the searchable words
        assert!(prepared.contains("MoMA"));
        assert!(prepared.contains("Civilizations"));
    }

    /// A NUL byte cannot appear in indexed text, but it used to reach the
    /// FTS5 query parser: a token that starts with one is quoted (`"\0x"`),
    /// and the parser reads the phrase as end-of-input — `sqlite:
    /// unterminated string` came back from `memory_query` as an internal
    /// error. This module's contract is that MATCH never errors on user text.
    #[test]
    fn nul_bytes_never_reach_the_match_expression() {
        for raw in ["\0", "\0x", "x\0", "\0 \0", "(\0)", "a\0b", "title:\0x"] {
            let prepared = prepare_fts5_query(raw);
            assert!(!prepared.contains('\0'), "NUL survived into {prepared:?}");
            if !prepared.is_empty() {
                assert_parses(&prepared);
            }
        }
    }

    /// The FTS5 query parser is superlinear in the number of terms: 100k
    /// distinct terms spent ~17 s inside `prepare_fts5_query` alone, before
    /// the real MATCH ran. Search text is a phrase, not a document, so the
    /// tail of an oversized query must be dropped before the parser sees it.
    #[test]
    fn oversized_query_text_is_bounded_before_parsing() {
        let raw = (0..100_000)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let prepared = prepare_fts5_query(&raw);
        assert!(
            prepared.len() <= 32 * 1024,
            "prepared expression is not bounded: {} bytes",
            prepared.len()
        );
        assert_parses(&prepared);
    }

    /// The bound must not touch an ordinary query: this is the exact
    /// expression every search has produced since the OR-join landed.
    #[test]
    fn ordinary_query_text_is_untouched_by_the_bound() {
        assert_eq!(
            prepare_fts5_query("cross project search strategy"),
            "cross OR project OR search OR strategy"
        );
    }

    /// 4 KiB lands mid-character for a 3-byte code point (4096 % 3 != 0); the
    /// cut has to move back to a UTF-8 boundary instead of panicking.
    #[test]
    fn the_bound_cuts_on_a_character_boundary() {
        let raw = "日".repeat(2_000);
        assert!(raw.len() > MAX_FTS_QUERY_BYTES);
        let prepared = prepare_fts5_query(&raw);
        assert_parses(&prepared);
    }

    /// Truncation can land inside a quoted phrase; whatever the cut leaves,
    /// the prepared expression must still parse and MATCH without error.
    #[test]
    fn truncated_explicit_syntax_stays_parseable() {
        let raw = format!("\"unclosed {}", "w ".repeat(3_000));
        let prepared = prepare_fts5_query(&raw);
        assert_parses(&prepared);
    }

    #[test]
    fn hostile_operator_soup_never_errors() {
        for raw in [
            "((",
            "\"unclosed phrase",
            "NEAR(",
            "OR",
            "a OR",
            "OR b",
            "NOT",
            ") misplaced (",
            "col:val:col ( OR \" NEAR",
            "\"\"\"",
        ] {
            let prepared = prepare_fts5_query(raw);
            if !prepared.is_empty() {
                assert_parses(&prepared);
            }
        }
    }

    #[test]
    fn deliberate_well_formed_syntax_is_preserved() {
        let prepared = prepare_fts5_query("title:handoff OR body:deploy");
        assert_parses(&prepared);
        assert_eq!(
            prepared,
            "{title title_parts}:handoff OR {body body_parts}:deploy"
        );
        let phrase = prepare_fts5_query("\"exact phrase\" AND deploy");
        assert_parses(&phrase);
        assert_eq!(phrase, "\"exact phrase\" AND deploy");
    }

    #[test]
    fn colon_is_not_column_syntax() {
        // Bare multi-word → OR-joined (no explicit operator present).
        // `ai-memory` expands to BOTH the whole token (matches content) and
        // the sub-token phrase (matches the split path index) — see
        // `quote_fts5_token`.
        let q = prepare_fts5_query("pick: handoff ai-memory");
        assert_eq!(q, "\"pick\" OR handoff OR (\"ai-memory\" OR \"ai memory\")");
    }

    #[test]
    fn bare_multi_word_is_or_joined() {
        // The recall fix: every word no longer has to co-occur.
        assert_eq!(
            prepare_fts5_query("cross project search strategy"),
            "cross OR project OR search OR strategy"
        );
    }

    #[test]
    fn portuguese_accented_terms_or_join_and_keep_accents() {
        // PT natural-language query: tokens preserved (accents intact),
        // joined with OR so a page matching any term is found.
        assert_eq!(
            prepare_fts5_query("descrição testes commits"),
            "descrição OR testes OR commits"
        );
    }

    #[test]
    fn single_word_has_no_or() {
        assert_eq!(prepare_fts5_query("handoff"), "handoff");
    }

    /// Regression: a filename like `current.md` used to pass through bare and
    /// FTS5 errored with `syntax error near "."`. Quoting it as a phrase both
    /// avoids the error and matches `architecture-current.md` (the tokens
    /// `current` + `md` are adjacent in the indexed path).
    #[test]
    fn dotted_filename_token_is_quoted() {
        // Whole token OR sub-token phrase. The split form (`current md`)
        // matches the tokenised path; the whole form covers content tokens.
        assert_eq!(
            prepare_fts5_query("current.md"),
            "(\"current.md\" OR \"current md\")"
        );
        assert_eq!(
            prepare_fts5_query("00-index.md"),
            "(\"00-index.md\" OR \"00 index md\")"
        );
        assert_eq!(
            prepare_fts5_query("a/b/c.md"),
            "(\"a/b/c.md\" OR \"a b c md\")"
        );
    }

    /// Regression for the live-found bug: searching `ui-refresh` returned
    /// nothing even though `follow-ups/ui-refresh-scroll-restoration.md`
    /// exists. The old quoting produced `"ui-refresh"`, which FTS5 does NOT
    /// match against the indexed `ui refresh`; the sub-token phrase
    /// `"ui refresh"` does. See the real-FTS5 test in `ops.rs`.
    #[test]
    fn hyphenated_token_quotes_as_subtoken_phrase() {
        assert_eq!(
            prepare_fts5_query("ui-refresh"),
            "(\"ui-refresh\" OR \"ui refresh\")"
        );
        assert_eq!(
            prepare_fts5_query("scroll-restoration"),
            "(\"scroll-restoration\" OR \"scroll restoration\")"
        );
    }

    /// The FTS5 prefix operator (`term*`) must survive — a trailing `*` is not
    /// quoted away.
    #[test]
    fn prefix_star_token_stays_bare() {
        assert_eq!(prepare_fts5_query("curr*"), "curr*");
    }

    /// A punctuated token is quoted, and inside an FTS5 string `*` is only a
    /// separator. The prefix operator has to follow each closing quote, or
    /// `ai-mem*` silently becomes an exact search for `ai-mem`.
    #[test]
    fn prefix_star_survives_quoting_of_punctuated_tokens() {
        assert_eq!(prepare_fts5_query("ai-mem*"), r#"("ai-mem"* OR "ai mem"*)"#);
        assert_eq!(
            prepare_fts5_query("current.m*"),
            r#"("current.m"* OR "current m"*)"#
        );
        // Unknown column syntax is split, and the prefix stays on its term.
        assert_eq!(prepare_fts5_query("pick:hand*"), r#""pick" OR "hand"*"#);
        // A token of punctuation alone has no term to prefix-match.
        assert_eq!(quote_fts5_token("-*"), r#""-*""#);
        for raw in ["ai-mem*", "current.m*", "pick:hand*", "a-* b", "-*", "x.*"] {
            let prepared = prepare_fts5_query(raw);
            if !prepared.is_empty() {
                assert_parses(&prepared);
            }
        }
    }

    #[test]
    fn empty_yields_empty() {
        assert_eq!(prepare_fts5_query("   "), "");
    }

    #[test]
    fn quote_emits_whole_and_subtoken_phrase() {
        // Punctuated identifier → both forms OR'd.
        assert_eq!(
            quote_fts5_token("ai-memory"),
            r#"("ai-memory" OR "ai memory")"#
        );
        // A literal-quote fragment keeps the simple escaped form (no expansion).
        assert_eq!(quote_fts5_token(r#"say "hello""#), r#""say ""hello""""#);
        // No punctuation → single phrase.
        assert_eq!(quote_fts5_token("handoff"), r#""handoff""#);
    }

    #[test]
    fn boolean_operators_are_preserved() {
        assert_eq!(prepare_fts5_query("quick OR slow"), "quick OR slow");
    }

    /// AND is the FTS5 default but operators can be explicit — when the
    /// caller writes one, the OR-join must NOT mangle it into
    /// `foo OR AND OR bar`. Same for NOT and NEAR. (The escape hatch from
    /// the broad-recall default is what makes the OR-join safe to land.)
    #[test]
    fn explicit_and_operator_is_preserved() {
        assert_eq!(prepare_fts5_query("foo AND bar"), "foo AND bar");
    }

    #[test]
    fn explicit_not_operator_is_preserved() {
        assert_eq!(prepare_fts5_query("foo NOT bar"), "foo NOT bar");
    }

    #[test]
    fn explicit_near_operator_is_preserved() {
        assert_eq!(prepare_fts5_query("foo NEAR bar"), "foo NEAR bar");
    }

    /// A query containing a quoted phrase is treated as explicit FTS5
    /// syntax — `"exact phrase" baz` must not become
    /// `"exact" OR "phrase" OR baz` (which destroys the phrase semantics).
    #[test]
    fn quoted_phrase_query_is_not_or_joined() {
        let q = prepare_fts5_query("\"exact phrase\" baz");
        assert_eq!(q, "\"exact phrase\" baz");
    }

    #[test]
    fn quoted_phrases_keep_filters_groups_escapes_and_prefixes() {
        for (raw, expected) in [
            ("title:\"alpha beta\"", "{title title_parts}:\"alpha beta\""),
            ("body:\"alpha beta\"*", "{body body_parts}:\"alpha beta\"*"),
            ("(\"alpha beta\") OR gamma", "(\"alpha beta\") OR gamma"),
            ("\"say \"\"hello\"\" now\"", "\"say \"\"hello\"\" now\""),
            ("\"alpha beta\"*", "\"alpha beta\"*"),
            ("\"alpha\tbeta\" gamma", "\"alpha\tbeta\" gamma"),
        ] {
            assert_eq!(prepare_fts5_query(raw), expected, "{raw}");
            assert_parses(expected);
        }
    }

    /// Same escape-hatch logic for parenthesised sub-expressions —
    /// `(foo OR bar) AND baz` must survive unmangled.
    #[test]
    fn parenthesised_query_is_not_or_joined() {
        let q = prepare_fts5_query("(foo OR bar) AND baz");
        assert!(
            !q.contains("OR (foo"),
            "parens detection must skip OR-join entirely; got {q}"
        );
        assert!(
            q.contains("AND"),
            "explicit AND inside parens query must survive; got {q}"
        );
    }

    #[test]
    fn known_columns_are_preserved() {
        assert_eq!(
            prepare_fts5_query("title:handoff"),
            "{title title_parts}:handoff"
        );
    }

    #[test]
    fn known_column_filters_allow_whitespace_around_the_colon() {
        for column in ["title", "body"] {
            for suffix in [
                "alpha",
                "alpha beta",
                r#""alpha beta""#,
                "alpha OR beta",
                "alpha AND beta",
                "alpha NOT beta",
                r#""alpha beta" OR gamma"#,
            ] {
                let expected = prepare_fts5_query(&format!("{column}:{suffix}"));
                for separator in [": ", " :", " : ", "\t:\n"] {
                    let raw = format!("{column}{separator}{suffix}");
                    assert_eq!(prepare_fts5_query(&raw), expected, "{raw}");
                }
            }
        }
        for raw in [
            r#""title: alpha""#,
            r#""body : alpha""#,
            r#""title: ""alpha beta""""#,
            "note: alpha",
            "subtitle: x",
            "title:",
            "body:",
            "title: OR alpha",
            "title :AND alpha",
            "body : NOT alpha",
            "body: NEAR alpha",
        ] {
            assert_eq!(
                fts5_column_query_tokens(raw).collect::<Vec<_>>(),
                fts5_query_tokens(raw).collect::<Vec<_>>(),
                "{raw}"
            );
        }
        assert_eq!(prepare_fts5_query(r#""title: alpha""#), r#""title: alpha""#);
        for (spaced, compact) in [
            ("(title: alpha)", "(title:alpha)"),
            (
                "(title : alpha) OR (body: beta)",
                "(title:alpha) OR (body:beta)",
            ),
        ] {
            assert_eq!(prepare_fts5_query(spaced), prepare_fts5_query(compact));
        }
    }

    #[test]
    fn cjk_queries_allow_whitespace_around_the_column_colon() {
        for compact in ["title:支付服务", "body:支付服务", "(title:支付服务)"] {
            let expected = prepare_cjk_fts5_query(compact);
            for separator in [": ", " :", " : "] {
                let spaced = compact.replacen(':', separator, 1);
                assert_eq!(prepare_cjk_fts5_query(&spaced), expected, "{spaced}");
            }
        }
    }

    #[test]
    fn column_names_ignore_ascii_case_in_both_search_indexes() {
        for (raw, expected) in [
            ("TITLE:Alpha", "title:Alpha"),
            ("Body : alpha", "body:alpha"),
            (r#"Title:"Alpha beta""#, r#"title:"Alpha beta""#),
            ("TITLE:alpha NOT bOdY:beta", "title:alpha NOT body:beta"),
            ("(Title : 東京)", "(title:東京)"),
            ("BODY:أحمد", "body:أحمد"),
        ] {
            assert_eq!(
                prepare_fts5_query(raw),
                prepare_fts5_query(expected),
                "{raw}"
            );
            assert_eq!(
                prepare_cjk_fts5_query(raw),
                prepare_cjk_fts5_query(expected),
                "{raw}"
            );
        }
        assert_eq!(prepare_fts5_query(r#""TITLE:Alpha""#), r#""TITLE:Alpha""#);
        assert_eq!(prepare_fts5_query("SUBTITLE:x"), r#""SUBTITLE" OR "x""#);
    }

    #[test]
    fn column_filter_matches_only_the_requested_column() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE fts USING fts5(title, body, title_parts, body_parts);
             INSERT INTO fts VALUES ('alpha', '', 'alpha', '');
             INSERT INTO fts VALUES ('other', 'alpha', 'other', 'alpha');
             INSERT INTO fts VALUES ('title', '', 'title', '');",
        )
        .unwrap();
        for (expression, expected) in [
            ("title: alpha", 1),
            ("title :alpha", 1),
            ("title : alpha", 1),
            ("body: alpha", 2),
            ("TITLE:alpha", 1),
            ("Body : alpha", 2),
        ] {
            let query = prepare_fts5_query(expression);
            let mut stmt = conn
                .prepare("SELECT rowid FROM fts WHERE fts MATCH ?1 ORDER BY rowid")
                .unwrap();
            let matches: Vec<i64> = stmt
                .query_map([query], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(matches, [expected], "{expression}");
        }
    }

    /// A known column filter whose term carries punctuation keeps the filter
    /// on the quoted term, instead of quoting `title:` into the phrase and
    /// searching every column for the word "title".
    #[test]
    fn known_column_filter_survives_quoting_of_its_term() {
        assert_eq!(
            prepare_fts5_query("title:ai-memory"),
            r#"{title title_parts}:("ai-memory" OR "ai memory")"#
        );
        assert_eq!(
            prepare_fts5_query("body:current.md OR title:handoff"),
            r#"{body body_parts}:("current.md" OR "current md") OR {title title_parts}:handoff"#
        );
        for raw in ["title:ai-memory", "body:a.b c", "title:-", "title:a:b"] {
            let prepared = prepare_fts5_query(raw);
            if !prepared.is_empty() {
                assert_parses(&prepared);
            }
        }
    }

    /// A second colon inside a known column's term must not defeat the
    /// filter. FTS5 reads the inner `10` as a column name and rejects the
    /// expression, so the whole query degrades to the quoted bag of words:
    /// that drops the column filter and searches every column for the
    /// literal word "title", the outcome
    /// `known_column_filter_survives_quoting_of_its_term` exists to prevent.
    #[test]
    fn known_column_filter_survives_a_second_colon_in_its_term() {
        assert_eq!(
            prepare_fts5_query("title:10:30"),
            r#"{title title_parts}:("10:30" OR "10 30")"#
        );
        assert_parses(&prepare_fts5_query("title:10:30"));
    }

    /// A column filter inside a group keeps its column: the paren attached
    /// to `title:` must not turn it into an unknown column whose name is
    /// then searched as the literal word "title".
    #[test]
    fn grouped_known_column_filter_keeps_its_column() {
        assert_eq!(
            prepare_fts5_query("(title:handoff)"),
            "({title title_parts}:handoff)"
        );
        assert_eq!(
            prepare_fts5_query("(title:handoff OR body:deploy)"),
            "({title title_parts}:handoff OR {body body_parts}:deploy)"
        );
        assert_eq!(
            prepare_fts5_query("(title:ai-memory) AND deploy"),
            r#"({title title_parts}:("ai-memory" OR "ai memory")) AND deploy"#
        );
        for raw in [
            "(title:handoff)",
            "((title:a)",
            "(pick: handoff)",
            "(",
            "(title:)",
        ] {
            let prepared = prepare_fts5_query(raw);
            if !prepared.is_empty() {
                assert_parses(&prepared);
            }
        }
    }

    #[test]
    fn column_filter_applies_to_an_entire_parenthesized_expression() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE fts USING fts5(title, body, title_parts, body_parts);
             INSERT INTO fts VALUES ('alpha', '', 'alpha', '');
             INSERT INTO fts VALUES ('new-project', '', 'new project', '');
             INSERT INTO fts VALUES ('other', 'alpha project', 'other', 'alpha project');",
        )
        .unwrap();
        for expression in [
            "title:(alpha OR project)",
            "title: ( alpha OR project )",
            "title : (alpha OR project)",
            "TITLE :(alpha OR project)",
            r#"title:("alpha" OR project)"#,
        ] {
            let query = prepare_fts5_query(expression);
            assert!(query.starts_with("{title title_parts}:"), "{query}");
            let mut stmt = conn
                .prepare("SELECT rowid FROM fts WHERE fts MATCH ?1 ORDER BY rowid")
                .unwrap();
            let matches: Vec<i64> = stmt
                .query_map([query], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(matches, [1, 2], "{expression}");
        }
        assert_eq!(
            prepare_fts5_query(r#"body:(title:alpha OR "status: active")"#),
            r#"{body body_parts}:({title title_parts}:alpha OR "status: active")"#
        );
        assert_eq!(prepare_cjk_fts5_query("title:(東京 OR 大阪)"), None);
        assert_eq!(prepare_cjk_fts5_query("TITLE : (東京 OR 大阪)"), None);
        assert_eq!(prepare_cjk_fts5_query("body:(إدارة OR تشغيل)"), None);
    }

    // --- issue #953: configurable stopword list -----------------------

    /// A custom (Portuguese) list filters the words on that list, but never
    /// touches the English words that are not on it — a Portuguese config
    /// does not accidentally strip English content out of a mixed-language
    /// corpus.
    #[test]
    fn custom_list_filters_configured_words_not_english_ones() {
        let pt = FtsStopwords::new([
            "o", "a", "os", "as", "de", "da", "do", "em", "uma", "um", "com", "para", "que", "se",
            "no", "na",
        ]);
        assert_eq!(
            super::prepare_fts5_query("o teste de integração", &pt),
            "teste OR integração"
        );
        // English stopwords are untouched by the pt list.
        assert_eq!(
            super::prepare_fts5_query("the deploy of the release", &pt),
            "the OR deploy OR of OR the OR release"
        );
    }

    /// `stopwords = []` (`FtsStopwords::none()`) disables filtering
    /// entirely: every bare token, English or not, survives the OR-join.
    #[test]
    fn empty_list_disables_filtering() {
        let none = FtsStopwords::none();
        assert_eq!(
            super::prepare_fts5_query("the of and search", &none),
            "the OR of OR and OR search"
        );
    }

    /// The only-stopwords escape hatch (returning the user's literal terms
    /// beats returning nothing) holds for a custom list too, not just the
    /// built-in English one.
    #[test]
    fn only_configured_stopwords_query_keeps_its_terms() {
        let pt = FtsStopwords::new(["o", "a", "de"]);
        assert_eq!(super::prepare_fts5_query("o a de", &pt), "o OR a OR de");
    }

    /// Explicit FTS5 syntax bypasses the configured filter exactly as it
    /// bypasses the default one.
    #[test]
    fn explicit_syntax_bypasses_custom_list_too() {
        let pt = FtsStopwords::new(["o", "de"]);
        assert_eq!(super::prepare_fts5_query("o AND de", &pt), "o AND de");
    }

    /// Text that trips the explicit-syntax path but does not parse degrades
    /// to the quoted bag of words. That bag is a bare OR-join, so it drops
    /// stopwords the way the bare path does, folding case: `What is the
    /// cause of the stuck deploy` must not OR-in `What`/`is`/`the`/`of` just
    /// because the sentence ends in `(prod)`.
    #[test]
    fn unparseable_syntax_fallback_drops_stopwords() {
        let prepared = prepare_fts5_query("What is the cause of the stuck deploy (prod)");
        assert_parses(&prepared);
        assert_eq!(prepared, "\"cause\" OR \"stuck\" OR \"deploy\" OR \"prod\"");
    }

    /// The fallback filters through the configured list, not the built-in
    /// English one, and `FtsStopwords::none()` keeps every word.
    #[test]
    fn unparseable_syntax_fallback_uses_configured_list() {
        let pt = FtsStopwords::new(["o", "de"]);
        assert_eq!(
            super::prepare_fts5_query("the cause de o deploy (prod)", &pt),
            "\"the\" OR \"cause\" OR \"deploy\" OR \"prod\""
        );
        assert_eq!(
            super::prepare_fts5_query("the cause of the deploy (prod)", &FtsStopwords::none()),
            "\"the\" OR \"cause\" OR \"of\" OR \"the\" OR \"deploy\" OR \"prod\""
        );
    }

    /// A word the user quoted is kept in the fallback even when it is a
    /// stopword, as a quoted phrase is on the explicit-syntax path; the same
    /// word outside quotes is still dropped.
    #[test]
    fn unparseable_syntax_fallback_keeps_quoted_stopwords() {
        let prepared = prepare_fts5_query("\"the\" deploy (prod of the");
        assert_parses(&prepared);
        assert_eq!(prepared, "\"the\" OR \"deploy\" OR \"prod\"");
    }

    /// An unclosed quote does not protect the words after it: they were never
    /// quoted, so their stopwords are dropped like any others.
    #[test]
    fn unparseable_syntax_fallback_filters_after_an_unclosed_quote() {
        let prepared = prepare_fts5_query("the 12\" (rack) of the server");
        assert_parses(&prepared);
        assert_eq!(prepared, "\"12\" OR \"rack\" OR \"server\"");
    }

    /// A fallback query made only of stopwords keeps them all, as the bare
    /// path does: the user's literal words beat an empty search.
    #[test]
    fn unparseable_syntax_fallback_of_only_stopwords_keeps_its_terms() {
        let prepared = prepare_fts5_query("what is (the)");
        assert_parses(&prepared);
        assert_eq!(prepared, "\"what\" OR \"is\" OR \"the\"");
    }

    /// Worked example from the issue / docs: a Portuguese natural-language
    /// question, filtered against a Portuguese stopword list, keeps only the
    /// content words (OR-joined) and preserves their accents — the
    /// stopword comparison is ASCII-lowercase, never diacritic-stripping.
    #[test]
    fn portuguese_stopword_list_worked_example() {
        let pt = FtsStopwords::new([
            "o", "a", "os", "as", "de", "da", "do", "em", "uma", "um", "com", "para", "que", "se",
            "no", "na", "e", "é",
        ]);
        assert_eq!(
            super::prepare_fts5_query("o que fazer quando o teste de integração falha no CI", &pt),
            "fazer OR quando OR teste OR integração OR falha OR CI"
        );
    }

    /// Stopword comparison folds full Unicode case (`str::to_lowercase`, not
    /// ASCII-only) but never strips diacritics. A capitalized or all-caps
    /// accented query token still matches a lowercase configured entry
    /// (sentence-initial "É", all-caps "NÃO"), because the content FTS index
    /// itself is `unicode61 remove_diacritics 2` and this filter would
    /// otherwise be weaker than the index for exactly the languages this
    /// feature targets. But an accent is never folded away: "e" and "é"
    /// stay distinct tokens, so a list must spell out every form a user
    /// might actually type.
    #[test]
    fn stopword_comparison_is_unicode_case_insensitive_but_keeps_diacritics() {
        let pt = FtsStopwords::new(["é", "não"]);
        // Sentence-initial capital + accent still matches the lowercase entry.
        assert_eq!(super::prepare_fts5_query("É teste", &pt), "teste");
        // An all-caps accented entry in the query also folds and matches.
        assert_eq!(super::prepare_fts5_query("NÃO teste", &pt), "teste");
        // "e" (no accent) is a different token entirely and is not filtered
        // by an "é" entry — diacritics are never stripped, only case is folded.
        assert_eq!(super::prepare_fts5_query("e teste", &pt), "e OR teste");
    }

    #[test]
    fn turkish_dotted_capital_i_stopwords_match_lowercase() {
        let tr = FtsStopwords::new(["için", "ile", "ise"]);
        assert_eq!(
            super::prepare_fts5_query("İçin İle İse arama", &tr),
            "arama"
        );
        let fallback = super::prepare_fts5_query("İçin (arama", &tr);
        assert_parses(&fallback);
        assert_eq!(fallback, "\"arama\"");
    }

    #[test]
    fn turkish_dotless_i_in_query_always_expands_without_affecting_ascii() {
        let default = FtsStopwords::default();
        assert_eq!(
            super::prepare_fts5_query("tarım", &default),
            "(tarım OR tarim)"
        );
        assert_eq!(
            super::prepare_fts5_query("tarı*", &default),
            "(tarı* OR tari*)"
        );
        assert_eq!(
            super::prepare_fts5_query("title:tarım", &default),
            "{title title_parts}:(tarım OR tarim)"
        );
        assert_eq!(super::prepare_fts5_query("tarim", &default), "tarim");
        assert_eq!(
            super::prepare_fts5_query("pick: handoff ai-memory", &default),
            "\"pick\" OR handoff OR (\"ai-memory\" OR \"ai memory\")"
        );
        for raw in ["tarım", "tarı*", "title:tarım", "tarım-politikası"] {
            assert_parses(&super::prepare_fts5_query(raw, &default));
        }
    }

    #[test]
    fn turkish_fold_matches_all_dotless_i_combinations_in_real_fts5() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE docs (
                title TEXT NOT NULL,
                body TEXT NOT NULL,
                title_parts TEXT GENERATED ALWAYS AS (replace(replace(title, '-', ' '), '_', ' ')) VIRTUAL,
                body_parts  TEXT GENERATED ALWAYS AS (replace(replace(body, '-', ' '), '_', ' ')) VIRTUAL
             );
             CREATE VIRTUAL TABLE docs_fts USING fts5(
                title, body, title_parts, body_parts,
                content='docs', content_rowid='rowid',
                tokenize=\"unicode61 remove_diacritics 2 tokenchars '_-'\"
             );
             CREATE TRIGGER docs_ai AFTER INSERT ON docs BEGIN
                INSERT INTO docs_fts(rowid, title, body, title_parts, body_parts)
                VALUES (new.rowid, new.title, new.body, new.title_parts, new.body_parts);
             END;",
        )
        .unwrap();

        let corpus = [
            "tarım",
            "TARIM",
            "Çalışma",
            "Işık",
            "ışık",
            "kitaplık",
            "kırmızı",
            "bilgisayarcı",
            "İstanbul",
            "Öğrenci",
            "Şirket",
            "Ağaç",
            "tarım-politikası",
        ];
        for (idx, word) in corpus.iter().enumerate() {
            conn.execute(
                "INSERT INTO docs(rowid, title, body) VALUES (?1, ?2, ?2)",
                rusqlite::params![(idx + 1) as i64, word],
            )
            .unwrap();
        }

        let tr_fold = FtsStopwords::none().with_turkish_fold(true);
        for (query, expected_word) in [
            ("tarim", "tarım"),
            ("calisma", "Çalışma"),
            ("isik", "Işık"),
            ("isik", "ışık"),
            ("kitaplik", "kitaplık"),
            ("kirmizi", "kırmızı"),
            ("bilgisayarci", "bilgisayarcı"),
            ("istanbul", "İstanbul"),
            ("ogrenci", "Öğrenci"),
            ("sirket", "Şirket"),
            ("agac", "Ağaç"),
            ("tarim-politikasi", "tarım-politikası"),
            ("tarım", "TARIM"),
            ("Işık", "ışık"),
            ("ışık", "Işık"),
            ("Çalışma", "Çalışma"),
        ] {
            let prepared = super::prepare_fts5_query(query, &tr_fold);
            assert_parses(&prepared);
            let mut stmt = conn
                .prepare("SELECT docs.title FROM docs_fts JOIN docs ON docs.rowid = docs_fts.rowid WHERE docs_fts MATCH ?1")
                .unwrap();
            let hits: Vec<String> = stmt
                .query_map([&prepared], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert!(
                hits.iter().any(|h| h == expected_word),
                "query={query:?} -> prepared={prepared:?} missed {expected_word:?}, got {hits:?}"
            );
        }
    }

    #[test]
    fn turkish_fold_is_bounded_on_long_ascii_words() {
        let tr_fold = FtsStopwords::none().with_turkish_fold(true);
        let prepared = super::prepare_fts5_query("indivisibility", &tr_fold);
        assert_parses(&prepared);
        assert!(
            prepared.split(" OR ").count() <= 4,
            "too many variants: {prepared}"
        );
    }
}
