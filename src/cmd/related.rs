use crate::{config::Config, store, util};
use rusqlite::Connection;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

const MAX_DEPTH: usize = 6;
const MAX_NODES: usize = 48;
const MAX_TOPIC_MATCHES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum EdgeKind { Supersedes, Extends }

impl EdgeKind {
    fn from_db(s: &str) -> Option<Self> {
        match s { "supersedes" => Some(Self::Supersedes), "extends" => Some(Self::Extends), _ => None }
    }
    fn as_str(self) -> &'static str { match self { Self::Supersedes => "supersedes", Self::Extends => "extends" } }
    fn inverse_str(self) -> &'static str { match self { Self::Supersedes => "superseded_by", Self::Extends => "extended_by" } }
}

#[derive(Debug, Clone)]
struct IndexedRecord {
    file: String, doc: String, title: String, kind: String, tool: String, verdict: String,
    chosen: String, outcome: String, due: String, supersedes: String, superseded_by: String, topic: String, date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolveOutcome { Unique(usize), Missing, Ambiguous(Vec<usize>) }

#[derive(Debug, Clone)]
struct IncidentEdge { neighbor: usize, relation: &'static str, priority: u8, canonical: (usize, usize, EdgeKind) }

struct RecordGraph {
    records: Vec<IndexedRecord>,
    adj: Vec<Vec<IncidentEdge>>,
    superseders: Vec<Vec<usize>>,
    missing_edges: Vec<(usize, String, EdgeKind)>,
    ambiguous_edges: Vec<(usize, String, EdgeKind, Vec<usize>)>,
    broken_superseded_by: Vec<(usize, String)>,
    ambiguous_superseded_by: Vec<(usize, String, Vec<usize>)>,
}

#[derive(Debug, Clone, Serialize)]
struct RecordEvidence {
    doc: String, file: String, title: String, date: Option<String>, kind: String, tool: Option<String>,
    topic: Option<String>, status: String, verdict: Option<String>, chosen: Option<String>, outcome: Option<String>, due: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ConnectedRecord { #[serde(flatten)] record: RecordEvidence, relation: String, depth: usize, via_doc: String, via_file: String }

#[derive(Debug, Clone, Serialize)]
struct EdgeEvidence { from_doc: String, from_file: String, to_doc: String, to_file: String, relation: String }

#[derive(Debug, Clone, Serialize)]
struct TopicMatch { #[serde(flatten)] record: RecordEvidence, relation: String }

#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct AmbiguityNote { kind: String, record_doc: String, record_file: String, relation: String, raw_target: Option<String>, candidates: Vec<String>, detail: String }

#[derive(Debug, Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct MissingEvidence { kind: String, record_doc: String, record_file: String, relation: Option<String>, raw_target: Option<String>, detail: String }

#[derive(Debug, Clone, Serialize)]
struct BoundsInfo { max_depth: usize, max_nodes: usize, max_topic_matches: usize, explicit_truncated: bool, topic_matches_truncated: bool }

#[derive(Debug, Clone, Serialize)]
struct RelatedReport {
    target: RecordEvidence, explicit_connections: Vec<ConnectedRecord>, edges: Vec<EdgeEvidence>,
    topic_matches: Vec<TopicMatch>, ambiguities: Vec<AmbiguityNote>, missing_evidence: Vec<MissingEvidence>,
    cycles: Vec<Vec<String>>, bounds: BoundsInfo,
}

fn non_empty(s: &str) -> Option<String> { let t = s.trim(); (!t.is_empty()).then(|| t.to_string()) }
fn compact_inline(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }
fn fmt_opt(v: &Option<String>, fallback: &str) -> String { v.as_deref().map(compact_inline).filter(|s| !s.is_empty()).unwrap_or_else(|| fallback.into()) }

fn strip_md_ext(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let n = b.len();
    (n > 3 && b[n - 3] == b'.' && b[n - 2].eq_ignore_ascii_case(&b'm') && b[n - 1].eq_ignore_ascii_case(&b'd')).then(|| &s[..n - 3])
}

fn file_name_of(rel: &str) -> &str { rel.rsplit('/').next().unwrap_or(rel) }
fn file_stem_of(rel: &str) -> &str { let n = file_name_of(rel); strip_md_ext(n).unwrap_or(n) }

fn normalize_ref(cfg: &Config, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { return String::new(); }
    let p = Path::new(trimmed);
    let mut s = if p.is_absolute() {
        let root_norm = util::posix_str(&util::normalize_lexical(&cfg.root));
        let root_base = root_norm.trim_end_matches('/');
        let cand_norm = util::posix_str(&util::normalize_lexical(p));
        let under = if cfg!(windows) {
            cand_norm.to_ascii_lowercase().starts_with(&(root_base.to_ascii_lowercase() + "/"))
        } else {
            cand_norm.starts_with(&(root_base.to_string() + "/"))
        };
        if under { cand_norm[root_base.len() + 1..].to_string() } else { cfg.rel(p) }
    } else {
        trimmed.replace('\\', "/")
    };
    s = s.trim_start_matches("./").to_string();
    if s.contains('/') {
        s = util::posix_str(&util::normalize_lexical(Path::new(&s))).trim_start_matches("./").to_string();
    }
    s
}

fn find_records(records: &[IndexedRecord], mut pred: impl FnMut(&IndexedRecord) -> bool) -> Vec<usize> {
    records.iter().enumerate().filter_map(|(i, r)| pred(r).then_some(i)).collect()
}

fn classify_hits(mut hits: Vec<usize>) -> ResolveOutcome {
    hits.sort_unstable();
    hits.dedup();
    match hits.len() { 0 => ResolveOutcome::Missing, 1 => ResolveOutcome::Unique(hits[0]), _ => ResolveOutcome::Ambiguous(hits) }
}

fn resolve_ref(records: &[IndexedRecord], cfg: &Config, raw: &str) -> ResolveOutcome {
    let norm = normalize_ref(cfg, raw);
    if norm.is_empty() { return ResolveOutcome::Missing; }
    let exact = find_records(records, |r| r.file == norm);
    if !exact.is_empty() { return classify_hits(exact); }
    if norm.contains('/') {
        if norm.starts_with('/') || norm.starts_with("../") || Path::new(&norm).is_absolute() { return ResolveOutcome::Missing; }
        let with_md = strip_md_ext(&norm).is_none().then(|| format!("{norm}.md"));
        if let Some(ref wm) = with_md {
            let hits = find_records(records, |r| r.file == *wm);
            if !hits.is_empty() { return classify_hits(hits); }
        }
        let self_pre = cfg.self_rel.trim_matches('/').replace('\\', "/");
        if !self_pre.is_empty() {
            let (pre, pre_md) = (format!("{self_pre}/{norm}"), with_md.as_ref().map(|wm| format!("{self_pre}/{wm}")));
            let hits = find_records(records, |r| r.file == pre || pre_md.as_deref() == Some(r.file.as_str()));
            if !hits.is_empty() { return classify_hits(hits); }
        }
        let (suf, suf_md) = (format!("/{norm}"), with_md.as_ref().map(|wm| format!("/{wm}")));
        return classify_hits(find_records(records, |r| r.file.ends_with(&suf) || suf_md.as_deref().is_some_and(|sm| r.file.ends_with(sm))));
    }
    let exact_doc = find_records(records, |r| r.doc == norm);
    if !exact_doc.is_empty() { return classify_hits(exact_doc); }
    if let Some(stem) = strip_md_ext(&norm) {
        return classify_hits(find_records(records, |r| file_name_of(&r.file) == norm || r.doc == stem || file_stem_of(&r.file) == stem));
    }
    classify_hits(find_records(records, |r| file_stem_of(&r.file) == norm))
}

impl RecordEvidence {
    fn from_indexed(r: &IndexedRecord, superseded: bool) -> Self {
        Self {
            doc: r.doc.clone(), file: r.file.clone(), title: r.title.clone(), date: non_empty(&r.date),
            kind: r.kind.clone(), tool: non_empty(&r.tool), topic: non_empty(&r.topic),
            status: if superseded { "superseded".into() } else { "active".into() },
            verdict: non_empty(&r.verdict), chosen: non_empty(&r.chosen), outcome: non_empty(&r.outcome), due: non_empty(&r.due),
        }
    }
}

fn load_records(con: &Connection) -> Result<Vec<IndexedRecord>, String> {
    let mut st = con.prepare(
        "SELECT r.file, r.doc, \
         COALESCE(NULLIF((SELECT c.title FROM chunks c WHERE c.file = r.file ORDER BY c.rowid ASC LIMIT 1), ''), NULLIF(r.situation, ''), r.doc), \
         r.kind, r.tool, r.verdict, r.chosen, r.outcome, r.due, r.supersedes, r.superseded_by, r.topic, r.date \
         FROM records r ORDER BY r.file ASC",
    ).map_err(|e| format!("query records: {e}"))?;
    let rows = st.query_map([], |r| Ok(IndexedRecord {
        file: r.get(0)?, doc: r.get(1)?, title: r.get(2)?, kind: r.get(3)?, tool: r.get(4)?, verdict: r.get(5)?,
        chosen: r.get(6)?, outcome: r.get(7)?, due: r.get(8)?, supersedes: r.get(9)?, superseded_by: r.get(10)?,
        topic: r.get(11)?, date: r.get(12)?,
    })).map_err(|e| format!("read records: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("decode record: {e}"))
}

fn load_edges(con: &Connection) -> Result<Vec<(String, String, EdgeKind)>, String> {
    let mut st = con.prepare("SELECT src, dst, kind FROM edges WHERE kind IN ('supersedes', 'extends') ORDER BY src ASC, kind ASC, dst ASC")
        .map_err(|e| format!("query edges: {e}"))?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .map_err(|e| format!("read edges: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        let (src, dst, kind_s) = row.map_err(|e| format!("decode edge: {e}"))?;
        if let Some(kind) = EdgeKind::from_db(&kind_s) { out.push((src, dst, kind)); }
    }
    Ok(out)
}

impl RecordGraph {
    fn build(records: Vec<IndexedRecord>, raw_edges: Vec<(String, String, EdgeKind)>, cfg: &Config) -> Self {
        let file_to_idx: HashMap<String, usize> = records.iter().enumerate().map(|(i, r)| (r.file.clone(), i)).collect();
        let mut dedup_raw: BTreeSet<(usize, String, EdgeKind)> = BTreeSet::new();
        for (src, dst, kind) in raw_edges {
            if let Some(&s) = file_to_idx.get(&src) {
                if !dst.trim().is_empty() { dedup_raw.insert((s, dst.trim().into(), kind)); }
            }
        }
        for (i, r) in records.iter().enumerate() {
            if !r.supersedes.trim().is_empty() { dedup_raw.insert((i, r.supersedes.trim().into(), EdgeKind::Supersedes)); }
        }
        let (mut resolved, mut missing_edges, mut ambiguous_edges, mut ambig_sup) = (BTreeSet::new(), Vec::new(), Vec::new(), HashSet::new());
        for (src, raw_dst, kind) in dedup_raw {
            match resolve_ref(&records, cfg, &raw_dst) {
                ResolveOutcome::Unique(dst) => { resolved.insert((src, dst, kind)); }
                ResolveOutcome::Missing => missing_edges.push((src, raw_dst, kind)),
                ResolveOutcome::Ambiguous(cands) => {
                    if kind == EdgeKind::Supersedes { for &c in &cands { ambig_sup.insert((src, c)); } }
                    ambiguous_edges.push((src, raw_dst, kind, cands));
                }
            }
        }
        let (mut broken_superseded_by, mut ambiguous_superseded_by) = (Vec::new(), Vec::new());
        for (dst, r) in records.iter().enumerate() {
            let sb = r.superseded_by.trim();
            if sb.is_empty() { continue; }
            match resolve_ref(&records, cfg, sb) {
                ResolveOutcome::Unique(src) => if !ambig_sup.contains(&(src, dst)) { resolved.insert((src, dst, EdgeKind::Supersedes)); },
                ResolveOutcome::Missing => broken_superseded_by.push((dst, sb.to_string())),
                ResolveOutcome::Ambiguous(cands) => ambiguous_superseded_by.push((dst, sb.to_string(), cands)),
            }
        }
        let (mut adj, mut superseders) = (vec![Vec::new(); records.len()], vec![Vec::new(); records.len()]);
        for &(src, dst, kind) in &resolved {
            if kind == EdgeKind::Supersedes { superseders[dst].push(src); }
            let out_p = if kind == EdgeKind::Supersedes { 1 } else { 3 };
            adj[src].push(IncidentEdge { neighbor: dst, relation: kind.as_str(), priority: out_p, canonical: (src, dst, kind) });
            if src != dst {
                let in_p = if kind == EdgeKind::Supersedes { 0 } else { 2 };
                adj[dst].push(IncidentEdge { neighbor: src, relation: kind.inverse_str(), priority: in_p, canonical: (src, dst, kind) });
            }
        }
        for list in &mut adj {
            list.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| records[b.neighbor].date.cmp(&records[a.neighbor].date)).then_with(|| records[a.neighbor].file.cmp(&records[b.neighbor].file)));
        }
        for list in &mut superseders {
            list.sort_by(|a, b| records[*a].file.cmp(&records[*b].file));
            list.dedup();
        }
        Self { records, adj, superseders, missing_edges, ambiguous_edges, broken_superseded_by, ambiguous_superseded_by }
    }
    fn is_superseded(&self, idx: usize) -> bool { !self.superseders[idx].is_empty() || !self.records[idx].superseded_by.trim().is_empty() }
}

fn detect_cycles(visited_nodes: &[usize], edges: &BTreeSet<(usize, usize, EdgeKind)>, records: &[IndexedRecord]) -> Vec<Vec<String>> {
    let mut adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &(s, d, _) in edges { let e = adj.entry(s).or_default(); if !e.contains(&d) { e.push(d); } }
    for vs in adj.values_mut() { vs.sort_unstable(); }
    let mut nodes = visited_nodes.to_vec();
    nodes.sort_unstable();
    nodes.dedup();
    fn dfs(u: usize, adj: &BTreeMap<usize, Vec<usize>>, st: &mut HashMap<usize, u8>, stk: &mut Vec<usize>, seen: &mut BTreeSet<Vec<usize>>, recs: &[IndexedRecord], out: &mut Vec<Vec<String>>) {
        st.insert(u, 1);
        stk.push(u);
        for &v in adj.get(&u).into_iter().flatten() {
            match st.get(&v).copied().unwrap_or(0) {
                0 => dfs(v, adj, st, stk, seen, recs, out),
                1 => if let Some(pos) = stk.iter().position(|&x| x == v) {
                    let mut cyc = stk[pos..].to_vec();
                    if let Some((mi, _)) = cyc.iter().enumerate().min_by(|(_, a), (_, b)| recs[**a].file.cmp(&recs[**b].file)) { cyc.rotate_left(mi); }
                    if seen.insert(cyc.clone()) {
                        let mut path: Vec<String> = cyc.iter().map(|&i| recs[i].file.clone()).collect();
                        if let Some(first) = path.first().cloned() { path.push(first); }
                        out.push(path);
                    }
                },
                _ => {}
            }
        }
        stk.pop();
        st.insert(u, 2);
    }
    let (mut st, mut stk, mut seen, mut out) = (HashMap::new(), Vec::new(), BTreeSet::new(), Vec::new());
    for n in nodes { if st.get(&n).copied().unwrap_or(0) == 0 { dfs(n, &adj, &mut st, &mut stk, &mut seen, records, &mut out); } }
    out.sort();
    out
}

fn collect_related(cfg: &Config, target_arg: &str, max_depth: usize, max_nodes: usize, max_topics: usize) -> Result<RelatedReport, String> {
    if !cfg.shape_ok() { return Err(format!("unknown shape_version {} — refusing to run", cfg.shape_version)); }
    let con = store::open_ro(&cfg.index_path()).map_err(|e| {
        if e.starts_with("index missing:") { format!("index missing: {} (run plug index)", cfg.index_rel) }
        else { format!("index unreadable ({}): {}", cfg.index_rel, e) }
    })?;
    if !store::is_v2_schema(&con) { return Err(format!("{} needs a current schema (run plug index --full)", cfg.index_rel)); }
    let (revoked,_)=store::search::source_state(cfg,&con).map_err(|e|e.to_string())?;
    let mut records=load_records(&con)?;
    records.retain(|r|!revoked.contains(&r.file) && !cfg.is_excluded(&r.file));
    let graph = RecordGraph::build(records, load_edges(&con)?, cfg);
    let root_idx = match resolve_ref(&graph.records, cfg, target_arg) {
        ResolveOutcome::Unique(i) => i,
        ResolveOutcome::Missing => return Err(format!("record not found in index: '{target_arg}'")),
        ResolveOutcome::Ambiguous(cs) => {
            let names: Vec<&str> = cs.iter().map(|&i| graph.records[i].file.as_str()).collect();
            return Err(format!("ambiguous record '{}' matches {} indexed records: {} (specify a record file path)", target_arg, cs.len(), names.join(", ")));
        }
    };

    let (mut visited, mut queue) = (HashMap::from([(root_idx, 0usize)]), VecDeque::from([root_idx]));
    let (mut seen_edges, mut explicit_connections, mut explicit_truncated) = (BTreeSet::new(), Vec::new(), false);
    while let Some(u) = queue.pop_front() {
        let depth = visited[&u];
        for inc in &graph.adj[u] {
            if seen_edges.contains(&inc.canonical) { continue; }
            if visited.contains_key(&inc.neighbor) { seen_edges.insert(inc.canonical); continue; }
            if depth >= max_depth || visited.len() >= max_nodes.max(1) { explicit_truncated = true; continue; }
            visited.insert(inc.neighbor, depth + 1);
            seen_edges.insert(inc.canonical);
            explicit_connections.push(ConnectedRecord {
                record: RecordEvidence::from_indexed(&graph.records[inc.neighbor], graph.is_superseded(inc.neighbor)),
                relation: inc.relation.into(), depth: depth + 1,
                via_doc: graph.records[u].doc.clone(), via_file: graph.records[u].file.clone(),
            });
            queue.push_back(inc.neighbor);
        }
    }

    let mut edges: Vec<EdgeEvidence> = seen_edges.iter().map(|&(s, d, k)| EdgeEvidence {
        from_doc: graph.records[s].doc.clone(), from_file: graph.records[s].file.clone(),
        to_doc: graph.records[d].doc.clone(), to_file: graph.records[d].file.clone(), relation: k.as_str().into(),
    }).collect();
    edges.sort_by(|a, b| a.from_file.cmp(&b.from_file).then_with(|| a.relation.cmp(&b.relation)).then_with(|| a.to_file.cmp(&b.to_file)));

    let visited_list: Vec<usize> = visited.keys().copied().collect();
    let cycles = detect_cycles(&visited_list, &seen_edges, &graph.records);

    let (mut topic_matches, mut topic_matches_truncated) = (Vec::new(), false);
    let root_topic = graph.records[root_idx].topic.trim();
    if !root_topic.is_empty() {
        let mut peers: Vec<usize> = graph.records.iter().enumerate()
            .filter_map(|(i, r)| (!visited.contains_key(&i) && r.topic.trim() == root_topic).then_some(i)).collect();
        peers.sort_by(|&a, &b| graph.records[b].date.cmp(&graph.records[a].date).then_with(|| graph.records[a].file.cmp(&graph.records[b].file)));
        if peers.len() > max_topics { topic_matches_truncated = true; peers.truncate(max_topics); }
        topic_matches = peers.into_iter().map(|i| TopicMatch {
            record: RecordEvidence::from_indexed(&graph.records[i], graph.is_superseded(i)), relation: "same_topic".into(),
        }).collect();
    }

    let mut ambiguities = Vec::new();
    let push_ambig = |out: &mut Vec<AmbiguityNote>, kind: &str, r: &IndexedRecord, rel: &str, raw: Option<&str>, cands: &[usize], detail: String| {
        out.push(AmbiguityNote {
            kind: kind.into(), record_doc: r.doc.clone(), record_file: r.file.clone(), relation: rel.into(),
            raw_target: raw.map(String::from), candidates: cands.iter().map(|&c| graph.records[c].file.clone()).collect(), detail,
        });
    };
    for (src, raw_dst, kind, cands) in &graph.ambiguous_edges {
        let r = &graph.records[*src];
        if visited.contains_key(src) {
            push_ambig(&mut ambiguities, "ambiguous_edge", r, kind.as_str(), Some(raw_dst.as_str()), cands, format!("{} target '{}' ambiguously matches {} indexed records", kind.as_str(), raw_dst, cands.len()));
        } else if cands.iter().any(|c| visited.contains_key(c)) {
            push_ambig(&mut ambiguities, "ambiguous_incoming_edge", r, kind.as_str(), Some(raw_dst.as_str()), cands, format!("{} declares {} '{}' which ambiguously matches {} indexed records", r.doc, kind.as_str(), raw_dst, cands.len()));
        }
    }
    for (dst, raw_sb, cands) in &graph.ambiguous_superseded_by {
        if visited.contains_key(dst) {
            push_ambig(&mut ambiguities, "ambiguous_superseded_by", &graph.records[*dst], "superseded_by", Some(raw_sb.as_str()), cands, format!("superseded_by '{}' ambiguously matches {} indexed records", raw_sb, cands.len()));
        }
    }
    for &idx in &visited_list {
        if graph.superseders[idx].len() > 1 {
            let r = &graph.records[idx];
            push_ambig(&mut ambiguities, "multiple_superseders", r, "superseded_by", None, &graph.superseders[idx], format!("{} records supersede {}", graph.superseders[idx].len(), r.doc));
        }
    }
    ambiguities.sort();
    ambiguities.dedup();

    let mut missing_evidence = Vec::new();
    let push_miss = |out: &mut Vec<MissingEvidence>, kind: &str, r: &IndexedRecord, rel: Option<&str>, raw: Option<&str>, detail: String| {
        out.push(MissingEvidence {
            kind: kind.into(), record_doc: r.doc.clone(), record_file: r.file.clone(),
            relation: rel.map(String::from), raw_target: raw.map(String::from), detail,
        });
    };
    for (src, raw_dst, kind) in &graph.missing_edges {
        if visited.contains_key(src) {
            push_miss(&mut missing_evidence, "unresolved_edge", &graph.records[*src], Some(kind.as_str()), Some(raw_dst.as_str()), format!("{} target '{}' does not match any indexed record", kind.as_str(), raw_dst));
        }
    }
    for (dst, raw_sb) in &graph.broken_superseded_by {
        if visited.contains_key(dst) {
            push_miss(&mut missing_evidence, "missing_superseded_by", &graph.records[*dst], Some("superseded_by"), Some(raw_sb.as_str()), format!("superseded_by '{}' does not match any indexed record", raw_sb));
        }
    }
    if root_topic.is_empty() {
        push_miss(&mut missing_evidence, "missing_topic", &graph.records[root_idx], None, None, "target record has no topic; exact topic matching skipped".into());
    }
    for &idx in &visited_list {
        let r = &graph.records[idx];
        if r.date.trim().is_empty() { push_miss(&mut missing_evidence, "missing_date", r, None, None, "record has no indexed date".into()); }
        if r.kind == "decision" {
            if r.chosen.trim().is_empty() { push_miss(&mut missing_evidence, "missing_chosen", r, None, None, "decision record has no recorded chosen option".into()); }
            if r.outcome.trim().is_empty() { push_miss(&mut missing_evidence, "missing_outcome", r, None, None, "decision record has no recorded outcome".into()); }
        }
    }
    missing_evidence.sort();
    missing_evidence.dedup();

    Ok(RelatedReport {
        target: RecordEvidence::from_indexed(&graph.records[root_idx], graph.is_superseded(root_idx)),
        explicit_connections, edges, topic_matches, ambiguities, missing_evidence, cycles,
        bounds: BoundsInfo { max_depth, max_nodes, max_topic_matches: max_topics, explicit_truncated, topic_matches_truncated },
    })
}

fn format_plain(rep: &RelatedReport) -> String {
    let t = &rep.target;
    let mut lines = vec![
        format!("Target: {} ({})", t.doc, t.file),
        format!("  title: {}", compact_inline(&t.title)),
        format!("  date: {} | kind: {} | tool: {} | topic: {} | status: {}", fmt_opt(&t.date, "(missing)"), t.kind, fmt_opt(&t.tool, "-"), fmt_opt(&t.topic, "(missing)"), t.status),
    ];
    if let Some(v) = t.verdict.as_deref().map(compact_inline).filter(|s| !s.is_empty()) { lines.push(format!("  verdict: {v}")); }
    lines.push(format!("  chosen: {}", fmt_opt(&t.chosen, "(missing)")));
    lines.push(format!("  outcome: {}", fmt_opt(&t.outcome, "(missing)")));

    lines.push(String::new());
    lines.push(format!("Explicit connections ({}):", rep.explicit_connections.len()));
    if rep.explicit_connections.is_empty() { lines.push("  (none)".into()); }
    for c in &rep.explicit_connections {
        let r = &c.record;
        lines.push(format!("  - [{} | depth {} | via {}] {} ({}) | {} | status: {} | title: {}", c.relation, c.depth, c.via_doc, r.doc, r.file, fmt_opt(&r.date, "(missing)"), r.status, compact_inline(&r.title)));
        lines.push(format!("    chosen: {} | outcome: {}", fmt_opt(&r.chosen, "(missing)"), fmt_opt(&r.outcome, "(missing)")));
    }
    if rep.bounds.explicit_truncated { lines.push(format!("  (truncated at max_depth={}, max_nodes={})", rep.bounds.max_depth, rep.bounds.max_nodes)); }

    let tree_keys: HashSet<(&str, &str, &str)> = rep.explicit_connections.iter().map(|c| match c.relation.as_str() {
        "supersedes" => (c.via_file.as_str(), c.record.file.as_str(), "supersedes"),
        "superseded_by" => (c.record.file.as_str(), c.via_file.as_str(), "supersedes"),
        "extends" => (c.via_file.as_str(), c.record.file.as_str(), "extends"),
        "extended_by" => (c.record.file.as_str(), c.via_file.as_str(), "extends"),
        other => (c.via_file.as_str(), c.record.file.as_str(), other),
    }).collect();
    let extra: Vec<&EdgeEvidence> = rep.edges.iter().filter(|e| !tree_keys.contains(&(e.from_file.as_str(), e.to_file.as_str(), e.relation.as_str()))).collect();
    if !extra.is_empty() {
        lines.push(format!("Additional explicit edges ({}):", extra.len()));
        for e in extra { lines.push(format!("  - {} --[{}]--> {}", e.from_doc, e.relation, e.to_doc)); }
    }

    lines.push(String::new());
    match t.topic.as_deref() {
        Some(topic) => {
            lines.push(format!("Topic matches (exact topic \"{}\", separate from explicit connections) ({}):", topic, rep.topic_matches.len()));
            if rep.topic_matches.is_empty() { lines.push("  (none)".into()); }
            for m in &rep.topic_matches {
                let r = &m.record;
                lines.push(format!("  - [{}] {} ({}) | {} | status: {} | title: {}", m.relation, r.doc, r.file, fmt_opt(&r.date, "(missing)"), r.status, compact_inline(&r.title)));
                lines.push(format!("    chosen: {} | outcome: {}", fmt_opt(&r.chosen, "(missing)"), fmt_opt(&r.outcome, "(missing)")));
            }
            if rep.bounds.topic_matches_truncated { lines.push(format!("  (truncated at max_topic_matches={})", rep.bounds.max_topic_matches)); }
        }
        None => {
            lines.push("Topic matches (exact, separate from explicit connections) (0):".into());
            lines.push("  (skipped: target record has no topic)".into());
        }
    }
    if !rep.ambiguities.is_empty() {
        lines.push(String::new());
        lines.push(format!("Ambiguities ({}):", rep.ambiguities.len()));
        for a in &rep.ambiguities {
            let cs = if a.candidates.is_empty() { String::new() } else { format!(" (candidates: {})", a.candidates.join(", ")) };
            lines.push(format!("  - [{}] {}: {}{}", a.kind, a.record_doc, a.detail, cs));
        }
    }
    if !rep.cycles.is_empty() {
        lines.push(String::new());
        lines.push(format!("Cycles ({}):", rep.cycles.len()));
        for c in &rep.cycles { lines.push(format!("  - {}", c.join(" -> "))); }
    }
    if !rep.missing_evidence.is_empty() {
        lines.push(String::new());
        lines.push(format!("Missing evidence ({}):", rep.missing_evidence.len()));
        for m in &rep.missing_evidence { lines.push(format!("  - [{}] {}: {}", m.kind, m.record_doc, m.detail)); }
    }
    lines.join("\n")
}

fn parse_args(args: &[String]) -> Result<(String, bool), String> {
    let (mut target, mut as_json, mut pos_only) = (None, false, false);
    for arg in args {
        if !pos_only && arg == "--" { pos_only = true; continue; }
        if !pos_only && arg == "--json" { as_json = true; continue; }
        if !pos_only && arg.starts_with('-') { return Err(format!("unknown option '{arg}'")); }
        if target.is_some() { return Err("expected a single record file or doc id".into()); }
        if arg.trim().is_empty() { return Err("record file or doc id must not be empty".into()); }
        target = Some(arg.clone());
    }
    let Some(t) = target else { return Err("usage: plug related <record-file|doc-id> [--json]".into()); };
    Ok((t, as_json))
}

pub fn run(cfg: &Config, args: &[String]) -> i32 {
    let (target, as_json) = match parse_args(args) {
        Ok(v) => v,
        Err(e) => { if e.starts_with("usage:") { eprintln!("{e}"); } else { eprintln!("related: {e}"); } return 1; }
    };
    let rep = match collect_related(cfg, &target, MAX_DEPTH, MAX_NODES, MAX_TOPIC_MATCHES) {
        Ok(r) => r,
        Err(e) => { eprintln!("related: {e}"); return 1; }
    };
    if as_json { println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_else(|_| "{}".into())); }
    else { println!("{}", format_plain(&rep)); }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CTR: AtomicUsize = AtomicUsize::new(0);

    struct Fixture { dir: PathBuf, cfg: Config }
    impl Fixture {
        fn new(tag: &str, init_db: bool) -> Self {
            let dir = std::env::temp_dir().join(format!("ep-rel-{tag}-{}-{}", std::process::id(), CTR.fetch_add(1, Ordering::SeqCst)));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let mut cfg = Config::default();
            cfg.root = dir.clone();
            cfg.shape_version = 2;
            cfg.self_rel = "self".into();
            cfg.index_rel = ".kb/state.sqlite".into();
            if init_db { let con = store::open_rw(&cfg.index_path()).unwrap(); store::init_schema(&con, true, true).unwrap(); }
            Self { dir, cfg }
        }
        fn put_rec(&self, r: &IndexedRecord, chunk_title: Option<&str>) {
            let con = store::open_rw(&self.cfg.index_path()).unwrap();
            con.execute(
                "INSERT INTO records(file,doc,kind,tool,by,situation,verdict,chosen,outcome,due,supersedes,superseded_by,topic,date,has_four,cites_record,rule_refs,quote_ok,quote_all) VALUES(?1,?2,?3,?4,'pilot',?5,?6,?7,?8,?9,?10,?11,?12,?13,1,0,'[]',0,0)",
                params![r.file, r.doc, r.kind, r.tool, r.title, r.verdict, r.chosen, r.outcome, r.due, r.supersedes, r.superseded_by, r.topic, r.date],
            ).unwrap();
            if let Some(ct) = chunk_title {
                con.execute(
                    "INSERT INTO chunks(id,doc,title,file,lstart,lend,pos,scope,tool,kind,date,series,excerpt) VALUES(?1,?2,?3,?4,1,5,'','tools',?5,?6,?7,?8,'ex')",
                    params![format!("{}#1", r.doc), r.doc, ct, r.file, r.tool, r.kind, r.date, r.topic],
                ).unwrap();
            }
        }
        fn put_edge(&self, src: &str, dst: &str, kind: &str) {
            let con = store::open_rw(&self.cfg.index_path()).unwrap();
            con.execute("INSERT INTO edges(src,dst,kind) VALUES(?1,?2,?3)", params![src, dst, kind]).unwrap();
        }
        fn db_bytes(&self) -> Vec<u8> { fs::read(self.cfg.index_path()).unwrap() }
        fn root_entries(&self) -> Vec<String> {
            let mut out: Vec<String> = fs::read_dir(&self.dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            out.sort();
            out
        }
    }
    impl Drop for Fixture { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.dir); } }

    fn mk(file: &str, doc: &str, title: &str, date: &str) -> IndexedRecord {
        IndexedRecord {
            file: file.into(), doc: doc.into(), title: title.into(), kind: "decision".into(), tool: "adr".into(),
            verdict: "use option A".into(), chosen: String::new(), outcome: String::new(), due: String::new(),
            supersedes: String::new(), superseded_by: String::new(), topic: String::new(), date: date.into(),
        }
    }

    #[test]
    fn bidirectional_navigation_topic_separation_and_distinct_fields() {
        let fx = Fixture::new("bidir", true);
        let mut r1 = mk("self/records/2026-01-01-base.md", "2026-01-01-base", "Base choice", "2026-01-01");
        r1.topic = "billing".into(); r1.chosen = "option A".into(); r1.outcome = "it was right".into(); r1.superseded_by = "self/records/2026-02-01-rev.md".into();
        let mut r2 = mk("self/records/2026-02-01-rev.md", "2026-02-01-rev", "Revised choice", "2026-02-01");
        r2.topic = "billing".into(); r2.supersedes = "2026-01-01-base".into(); r2.chosen = "option B".into();
        let mut r3 = mk("self/records/2026-03-01-ext.md", "2026-03-01-ext", "", "2026-03-01");
        r3.kind = "note".into(); r3.topic = "billing".into();
        let mut r4 = mk("self/records/2026-02-15-peer.md", "2026-02-15-peer", "Peer billing", "2026-02-15");
        r4.topic = "billing".into(); r4.chosen = "agree".into(); r4.outcome = "unclear".into();
        let mut r5 = mk("self/records/2026-02-20-other.md", "2026-02-20-other", "Other topic", "2026-02-20");
        r5.topic = "billing-v2".into();
        for (r, ct) in [(&r1, Some("Base choice")), (&r2, Some("Revised choice")), (&r3, Some("Note chunk title")), (&r4, None), (&r5, None)] { fx.put_rec(r, ct); }
        fx.put_edge(&r2.file, "2026-01-01-base", "supersedes");
        fx.put_edge(&r3.file, "records/2026-02-01-rev.md", "extends");

        let (before_db, before_root) = (fx.db_bytes(), fx.root_entries());
        assert_eq!(run(&fx.cfg, &["--json".into(), "2026-01-01-base".into()]), 0);
        assert_eq!(run(&fx.cfg, &[fx.dir.join(&r1.file).to_string_lossy().into_owned()]), 0);
        assert_eq!(fx.db_bytes(), before_db);
        assert_eq!(fx.root_entries(), before_root);

        let rep = collect_related(&fx.cfg, "2026-01-01-base", 6, 48, 32).unwrap();
        assert_eq!((rep.target.status.as_str(), rep.target.chosen.as_deref(), rep.target.outcome.as_deref()), ("superseded", Some("option A"), Some("it was right")));
        assert_eq!(rep.explicit_connections.len(), 2);
        assert_eq!((rep.explicit_connections[0].record.doc.as_str(), rep.explicit_connections[0].relation.as_str(), rep.explicit_connections[0].depth, rep.explicit_connections[0].record.status.as_str()), ("2026-02-01-rev", "superseded_by", 1, "active"));
        assert_eq!((rep.explicit_connections[0].record.chosen.as_deref(), rep.explicit_connections[0].record.outcome.as_deref()), (Some("option B"), None));
        assert_eq!((rep.explicit_connections[1].record.doc.as_str(), rep.explicit_connections[1].relation.as_str(), rep.explicit_connections[1].record.title.as_str()), ("2026-03-01-ext", "extended_by", "Note chunk title"));
        assert_eq!(rep.topic_matches.len(), 1);
        assert_eq!((rep.topic_matches[0].record.doc.as_str(), rep.topic_matches[0].relation.as_str()), ("2026-02-15-peer", "same_topic"));
        assert!(rep.missing_evidence.iter().any(|m| m.kind == "missing_outcome" && m.record_doc == "2026-02-01-rev"));
        assert!(!rep.missing_evidence.iter().any(|m| m.kind == "missing_chosen" && m.record_doc == "2026-02-01-rev"));

        let mid = collect_related(&fx.cfg, "records/2026-02-01-rev.md", 6, 48, 32).unwrap();
        assert_eq!(mid.explicit_connections.iter().map(|c| (c.record.doc.as_str(), c.relation.as_str())).collect::<Vec<_>>(), vec![("2026-01-01-base", "supersedes"), ("2026-03-01-ext", "extended_by")]);
        let rev = collect_related(&fx.cfg, &r3.file, 6, 48, 32).unwrap();
        assert_eq!(rev.explicit_connections.iter().map(|c| (c.record.doc.as_str(), c.relation.as_str(), c.depth)).collect::<Vec<_>>(), vec![("2026-02-01-rev", "extends", 1), ("2026-01-01-base", "supersedes", 2)]);

        let plain = format_plain(&rep);
        assert!(plain.contains("Explicit connections (2):") && plain.contains("Topic matches (exact topic \"billing\", separate from explicit connections) (1):") && plain.contains("chosen: option B | outcome: (missing)"));
        let jv = serde_json::to_value(&rep).unwrap();
        assert_eq!(jv["explicit_connections"][0]["chosen"], "option B");
        assert!(jv["explicit_connections"][0]["outcome"].is_null());
    }

    #[test]
    fn cycle_safety_dag_diamond_and_bounds() {
        let fx = Fixture::new("cyc", true);
        let mut a = mk("self/records/2026-01-01-a.md", "2026-01-01-a", "A", "2026-01-01");
        a.supersedes = "2026-01-02-b".into(); a.superseded_by = "self/records/2026-01-02-b.md".into();
        let mut b = mk("self/records/2026-01-02-b.md", "2026-01-02-b", "B", "2026-01-02");
        b.supersedes = "2026-01-01-a".into(); b.superseded_by = "self/records/2026-01-01-a.md".into();
        let c = mk("self/records/2026-01-03-c.md", "2026-01-03-c", "Self", "2026-01-03");
        let (d0, d1, d2) = (mk("self/records/2026-03-01-d0.md", "2026-03-01-d0", "D0", "2026-03-01"), mk("self/records/2026-03-02-d1.md", "2026-03-02-d1", "D1", "2026-03-02"), mk("self/records/2026-03-03-d2.md", "2026-03-03-d2", "D2", "2026-03-03"));
        for r in [&a, &b, &c, &d0, &d1, &d2] { fx.put_rec(r, None); }
        fx.put_edge(&a.file, "2026-01-02-b", "supersedes");
        fx.put_edge(&b.file, "2026-01-01-a", "supersedes");
        fx.put_edge(&c.file, "2026-01-03-c", "extends");
        fx.put_edge(&d1.file, &d0.doc, "supersedes");
        fx.put_edge(&d2.file, &d0.doc, "extends");
        fx.put_edge(&d2.file, &d1.doc, "extends");

        let cyc = collect_related(&fx.cfg, &a.doc, 6, 48, 32).unwrap();
        assert_eq!((cyc.target.status.as_str(), cyc.explicit_connections.len()), ("superseded", 1));
        assert_eq!(cyc.cycles, vec![vec![a.file.clone(), b.file.clone(), a.file.clone()]]);
        let sl = collect_related(&fx.cfg, &c.doc, 6, 48, 32).unwrap();
        assert!(sl.explicit_connections.is_empty() && sl.cycles == vec![vec![c.file.clone(), c.file.clone()]]);
        let dia = collect_related(&fx.cfg, &d0.doc, 6, 48, 32).unwrap();
        assert!(dia.cycles.is_empty() && dia.edges.len() == 3 && format_plain(&dia).contains("Additional explicit edges (1):"));

        for i in 0..5 {
            let mut r = mk(&format!("self/records/2026-02-0{}-n{i}.md", i + 1), &format!("2026-02-0{}-n{i}", i + 1), &format!("N{i}"), &format!("2026-02-0{}", i + 1));
            r.topic = "shared".into();
            fx.put_rec(&r, None);
            if i > 0 { fx.put_edge(&r.file, &format!("2026-02-0{}-n{}", i, i - 1), "extends"); }
        }
        let bnd = collect_related(&fx.cfg, "2026-02-01-n0", 2, 48, 1).unwrap();
        assert!(bnd.explicit_connections.len() == 2 && bnd.bounds.explicit_truncated && bnd.topic_matches.len() == 1 && bnd.bounds.topic_matches_truncated);
        let nbnd = collect_related(&fx.cfg, "2026-02-01-n0", 6, 2, 32).unwrap();
        assert!(nbnd.explicit_connections.len() == 1 && nbnd.bounds.explicit_truncated);
    }

    #[test]
    fn rejects_invalid_targets_and_surfaces_ambiguity_and_missing_evidence() {
        let fx = Fixture::new("issues", true);
        let d1 = mk("self/records/2026-01-01-dup.md", "2026-01-01-dup", "Dup1", "2026-01-01");
        let d2 = mk("alt/records/2026-01-01-dup.md", "2026-01-01-dup", "Dup2", "2026-01-01");
        let mut newer = mk("self/records/2026-02-01-newer.md", "2026-02-01-newer", "Newer", "");
        newer.supersedes = "2026-01-01-dup".into();
        let base = mk("self/records/2026-01-10-base.md", "2026-01-10-base", "Base", "2026-01-10");
        let mut s1 = mk("self/records/2026-02-10-s1.md", "2026-02-10-s1", "S1", "2026-02-10");
        s1.supersedes = "2026-01-10-base".into();
        let mut s2 = mk("self/records/2026-02-11-s2.md", "2026-02-11-s2", "S2", "2026-02-11");
        s2.supersedes = "2026-01-10-base".into();
        for r in [&d1, &d2, &newer, &base, &s1, &s2] { fx.put_rec(r, None); }
        fx.put_edge(&newer.file, "2026-01-01-dup", "supersedes");
        fx.put_edge(&newer.file, "2026-01-01-ghost", "extends");
        fx.put_edge(&s1.file, "2026-01-10-base", "supersedes");
        fx.put_edge(&s2.file, "2026-01-10-base", "supersedes");

        let bad_cases: [&[&str]; 7] = [
            &[], &["missing"], &["wrong/2026-01-10-base.md"], &["2026-01-01-dup"],
            &["2026-01-01-dup.md"], &["--bad", "2026-01-10-base"], &["2026-01-10-base", "extra"],
        ];
        for bad in bad_cases {
            let args: Vec<String> = bad.iter().map(|s| (*s).into()).collect();
            assert_eq!(run(&fx.cfg, &args), 1);
        }
        assert_eq!(run(&fx.cfg, &["self/records/2026-01-01-dup.md".into(), "--json".into()]), 0);

        let nr = collect_related(&fx.cfg, "2026-02-01-newer", 6, 48, 32).unwrap();
        assert!(nr.ambiguities.iter().any(|a| a.kind == "ambiguous_edge" && a.candidates.len() == 2));
        assert!(nr.missing_evidence.iter().any(|m| m.kind == "unresolved_edge" && m.raw_target.as_deref() == Some("2026-01-01-ghost")));
        assert!(nr.missing_evidence.iter().any(|m| m.kind == "missing_date" && m.record_doc == "2026-02-01-newer"));
        assert!(nr.missing_evidence.iter().any(|m| m.kind == "missing_topic" && m.record_doc == "2026-02-01-newer"));

        let dr = collect_related(&fx.cfg, "self/records/2026-01-01-dup.md", 6, 48, 32).unwrap();
        assert!(dr.ambiguities.iter().any(|a| a.kind == "ambiguous_incoming_edge" && a.record_doc == "2026-02-01-newer"));

        let br = collect_related(&fx.cfg, "2026-01-10-base", 6, 48, 32).unwrap();
        assert_eq!((br.target.status.as_str(), br.explicit_connections.len()), ("superseded", 2));
        assert!(br.ambiguities.iter().any(|a| a.kind == "multiple_superseders" && a.candidates.len() == 2));

        let no_db = Fixture::new("missing-db", false);
        assert_eq!(run(&no_db.cfg, &["anything".into()]), 1);
        assert!(!no_db.cfg.index_path().exists());
    }
}
