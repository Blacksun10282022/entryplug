use super::records::{fm_refs, TopicMatcher};
use crate::{config::Config, domain::shapes, store};
use chrono::NaiveDate;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Default)]
pub(super) struct RepoEvidence {
    pub expired_rules: usize,
    pub rules_review_due: usize,
    pub expired_materials: usize,
    pub expired_proposals: usize,
    pub duplicate_proposals: usize,
    pub duplicate_entry_names: usize,
}

fn collect_md_files(dir: &Path, recursive: bool, skip_name: Option<&str>, out: &mut Vec<PathBuf>) {
    for ent in fs::read_dir(dir).ok().into_iter().flatten().flatten() {
        let Ok(ft) = ent.file_type() else {
            continue;
        };
        let p = ent.path();
        if ft.is_dir() {
            let ns = ent.file_name().to_string_lossy().to_string();
            if recursive && !ns.starts_with('.') && ns != "retired" && ns != "__pycache__" {
                collect_md_files(&p, true, skip_name, out);
            }
        } else if ft.is_file() {
            let is_md = p
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
            let skipped = skip_name.is_some_and(|sk| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(sk))
            });
            if is_md && !skipped {
                out.push(p);
            }
        }
    }
}

fn list_md_files(dir: &Path, recursive: bool, skip_name: Option<&str>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect_md_files(dir, recursive, skip_name, &mut out);
    out.sort();
    out
}

fn infer_day_from_path(p: &Path) -> Option<NaiveDate> {
    p.file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.get(..10))
        .and_then(shapes::parse_day)
}

pub(super) fn collect_memory(
    cfg: &Config,
    tm: Option<&TopicMatcher>,
) -> (HashMap<String, usize>, Vec<String>) {
    let files = list_md_files(&cfg.memory_dir(), true, Some("MEMORY.md"));
    let (mut counts, mut matches) = (HashMap::<String, usize>::new(), Vec::new());

    for p in files {
        let rel = cfg.rel(&p);
        if cfg.is_excluded(&rel) {
            continue;
        }
        let Ok(txt) = fs::read_to_string(&p) else {
            continue;
        };
        let (fm_opt, body, _) = shapes::split_frontmatter(&txt);
        let st = fm_opt
            .as_ref()
            .map(|f| shapes::fm_str(f, "status"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unverified".into());
        *counts.entry(st.clone()).or_insert(0) += 1;

        if let Some(m) = tm {
            let fm_topic = fm_opt
                .as_ref()
                .map(|f| shapes::fm_str(f, "topic"))
                .unwrap_or_default();
            let fm_tags = fm_opt
                .as_ref()
                .map(|f| fm_refs(f, "tags"))
                .unwrap_or_default();
            let matched = if !fm_topic.is_empty() {
                m.matches_exact_label(&fm_topic)
                    || fm_tags.iter().any(|t| m.matches_exact_label(t))
            } else {
                fm_tags.iter().any(|t| m.matches_exact_label(t))
                    || m.matches_slug(&rel)
                    || m.matches_text(&body)
            };
            if matched {
                matches.push(format!("{} [{}]", rel, st));
            }
        }
    }
    (counts, matches)
}

type Days = BTreeMap<String, (usize, usize)>;

fn allowed_day(cfg: &Config, day: &str, cutoff: &str) -> bool {
    day >= cutoff && shapes::parse_day(day).is_some()
        && !cfg.is_excluded(&format!("logs/{day}.md"))
}

fn archive_days(
    cfg: &Config,
    db: &rusqlite::Connection,
    cutoff_day: &str,
    tm: Option<&TopicMatcher>,
) -> rusqlite::Result<Days> {
    let mut days = Days::new();
    let mut st = db.prepare("SELECT id, substr(at,1,10), CASE WHEN ?2 THEN body END FROM messages
        WHERE at>=?1 AND role IN ('user','assistant') AND body<>''
        AND kind NOT IN ('progress','quote','automation','unattributed')")?;
    let mut rows = st.query((cutoff_day, tm.is_some()))?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let day: String = row.get(1)?;
        if !allowed_day(cfg, &day, cutoff_day) || cfg.is_excluded(&format!("archive-v3/{id}.md")) {
            continue;
        }
        let hits = match tm {
            Some(m) => m.count_mentions(row.get_ref(2)?.as_str()?),
            None => 1,
        };
        if hits > 0 {
            days.entry(day).or_default().0 += hits;
        }
    }
    Ok(days)
}

pub(super) fn collect_matching_logs(
    cfg: &Config,
    cutoff_day: &str,
    tm: Option<&TopicMatcher>,
) -> Vec<String> {
    if cfg.plug_off() {
        return Vec::new();
    }
    // Native and exported logs can overlap. Keep one line per day, never sum
    // the two mention counts, and only inspect metadata without a topic.
    let mut days = Days::new();
    let archive = cfg.kb_dir().join("archive-v3.sqlite");
    if !cfg.is_excluded("archive-v3/messages.md") && !cfg.is_excluded(&cfg.rel(&archive))
        && archive.symlink_metadata().is_ok_and(|m| m.is_file())
    {
        match store::open_ro(&archive).ok().and_then(|db| archive_days(cfg, &db, cutoff_day, tm).ok()) {
            Some(native) => days = native,
            None => eprintln!("review: archive counts unavailable"),
        }
    }
    if let Some(dir) = cfg.logs_rel.as_ref().map(|p| cfg.root.join(p))
        .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_dir()))
    {
        for entry in fs::read_dir(dir).ok().into_iter().flatten().flatten() {
            let p = entry.path();
            let Some(day) = p.file_name().and_then(|s| s.to_str()).and_then(|n| n.strip_suffix(".md")) else { continue };
            if !allowed_day(cfg, day, cutoff_day) || !p.symlink_metadata().is_ok_and(|m| m.is_file())
                || cfg.is_excluded(&cfg.rel(&p)) {
                continue;
            }
            let hits = tm.map_or(1, |m| fs::read_to_string(&p).map_or(0, |t| m.count_mentions(&t)));
            if hits > 0 {
                days.entry(day.into()).or_default().1 = hits;
            }
        }
    }
    days.into_iter().rev().map(|(day, (archive, legacy))| {
        let mut parts = Vec::new();
        for (suffix, n) in [(" [archive]", archive), (".md", legacy)] {
            if n > 0 {
                let hits = if tm.is_some() { format!(" ({n} mentions)") } else { String::new() };
                parts.push(format!("{day}{suffix}{hits}"));
            }
        }
        parts.join(" · ")
    }).collect()
}

pub(super) fn collect_repo_evidence(cfg: &Config, today: NaiveDate) -> RepoEvidence {
    let mut ev = RepoEvidence::default();
    let today_str = today.format("%Y-%m-%d").to_string();
    let ym = today.format("%Y-%m").to_string();

    if let Ok(txt) = fs::read_to_string(cfg.self_dir().join("RULES.md")) {
        let rules = shapes::parse_rules(&txt);
        for s in &rules.sections {
            if s.expires.as_deref().is_some_and(|e| e < today_str.as_str()) {
                ev.expired_rules += 1;
            }
            for l in &s.lines {
                let due_rev = [l.review.as_deref(), s.review.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|rv| rv < ym.as_str());
                if due_rev {
                    ev.rules_review_due += 1;
                }
            }
        }
    }

    let pending_files = list_md_files(&cfg.proposals_dir().join("pending"), false, None);
    let mut seen_props: HashSet<(String, String)> = HashSet::new();
    for p in pending_files {
        let rel = cfg.rel(&p);
        if cfg.is_excluded(&rel) {
            continue;
        }
        let Ok(txt) = fs::read_to_string(&p) else {
            continue;
        };
        let fm = shapes::split_frontmatter(&txt).0.unwrap_or_default();
        let (target, from) = (shapes::fm_str(&fm, "target"), shapes::fm_str(&fm, "from"));
        if !target.is_empty() && !from.is_empty() && !seen_props.insert((target, from)) {
            ev.duplicate_proposals += 1;
        }
        let pday = infer_day_from_path(&p).or_else(|| shapes::parse_day(&shapes::fm_str(&fm, "date")));
        if pday.is_some_and(|d| (today - d).num_days() > 30) {
            ev.expired_proposals += 1;
        }
    }

    let mut seen_names: HashMap<(String, String), String> = HashMap::new();
    for t in &cfg.tools {
        for sub in ["materials", "kit"] {
            let mats = list_md_files(&t.dir.join(sub), true, None);
            for p in mats {
                let rel = cfg.rel(&p);
                if cfg.is_excluded(&rel) {
                    continue;
                }
                let Ok(txt) = fs::read_to_string(&p) else {
                    continue;
                };
                let fm = shapes::split_frontmatter(&txt).0.unwrap_or_default();
                if let Some(exp) = shapes::parse_day(&shapes::fm_str(&fm, "expires")) {
                    if exp < today {
                        ev.expired_materials += 1;
                    }
                    continue;
                }
                if sub == "kit" {
                    continue;
                }
                let mday = shapes::parse_day(&shapes::fm_str(&fm, "date"))
                    .or_else(|| infer_day_from_path(&p));
                if let Some(d) = mday {
                    let age = (today - d).num_days().max(0);
                    let k = shapes::fm_str(&fm, "kind");
                    let ttl = t
                        .ttl_days
                        .get(&k)
                        .or_else(|| t.ttl_days.get("default"))
                        .copied()
                        .unwrap_or(90);
                    if age > ttl {
                        ev.expired_materials += 1;
                    }
                }
            }
        }

        for (sub, skip) in [("dict", None), ("playbooks", Some("INDEX.md"))] {
            let entries = list_md_files(&t.dir.join(sub), false, skip);
            for p in entries {
                let rel = cfg.rel(&p);
                if cfg.is_excluded(&rel) {
                    continue;
                }
                let Ok(txt) = fs::read_to_string(&p) else {
                    continue;
                };
                let Some(fm) = shapes::split_frontmatter(&txt).0 else {
                    continue;
                };
                for nm in std::iter::once(shapes::fm_str(&fm, "title"))
                    .chain(shapes::fm_list(&fm, "aliases"))
                    .filter(|s| !s.is_empty())
                {
                    let key = (t.name.clone(), nm);
                    match seen_names.get(&key) {
                        Some(prev) if prev != &rel => ev.duplicate_entry_names += 1,
                        None => {
                            seen_names.insert(key, rel.clone());
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    ev
}
