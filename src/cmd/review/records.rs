use crate::{
    config::Config,
    domain::shapes::{self, RecordKind},
    store,
};
use chrono::NaiveDate;
use regex::Regex;
pub(super) use crate::domain::shapes::fm_refs;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use super::{clip, RecordDigest};

pub(super) const RECENT_LIMIT: usize = 120;

pub(super) struct TopicMatcher {
    norm_slug: String,
    re: Regex,
    bound_left: bool,
    bound_right: bool,
}

fn is_cjk_like(c: char) -> bool {
    matches!(
        c,
        '\u{3000}'..='\u{30FF}'
            | '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{AC00}'..='\u{D7AF}'
    )
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || (c.is_alphanumeric() && !is_cjk_like(c))
}

fn normalize_slug(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_'))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn compact_lower(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

fn strip_date_prefix(stem: &str) -> &str {
    if let (Some(day), Some(sep), Some(rest)) =
        (stem.get(..10), stem.as_bytes().get(10), stem.get(11..))
    {
        if matches!(sep, b'-' | b'_') && !rest.is_empty() && shapes::parse_day(day).is_some() {
            return rest;
        }
    }
    stem
}

impl TopicMatcher {
    pub(super) fn new(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let segs: Vec<&str> = trimmed
            .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_'))
            .filter(|s| !s.is_empty())
            .collect();
        let norm_slug = if segs.is_empty() {
            trimmed.to_lowercase()
        } else {
            segs.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>().join("-")
        };
        let pat = if segs.is_empty() {
            format!("(?i){}", regex::escape(trimmed))
        } else {
            format!(
                "(?i){}",
                segs.iter().map(|s| regex::escape(s)).collect::<Vec<_>>().join(r"[\s\-_]+")
            )
        };
        let re = Regex::new(&pat).ok()?;
        let first = segs
            .first()
            .and_then(|s| s.chars().next())
            .or_else(|| trimmed.chars().next());
        let last = segs
            .last()
            .and_then(|s| s.chars().next_back())
            .or_else(|| trimmed.chars().next_back());
        Some(Self {
            norm_slug,
            re,
            bound_left: first.is_some_and(is_word_char),
            bound_right: last.is_some_and(is_word_char),
        })
    }

    pub(super) fn matches_exact_label(&self, label: &str) -> bool {
        let trimmed = label.trim();
        if trimmed.is_empty() {
            return false;
        }
        if normalize_slug(trimmed) == self.norm_slug {
            return true;
        }
        trimmed
            .split([',', ';', '|', '/'])
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .any(|p| normalize_slug(p) == self.norm_slug)
    }

    pub(super) fn count_mentions(&self, text: &str) -> usize {
        let (mut pos, mut count) = (0usize, 0usize);
        while pos < text.len() {
            let Some(m) = self.re.find(&text[pos..]) else {
                break;
            };
            let start = pos + m.start();
            let end = pos + m.end();
            if end == start {
                let step = text[start..].chars().next().map(char::len_utf8).unwrap_or(1);
                pos = start + step;
                continue;
            }
            let left_ok = !self.bound_left
                || text[..start].chars().next_back().is_none_or(|c| !is_word_char(c));
            let right_ok = !self.bound_right
                || text[end..].chars().next().is_none_or(|c| !is_word_char(c));
            if left_ok && right_ok {
                count += 1;
                pos = end;
            } else {
                let step = text[start..].chars().next().map(char::len_utf8).unwrap_or(1);
                pos = start + step;
            }
        }
        count
    }

    pub(super) fn matches_text(&self, text: &str) -> bool {
        self.count_mentions(text) > 0
    }

    pub(super) fn matches_slug(&self, rel_path: &str) -> bool {
        let stem = Path::new(rel_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let slug = strip_date_prefix(stem);
        !slug.is_empty() && self.matches_text(slug)
    }

    pub(super) fn matches_pulse(&self, pulse_topic: &str) -> bool {
        self.matches_exact_label(pulse_topic)
    }
}

#[derive(Debug, Clone)]
struct LoadedRecord {
    file: String,
    doc: String,
    kind: RecordKind,
    tool: String,
    date: String,
    activity_date: String,
    situation: String,
    title: String,
    body_head: String,
    verdict: String,
    chosen: String,
    outcome: String,
    due_day: Option<NaiveDate>,
    topic: String,
    tags: Vec<String>,
    status: String,
    supersedes: String,
    amends: Vec<String>,
    sqlite_superseded: bool,
}

#[derive(Debug, Clone)]
struct EffectiveRecord {
    file: String,
    doc: String,
    kind: RecordKind,
    tool: String,
    topic_tool: String,
    date: String,
    activity_date: String,
    situation: String,
    title: String,
    body_head: String,
    eff_verdict: String,
    eff_chosen: String,
    eff_outcome: String,
    eff_due: Option<NaiveDate>,
    eff_topics: Vec<String>,
    eff_tags: Vec<String>,
    is_amendment: bool,
    due_owned_by_parent: bool,
    superseded: bool,
}

impl EffectiveRecord {
    fn pending(&self, cfg:&Config, today:NaiveDate) -> bool {
        if self.superseded || !self.eff_outcome.is_empty() || self.due_owned_by_parent {return false;}
        if let Some(day)=self.eff_due {return day<=today;}
        let days=tool_outcome_days(cfg,&self.tool);
        self.kind==RecordKind::Decision && days>0 && shapes::parse_day(&self.date).is_some_and(|d|(today-d).num_days()>=days)
    }

    fn kind_str(&self) -> &'static str {
        if self.kind == RecordKind::Note { "note" } else { "decision" }
    }

    fn summary(&self) -> &str {
        if !self.situation.is_empty() {
            &self.situation
        } else if !self.title.is_empty() {
            &self.title
        } else if !self.body_head.is_empty() {
            &self.body_head
        } else {
            &self.doc
        }
    }

    fn matches_topic(&self, tm: &TopicMatcher) -> bool {
        if !self.topic_tool.is_empty()
            && !self.topic_tool.eq_ignore_ascii_case("none")
            && tm.matches_exact_label(&self.topic_tool)
        {
            return true;
        }
        if self.eff_topics.iter().any(|t| tm.matches_exact_label(t)) {
            return true;
        }
        if self.eff_tags.iter().any(|t| tm.matches_exact_label(t)) {
            return true;
        }
        if !self.eff_topics.is_empty() {
            return false;
        }
        tm.matches_slug(&self.file)
            || (!self.title.is_empty() && tm.matches_text(&self.title))
            || (!self.situation.is_empty() && tm.matches_text(&self.situation))
    }
}

#[derive(Debug, Default)]
pub(in crate::cmd) struct RecordStats {
    pub active_records: usize,
    pub first_due: Option<String>,
    pub superseded_records: usize,
    pub active_amendments: usize,
    pub unresolved_active_choices: usize,
    pub explicit_due_active: usize,
    pub explicit_due_notes: usize,
    pub implicit_overdue_decisions: usize,
    pub duplicate_active_records: usize,
}

#[derive(Debug, Default)]
pub(super) struct RecordSelection {
    pub records_total: i64,
    pub recent_records: Vec<RecordDigest>,
    pub overdue_decisions: Vec<String>,
    pub stats: RecordStats,
}

fn infer_date_from_stem(stem: &str) -> String {
    stem.get(..10)
        .filter(|s| shapes::parse_day(s).is_some())
        .map(String::from)
        .unwrap_or_default()
}

fn first_body_line(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("")
        .to_string()
}

fn load_live_records(cfg: &Config) -> Vec<LoadedRecord> {
    use rayon::prelude::*;
    let rdir = cfg.records_dir();
    let mut paths: Vec<PathBuf> = fs::read_dir(&rdir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        })
        .collect();
    paths.sort();

    let read = |path: &PathBuf| {
        if !path.symlink_metadata().ok()?.is_file() { return None; }
        let rel = cfg.rel(path);
        if cfg.is_excluded(&rel) {
            return None;
        }
        let text = fs::read_to_string(path).ok()?;
        let (fm, body, _) = shapes::split_frontmatter(&text);
        Some(live_record(rel, &fm?, &body))
    };
    // Preserve sorted path order so reference resolution and tied dates are stable.
    // Small workspaces avoid launching a pool on each short-lived CLI invocation.
    if paths.len() >= 128 {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(n).build() {
            return pool.install(|| paths.par_iter().filter_map(read).collect());
        }
    }
    paths.iter().filter_map(read).collect()
}

fn live_record(rel:String, fm:&shapes::Fm, body:&str) -> LoadedRecord {
    let doc = Path::new(&rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("record")
        .to_string();
    let fm_date = shapes::fm_str(fm, "date");
    let date = if !fm_date.is_empty() {
        fm_date
    } else {
        infer_date_from_stem(&doc)
    };
    let amended = shapes::fm_str(fm, "amended");
    let activity_date = if shapes::parse_day(&amended).is_some()
        && amended.as_str() > date.as_str()
    {
        amended
    } else {
        date.clone()
    };
    let due_raw = shapes::fm_str(fm, "due");
    LoadedRecord {
        file: rel,
        doc,
        kind: shapes::record_kind(fm),
        tool: shapes::fm_str(fm, "tool"),
        date,
        activity_date,
        situation: shapes::fm_str(fm, "situation"),
        title: shapes::fm_str(fm, "title"),
        body_head: first_body_line(body),
        verdict: shapes::fm_str(fm, "verdict"),
        chosen: shapes::fm_str(fm, "chosen"),
        outcome: shapes::fm_str(fm, "outcome"),
        due_day: shapes::parse_day(&due_raw),
        topic: shapes::fm_str(fm, "topic"),
        tags: fm_refs(fm, "tags"),
        status: shapes::fm_str(fm, "status"),
        supersedes: fm_refs(fm, "supersedes").join(", "),
        // An extension has its own decision, due date and outcome.
        amends: fm_refs(fm, "amends"),
        sqlite_superseded: false,
    }
}

// Check already parsed every file. Run exactly the review rule on that snapshot.
pub(in crate::cmd) fn pending_dates<'a>(cfg:&Config, today:NaiveDate,
    records:impl Iterator<Item=(&'a str,&'a shapes::ParsedFile)>) -> HashMap<String,Option<NaiveDate>> {
    let rows=records.map(|(file,p)|live_record(file.to_owned(),&p.fm,&p.body)).collect::<Vec<_>>();
    resolve_effective(&rows).into_iter().filter(|r|r.pending(cfg,today)).map(|r|(r.file,r.eff_due)).collect()
}

fn load_sqlite_records(cfg: &Config) -> Vec<LoadedRecord> {
    let Ok(con) = store::open_ro(&cfg.index_path()) else {
        return Vec::new();
    };
    let Ok(mut st) = con.prepare(
        &format!("SELECT file, doc, kind, tool, situation, verdict, chosen, outcome, due, supersedes, superseded_by, topic, date, retired FROM {}",store::RECORDS),
    ) else {
        return Vec::new();
    };
    let mut rows: Vec<LoadedRecord> = st
        .query_map([], |r| {
            let file: String = r.get(0)?;
            let doc: String = r.get(1)?;
            let kind_s: String = r.get(2)?;
            let tool: String = r.get(3)?;
            let situation: String = r.get(4)?;
            let verdict: String = r.get(5)?;
            let chosen: String = r.get(6)?;
            let outcome: String = r.get(7)?;
            let due_raw: String = r.get(8)?;
            let sup_raw: String = r.get(9)?;
            let sup_by: String = r.get(10)?;
            let topic: String = r.get(11)?;
            let date: String = r.get(12)?;
            Ok(LoadedRecord {
                file,
                doc,
                kind: if kind_s.eq_ignore_ascii_case("note") {
                    RecordKind::Note
                } else {
                    RecordKind::Decision
                },
                tool,
                activity_date: date.clone(),
                date,
                situation,
                title: String::new(),
                body_head: String::new(),
                verdict,
                chosen,
                outcome,
                due_day: shapes::parse_day(&due_raw),
                topic,
                tags: Vec::new(),
                status: String::new(),
                supersedes: sup_raw,
                amends: Vec::new(),
                sqlite_superseded: !sup_by.trim().is_empty() || r.get::<_,bool>(13)?,
            })
        })
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|r| !cfg.is_excluded(&r.file))
        .collect();

    if let Ok(mut est) = con.prepare(
        "SELECT src, dst FROM edges WHERE kind='amends'",
    ) {
        let edges: Vec<(String, String)> = est
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .collect();
        let by_file: HashMap<String, usize> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.file.clone(), i))
            .collect();
        for (src, dst) in edges {
            let Some(&idx) = by_file.get(&src) else {
                continue;
            };
            if !rows[idx].amends.iter().any(|x| x == &dst) {
                rows[idx].amends.push(dst);
            }
        }
    }
    rows
}

fn load_records(cfg: &Config) -> Vec<LoadedRecord> {
    if cfg.records_dir().is_dir() {
        load_live_records(cfg)
    } else {
        load_sqlite_records(cfg)
    }
}

fn resolve_ref(raw: &str, self_idx: usize, recs: &[LoadedRecord]) -> Option<usize> {
    shapes::record_target(raw, recs.iter().map(|r| (r.file.as_str(), r.doc.as_str())))
        .filter(|&i| i != self_idx)
}

fn collect_reachable(start: usize, adj: &[Vec<usize>]) -> Vec<usize> {
    let mut seen = HashSet::new();
    seen.insert(start);
    let mut q = VecDeque::new();
    for &next in &adj[start] {
        if seen.insert(next) {
            q.push_back(next);
        }
    }
    let mut out = Vec::new();
    while let Some(cur) = q.pop_front() {
        out.push(cur);
        for &next in &adj[cur] {
            if seen.insert(next) {
                q.push_back(next);
            }
        }
    }
    out
}

fn resolve_effective(recs: &[LoadedRecord]) -> Vec<EffectiveRecord> {
    let n = recs.len();
    let replacements = shapes::supersessions(recs, |r| (&r.file, &r.doc, &r.supersedes));
    let mut superseded = vec![false; n];
    for &(_, prior) in &replacements { superseded[prior] = true; }
    let mut ext_parents: Vec<Vec<usize>> = vec![Vec::new(); n];

    for (i, r) in recs.iter().enumerate() {
        if r.sqlite_superseded || r.status.eq_ignore_ascii_case("superseded") {
            superseded[i] = true;
        }
        for target in &r.amends {
            if let Some(ti) = resolve_ref(target, i, recs) {
                if !replacements.contains(&(i, ti)) && !ext_parents[i].contains(&ti) {
                    ext_parents[i].push(ti);
                }
            }
        }
    }

    loop {
        let mut changed = false;
        for i in 0..n {
            if !superseded[i]
                && !ext_parents[i].is_empty()
                && ext_parents[i].iter().all(|&p| superseded[p])
            {
                superseded[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut active_parents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut active_children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        if superseded[i] {
            continue;
        }
        for &p in &ext_parents[i] {
            if !superseded[p] {
                active_parents[i].push(p);
                active_children[p].push(i);
            }
        }
    }

    let mut eff: Vec<EffectiveRecord> = recs
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let eff_topics = if r.topic.is_empty() {
                Vec::new()
            } else {
                vec![r.topic.clone()]
            };
            EffectiveRecord {
                file: r.file.clone(),
                doc: r.doc.clone(),
                kind: r.kind.clone(),
                tool: r.tool.clone(),
                topic_tool: r.tool.clone(),
                date: r.date.clone(),
                activity_date: r.activity_date.clone(),
                situation: r.situation.clone(),
                title: r.title.clone(),
                body_head: r.body_head.clone(),
                eff_verdict: r.verdict.clone(),
                eff_chosen: r.chosen.clone(),
                eff_outcome: r.outcome.clone(),
                eff_due: r.due_day,
                eff_topics,
                eff_tags: r.tags.clone(),
                is_amendment: !active_parents[i].is_empty(),
                due_owned_by_parent: false,
                superseded: superseded[i],
            }
        })
        .collect();

    let mut due_owned_by_parent = vec![false; n];
    for p in 0..n {
        if superseded[p] || active_children[p].is_empty() {
            continue;
        }
        let mut desc = collect_reachable(p, &active_children);
        desc.sort_by(|&a, &b| {
            recs[a]
                .date
                .is_empty()
                .cmp(&recs[b].date.is_empty())
                .then_with(|| recs[a].date.cmp(&recs[b].date))
                .then_with(|| recs[a].file.cmp(&recs[b].file))
        });
        let p_tracks_due = recs[p].kind == RecordKind::Decision || recs[p].due_day.is_some();
        let mut settled_so_far = !recs[p].outcome.is_empty();
        for d in desc {
            if !recs[d].verdict.is_empty() {
                eff[p].eff_verdict = recs[d].verdict.clone();
            }
            if !recs[d].chosen.is_empty() {
                eff[p].eff_chosen = recs[d].chosen.clone();
            }
            if !recs[d].outcome.is_empty() {
                eff[p].eff_outcome = recs[d].outcome.clone();
                settled_so_far = true;
            }
            if recs[d].due_day.is_some() && p_tracks_due && !settled_so_far {
                eff[p].eff_due = recs[d].due_day;
                due_owned_by_parent[d] = true;
            }
            if !recs[d].topic.is_empty()
                && !eff[p].eff_topics.iter().any(|x| x.eq_ignore_ascii_case(&recs[d].topic))
            {
                eff[p].eff_topics.push(recs[d].topic.clone());
            }
            for tag in &recs[d].tags {
                if !eff[p].eff_tags.iter().any(|x| x == tag) {
                    eff[p].eff_tags.push(tag.clone());
                }
            }
        }
    }

    for i in 0..n {
        eff[i].due_owned_by_parent = due_owned_by_parent[i];
        if superseded[i] || active_parents[i].is_empty() {
            continue;
        }
        let ancestors = collect_reachable(i, &active_parents);
        for a in ancestors {
            if eff[i].eff_topics.is_empty() && !recs[a].topic.is_empty() {
                eff[i].eff_topics.push(recs[a].topic.clone());
            }
            if (eff[i].topic_tool.is_empty() || eff[i].topic_tool.eq_ignore_ascii_case("none"))
                && !recs[a].tool.is_empty()
                && !recs[a].tool.eq_ignore_ascii_case("none")
            {
                eff[i].topic_tool = recs[a].tool.clone();
            }
            for tag in &recs[a].tags {
                if !eff[i].eff_tags.iter().any(|x| x == tag) {
                    eff[i].eff_tags.push(tag.clone());
                }
            }
        }
    }

    eff
}

fn tool_outcome_days(cfg: &Config, tool: &str) -> i64 {
    cfg.tools
        .iter()
        .find(|x| x.name == tool)
        .and_then(|x| x.outcome_days)
        .unwrap_or(cfg.outcome_days)
}

pub(super) fn select_records(
    cfg: &Config,
    tm: Option<&TopicMatcher>,
    cutoff_day: &str,
    today: NaiveDate,
    clip_json: bool,
) -> RecordSelection {
    let loaded = load_records(cfg);
    let effective = resolve_effective(&loaded);
    let matches_topic = |er: &EffectiveRecord| tm.map_or(true, |m| er.matches_topic(m));

    let mut stats = RecordStats::default();
    let mut matching_recent: Vec<&EffectiveRecord> = Vec::new();
    let mut explicit_due: Vec<(NaiveDate, String, String)> = Vec::new();
    let mut implicit_due: Vec<(String, String, String)> = Vec::new();
    let mut seen_active_sig: HashSet<(String, String, String)> = HashSet::new();

    for er in &effective {
        if !matches_topic(er) {
            continue;
        }
        if er.superseded {
            stats.superseded_records += 1;
            continue;
        }
        stats.active_records += 1;
        if er.is_amendment {
            stats.active_amendments += 1;
        } else if !er.situation.trim().is_empty() {
            let sig = (
                er.kind_str().to_string(),
                er.tool.to_ascii_lowercase(),
                compact_lower(&er.situation),
            );
            if !seen_active_sig.insert(sig) {
                stats.duplicate_active_records += 1;
            }
        }
        if er.kind == RecordKind::Decision
            && er.eff_chosen.is_empty()
            && er.eff_outcome.is_empty()
        {
            stats.unresolved_active_choices += 1;
        }
        if !er.activity_date.is_empty() && er.activity_date.as_str() >= cutoff_day {
            matching_recent.push(er);
        }

        if !er.pending(cfg,today) {continue;}
        if let Some(due_day) = er.eff_due {
            stats.explicit_due_active += 1;
            if er.kind == RecordKind::Note {stats.explicit_due_notes += 1;}
            explicit_due.push((due_day, er.file.clone(), format!("{} (due {}): {}", er.file, due_day, er.summary())));
        } else {
            stats.implicit_overdue_decisions += 1;
            implicit_due.push((er.date.clone(), er.file.clone(), format!("{} (no outcome since {}): {}", er.file, er.date, er.summary())));
        }
    }

    matching_recent.sort_by(|a, b| {
        b.activity_date
            .cmp(&a.activity_date)
            .then_with(|| b.file.cmp(&a.file))
    });
    let records_total = matching_recent.len() as i64;
    let recent_records = matching_recent
        .into_iter()
        .take(RECENT_LIMIT)
        .map(|er| {
            let raw_sit = if !er.situation.is_empty() {
                er.situation.as_str()
            } else if !er.title.is_empty() {
                er.title.as_str()
            } else {
                er.body_head.as_str()
            };
            let (situation, verdict) = if clip_json {
                (clip(raw_sit, 240), clip(&er.eff_verdict, 240))
            } else {
                (raw_sit.to_string(), er.eff_verdict.clone())
            };
            RecordDigest {
                file: er.file.clone(),
                date: er.date.clone(),
                tool: er.tool.clone(),
                kind: er.kind_str().to_string(),
                situation,
                verdict,
                outcome: er.eff_outcome.clone(),
            }
        })
        .collect();

    explicit_due.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    implicit_due.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    stats.first_due = explicit_due.first().map(|(day, file, _)| format!("{file} (due {day})"))
        .or_else(|| implicit_due.first().map(|(day, file, _)| format!("{file} (no outcome since {day})")));
    let mut overdue_decisions: Vec<String> = explicit_due.into_iter().map(|x| x.2).collect();
    overdue_decisions.extend(implicit_due.into_iter().map(|x| x.2));

    RecordSelection {
        records_total,
        recent_records,
        overdue_decisions,
        stats,
    }
}
