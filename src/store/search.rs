use crate::{config::Config, domain::tokenize, store::{self, telemetry}};
use rusqlite::{params_from_iter, types::Value as SqlVal, Connection};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

mod evidence;
mod encoder;
pub mod vectors;

pub const SCOPES: [&str; 8] = ["tools","corpus","books","logs","tools,logs","memory","proposals","all"];
pub const BAD_SCOPE: &str = "unknown scope, expected tools, corpus, books, logs, tools,logs, memory, proposals or all";

#[derive(Debug, Clone)]
pub struct SearchOpts { pub queries: Vec<String>, pub scope: String, pub tool: Option<String>, pub kind: Option<String>, pub date_from: Option<String>, pub date_to: Option<String>, pub series: Option<String>, pub history: bool, pub view: String, pub k: usize, pub per_doc: usize, pub check_stale: bool, pub record_telemetry: bool, pub mode: String }
impl Default for SearchOpts { fn default() -> Self { Self { queries: Vec::new(), scope: "tools".into(), tool: None, kind: None, date_from: None, date_to: None, series: None, history: false, view: "compact".into(), k: 8, per_doc: 2, check_stale: true, record_telemetry: false, mode: "lexical".into() } } }
#[derive(Debug, Clone, Serialize)]
pub struct SearchRow { pub id: String, pub doc: String, pub title: String, pub file: String, pub lstart: i64, pub lend: i64, pub pos: String, pub scope: String, pub tool: String, pub kind: String, pub date: String, pub series: String, pub excerpt: String, pub verdict: String, pub chosen: String, pub outcome: String, pub supersedes: String, pub extends: String, pub superseded_by: String, #[serde(skip_serializing_if="Option::is_none")] pub record_status: Option<&'static str>, #[serde(skip_serializing_if="Option::is_none")] pub preview: Option<evidence::Preview>, #[serde(skip_serializing_if="Option::is_none")] pub document_end: Option<evidence::Preview>, #[serde(skip_serializing_if="Vec::is_empty")] pub amendments: Vec<evidence::Preview> }
impl SearchRow {
    // A short name identifies a section for display, not an ordinary file.
    // Keep author-defined IDs across volumes and separate messages within a log.
    fn group(&self) -> (&str, Option<&str>) {
        let ordinary = matches!(self.scope.as_str(), "tools" | "proposals");
        (&self.doc, ordinary.then_some(self.file.as_str()))
    }
}
#[derive(Debug, Clone, Serialize)]
pub struct SearchResult {
    pub rows: Vec<SearchRow>, pub total: usize, pub stale: Option<String>, pub view: String, pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub next_view: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")] pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub semantic_limits: Option<&'static str>,
}

fn load_aliases(con: &Connection) -> HashMap<String, Vec<String>> { con.query_row("SELECT value FROM meta WHERE key='aliases'", [], |r| r.get::<_, String>(0)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default() }

// A search reports freshness for its own scope. Global status calls this with "all".
// Admit only sources confirmed by this request's walk. Skipping a directory must
// never make its indexed rows implicitly eligible, even if a document forged its kind.
pub(crate) fn source_state(cfg: &Config, con: &Connection, scope:&str) -> rusqlite::Result<(HashSet<String>,Option<String>)> {
    projection_state(con, store::index::scoped_files(cfg,scope),scope)
}

fn projection_state(con: &Connection, files: Vec<crate::config::WalkFile>,scope:&str) -> rusqlite::Result<(HashSet<String>,Option<String>)> {
    let old_records=files.iter().any(|f|f.area=="record") && !con.query_row(
        "SELECT EXISTS(SELECT 1 FROM meta WHERE key='projection_policy' AND value LIKE '2:%')",[],|r|r.get::<_,bool>(0))?;
    let mut live: HashMap<_,_> = files.into_iter().map(|f| (f.rel.clone(), f)).collect();
    let area=match scope {
        "memory"=>"area='memory'", "logs"=>"area='log'", "proposals"=>"area='proposal'", "corpus"=>"area='corpus'",
        "tools"=>"area NOT IN ('log','proposal','corpus')", "tools,logs"=>"area NOT IN ('proposal','corpus')", _=>"1",
    };
    let mut stmt = con.prepare(&format!("SELECT file,mtime_ns,size,sha1,sub FROM files WHERE area!='archive' AND {area}"))?;
    let mut rows = stmt.query([])?;
    let (mut visible,mut changes) = (HashSet::new(),0);
    while let Some(row) = rows.next()? {
        let file: String = row.get(0)?;
        let info: (i64,i64) = (row.get(1)?,row.get(2)?);
        if let Some(source) = live.remove(&file) {
            if old_records && source.area=="record" {changes+=1;continue;}
            if source.area=="log" && row.get::<_,String>(4)?.trim_end_matches('?')!=source.sub {changes+=1;continue;}
            if (source.mtime_ns,source.size)==info { visible.insert(file);continue; }
            let digest: String = row.get(3)?;
            if std::fs::read(&source.path).is_ok_and(|b| crate::util::sha1_hex(&b)==digest) {visible.insert(file);continue; }
        }
        changes+=1;
    }
    changes+=live.len();
    let stale = if !store::is_v2_schema(con) { Some("older schema (needs rebuild)".into()) }
        else { (changes>0).then(||format!("{changes} file(s) changed/removed since last index")) };
    Ok((visible,stale))
}

struct Visibility<'a> {
    history:bool, cfg: &'a Config, visible: HashSet<String>, archive: Option<Connection>,
    archive_stale: std::cell::Cell<bool>,
    spills: std::cell::RefCell<HashMap<String,bool>>,
}
impl<'a> Visibility<'a> {
    fn new(cfg: &'a Config, visible: HashSet<String>, scope: &str,history:bool) -> Self {
        let archive = if matches!(scope,"logs"|"all"|"tools,logs") {
            cfg.readable_archive().ok().and_then(|p| store::open_ro(&p).ok())
                .filter(|db| db.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").is_ok())
        } else { None };
        Self { cfg,history, visible, archive, archive_stale: std::cell::Cell::new(false), spills:Default::default() }
    }
    fn allows(&self, file: &str) -> bool {
        (self.visible.contains(file) || self.archive.is_some() && file.starts_with("archive-v3/") && file.ends_with(".md")) &&
            (self.cfg.exclude_res.is_empty() || !self.cfg.is_excluded(file))
    }
    // Do this only for competitive candidates, before taking a slot. An archive deletion,
    // role change or redaction must take effect even before a subsequent index refresh.
    fn current(&self, file: &str, digest: &str, pos: &str) -> bool {
        if let Some(key)=self.cfg.memory_key(file){
            if !crate::config::memory_leaf(key) {return false;}
            if let Some(&ok)=self.spills.borrow().get(file){return ok;}
            let data=store::index::plain_path(&self.cfg.root,file).then(||std::fs::read_to_string(self.cfg.root.join(file)).ok()).flatten();
            let fresh=data.as_ref().is_some_and(|s|crate::util::sha1_hex(s.as_bytes())==digest);
            if !fresh{self.archive_stale.set(true);}
            let ok=fresh && (self.history || data.as_deref().is_some_and(crate::cmd::memory::active));
            self.spills.borrow_mut().insert(file.into(),ok);
            return ok;
        }
        if file.starts_with("logs/") && pos.starts_with("logs/粘贴/") {
            if let Some(&ok) = self.spills.borrow().get(pos) { return ok; }
            let ok = store::index::spill(self.cfg,pos).is_some();
            if !ok { self.archive_stale.set(true); }
            self.spills.borrow_mut().insert(pos.into(),ok);
            return ok;
        }
        let Some(id) = file.strip_prefix("archive-v3/").and_then(|s|s.strip_suffix(".md")) else { return true; };
        let ok = self.archive.as_ref().and_then(|db| {
            let mut st = db.prepare_cached("SELECT at||' · '||pilot||' · '||role||' · '||kind||' ['||status||']'||char(10)||body
                FROM messages WHERE id=? AND role IN ('user','assistant') AND kind NOT IN ('progress','quote','automation','unattributed') AND body<>''").ok()?;
            st.query_row([id], |r| r.get::<_,String>(0)).ok()
        }).is_some_and(|text| crate::util::sha1_hex(text.as_bytes())==digest);
        if !ok { self.archive_stale.set(true); }
        ok
    }

}

fn filters(sql: &mut String, vals: &mut Vec<SqlVal>, opts: &SearchOpts, is_books: bool) {
    if !is_books {
        if opts.scope == "memory" { sql.push_str(" AND c.scope='tools' AND c.file IN (SELECT file FROM files WHERE area='memory')"); }
        else if opts.scope == "tools,logs" { sql.push_str(" AND c.scope IN ('tools','logs')"); }
        else if opts.scope != "all" { sql.push_str(" AND c.scope = ?"); vals.push(SqlVal::Text(opts.scope.clone())); }
        if !opts.history { sql.push_str(" AND (r.file IS NULL OR (r.superseded_by = '' AND NOT r.retired)) AND c.kind NOT IN ('memory:retired','memory:archived','memory:candidate','memory:pending','log:legacy','log:duplicate')"); }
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
const EXTENSION: &str = "COALESCE((SELECT e.dst FROM edges e WHERE e.src=r.file AND e.kind='extends' ORDER BY e.rowid LIMIT 1),'') AS direct_extension, COALESCE(r.superseded_by,'') AS replaced_by, r.retired AS retired";
fn read_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SearchRow> {
    Ok(SearchRow {
        preview:None, document_end:None, amendments:Vec::new(), id: r.get(0)?, doc: r.get(1)?, title: r.get(2)?, file: r.get(3)?, lstart: r.get(4)?, lend: r.get(5)?,
        pos: r.get(6)?, scope: r.get(7)?, tool: r.get(8)?, kind: r.get(9)?, date: r.get(10)?, series: r.get(11)?,
        excerpt: r.get(12)?, verdict: r.get(13)?, outcome: r.get(14)?, supersedes: r.get(15)?, chosen: r.get(16)?,
        extends: r.get("direct_extension")?, superseded_by: r.get("replaced_by")?, record_status: r.get::<_,Option<bool>>("retired")?.map(|retired| if retired {"superseded"} else {"visible"}),
    })
}

fn run_single_db(access: &Visibility, con: &Connection, fts_expr: &str, opts: &SearchOpts, is_books: bool, limit: usize) -> Result<Vec<SearchRow>, String> {
    let mut sql = if is_books {
        format!("{COLUMNS}, '', '', '', '', '', '' AS direct_extension, '' AS replaced_by, NULL AS retired FROM fts JOIN chunks c ON c.rowid = fts.rowid WHERE fts MATCH ?")
    } else {
        format!("{COLUMNS}{DECISION}, CASE WHEN c.file LIKE 'archive-v3/%' OR c.kind LIKE 'memory%' THEN (SELECT sha1 FROM files WHERE file=c.file) ELSE '' END, {EXTENSION} FROM fts JOIN chunks c ON c.rowid = fts.rowid LEFT JOIN {} r ON r.file = c.file WHERE fts MATCH ?",store::RECORDS)
    };
    let mut vals: Vec<SqlVal> = vec![SqlVal::Text(fts_expr.into())];
    filters(&mut sql, &mut vals, opts, is_books);
    if is_books || opts.scope == "corpus" { sql.push_str(" ORDER BY bm25(fts, 20.0, 1.0) LIMIT ?"); }
    else { sql.push_str(" ORDER BY bm25(fts, 20.0, 1.0) * (CASE WHEN c.scope='tools' AND c.kind IN ('memory:verified','memory:caution','rules','manual') THEN 1.35 WHEN c.scope='tools' AND (c.kind='memory' OR c.kind LIKE 'memory:%') THEN 1.20 ELSE 1.0 END) * (CASE WHEN c.scope IN ('tools','logs') AND c.date >= date('now','-30 days') THEN 1.10 WHEN c.scope IN ('tools','logs') AND c.date >= date('now','-90 days') THEN 1.04 ELSE 1.0 END) LIMIT ?"); }
    // Bound the first sort. If exclusions used any of a full batch's
    // slots, restart under the same snapshot with the original unbounded
    // ordering. Never splice pages across a tie or count a denied hit.
    let mut st = con.prepare(&sql).map_err(|e| format!("search prepare: {}", e))?;
    let mut cap=limit as i64;
    loop {
        let (mut hits,mut scanned)=(Vec::new(),0);
        let rows=st.query_map(params_from_iter(vals.iter().chain([&SqlVal::Integer(cap)])), |r| Ok((read_row(r)?, r.get::<_,String>(17)?))).map_err(|e|format!("search query: {e}"))?;
        for item in rows {
            let (r,digest)=item.map_err(|e|format!("search row: {e}"))?;
            scanned+=1;
            if access.allows(&r.file) && (is_books || access.current(&r.file,&digest,&r.pos)) {hits.push(r);}
            if hits.len()==limit {return Ok(hits);}
        }
        if scanned<limit || cap<0 {return Ok(hits);}
        cap = -1;
    }
}

fn fts_and(expr:&str)->String{
    expr.replace("\" (", "\" AND (").replace(") \"", ") AND \"").replace(") (", ") AND (")
}

pub fn search(cfg: &Config, opts: &SearchOpts) -> Result<SearchResult, String> {
    if cfg.plug_off(){return Err("plug is out; local retrieval is disabled".into());}
    let t0 = Instant::now();
    if !cfg.shape_ok() { return Err(format!("unknown shape_version {} — refusing to run", cfg.shape_version)); }
    if !SCOPES.contains(&opts.scope.as_str()) { return Err(BAD_SCOPE.into()); }
    if opts.queries.is_empty() {return Err("query must not be empty".into());}
    if !matches!(opts.mode.as_str(), "lexical" | "vector" | "hybrid") { return Err("mode must be lexical, vector or hybrid".into()); }
    if opts.queries.len() > 32 || opts.queries.iter().any(|q| q.len() > 8192) { return Err("search supports up to 32 queries, each up to 8192 bytes".into()); }
    let k = opts.k.clamp(1, 60);
    let per_doc = if opts.view == "spine" { 1 } else { opts.per_doc.clamp(1, 5) };
    let lim = (k * 25).max(200);
    let state_con = (opts.scope != "books").then(|| store::open_ro(&cfg.index_path())).transpose()?;
    let books_con = if !cfg.books.is_empty() && (opts.scope=="books" || (opts.scope=="all" && cfg.books_index_path().is_file())) {
        Some(store::open_ro(&cfg.books_index_path())?)
    } else {None};
    // --no-stale suppresses diagnostics only. Take one stable projection snapshot per DB.
    for con in state_con.iter().chain(&books_con) {
        con.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").map_err(|_|"cannot open search snapshot")?;
    }
    let (visible,mut stale)=match &state_con {
        Some(con)=>source_state(cfg,con,&opts.scope).map_err(|_|"cannot check current source permissions")?,
        None=>Default::default(),
    };
    let (book_visible,book_warning)=match &books_con {
        Some(con)=>projection_state(con,crate::config::walk_books(cfg),"books").map_err(|_|"cannot check current book permissions")?,
        None if opts.scope=="all" && !cfg.books.is_empty()=>(HashSet::new(),Some("index missing".into())),
        None=>Default::default(),
    };
    if let Some(reason)=book_warning {
        stale=Some(format!("{}books: {reason}",stale.map(|s|format!("{s}, ")).unwrap_or_default()));
    }
    let access=Visibility::new(cfg,visible,&opts.scope,opts.history);
    let books_access=Visibility::new(cfg,book_visible,"books",opts.history);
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
    let mut displaced=None;
    let mut more_record=None;
    for (i, raw_q) in opts.queries.iter().enumerate() {
        if mode == "vector" { lists.push(std::mem::take(&mut dense[i])); continue; }
        let mut hits = Vec::new();
        if let (Some(p_expr), fb) = tokenize::build_fts_queries(raw_q, &aliases) {
            // FTS5 requires explicit AND next to parenthesized alias groups.
            let p_expr = fts_and(&p_expr);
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
        // Always apply the original visibility, date, tool and retirement filters.
        // For a bare identifier buried under progress notes, protect one slot per pass.
        if matches!(opts.scope.as_str(),"tools"|"tools,logs"|"all") && opts.kind.is_none() && !opts.history {
            let intent=evidence::decision_subject(raw_q);
            let crowded=opts.queries.len()==1 && k>=4 && hits.len()>=k && raw_q.split_whitespace().count()==1
                && raw_q.chars().all(|c|c.is_alphanumeric() || c=='-') && raw_q.chars().count()>=3 && !["进展","进度","情况","最近","动态"].iter().any(|t|raw_q.contains(t))
                && hits.iter().take(k).all(|h|h.kind=="note");
            if intent.is_some() || crowded {
                if let (Some(con), (Some(expr),_))=(&state_con,tokenize::build_fts_queries(intent.unwrap_or(raw_q),&aliases)){
                    let filter=SearchOpts{kind:Some("record".into()),..opts.clone()};
                    // Long CJK runs expand into an OR of bigrams. A shared
                    // fragment is insufficient to promote another topic's choice.
                    let exact=intent.filter(|s|s.split(|c|!tokenize::is_cjk(c)).any(|run|run.chars().count()>4)
                        && expr.contains(" OR ") && !aliases.contains_key(*s) && !aliases.contains_key(&s.to_lowercase()))
                        .and_then(tokenize::phrase_for_fts);
                    let mut records=run_single_db(&access,con,&fts_and(exact.as_ref().unwrap_or(&expr)),&filter,false,lim)?;
                    records.sort_by_key(|r|r.chosen.trim().is_empty());
                    if intent.is_some() { records.extend(hits); hits=records; }
                    else {
                        let mut records=records.into_iter();
                        if let Some(best)=records.next(){
                            if hits.iter().take(k).map(SearchRow::group).collect::<HashSet<_>>().len()==k {
                                displaced=Some(hits[k-1].file.clone());hits.insert(k-1,best);
                                if let Some(next)=records.find(|r| !hits[..=k].iter().any(|h|h.group()==r.group())){
                                    more_record=Some(next.file.clone());
                                    if !hits.iter().any(|h|h.group()==next.group()) { hits.push(next); }
                                }
                            }
                        }
                    }
                }
            }
        }
        lists.push(hits);
    }

    let more=opts.view=="more";
    let mut additional=Vec::new();
    let mut next_view=None;
    // Validate only records taking a result slot, never the whole vector pool.
    // Reuse one read per document across its choice, sections and previews.
    let mut records=HashMap::new();
    let mut current=|row:&SearchRow| row.record_status.is_none() || records.entry(row.file.clone()).or_insert_with(||
        state_con.as_ref().and_then(|db|evidence::verified(cfg,db,&row.file,"record"))).is_some();
    let (mut seen, mut doc_cnt, mut merged, mut curs) = (HashSet::new(), HashMap::new(), Vec::new(), vec![0; lists.len()]);
    loop {
        let mut moved = false;
        for (qi, list) in lists.iter().enumerate() {
            while curs[qi] < list.len() {
                let row = &list[curs[qi]]; curs[qi] += 1; moved = true;
                if !seen.insert((row.file.as_str(),row.id.as_str())) { continue; }
                if merged.len() < k {
                    if !current(row) {continue;}
                    let c = doc_cnt.entry(row.group()).or_insert(0);
                    if *c < per_doc {
                        *c += 1;
                        merged.push((qi,row));
                        break;
                    }
                } else if (more || next_view.is_none()) && !doc_cnt.contains_key(&row.group()) {
                    if more { additional.push((qi,row)); break; }
                    if opts.view=="compact" && current(row) { next_view=Some("more"); }
                }
            }
        }
        if !moved { break; }
    }
    if more {
        let anchor=opts.date_to.as_deref().and_then(crate::domain::shapes::parse_day).unwrap_or_else(||chrono::Local::now().date_naive());
        let held=displaced.and_then(|file|additional.iter().find(|r|r.1.file==file).copied());
        let extra=more_record.and_then(|file|additional.iter().find(|r|r.1.file==file).copied());
        merged=evidence::additional(additional,anchor,k,&mut current);
        if let Some(row)=held.filter(|r|current(r.1)){
            merged.retain(|t|t.1.group()!=row.1.group());merged.insert(0,row);merged.truncate(k);
        }
        if let Some(row)=extra.filter(|r|current(r.1)){
            if !merged.iter().any(|t|t.1.group()==row.1.group()){
                if merged.len()==k { merged.pop(); }
                merged.push(row);
            }
        }
    }
    if opts.view == "spine" {
        merged.sort_by_key(|(_, row)| (&row.date, &row.file));
    }
    if records.values().any(Option::is_none) {
        stale=Some(format!("{}record changed or unavailable, run plug index --full",stale.map(|s|format!("{s}, ")).unwrap_or_default()));
        seen.retain(|(file,_)| !records.get(*file).is_some_and(Option::is_none));
    }
    let total=seen.len();
    let mut endings=HashSet::new();
    let mut merged: Vec<_>=merged.into_iter().map(|(qi,hit)| {
        let mut row=hit.clone();
        if opts.view!="spine" {
            let text=records.get(&row.file).and_then(Option::as_deref);
            row.preview=state_con.as_ref().and_then(|db|evidence::preview(cfg,db,&mut row,&opts.queries[qi],&mut endings,text));
        }
        row
    }).collect();
    // A historical row is evidence of its own time. A stale or revoked
    // successor can invalidate a recommendation, never authorize a path leak.
    for r in merged.iter_mut().filter(|r|!r.superseded_by.is_empty()) {
        let path=&r.superseded_by;
        let verified=access.allows(path) && store::index::plain_path(&cfg.root,path) && state_con.as_ref().is_some_and(|con| {
            let hash=con.query_row("SELECT sha1 FROM files WHERE area='record' AND file=?",[path],|r|r.get::<_,String>(0));
            hash.is_ok_and(|sha|std::fs::read(cfg.root.join(path)).is_ok_and(|b|crate::util::sha1_hex(&b)==sha))
        });
        if !verified { r.superseded_by.clear(); }
        r.record_status=Some(if verified || r.record_status==Some("superseded") {"superseded"}else{"unverified"});
    }
    if opts.record_telemetry && cfg.kb_dir().is_dir() {
        let scope = opts.scope.as_str();
        let (ms, qd) = (t0.elapsed().as_secs_f64() * 1000.0, format!("scope={scope} mode={mode}"));
        telemetry::log_span(cfg, "search_call", &qd, "", "", None, Some(scope), Some(ms), Some(total));
        if total == 0 { telemetry::log_span(cfg, "zero_hit", &qd, "", "", None, Some(scope), Some(ms), Some(0)); }
    }
    if access.archive_stale.get() && stale.is_none() { stale = Some("archive or memory changed or unavailable".into()); }
    if stale.is_some() {next_view=None;}
    if !opts.check_stale {stale=None;}
    let semantic_limits=(mode!="lexical" && opts.scope=="all").then_some("books, proposals and facts are lexical only");
    Ok(SearchResult { rows: merged, total, stale, view: opts.view.clone(), mode: mode.into(), next_view, fallback, semantic_limits })
}

fn append_pointers(line: &mut String, r: &SearchRow) {
    if r.record_status==Some("superseded") && r.superseded_by.is_empty() { line.push_str(" | status: superseded"); }
    if r.record_status==Some("visible") { line.push_str(" | visible in this index"); }
    if r.record_status==Some("unverified") { line.push_str(" | supersession unverified (refresh the index)"); }
    for (label, target) in [("supersedes", r.supersedes.trim()), ("extends", r.extends.trim()), ("superseded_by", r.superseded_by.trim())] {
        if !target.is_empty() { line.push_str(&format!(" | {label}: {target}")); }
    }
}

pub fn format_rows(res: &SearchResult) -> String {
    let mut lines = Vec::new();
    if let Some(reason) = &res.fallback { lines.push(format!("WARNING using lexical search ({reason})")); }
    if let Some(s) = res.semantic_limits {lines.push(format!("Semantic coverage limited ({s})"));}
    if let Some(s) = &res.stale {
        let refresh=if s.contains("plug index --full") {""} else {"run plug index then "};
        lines.push(format!("WARNING index stale ({s}) — {refresh}search again"));
    }
    if res.view=="more" {lines.push("Additional documents. Keep the first results. This is the last pass for these parameters.".into());}
    if res.view == "spine" {
        for r in &res.rows {
            let core: String = (if !r.verdict.is_empty() { &r.verdict } else { &r.excerpt }).chars().take(68).collect();
            let mut tail = String::new();
            if !r.chosen.is_empty() { tail.push_str(&format!(" | chosen: {}", r.chosen.chars().take(64).collect::<String>())); }
            if !r.outcome.is_empty() { tail.push_str(&format!(" | outcome: {}", r.outcome.chars().take(32).collect::<String>())); }
            append_pointers(&mut tail, r);
            lines.push(format!("{} | {} [{}] | {}{}", if r.date.is_empty() { "----------" } else { &r.date }, r.file, r.tool, core, tail));
        }
        lines.push(format!("spine showing {}/{}", res.rows.len(), res.total));
        return lines.join("\n");
    }
    for r in &res.rows {
        let pos = if r.pos.is_empty() { String::new() } else { format!(" [{}]", r.pos) };
        let mut line = format!("{} · {} · {}#L{}-L{}{} · {} · {}", r.id, if r.title.is_empty() { &r.doc } else { &r.title }, r.file, r.lstart, r.lend, pos, r.kind, r.excerpt);
        if let Some(p)=&r.preview {
            if let Some(context)=&p.previous { line.push_str(&format!(" | … #L{} · {}",p.line-1,context)); }
            line.push_str(&format!(" | {} #L{} · {}",p.kind,p.line,p.text));
        }
        for p in &r.amendments {
            if let Some(prev)=&p.previous{line.push_str(&format!(" | … #L{} · {}",p.line-1,prev));}
            line.push_str(&format!(" | {} #L{} · {}",p.kind,p.line,p.text));
        }
        if let Some(p)=&r.document_end { line.push_str(&format!(" | file end #L{} · {}",p.line,p.text)); }
        if !r.chosen.is_empty() { line.push_str(&format!(" | chosen: {}", r.chosen.chars().take(96).collect::<String>())); }
        append_pointers(&mut line, r);
        lines.push(line);
    }
    if res.next_view.is_some() {
        lines.push("If evidence is missing, repeat search ONCE with view=\"more\". Keep all other arguments identical.".into());
    }
    lines.push(format!("showing {}/{}", res.rows.len(), res.total));
    lines.join("\n")
}
