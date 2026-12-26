use super::records::{fm_refs, TopicMatcher};
use crate::{config::Config, domain::shapes};
use chrono::NaiveDate;
use std::{
    collections::{HashMap, HashSet},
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

pub(super) fn collect_matching_logs(
    cfg: &Config,
    cutoff_day: &str,
    tm: Option<&TopicMatcher>,
) -> Vec<String> {
    let Some(ldir) = cfg.logs_dir() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = fs::read_dir(&ldir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();

    let mut out = Vec::new();
    for p in files.into_iter().rev() {
        let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let Some(day) = n.strip_suffix(".md").filter(|d| d.len() == 10 && shapes::parse_day(d).is_some()) else {
            continue;
        };
        if day < cutoff_day {
            continue;
        }
        if let Some(m) = tm {
            let hits = fs::read_to_string(&p)
                .map(|t| m.count_mentions(&t))
                .unwrap_or(0);
            if hits > 0 {
                out.push(format!("{} ({} mentions)", n, hits));
            }
        } else {
            out.push(n.into());
        }
    }
    out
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
