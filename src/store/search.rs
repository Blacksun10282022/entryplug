use crate::config::Config;
use crate::domain::tokenize;
use crate::store::{self, telemetry};
use rusqlite::{params_from_iter, types::Value as SqlVal, Connection};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

mod encoder;
pub mod vectors;

pub const SCOPES: [&str; 8] = ["tools","corpus","books","logs","tools,logs","memory","proposals","all"];
pub const BAD_SCOPE: &str = "unknown scope, expected tools, corpus, books, logs, tools,logs, memory, proposals or all";

#[derive(Debug, Clone)]
pub struct SearchOpts { pub queries: Vec<String>, pub scope: String, pub tool: Option<String>, pub kind: Option<String>, pub date_from: Option<String>, pub date_to: Option<String>, pub series: Option<String>, pub history: bool, pub view: String, pub k: usize, pub per_doc: usize, pub check_stale: bool, pub record_telemetry: bool, pub mode: String }
impl Default for SearchOpts { fn default() -> Self { Self { queries: Vec::new(), scope: "tools".into(), tool: None, kind: None, date_from: None, date_to: None, series: None, history: false, view: "compact".into(), k: 8, per_doc: 2, check_stale: true, record_telemetry: false, mode: "lexical".into() } } }
#[derive(Debug, Clone, Serialize)]
pub struct SearchRow { pub id: String, pub doc: String, pub title: String, pub file: String, pub lstart: i64, pub lend: i64, pub pos: String, pub scope: String, pub tool: String, pub kind: String, pub date: String, pub series: String, pub excerpt: String, pub verdict: String, pub chosen: String, pub outcome: String, pub supersedes: String, pub extends: String, pub superseded_by: String, #[serde(skip_serializing_if="Option::is_none")] pub record_status: Option<&'static str> }
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub rows: Vec<SearchRow>, pub total: usize, pub stale: Option<String>, pub view: String, pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub semantic_limits: Option<&'static str>,
}

fn load_aliases(con: &Connection) -> HashMap<String, Vec<String>> { con.query_row("SELECT value FROM meta WHERE key='aliases'", [], |r| r.get::<_, String>(0)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() }

// Check freshness and revocations in one walk. The index is never mutated during search.
pub(crate) fn source_state(cfg: &Config, con: &Connection) -> rusqlite::Result<(HashSet<String>,Option<String>)> {
    projection_state(cfg, con, store::index::walk_indexable(cfg))
}

fn projection_state(cfg: &Config, con: &Connection, files: Vec<crate::config::WalkFile>) -> rusqlite::Result<(HashSet<String>,Option<String>)> {
    let mut live: HashMap<_,_> = files.into_iter().map(|f| (f.rel.clone(), f)).collect();
    let mut stmt = con.prepare("SELECT file,mtime_ns,size,sha1 FROM files WHERE area!='archive'")?;
    let mut rows = stmt.query([])?;
    let mut hidden = HashSet::new();
    while let Some(row) = rows.next()? {
        let file: String = row.get(0)?;
        let info: (i64,i64) = (row.get(1)?,row.get(2)?);
        if let Some(source) = live.remove(&file) {
            // A proposal's target can be excluded independently of the proposal path.
            if source.area=="proposal" && !cfg.exclude_res.is_empty() {
                use crate::domain::shapes::{fm_str,split_frontmatter};
                let target=std::fs::read_to_string(&source.path).ok()
                    .and_then(|s|split_frontmatter(&s).0).map(|fm|fm_str(&fm,"target"));
                if target.is_none_or(|p|cfg.is_excluded(&p)) {hidden.insert(file);continue;}
            }
            if (source.mtime_ns,source.size)==info { continue; }
            let digest: String = row.get(3)?;
            if std::fs::read(&source.path).is_ok_and(|b| crate::util::sha1_hex(&b)==digest) { continue; }
        }
        hidden.insert(file);
    }
    let changes = hidden.len() + live.len();
    let stale = if !store::is_v2_schema(con) { Some("older schema (needs rebuild)".into()) }
        else { (changes>0).then(||format!("{changes} file(s) changed/removed since last index")) };
    Ok((hidden,stale))
}

struct Visibility<'a> {
    cfg: &'a Config, hidden: HashSet<String>, archive: Option<Connection>,
    archive_stale: std::cell::Cell<bool>,
    spills: std::cell::RefCell<HashMap<String,bool>>,
}
impl<'a> Visibility<'a> {
    fn new(cfg: &'a Config, hidden: HashSet<String>, scope: &str) -> Self {
        let archive = if matches!(scope,"logs"|"all"|"tools,logs") {
            cfg.readable_archive().ok().and_then(|p| store::open_ro(&p).ok())
                .filter(|db| db.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").is_ok())
        } else { None };
        Self { cfg, hidden, archive, archive_stale: std::cell::Cell::new(false), spills:Default::default() }
    }
    fn allows(&self, file: &str) -> bool {
        (self.hidden.is_empty() || !self.hidden.contains(file)) &&
            (self.cfg.exclude_res.is_empty() || !self.cfg.is_excluded(file))
    }
    // Do this only for competitive candidates, before taking a slot. An archive deletion,
    // role change or redaction must take effect even before a subsequent index refresh.
    fn current(&self, file: &str, digest: &str, pos: &str) -> bool {
        if file.starts_with("logs/") && pos.starts_with("logs/粘贴/") {
            if let Some(&ok) = self.spills.borrow().get(pos) { return ok; }
            let ok = self.spill_current(pos);
            if !ok { self.archive_stale.set(true); }
            self.spills.borrow_mut().insert(pos.into(),ok);
            return ok;
        }
        let Some(id) = file.strip_prefix("archive-v3/").and_then(|s|s.strip_suffix(".md")) else { return true; };
        let ok = self.archive.as_ref().and_then(|db| {
            let mut st = db.prepare_cached("SELECT at||' · '||pilot||' · '||role||' · '||kind||' ['||status||']'||char(10)||body
                FROM messages WHERE id=? AND role IN ('user','assistant') AND kind NOT IN ('progress','quote','automation') AND body<>''").ok()?;
            st.query_row([id], |r| r.get::<_,String>(0)).ok()
        }).is_some_and(|text| crate::util::sha1_hex(text.as_bytes())==digest);
        if !ok { self.archive_stale.set(true); }
        ok
    }
    fn spill_current(&self, pos: &str) -> bool {
        use std::io::Read;
        if self.cfg.plug_off() || self.cfg.is_excluded(pos) { return false; }
        let Some(hash) = pos.strip_prefix("logs/粘贴/").and_then(|s|s.strip_suffix(".txt")) else { return false; };
        if hash.len()!=12 || !hash.bytes().all(|b|b.is_ascii_hexdigit()) { return false; }
        let Some(root) = self.cfg.logs_dir() else { return false; };
        let dir = root.join("粘贴");
        let path = dir.join(format!("{hash}.txt"));
        if self.cfg.is_excluded(&self.cfg.rel(&path)) || dir.is_symlink() || path.is_symlink() || !path.is_file() { return false; }
        let Ok(file) = std::fs::File::open(path) else { return false; };
        let mut body=String::new();
        const LIMIT: u64 = 64*1024*1024;
        if file.take(LIMIT+1).read_to_string(&mut body).is_err() || body.len() as u64 > LIMIT { return false; }
        crate::util::sha256_hex(body.as_bytes()).starts_with(hash) ||
            (body.contains("\r\n") && crate::util::sha256_hex(body.replace("\r\n","\n").as_bytes()).starts_with(hash))
    }
}

fn filters(sql: &mut String, vals: &mut Vec<SqlVal>, opts: &SearchOpts, is_books: bool) {
    if !is_books {
        if opts.scope == "memory" { sql.push_str(" AND (c.kind = 'memory' OR c.kind LIKE 'memory:%')"); }
        else if opts.scope == "tools,logs" { sql.push_str(" AND c.scope IN ('tools','logs')"); }
        else if opts.scope != "all" { sql.push_str(" AND c.scope = ?"); vals.push(SqlVal::Text(opts.scope.clone())); }
        if !opts.history { sql.push_str(" AND (r.superseded_by IS NULL OR r.superseded_by = '') AND c.kind NOT IN ('memory:retired','memory:archived','memory:candidate','memory:pending','log:legacy','log:duplicate')"); }
    }
    for (col, val) in [("c.tool = ?", &opts.tool), ("c.kind = ?", &opts.kind), ("c.date >= ?", &opts.date_from), ("c.date != '' AND c.date <= ?", &opts.date_to)] {
        if let Some(v) = val.as_deref().filter(|s| !s.is_empty()) { sql.push_str(" AND "); sql.push_str(col); vals.push(SqlVal::Text(v.into())); }
    }
    if let Some(s) = opts.series.as_deref().filter(|s| !s.is_empty()) { sql.push_str(" AND c.series LIKE ?"); vals.push(SqlVal::Text(format!("%{}%", s))); }
}

const COLUMNS: &str = "SELECT c.id, c.doc, c.title, c.file, c.lstart, c.lend, c.pos, c.scope, c.tool, c.kind, c.date, c.series, c.excerpt";
const DECISION: &str = ", COALESCE(r.verdict,''), COALESCE(r.outcome,''), COALESCE(r.supersedes,''), COALESCE(r.chosen,'')";
// Append a named column so the original decision and archive digest offsets stay stable.
// A direct scalar edge cannot multiply hits or import text from another record.
const EXTENSION: &str = "COALESCE((SELECT e.dst FROM edges e WHERE e.src=r.file AND e.kind='extends' ORDER BY e.rowid LIMIT 1),'') AS direct_extension, COALESCE(r.superseded_by,'') AS replaced_by";
fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SearchRow> {
    Ok(SearchRow {
        id: r.get(0)?, doc: r.get(1)?, title: r.get(2)?, file: r.get(3)?, lstart: r.get(4)?, lend: r.get(5)?,
        pos: r.get(6)?, scope: r.get(7)?, tool: r.get(8)?, kind: r.get(9)?, date: r.get(10)?, series: r.get(11)?,
        excerpt: r.get(12)?, verdict: r.get(13)?, outcome: r.get(14)?, supersedes: r.get(15)?, chosen: r.get(16)?,
        extends: r.get("direct_extension")?, superseded_by: r.get("replaced_by")?, record_status: None,
    })
}

fn run_single_db(access: &Visibility, con: &Connection, fts_expr: &str, opts: &SearchOpts, is_books: bool, limit: usize) -> Result<Vec<SearchRow>, String> {
    let mut sql = if is_books {
        format!("{COLUMNS}, '', '', '', '', '', '' AS direct_extension, '' AS replaced_by FROM fts JOIN chunks c ON c.rowid = fts.rowid WHERE fts MATCH ?")
    } else {
        format!("{COLUMNS}{DECISION}, CASE WHEN c.file LIKE 'archive-v3/%' THEN (SELECT sha1 FROM files WHERE file=c.file) ELSE '' END, {EXTENSION} FROM fts JOIN chunks c ON c.rowid = fts.rowid LEFT JOIN records r ON r.file = c.file WHERE fts MATCH ?")
    };
    let mut vals: Vec<SqlVal> = vec![SqlVal::Text(fts_expr.into())];
    filters(&mut sql, &mut vals, opts, is_books);
    if is_books || opts.scope == "corpus" { sql.push_str(" ORDER BY bm25(fts, 20.0, 1.0) LIMIT ?"); }
    else { sql.push_str(" ORDER BY bm25(fts, 20.0, 1.0) * (CASE WHEN c.scope='tools' AND c.kind IN ('memory:verified','memory:caution','rules','manual') THEN 1.35 WHEN c.scope='tools' AND (c.kind='memory' OR c.kind LIKE 'memory:%') THEN 1.20 ELSE 1.0 END) * (CASE WHEN c.scope IN ('tools','logs') AND c.date >= date('now','-30 days') THEN 1.10 WHEN c.scope IN ('tools','logs') AND c.date >= date('now','-90 days') THEN 1.04 ELSE 1.0 END) LIMIT ?"); }
    // A revoked native row, detached book or missing legacy spill must not spend
    // one of the available slots. Stream as far as the first N permitted matches.
    let post_filter = is_books || matches!(opts.scope.as_str(),"all"|"logs"|"tools,logs")
        || !access.hidden.is_empty() || !access.cfg.exclude_res.is_empty();
    vals.push(SqlVal::Integer(if post_filter { -1 } else { limit as i64 }));

    let mut st = con.prepare(&sql).map_err(|e| format!("search prepare: {}", e))?;
    let mut hits=Vec::new();
    let rows=st.query_map(params_from_iter(vals), |r| Ok((read_row(r)?, r.get::<_,String>(17)?))).map_err(|e|format!("search query: {e}"))?;
    for item in rows {
        let (r,digest)=item.map_err(|e|format!("search row: {e}"))?;
        if access.allows(&r.file) && (is_books || access.current(&r.file,&digest,&r.pos)) {hits.push(r);}
        if hits.len()>=limit {break;}
    }
    Ok(hits)
}

pub fn search(cfg: &Config, opts: &SearchOpts) -> Result<SearchResult, String> {
    if cfg.plug_off(){return Err("plug is out; local retrieval is disabled".into());}
    let t0 = Instant::now();
    if !cfg.shape_ok() { return Err(format!("unknown shape_version {} — refusing to run", cfg.shape_version)); }
    if !SCOPES.contains(&opts.scope.as_str()) { return Err(BAD_SCOPE.into()); }
    if opts.queries.is_empty() {return Err("query must not be empty".into());}
    if !matches!(opts.mode.as_str(), "lexical" | "vector" | "hybrid") { return Err("mode must be lexical, vector or hybrid".into()); }
    if opts.queries.len() > 32 || opts.queries.iter().any(|q| q.len() > 8192) { return Err("search supports up to 32 queries, each up to 8192 bytes".into()); }
    let (k, per_doc) = (opts.k.clamp(1, 60), opts.per_doc.clamp(1, 5));
    let lim = (k * 25).max(200);
    let state_con = (opts.scope != "books").then(|| store::open_ro(&cfg.index_path())).transpose()?;
    let books_con = if opts.scope=="books" || (opts.scope=="all" && cfg.books_index_path().is_file()) {
        Some(store::open_ro(&cfg.books_index_path())?)
    } else {None};
    // --no-stale suppresses diagnostics only. Take one stable projection snapshot per DB.
    for con in state_con.iter().chain(&books_con) {
        con.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").map_err(|_|"cannot open search snapshot")?;
    }
    let (hidden,mut stale)=match &state_con {
        Some(con)=>source_state(cfg,con).map_err(|_|"cannot check current source permissions")?,
        None=>Default::default(),
    };
    let (book_hidden,book_warning)=match &books_con {
        Some(con)=>projection_state(cfg,con,crate::config::walk_books(cfg)).map_err(|_|"cannot check current book permissions")?,
        None if opts.scope=="all" && !cfg.books.is_empty()=>(HashSet::new(),Some("index missing".into())),
        None=>Default::default(),
    };
    if let Some(reason)=book_warning {
        stale=Some(format!("{}books: {reason}",stale.map(|s|format!("{s}, ")).unwrap_or_default()));
    }
    let access=Visibility::new(cfg,hidden,&opts.scope);
    let books_access=Visibility::new(cfg,book_hidden,"books");
    let aliases = state_con.as_ref().map(load_aliases).unwrap_or_else(|| store::open_ro(&cfg.index_path()).ok().map(|c| load_aliases(&c)).unwrap_or_default());

    let mut fallback = None;
    let mut dense = Vec::new();
    if opts.mode != "lexical" {
        let result=match opts.scope.as_str() {
            "proposals"=>Err("proposals are lexical only"),
            _=>state_con.as_ref().ok_or("books are lexical only").and_then(|c|vectors::retrieve(&access,c,opts,lim)),
        };
        match result {
            Ok(rows) => dense = rows,
            Err(reason) => fallback = Some(reason.to_owned()),
        }
    }
    let mode = if fallback.is_some() { "lexical" } else { &opts.mode };
    let mut lists = Vec::new();
    for (i, raw_q) in opts.queries.iter().enumerate() {
        if mode == "vector" { lists.push(std::mem::take(&mut dense[i])); continue; }
        let mut hits = Vec::new();
        if let (Some(p_expr), fb) = tokenize::build_fts_queries(raw_q, &aliases) {
            // FTS5 requires explicit AND next to parenthesized alias groups.
            let p_expr = p_expr.replace("\" (", "\" AND (").replace(") \"", ") AND \"").replace(") (", ") AND (");
            for (con_opt, is_b) in [(&state_con, false), (&books_con, true)] {
                if let Some(con) = con_opt {
                    let visibility=if is_b {&books_access} else {&access};
                    let mut r = run_single_db(visibility, con, &p_expr, opts, is_b, lim)?;
                    if r.len() < k { if let Some(f) = &fb { r.extend(run_single_db(visibility, con, f, opts, is_b, lim)?); } }
                    hits.extend(r);
                }
            }
        }
        if mode == "hybrid" { hits = vectors::fuse(raw_q, hits, std::mem::take(&mut dense[i])); }
        lists.push(hits);
    }

    let (mut seen, mut doc_cnt, mut total, mut merged, mut curs) = (HashSet::new(), HashMap::<String, usize>::new(), 0, Vec::new(), vec![0; lists.len()]);
    loop {
        let mut moved = false;
        for (qi, list) in lists.iter().enumerate() {
            while curs[qi] < list.len() {
                let row = &list[curs[qi]]; curs[qi] += 1; moved = true;
                if !seen.insert(format!("{}:{}", row.file, row.id)) { continue; }
                total += 1;
                if merged.len() < k {
                    let c = doc_cnt.entry(row.doc.clone()).or_insert(0);
                    if *c < per_doc { *c += 1; merged.push(row.clone()); break; }
                }
            }
        }
        if !moved { break; }
    }
    // A historical row is evidence of its own time. A stale or revoked
    // successor can invalidate a recommendation, never authorize a path leak.
    for r in merged.iter_mut().filter(|r|!r.superseded_by.is_empty()) {
        let path=&r.superseded_by;
        let verified=access.allows(path) && store::index::plain_path(&cfg.root,path) && state_con.as_ref().is_some_and(|con| {
            let hash=con.query_row("SELECT sha1 FROM files WHERE area='record' AND file=?",[path],|r|r.get::<_,String>(0));
            hash.is_ok_and(|sha|std::fs::read(cfg.root.join(path)).is_ok_and(|b|crate::util::sha1_hex(&b)==sha))
        });
        if !verified { r.superseded_by.clear(); }
        r.record_status=Some(if verified {"superseded"}else{"unverified"});
    }
    if opts.record_telemetry && cfg.kb_dir().is_dir() {
        let scope = opts.scope.as_str();
        let (ms, qd) = (t0.elapsed().as_secs_f64() * 1000.0, format!("scope={scope} mode={mode}"));
        telemetry::log_span(cfg, "search_call", &qd, "", "", None, Some(scope), Some(ms), Some(total));
        if total == 0 { telemetry::log_span(cfg, "zero_hit", &qd, "", "", None, Some(scope), Some(ms), Some(0)); }
    }
    if access.archive_stale.get() && stale.is_none() { stale = Some("archive changed or unavailable".into()); }
    if !opts.check_stale {stale=None;}
    let semantic_limits=(mode!="lexical" && opts.scope=="all").then_some("books, proposals and facts are lexical only");
    Ok(SearchResult { rows: merged, total, stale, view: opts.view.clone(), mode: mode.into(), fallback, semantic_limits })
}

fn append_pointers(line: &mut String, r: &SearchRow) {
    if r.record_status==Some("unverified") { line.push_str(" | supersession unverified (refresh the index)"); }
    for (label, target) in [("supersedes", r.supersedes.trim()), ("extends", r.extends.trim()), ("superseded_by", r.superseded_by.trim())] {
        if !target.is_empty() { line.push_str(&format!(" | {label}: {target}")); }
    }
}

pub fn format_rows(res: &SearchResult) -> String {
    let mut lines = Vec::new();
    if let Some(reason) = &res.fallback { lines.push(format!("WARNING using lexical search ({reason})")); }
    if let Some(s) = res.semantic_limits {lines.push(format!("Semantic coverage limited ({s})"));}
    if let Some(s) = &res.stale { lines.push(format!("WARNING index stale ({}) — run plug index then search again", s)); }
    if res.view == "spine" {
        let mut sorted = res.rows.clone();
        sorted.sort_by(|a, b| a.date.cmp(&b.date).then(a.file.cmp(&b.file)));
        let mut seen = HashSet::new();
        for r in sorted {
            if !seen.insert(r.doc.clone()) { continue; }
            let core: String = (if !r.verdict.is_empty() { &r.verdict } else { &r.excerpt }).chars().take(68).collect();
            let mut tail = String::new();
            if !r.chosen.is_empty() { tail.push_str(&format!(" | chosen: {}", r.chosen.chars().take(64).collect::<String>())); }
            if !r.outcome.is_empty() { tail.push_str(&format!(" | outcome: {}", r.outcome.chars().take(32).collect::<String>())); }
            append_pointers(&mut tail, &r);
            lines.push(format!("{} | {} [{}] | {}{}", if r.date.is_empty() { "----------" } else { &r.date }, r.file, r.tool, core, tail));
        }
        lines.push(format!("spine showing {}/{}", res.rows.len(), res.total));
        return lines.join("\n");
    }
    for r in &res.rows {
        let pos = if r.pos.is_empty() { String::new() } else { format!(" [{}]", r.pos) };
        let mut line = format!("{} · {} · {}#L{}-L{}{} · {} · {}", r.id, if r.title.is_empty() { &r.doc } else { &r.title }, r.file, r.lstart, r.lend, pos, r.kind, r.excerpt);
        if !r.chosen.is_empty() { line.push_str(&format!(" | chosen: {}", r.chosen.chars().take(96).collect::<String>())); }
        append_pointers(&mut line, r);
        lines.push(line);
    }
    lines.push(format!("showing {}/{}", res.rows.len(), res.total));
    lines.join("\n")
}
