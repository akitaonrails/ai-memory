//! `retrieval-compare`: pair two saved retrieval reports question by question.
//!
//! A release comparison publishes slice averages, and an average that moves by
//! a few questions cannot say whether the ranking changed or whether questions
//! near a cutoff traded places (#1854). This reads the `report.json` of two
//! single-config `retrieval` runs (the previous release and the candidate, or
//! two runs of one build) and lists every question whose first hit moved, with
//! the cutoffs it moved between. Moves of one cutoff in both directions,
//! spread across question types, look like boundary noise; moves that skip
//! cutoffs, go one way, or cluster in one type point at a ranking change.
//! With `--fts`, moved questions are marked by whether their rows exactly
//! match the candidate build's FTS report, when it has a corresponding row.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

#[derive(clap::Args, Debug)]
pub struct CompareArgs {
    /// The earlier run: its run directory or its `report.json`.
    #[arg(long)]
    baseline: PathBuf,

    /// The later run: its run directory or its `report.json`.
    #[arg(long)]
    candidate: PathBuf,

    /// The candidate build's FTS run, to mark moved questions whose candidate
    /// row matches it exactly.
    #[arg(long)]
    fts: Option<PathBuf>,
}

pub fn run(args: CompareArgs) -> Result<()> {
    let baseline = load(&args.baseline)?;
    let candidate = load(&args.candidate)?;
    let fts = args.fts.as_deref().map(load).transpose()?;
    print!(
        "{}",
        to_markdown(&compare(&baseline, &candidate, fts.as_ref())?)
    );
    Ok(())
}

/// The part of a saved single-config report a comparison reads. Reports from
/// earlier releases lack later fields (`recall_all_at`, `ingest_ms`), so only
/// what every release report carries is required.
#[derive(Debug, Deserialize)]
struct SavedReport {
    #[serde(default)]
    commit: String,
    #[serde(default)]
    config: String,
    #[serde(default)]
    mode: String,
    dataset_sha256: Option<String>,
    ingest: Option<SavedIngest>,
    #[serde(default)]
    embedding_cache: bool,
    per_question: Vec<SavedQuestion>,
}

#[derive(Debug, Deserialize)]
struct SavedIngest {
    concurrency: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct SavedQuestion {
    question_id: String,
    question_type: String,
    hit_at: BTreeMap<usize, f64>,
    recall_at: BTreeMap<usize, f64>,
    #[serde(default)]
    recall_all_at: BTreeMap<usize, f64>,
    #[serde(default)]
    retrieved_sessions: usize,
    #[serde(default)]
    latency_ms: u64,
    #[serde(default)]
    context_tokens: usize,
}

fn load(path: &Path) -> Result<SavedReport> {
    let file = if path.is_dir() {
        path.join("report.json")
    } else {
        path.to_path_buf()
    };
    let text =
        std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", file.display()))?;
    if value.get("per_question").is_none() && value.get("baseline").is_some() {
        bail!(
            "{} is an A/B report; compare the single-config runs instead",
            file.display()
        );
    }
    serde_json::from_value(value).with_context(|| format!("reading {}", file.display()))
}

/// The smallest cutoff a question hit at, or `None` when it missed them all.
fn first_hit(question: &SavedQuestion) -> Option<usize> {
    question
        .hit_at
        .iter()
        .find(|(_, hit)| **hit > 0.0)
        .map(|(k, _)| *k)
}

#[derive(Debug)]
struct Comparison {
    baseline: String,
    candidate: String,
    ks: Vec<usize>,
    paired: usize,
    has_recall_all: bool,
    flip_k: usize,
    only_baseline: Vec<String>,
    only_candidate: Vec<String>,
    cutoffs: Vec<CutoffRow>,
    moved: Vec<Moved>,
    recall_all_flips: Vec<RecallAllFlip>,
    by_type: BTreeMap<String, TypeCounts>,
    fts_checked: bool,
}

#[derive(Debug)]
struct CutoffRow {
    k: usize,
    baseline_hit: f64,
    candidate_hit: f64,
    gained: usize,
    lost: usize,
    baseline_recall: f64,
    candidate_recall: f64,
    baseline_recall_all: Option<f64>,
    candidate_recall_all: Option<f64>,
    recall_all_gained: Option<usize>,
    recall_all_lost: Option<usize>,
}

#[derive(Debug, PartialEq)]
struct RecallAllFlip {
    question_id: String,
    question_type: String,
    first_hit_before: Option<usize>,
    first_hit_after: Option<usize>,
    recall_before: f64,
    recall_after: f64,
    recall_all_before: f64,
    recall_all_after: f64,
    completed: bool,
}

#[derive(Debug)]
struct Moved {
    question_id: String,
    question_type: String,
    before: Option<usize>,
    after: Option<usize>,
    /// How many cutoffs the first hit crossed; a miss counts as the cutoff
    /// after the largest.
    crossed: usize,
    improved: bool,
    recall_before: f64,
    recall_after: f64,
    latency_before: u64,
    latency_after: u64,
    same_as_fts: Option<bool>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct TypeCounts {
    paired: usize,
    improved: usize,
    worsened: usize,
}

fn label(report: &SavedReport) -> String {
    let commit: String = report.commit.chars().take(8).collect();
    let concurrency = report
        .ingest
        .as_ref()
        .and_then(|ingest| ingest.concurrency)
        .map_or_else(String::new, |value| format!(" concurrency={value}"));
    let cache = super::report::cache_label(report.embedding_cache);
    format!(
        "{}{cache}{concurrency} ({}) at {commit}",
        report.config, report.mode
    )
}

fn check_dataset(left: &SavedReport, right: &SavedReport, sides: &str) -> Result<()> {
    // Older reports may not carry a checksum. Reject only an explicit mismatch.
    if let (Some(left), Some(right)) = (&left.dataset_sha256, &right.dataset_sha256)
        && left != right
    {
        bail!(
            "{sides} have different dataset SHA-256 digests ({left} vs {right}); compare reports generated from the same dataset variant"
        );
    }
    Ok(())
}

fn measured_cutoffs(report: &SavedReport, side: &str) -> Result<Vec<usize>> {
    let expected: Vec<usize> = report
        .per_question
        .first()
        .map(|question| question.hit_at.keys().copied().collect())
        .unwrap_or_default();
    let expects_recall_all = report
        .per_question
        .first()
        .is_some_and(|question| !question.recall_all_at.is_empty());
    for question in &report.per_question {
        let hit: Vec<usize> = question.hit_at.keys().copied().collect();
        let recall: Vec<usize> = question.recall_at.keys().copied().collect();
        if hit != recall {
            bail!(
                "{side} question {} has different hit and recall cutoff grids: {hit:?} vs {recall:?}",
                question.question_id
            );
        }
        if !question.recall_all_at.is_empty() {
            let recall_all: Vec<usize> = question.recall_all_at.keys().copied().collect();
            if hit != recall_all {
                bail!(
                    "{side} question {} has different hit and recall_all cutoff grids: {hit:?} vs {recall_all:?}",
                    question.question_id
                );
            }
        }
        if question.recall_all_at.is_empty() == expects_recall_all {
            bail!(
                "{side} question {} has inconsistent recall_all_at cutoff grid presence",
                question.question_id
            );
        }
        if hit != expected {
            bail!(
                "{side} question {} has cutoff grid {hit:?}, different from the report's {expected:?}",
                question.question_id
            );
        }
    }
    Ok(expected)
}

fn compare(
    baseline: &SavedReport,
    candidate: &SavedReport,
    fts: Option<&SavedReport>,
) -> Result<Comparison> {
    let baseline_cutoffs = measured_cutoffs(baseline, "baseline")?;
    let candidate_cutoffs = measured_cutoffs(candidate, "candidate")?;
    let fts_cutoffs = fts
        .map(|report| measured_cutoffs(report, "FTS"))
        .transpose()?;
    let by_id = |report: &SavedReport, side: &str| -> Result<BTreeMap<String, usize>> {
        let mut ids = BTreeMap::new();
        for (index, question) in report.per_question.iter().enumerate() {
            if ids.insert(question.question_id.clone(), index).is_some() {
                bail!(
                    "{side} contains duplicate question ID {}",
                    question.question_id
                );
            }
        }
        Ok(ids)
    };
    let base_ids = by_id(baseline, "baseline")?;
    let cand_ids = by_id(candidate, "candidate")?;
    let fts_ids = fts.map(|report| by_id(report, "FTS")).transpose()?;
    let mut ks: Vec<usize> = baseline_cutoffs
        .iter()
        .chain(&candidate_cutoffs)
        .copied()
        .collect();
    ks.sort_unstable();
    ks.dedup();
    let position = |hit: Option<usize>| hit.map_or(ks.len(), |k| ks.partition_point(|c| *c < k));
    let max_k = ks.last().copied().unwrap_or_default();

    let pairs: Vec<(&SavedQuestion, &SavedQuestion)> = baseline
        .per_question
        .iter()
        .filter_map(|b| Some((b, &candidate.per_question[*cand_ids.get(&b.question_id)?])))
        .collect();
    let paired = pairs.len();
    if paired > 0 {
        check_dataset(baseline, candidate, "baseline and candidate")?;
        // A coarser grid makes identical first hits look like ranking moves.
        if baseline_cutoffs != candidate_cutoffs {
            bail!(
                "baseline and candidate have incompatible cutoff grids: {baseline_cutoffs:?} vs {candidate_cutoffs:?}; compare reports generated with the same --ks"
            );
        }
    }
    if let (Some(report), Some(grid), Some(ids)) = (fts, &fts_cutoffs, &fts_ids)
        && pairs
            .iter()
            .any(|(_, question)| ids.contains_key(&question.question_id))
    {
        check_dataset(candidate, report, "candidate and FTS")?;
        // The baseline can establish a mismatch when the candidate lacks a digest.
        check_dataset(baseline, report, "baseline and FTS")?;
        if grid != &candidate_cutoffs {
            bail!(
                "candidate and FTS have incompatible cutoff grids: {candidate_cutoffs:?} vs {grid:?}; compare reports generated with the same --ks"
            );
        }
    }
    let mean = |values: &mut dyn Iterator<Item = f64>| {
        if paired == 0 {
            0.0
        } else {
            values.sum::<f64>() / paired as f64
        }
    };
    let hit = |question: &SavedQuestion, k: usize| question.hit_at[&k];
    let hits = |question: &SavedQuestion, k: usize| hit(question, k) > 0.0;
    let recall = |question: &SavedQuestion, k: usize| question.recall_at[&k];
    let recall_all = |question: &SavedQuestion, k: usize| question.recall_all_at[&k];
    let recalls_all = |question: &SavedQuestion, k: usize| recall_all(question, k) > 0.0;
    let has_recall_all = !pairs.is_empty()
        && pairs
            .iter()
            .all(|(b, c)| !b.recall_all_at.is_empty() && !c.recall_all_at.is_empty());
    let flip_k = if ks.contains(&5) { 5 } else { max_k };
    let cutoffs = ks
        .iter()
        .map(|&k| CutoffRow {
            k,
            baseline_hit: mean(&mut pairs.iter().map(|(b, _)| hit(b, k))),
            candidate_hit: mean(&mut pairs.iter().map(|(_, c)| hit(c, k))),
            gained: pairs
                .iter()
                .filter(|(b, c)| !hits(b, k) && hits(c, k))
                .count(),
            lost: pairs
                .iter()
                .filter(|(b, c)| hits(b, k) && !hits(c, k))
                .count(),
            baseline_recall: mean(&mut pairs.iter().map(|(b, _)| recall(b, k))),
            candidate_recall: mean(&mut pairs.iter().map(|(_, c)| recall(c, k))),
            baseline_recall_all: has_recall_all
                .then(|| mean(&mut pairs.iter().map(|(b, _)| recall_all(b, k)))),
            candidate_recall_all: has_recall_all
                .then(|| mean(&mut pairs.iter().map(|(_, c)| recall_all(c, k)))),
            recall_all_gained: has_recall_all.then(|| {
                pairs
                    .iter()
                    .filter(|(b, c)| !recalls_all(b, k) && recalls_all(c, k))
                    .count()
            }),
            recall_all_lost: has_recall_all.then(|| {
                pairs
                    .iter()
                    .filter(|(b, c)| recalls_all(b, k) && !recalls_all(c, k))
                    .count()
            }),
        })
        .collect();

    let mut moved = Vec::new();
    let mut recall_all_flips = Vec::new();
    let mut by_type: BTreeMap<String, TypeCounts> = BTreeMap::new();
    for (b, c) in &pairs {
        let counts = by_type.entry(c.question_type.clone()).or_default();
        counts.paired += 1;
        let (before, after) = (first_hit(b), first_hit(c));
        if has_recall_all && flip_k > 0 {
            let (all_before, all_after) = (recalls_all(b, flip_k), recalls_all(c, flip_k));
            if all_before != all_after {
                recall_all_flips.push(RecallAllFlip {
                    question_id: c.question_id.clone(),
                    question_type: c.question_type.clone(),
                    first_hit_before: before,
                    first_hit_after: after,
                    recall_before: recall(b, flip_k),
                    recall_after: recall(c, flip_k),
                    recall_all_before: recall_all(b, flip_k),
                    recall_all_after: recall_all(c, flip_k),
                    completed: all_after,
                });
            }
        }
        if before == after {
            continue;
        }
        let (from, to) = (position(before), position(after));
        let improved = to < from;
        if improved {
            counts.improved += 1;
        } else {
            counts.worsened += 1;
        }
        let same_as_fts = fts.zip(fts_ids.as_ref()).and_then(|(fts, ids)| {
            ids.get(&c.question_id).map(|&index| {
                let f = &fts.per_question[index];
                f.hit_at == c.hit_at
                    && f.recall_at == c.recall_at
                    && (f.recall_all_at.is_empty()
                        || c.recall_all_at.is_empty()
                        || f.recall_all_at == c.recall_all_at)
                    && f.retrieved_sessions == c.retrieved_sessions
                    && f.context_tokens == c.context_tokens
            })
        });
        moved.push(Moved {
            question_id: c.question_id.clone(),
            question_type: c.question_type.clone(),
            before,
            after,
            crossed: from.abs_diff(to),
            improved,
            recall_before: recall(b, max_k),
            recall_after: recall(c, max_k),
            latency_before: b.latency_ms,
            latency_after: c.latency_ms,
            same_as_fts,
        });
    }
    // The widest moves first, losses before gains: those are the leads.
    moved.sort_by(|a, b| {
        b.crossed
            .cmp(&a.crossed)
            .then(a.improved.cmp(&b.improved))
            .then(a.question_type.cmp(&b.question_type))
            .then(a.question_id.cmp(&b.question_id))
    });
    recall_all_flips.sort_by(|a, b| {
        a.completed
            .cmp(&b.completed)
            .then(a.question_type.cmp(&b.question_type))
            .then(a.question_id.cmp(&b.question_id))
    });
    let unpaired = |from: &SavedReport, other: &BTreeMap<String, usize>| -> Vec<String> {
        from.per_question
            .iter()
            .filter(|question| !other.contains_key(&question.question_id))
            .map(|question| question.question_id.clone())
            .collect()
    };
    Ok(Comparison {
        baseline: label(baseline),
        candidate: label(candidate),
        only_baseline: unpaired(baseline, &cand_ids),
        only_candidate: unpaired(candidate, &base_ids),
        ks,
        paired,
        has_recall_all,
        flip_k,
        cutoffs,
        moved,
        recall_all_flips,
        by_type,
        fts_checked: fts.is_some(),
    })
}

fn cutoff(hit: Option<usize>) -> String {
    hit.map_or_else(|| "miss".to_owned(), |k| format!("@{k}"))
}

fn to_markdown(c: &Comparison) -> String {
    let mut md = String::from("# Retrieval comparison\n\n");
    md.push_str(&format!(
        "- baseline: {}\n- candidate: {}\n- {} questions in both runs",
        c.baseline, c.candidate, c.paired
    ));
    for (side, ids) in [
        ("baseline", &c.only_baseline),
        ("candidate", &c.only_candidate),
    ] {
        if !ids.is_empty() {
            md.push_str(&format!("; {} only in the {side}", ids.len()));
        }
    }
    if c.paired == 0 {
        md.push_str("\n\nNo shared question IDs. Scores and ranking changes are unavailable.\n");
        return md;
    }
    if c.has_recall_all {
        md.push_str(
            "\n\n| cutoff | base hit | cand hit | Δ hit | hit +/− | base recall | cand recall | \
             Δ recall | base recall-all | cand recall-all | Δ recall-all | all +/− |\n",
        );
        md.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
        for row in &c.cutoffs {
            let base_all = row.baseline_recall_all.unwrap_or_default();
            let cand_all = row.candidate_recall_all.unwrap_or_default();
            let all_gained = row.recall_all_gained.unwrap_or_default();
            let all_lost = row.recall_all_lost.unwrap_or_default();
            md.push_str(&format!(
                "| @{} | {:.3} | {:.3} | {:+.3} | +{}/−{} | {:.3} | {:.3} | {:+.3} | {:.3} | {:.3} | {:+.3} | +{}/−{} |\n",
                row.k,
                row.baseline_hit,
                row.candidate_hit,
                row.candidate_hit - row.baseline_hit,
                row.gained,
                row.lost,
                row.baseline_recall,
                row.candidate_recall,
                row.candidate_recall - row.baseline_recall,
                base_all,
                cand_all,
                cand_all - base_all,
                all_gained,
                all_lost,
            ));
        }
    } else {
        md.push_str("\n\n| metric | baseline | candidate | delta | gained | lost |\n");
        md.push_str("|---|---:|---:|---:|---:|---:|\n");
        for row in &c.cutoffs {
            md.push_str(&format!(
                "| hit@{} | {:.3} | {:.3} | {:+.3} | {} | {} |\n",
                row.k,
                row.baseline_hit,
                row.candidate_hit,
                row.candidate_hit - row.baseline_hit,
                row.gained,
                row.lost
            ));
        }
        for row in &c.cutoffs {
            md.push_str(&format!(
                "| recall@{} | {:.3} | {:.3} | {:+.3} | | |\n",
                row.k,
                row.baseline_recall,
                row.candidate_recall,
                row.candidate_recall - row.baseline_recall
            ));
        }
    }

    let improved = c.moved.iter().filter(|m| m.improved).count();
    let one_cutoff = c.moved.iter().filter(|m| m.crossed == 1).count();
    md.push_str(&format!(
        "\n## Questions whose first hit moved\n\n{} moved: {improved} earlier, {} later; \
         {one_cutoff} by one cutoff.\n",
        c.moved.len(),
        c.moved.len() - improved
    ));
    if !c.moved.is_empty() {
        let max_k = c.ks.last().copied().unwrap_or_default();
        let fts_header = if c.fts_checked {
            " candidate row = FTS row |"
        } else {
            ""
        };
        md.push_str(&format!(
            "\n| question | type | first hit | cutoffs crossed | recall@{max_k} | \
             latency ms |{fts_header}\n|---|---|---|---:|---|---|{}\n",
            if c.fts_checked { "---|" } else { "" }
        ));
        for m in &c.moved {
            let fts_cell = match m.same_as_fts {
                Some(true) => " yes |",
                Some(false) => " no |",
                None if c.fts_checked => " unavailable |",
                None => "",
            };
            md.push_str(&format!(
                "| {} | {} | {} → {} | {} | {:.2} → {:.2} | {} → {} |{fts_cell}\n",
                m.question_id,
                m.question_type,
                cutoff(m.before),
                cutoff(m.after),
                m.crossed,
                m.recall_before,
                m.recall_after,
                m.latency_before,
                m.latency_after,
            ));
        }
    }

    if c.has_recall_all && c.flip_k > 0 {
        let completed = c.recall_all_flips.iter().filter(|f| f.completed).count();
        let lost = c.recall_all_flips.len() - completed;
        md.push_str(&format!(
            "\n### Multi-session completion flips (recall-all@{})\n\n{} flipped: {completed} \
             completed, {lost} lost.\n",
            c.flip_k,
            c.recall_all_flips.len(),
        ));
        if !c.recall_all_flips.is_empty() {
            md.push_str(&format!(
                "\n| question | type | first hit | recall@{} | recall-all@{} |\n\
                 |---|---|---|---|---|\n",
                c.flip_k, c.flip_k,
            ));
            for f in &c.recall_all_flips {
                md.push_str(&format!(
                    "| {} | {} | {} → {} | {:.2} → {:.2} | {:.2} → {:.2} |\n",
                    f.question_id,
                    f.question_type,
                    cutoff(f.first_hit_before),
                    cutoff(f.first_hit_after),
                    f.recall_before,
                    f.recall_after,
                    f.recall_all_before,
                    f.recall_all_after,
                ));
            }
        }
    }

    md.push_str("\n## By question type\n\n| type | questions | earlier | later |\n");
    md.push_str("|---|---:|---:|---:|\n");
    for (question_type, counts) in &c.by_type {
        md.push_str(&format!(
            "| {question_type} | {} | {} | {} |\n",
            counts.paired, counts.improved, counts.worsened
        ));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: &str, question_type: &str, first_hit: Option<usize>) -> serde_json::Value {
        let hit: serde_json::Map<String, serde_json::Value> = [1, 3, 5, 10]
            .into_iter()
            .map(|k| {
                let hit = first_hit.is_some_and(|first| k >= first);
                (
                    k.to_string(),
                    serde_json::json!(if hit { 1.0 } else { 0.0 }),
                )
            })
            .collect();
        serde_json::json!({
            "question_id": id,
            "question_type": question_type,
            "hit_at": hit.clone(),
            "recall_at": hit,
            "retrieved_sessions": 9,
            "latency_ms": 120,
            "context_tokens": 500,
        })
    }

    fn report(commit: &str, questions: Vec<serde_json::Value>) -> SavedReport {
        serde_json::from_value(serde_json::json!({
            "commit": commit,
            "config": "embeddings=local",
            "mode": "server",
            "per_question": questions,
        }))
        .unwrap()
    }

    #[test]
    fn saved_comparison_marks_the_cached_side() {
        let legacy = report("same", vec![]);
        let cached = serde_json::from_value(serde_json::json!({
            "commit": "same",
            "config": "embeddings=local",
            "mode": "server",
            "embedding_cache": true,
            "per_question": [],
        }))
        .unwrap();
        let markdown = to_markdown(&compare(&legacy, &cached, None).unwrap());
        assert!(markdown.contains("- baseline: embeddings=local (server) at same"));
        assert!(
            markdown
                .contains("- candidate: embeddings=local embedding_cache=true (server) at same")
        );
    }

    #[test]
    fn comparison_labels_include_recorded_concurrency() {
        let saved = |ingest: serde_json::Value| -> SavedReport {
            serde_json::from_value(serde_json::json!({
                "commit": "candidate",
                "config": "embeddings=local",
                "mode": "server",
                "ingest": ingest,
                "per_question": [],
            }))
            .unwrap()
        };
        let serial = saved(serde_json::json!({"concurrency": 1}));
        let concurrent = saved(serde_json::json!({"concurrency": 6}));
        let historical = saved(serde_json::json!({"mode": "hooks"}));
        let markdown = to_markdown(&compare(&serial, &concurrent, None).unwrap());
        assert!(
            markdown.contains("- baseline: embeddings=local concurrency=1 (server)"),
            "{markdown}"
        );
        assert!(
            markdown.contains("- candidate: embeddings=local concurrency=6 (server)"),
            "{markdown}"
        );
        assert_eq!(label(&historical), "embeddings=local (server) at candidat");
    }

    fn measured_at(mut question: serde_json::Value, ks: &[usize]) -> serde_json::Value {
        for metric in ["hit_at", "recall_at"] {
            question[metric]
                .as_object_mut()
                .unwrap()
                .retain(|k, _| ks.contains(&k.parse::<usize>().unwrap()));
        }
        question
    }

    fn compare_files(
        baseline: Vec<serde_json::Value>,
        candidate: Vec<serde_json::Value>,
        fts: Option<Vec<serde_json::Value>>,
    ) -> Result<()> {
        let tmp = tempfile::TempDir::new().unwrap();
        let write = |name: &str, questions: Vec<serde_json::Value>| {
            let path = tmp.path().join(name);
            std::fs::write(
                &path,
                serde_json::json!({
                    "commit": "historical",
                    "config": name,
                    "mode": "server",
                    "per_question": questions,
                })
                .to_string(),
            )
            .unwrap();
            path
        };
        run(CompareArgs {
            baseline: write("baseline.json", baseline),
            candidate: write("candidate.json", candidate),
            fts: fts.map(|questions| write("fts.json", questions)),
        })
    }

    #[test]
    fn duplicate_ids_are_refused_in_each_report_before_pairing() {
        let q = question("shared", "user", Some(1));
        let missed = question("shared", "user", None);
        for (index, side) in ["baseline", "candidate", "FTS"].iter().enumerate() {
            let mut runs = [vec![q.clone()], vec![q.clone()], vec![q.clone()]];
            runs[index].push(missed.clone());
            let [baseline, candidate, fts] = runs;
            let error = compare_files(baseline, candidate, Some(fts))
                .expect_err("each question ID must identify one row per report");
            let message = error.to_string();
            assert!(message.contains(side), "{message}");
            assert!(
                message.contains("duplicate question ID shared"),
                "{message}"
            );
        }
    }

    #[test]
    fn incompatible_cutoffs_do_not_become_zero_measurements() {
        let q = question("q", "user", Some(1));
        let error = compare_files(
            vec![measured_at(q.clone(), &[5])],
            vec![measured_at(q, &[1, 5])],
            None,
        )
        .expect_err("an unmeasured cutoff must not become a zero or a first-hit move");
        assert!(error.to_string().contains("cutoff"), "{error}");
    }

    #[test]
    fn incomplete_hit_or_recall_grids_are_refused_in_every_report() {
        let q = question("q", "user", Some(1));
        for side in 0..3 {
            for metric in ["hit_at", "recall_at"] {
                let mut malformed = q.clone();
                malformed[metric].as_object_mut().unwrap().remove("3");
                let mut rows = [vec![q.clone()], vec![q.clone()], vec![q.clone()]];
                rows[side] = vec![malformed];
                let [baseline, candidate, fts] = rows;
                let error = compare_files(baseline, candidate, Some(fts))
                    .expect_err("a missing metric cell must not be padded with zero");
                assert!(error.to_string().contains("q"), "{error}");
                assert!(error.to_string().contains("cutoff"), "{error}");
            }
        }
    }

    #[test]
    fn inconsistent_question_grids_are_refused_in_every_report() {
        let q1 = question("q1", "user", Some(1));
        let q2 = question("q2", "user", Some(1));
        for side in 0..3 {
            let mut rows = [
                vec![q1.clone(), q2.clone()],
                vec![q1.clone(), q2.clone()],
                vec![q1.clone(), q2.clone()],
            ];
            rows[side][1] = measured_at(q2.clone(), &[5]);
            let [baseline, candidate, fts] = rows;
            let error = compare_files(baseline, candidate, Some(fts))
                .expect_err("each row must contain the report's complete cutoff grid");
            assert!(error.to_string().contains("q2"), "{error}");
            assert!(error.to_string().contains("cutoff"), "{error}");
        }
    }

    #[test]
    fn an_unpaired_row_cannot_add_unmeasured_cutoffs_to_paired_rows() {
        let q = measured_at(question("paired", "user", Some(1)), &[5]);
        let extra = measured_at(question("unpaired", "user", Some(1)), &[1, 5]);
        compare_files(vec![q.clone(), extra], vec![q], None)
            .expect_err("unpaired rows must not introduce zero-filled paired measurements");
    }

    #[test]
    fn fts_marking_refuses_incompatible_cutoffs_for_overlapping_questions() {
        let q = question("q", "user", Some(1));
        compare_files(
            vec![question("q", "user", Some(5))],
            vec![q.clone()],
            Some(vec![measured_at(q, &[5])]),
        )
        .expect_err("an unmeasured FTS cutoff must not look like a different retrieval row");
    }

    fn report_with_dataset(sha256: Option<&str>, id: &str) -> SavedReport {
        serde_json::from_value(serde_json::json!({
            "dataset_sha256": sha256,
            "per_question": [question(id, "user", Some(5))],
        }))
        .unwrap()
    }

    #[test]
    fn paired_questions_require_the_same_recorded_dataset() {
        use crate::retrieval::dataset::{VARIANT_S, VARIANT_S_CLEANED};

        let original = report_with_dataset(Some(VARIANT_S.sha256), "q");
        let cleaned = report_with_dataset(Some(VARIANT_S_CLEANED.sha256), "q");

        let error = compare(&original, &cleaned, None)
            .expect_err("shared IDs do not guarantee the same haystack");
        assert!(
            error.to_string().contains("baseline and candidate"),
            "{error}"
        );
    }

    #[test]
    fn fts_marking_requires_the_same_recorded_dataset_for_paired_questions() {
        use crate::retrieval::dataset::{VARIANT_S, VARIANT_S_CLEANED};

        let original = report_with_dataset(Some(VARIANT_S.sha256), "q");
        let cleaned = report_with_dataset(Some(VARIANT_S_CLEANED.sha256), "q");

        let error = compare(&original, &original, Some(&cleaned))
            .expect_err("FTS markings must refer to the candidate's haystack");
        assert!(error.to_string().contains("candidate and FTS"), "{error}");
    }

    #[test]
    fn fts_marking_checks_known_digests_with_a_historical_candidate() {
        use crate::retrieval::dataset::{VARIANT_S, VARIANT_S_CLEANED};

        let original = report_with_dataset(Some(VARIANT_S.sha256), "paired");
        let historical = report(
            "historical",
            vec![
                question("paired", "user", Some(3)),
                question("candidate-only", "user", Some(5)),
            ],
        );
        let same_dataset = compare(&original, &historical, Some(&original)).unwrap();
        assert_eq!(same_dataset.moved[0].same_as_fts, Some(false));

        let candidate_only = report_with_dataset(Some(VARIANT_S_CLEANED.sha256), "candidate-only");
        let no_fts_for_pair = compare(&original, &historical, Some(&candidate_only)).unwrap();
        assert_eq!(no_fts_for_pair.moved[0].same_as_fts, None);

        let different_dataset = report_with_dataset(Some(VARIANT_S_CLEANED.sha256), "paired");
        let error = compare(&original, &historical, Some(&different_dataset))
            .expect_err("the baseline and FTS digests contradict each other");
        assert!(error.to_string().contains("baseline and FTS"), "{error}");
    }

    #[test]
    fn dataset_checks_preserve_historical_and_disjoint_comparisons() {
        use crate::retrieval::dataset::{VARIANT_S, VARIANT_S_CLEANED};

        let original = report_with_dataset(Some(VARIANT_S.sha256), "q");
        let disjoint = report_with_dataset(Some(VARIANT_S_CLEANED.sha256), "other");
        let historical = report("historical", vec![question("q", "user", Some(5))]);

        assert_eq!(
            compare(&original, &original, Some(&original))
                .unwrap()
                .paired,
            1
        );
        assert_eq!(
            compare(&original, &historical, Some(&historical))
                .unwrap()
                .paired,
            1
        );
        assert_eq!(
            compare(&original, &disjoint, Some(&disjoint))
                .unwrap()
                .paired,
            0
        );
        assert_eq!(
            compare(&original, &original, Some(&disjoint))
                .unwrap()
                .paired,
            1
        );
    }

    #[test]
    fn reports_with_and_without_top_five_tokens_compare_in_either_order() {
        let mut measured = question("q", "multi-session", Some(1));
        measured["top_five_context_tokens"] = serde_json::json!(250);
        let older = report("older", vec![question("q", "multi-session", Some(1))]);
        let newer = report("newer", vec![measured]);
        for (baseline, candidate) in [(&older, &newer), (&newer, &older)] {
            let comparison = compare(baseline, candidate, None).unwrap();
            assert_eq!(comparison.paired, 1);
            assert!(comparison.moved.is_empty());
        }
    }

    #[test]
    fn unpaired_reports_do_not_print_zero_scores() {
        let left = report("left", vec![question("q1", "user", Some(1))]);
        let right = report("right", vec![question("q2", "user", Some(1))]);
        let empty = report("empty", vec![]);
        for (base, candidate) in [(&left, &right), (&left, &empty), (&empty, &empty)] {
            let md = to_markdown(&compare(base, candidate, None).unwrap());
            assert!(md.contains("0 questions in both runs"), "{md}");
            assert!(md.contains("No shared question IDs"), "{md}");
            assert!(
                !md.contains("0.000") && !md.contains("## Questions"),
                "{md}"
            );
        }
        let missed = report("missed", vec![question("q1", "user", None)]);
        let md = to_markdown(&compare(&missed, &missed, None).unwrap());
        assert!(md.contains("| hit@1 | 0.000 | 0.000 |"), "{md}");
    }

    #[test]
    fn compatible_historical_reports_keep_partial_and_disjoint_question_support() {
        // No `ks`, `recall_all_at`, or `ingest_ms`: older saved reports still
        // compare, and the config labels are deliberately different.
        let q1 = measured_at(question("q1", "user", Some(1)), &[5]);
        let q2 = measured_at(question("q2", "user", Some(1)), &[5]);
        compare_files(vec![q1.clone()], vec![q1.clone()], None).unwrap();
        compare_files(vec![q1.clone(), q2.clone()], vec![q1.clone()], None).unwrap();
        compare_files(
            vec![q1.clone()],
            vec![measured_at(question("q2", "user", Some(1)), &[1, 5])],
            None,
        )
        .unwrap();
        compare_files(vec![], vec![], None).unwrap();
        compare_files(vec![], vec![q1.clone()], None).unwrap();
        compare_files(vec![q1.clone()], vec![], None).unwrap();
        // An FTS run with no overlapping questions makes no paired claim.
        compare_files(
            vec![q1.clone()],
            vec![q1],
            Some(vec![measured_at(question("q2", "user", Some(1)), &[1, 5])]),
        )
        .unwrap();
    }

    #[test]
    fn moved_questions_carry_their_cutoffs_and_direction() {
        let baseline = report(
            "aaaaaaaaaaaa",
            vec![
                question("q1", "user", Some(5)),
                question("q2", "user", Some(10)),
                question("q3", "preference", None),
                question("q4", "temporal", Some(1)),
                question("q5", "temporal", Some(1)),
            ],
        );
        let candidate = report(
            "bbbbbbbbbbbb",
            vec![
                question("q1", "user", Some(10)),
                question("q2", "user", None),
                question("q3", "preference", Some(10)),
                question("q4", "temporal", None),
            ],
        );
        let c = compare(&baseline, &candidate, None).unwrap();

        assert_eq!(c.ks, vec![1, 3, 5, 10]);
        assert_eq!(c.paired, 4);
        assert_eq!(c.only_baseline, vec!["q5"]);
        assert!(c.only_candidate.is_empty());
        let summary: Vec<_> = c
            .moved
            .iter()
            .map(|m| {
                (
                    m.question_id.as_str(),
                    m.before,
                    m.after,
                    m.crossed,
                    m.improved,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("q4", Some(1), None, 4, false),
                ("q1", Some(5), Some(10), 1, false),
                ("q2", Some(10), None, 1, false),
                ("q3", None, Some(10), 1, true),
            ],
            "the widest move leads, then losses before gains"
        );
        let at10 = c.cutoffs.iter().find(|row| row.k == 10).unwrap();
        assert_eq!((at10.gained, at10.lost), (1, 2));
        assert!((at10.baseline_hit - 0.75).abs() < 1e-9);
        assert!((at10.candidate_hit - 0.5).abs() < 1e-9);
        assert_eq!(
            c.by_type["user"],
            TypeCounts {
                paired: 2,
                improved: 0,
                worsened: 2
            }
        );
        assert_eq!(c.by_type["preference"].improved, 1);

        let md = to_markdown(&c);
        assert!(md.contains("4 questions in both runs; 1 only in the baseline"));
        assert!(md.contains("4 moved: 1 earlier, 3 later; 3 by one cutoff."));
        assert!(md.contains("| hit@10 | 0.750 | 0.500 | -0.250 | 1 | 2 |"));
        assert!(md.contains("| q1 | user | @5 → @10 | 1 | 1.00 → 1.00 | 120 → 120 |"));
        assert!(md.contains("| q3 | preference | miss → @10 | 1 | 0.00 → 1.00 | 120 → 120 |"));
        assert!(md.contains("embeddings=local (server) at aaaaaaaa"));
    }

    #[test]
    fn the_fts_run_marks_moved_rows_it_matches_exactly() {
        let baseline = report(
            "a",
            vec![
                question("q1", "user", Some(5)),
                question("q2", "user", Some(5)),
                question("q3", "user", Some(5)),
            ],
        );
        let candidate = report(
            "b",
            vec![
                question("q1", "user", Some(10)),
                question("q2", "user", Some(10)),
                question("q3", "user", Some(10)),
            ],
        );
        let mut matching = question("q1", "user", Some(10));
        matching["latency_ms"] = serde_json::json!(15);
        let mut differing = question("q2", "user", Some(10));
        differing["retrieved_sessions"] = serde_json::json!(8);
        let fts = report("b", vec![matching, differing]);

        let c = compare(&baseline, &candidate, Some(&fts)).unwrap();
        let marks: Vec<(&str, Option<bool>)> = c
            .moved
            .iter()
            .map(|m| (m.question_id.as_str(), m.same_as_fts))
            .collect();
        assert_eq!(
            marks,
            vec![("q1", Some(true)), ("q2", Some(false)), ("q3", None)]
        );
        let md = to_markdown(&c);
        assert!(md.contains("candidate row = FTS row |"));
        assert!(md.contains("| q1 | user | @5 → @10 | 1 | 1.00 → 1.00 | 120 → 120 | yes |"));
        assert!(md.contains("| q2 | user | @5 → @10 | 1 | 1.00 → 1.00 | 120 → 120 | no |"));
        assert!(
            md.contains("| q3 | user | @5 → @10 | 1 | 1.00 → 1.00 | 120 → 120 | unavailable |")
        );
        assert!(
            compare(&baseline, &candidate, None).unwrap().moved[0]
                .same_as_fts
                .is_none()
        );
    }

    #[test]
    fn saved_reports_load_from_a_run_dir_and_refuse_an_ab_report() {
        let tmp = tempfile::TempDir::new().unwrap();
        // A report from before `recall_all_at` and `ingest_ms` existed.
        std::fs::write(
            tmp.path().join("report.json"),
            serde_json::json!({
                "commit": "c0ffee",
                "config": "embeddings=off",
                "mode": "server",
                "per_question": [question("q1", "user", Some(3))],
            })
            .to_string(),
        )
        .unwrap();
        let loaded = load(tmp.path()).unwrap();
        assert_eq!(loaded.per_question.len(), 1);
        assert_eq!(first_hit(&loaded.per_question[0]), Some(3));

        let ab = tmp.path().join("ab.json");
        std::fs::write(
            &ab,
            serde_json::json!({ "baseline": {}, "candidate": {}, "delta": {} }).to_string(),
        )
        .unwrap();
        let error = load(&ab).unwrap_err().to_string();
        assert!(error.contains("is an A/B report"), "{error}");
    }

    fn multi_evidence_question(
        id: &str,
        question_type: &str,
        first_rank: Option<usize>,
        second_rank: Option<usize>,
    ) -> serde_json::Value {
        let mut hit = serde_json::Map::new();
        let mut recall = serde_json::Map::new();
        let mut recall_all = serde_json::Map::new();
        for k in [1_usize, 3, 5, 10] {
            let found_first = first_rank.is_some_and(|r| k >= r);
            let found_second = second_rank.is_some_and(|r| k >= r);
            let found = usize::from(found_first) + usize::from(found_second);
            hit.insert(
                k.to_string(),
                serde_json::json!(if found > 0 { 1.0 } else { 0.0 }),
            );
            recall.insert(k.to_string(), serde_json::json!(found as f64 / 2.0));
            recall_all.insert(
                k.to_string(),
                serde_json::json!(if found == 2 { 1.0 } else { 0.0 }),
            );
        }
        serde_json::json!({
            "question_id": id,
            "question_type": question_type,
            "hit_at": hit,
            "recall_at": recall,
            "recall_all_at": recall_all,
            "retrieved_sessions": 9,
            "latency_ms": 100,
            "context_tokens": 420,
        })
    }

    #[test]
    fn multi_evidence_completion_flip_surfaces_when_first_hit_is_unchanged() {
        // Session 1 stays at rank 1 in both runs (`hit@1 == 1.0`, `first_hit`
        // unchanged), while session 2 moves from rank 10 into rank 4 so
        // `recall@5` moves 0.5 -> 1.0 and `recall-all@5` flips 0.0 -> 1.0.
        let baseline = report(
            "111111111111",
            vec![multi_evidence_question(
                "q-multi",
                "multi-session",
                Some(1),
                Some(10),
            )],
        );
        let candidate = report(
            "222222222222",
            vec![multi_evidence_question(
                "q-multi",
                "multi-session",
                Some(1),
                Some(4),
            )],
        );
        let c = compare(&baseline, &candidate, None).unwrap();

        assert!(c.has_recall_all);
        assert!(
            c.moved.is_empty(),
            "first hit stayed at @1 so first-hit movement is empty"
        );
        let at1 = c.cutoffs.iter().find(|r| r.k == 1).unwrap();
        assert_eq!((at1.baseline_hit, at1.candidate_hit), (1.0, 1.0));
        assert_eq!(at1.baseline_recall_all, Some(0.0));
        assert_eq!(at1.candidate_recall_all, Some(0.0));

        let at5 = c.cutoffs.iter().find(|r| r.k == 5).unwrap();
        assert_eq!((at5.baseline_hit, at5.candidate_hit), (1.0, 1.0));
        assert!((at5.baseline_recall - 0.5).abs() < 1e-9);
        assert!((at5.candidate_recall - 1.0).abs() < 1e-9);
        assert_eq!(at5.baseline_recall_all, Some(0.0));
        assert_eq!(at5.candidate_recall_all, Some(1.0));
        assert_eq!(at5.recall_all_gained, Some(1));
        assert_eq!(at5.recall_all_lost, Some(0));

        assert_eq!(
            c.recall_all_flips,
            vec![RecallAllFlip {
                question_id: "q-multi".into(),
                question_type: "multi-session".into(),
                first_hit_before: Some(1),
                first_hit_after: Some(1),
                recall_before: 0.5,
                recall_after: 1.0,
                recall_all_before: 0.0,
                recall_all_after: 1.0,
                completed: true,
            }]
        );

        let md = to_markdown(&c);
        assert!(
            md.contains("| base recall-all | cand recall-all | Δ recall-all | all +/− |"),
            "{md}"
        );
        assert!(
            md.contains("| @5 | 1.000 | 1.000 | +0.000 | +0/−0 | 0.500 | 1.000 | +0.500 | 0.000 | 1.000 | +1.000 | +1/−0 |"),
            "{md}"
        );
        assert!(
            md.contains("### Multi-session completion flips (recall-all@5)"),
            "{md}"
        );
        assert!(md.contains("1 flipped: 1 completed, 0 lost."), "{md}");
        assert!(
            md.contains("| q-multi | multi-session | @1 → @1 | 0.50 → 1.00 | 0.00 → 1.00 |"),
            "{md}"
        );
    }

    #[test]
    fn mixed_legacy_and_modern_reports_keep_legacy_table_and_validate_recall_all_grids() {
        let legacy = report("aaaaaaaaaaaa", vec![question("q1", "user", Some(1))]);
        let modern = report(
            "bbbbbbbbbbbb",
            vec![multi_evidence_question("q1", "user", Some(1), Some(3))],
        );
        for (b, cand) in [(&legacy, &modern), (&modern, &legacy), (&legacy, &legacy)] {
            let c = compare(b, cand, None).unwrap();
            assert!(!c.has_recall_all);
            assert!(c.recall_all_flips.is_empty());
            assert!(c.cutoffs.iter().all(|r| r.baseline_recall_all.is_none()));
            let md = to_markdown(&c);
            assert!(
                md.contains("| metric | baseline | candidate | delta | gained | lost |"),
                "{md}"
            );
            assert!(!md.contains("base recall-all"), "{md}");
            assert!(!md.contains("Multi-session completion flips"), "{md}");
        }

        let mut bad_grid = multi_evidence_question("q1", "user", Some(1), Some(3));
        bad_grid["recall_all_at"]
            .as_object_mut()
            .unwrap()
            .remove("5");
        let err = compare_files(
            vec![bad_grid],
            vec![multi_evidence_question("q1", "user", Some(1), Some(3))],
            None,
        )
        .expect_err("incomplete recall_all_at grid must be refused");
        assert!(err.to_string().contains("recall_all"), "{err}");
    }
}
