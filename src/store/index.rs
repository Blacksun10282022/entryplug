mod history;
pub(crate) use history::{spill,stale_spills};
use crate::config::{self, Config, WalkFile};
use crate::domain::{entries, quotes, shapes, tokenize};
use crate::store;
use crate::util;
use rayon::prelude::*;
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

const INDEX_MD_CAP: usize = 36_000;

#[derive(Debug, Clone)]
pub struct ChunkRow { pub id: String, pub doc: String, pub title: String, pub file: String, pub lstart: usize, pub lend: usize, pub pos: String, pub scope: String, pub tool: String, pub kind: String, pub date: String, pub series: String, pub original:Option<String>, pub passage: String, pub excerpt: String, pub title_tokens: String, pub tokens: String, pub lexical: bool }
#[derive(Debug, Clone)]
pub struct RecordRow { pub file: String, pub doc: String, pub kind: String, pub tool: String, pub by: String, pub situation: String, pub verdict: String, pub chosen: String, pub outcome: String, pub due: String, pub supersedes: String, pub topic: String, pub date: String, pub has_four: i64, pub cites_record: i64, pub rule_refs: String, pub quote_all: i64 }
#[derive(Debug, Clone)]
pub struct PreparedFile { pub file: String, pub sha1: String, pub mtime_ns: i64, pub size: i64, pub area: String, pub sub: String, pub tool: String, pub doc: String, pub chunks: Vec<ChunkRow>, pub record: Option<RecordRow>, pub edges: Vec<(String, String, String)> }
#[derive(Debug, Default)]
pub struct BuildStats { pub indexed_files: usize, pub skipped_files: usize, pub removed_files: usize, pub total_docs: usize, pub total_chunks: usize, pub books_indexed: usize, pub books_chunks: usize }

fn compact_excerpt(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let cs: Vec<char> = one.chars().collect();
    if cs.len() <= 120 { one } else { format!("{}…", cs[..119].iter().collect::<String>()) }
}
fn infer_date(rel: &str) -> String {
    Path::new(rel).file_stem().and_then(|s| s.to_str()).and_then(|s| s.get(..10)).filter(|c| shapes::parse_day(c).is_some()).map(String::from).unwrap_or_default()
}
#[allow(clippy::too_many_arguments)]
fn push_chunk(out: &mut Vec<ChunkRow>, id: String, doc: &str, title: &str, file: &str, lstart: usize, lend: usize, pos: String, scope: &str, tool: &str, kind: &str, date: &str, series: &str, excerpt: String, title_tokens: String, tokens: String) {
    out.push(ChunkRow { id, doc: doc.into(), title: title.into(), file: file.into(), lstart, lend: lend.max(lstart), pos, scope: scope.into(), tool: tool.into(), kind: kind.into(), date: date.into(), series: series.into(), original:None, passage: excerpt.clone(), excerpt, title_tokens, tokens, lexical: true });
}
#[allow(clippy::too_many_arguments)]
fn chunk_lines(text: &str, base: usize, doc: &str, title: &str, file: &str, scope: &str, tool: &str, kind: &str, date: &str, series: &str, title_tok: &str, out: &mut Vec<ChunkRow>) {
    let (lines, mut cur, mut sl, mut idx): (Vec<&str>, String, usize, usize) = (text.lines().collect(), String::new(), base, 0);
    let mut flush = |c: &mut String, s: usize, e: usize| {
        let tr = c.trim();
        if !tr.is_empty() {
            idx += 1;
            push_chunk(out, format!("{}#{}", doc, idx), doc, title, file, s, e, String::new(), scope, tool, kind, date, series, compact_excerpt(tr), if idx == 1 { title_tok.into() } else { String::new() }, tokenize::tokenize_text(tr));
            out.last_mut().unwrap().passage=tr.into();
        }
        c.clear();
    };
    for (i, line) in lines.iter().enumerate() {
        if !cur.is_empty() && cur.len() + line.len() > 1400 { flush(&mut cur, sl, base + i - 1); sl = base + i; }
        if !cur.is_empty() { cur.push('\n'); }
        cur.push_str(line);
    }
    if !lines.is_empty() { flush(&mut cur, sl, base + lines.len() - 1); }
}

pub fn prepare_file(cfg: &Config, wf: &WalkFile, rule_ids: &HashSet<String>) -> Option<PreparedFile> {
    let text = fs::read_to_string(&wf.path).ok()?;
    let (mtime_ns, size, sha1) = (wf.mtime_ns, wf.size, util::sha1_hex(text.as_bytes()));
    let stem = wf.path.file_stem().and_then(|s| s.to_str()).unwrap_or("doc").to_string();
    let (mut chunks, mut record, mut edges) = (Vec::new(), None, Vec::new());

    if wf.area == "corpus" || wf.area == "book" {
        let d = shapes::parse_doc(&text, &wf.path);
        let scope = if wf.area == "book" { "books" } else { "corpus" };
        let ttok = tokenize::tokenize_text(&if wf.area == "book" { format!("{} {} {} {}", d.title, stem, d.series, d.speaker) } else { format!("{} {} {}", d.title, d.series, d.speaker) });
        if d.units.len() > 1 {
            let (mut cur, mut ls, mut le, mut fpos, mut seq) = (String::new(), 0, 0, String::new(), 0usize);
            let mut used = HashSet::new();
            let mut flush = |c: &mut String, fp: &mut String, ls: usize, le: usize| {
                let t = c.trim();
                if !t.is_empty() {
                    seq += 1;
                    let mut id = format!("{}#{}", d.id, if fp.is_empty() { seq.to_string() } else { fp.clone() });
                    while !used.insert(id.clone()) { id.push_str(&format!("~{seq}")); }
                    push_chunk(&mut chunks, id, &d.id, &d.title, &wf.rel, ls, le, fp.clone(), scope, &wf.tool, &d.kind, &d.date, &d.series, compact_excerpt(t), if seq == 1 { ttok.clone() } else { String::new() }, tokenize::tokenize_text(t));
                    chunks.last_mut().unwrap().passage=t.into();
                }
                c.clear(); fp.clear();
            };
            for (uls, ule, upos, ut) in &d.units {
                if !cur.is_empty() && cur.len() + ut.len() > 1100 { flush(&mut cur, &mut fpos, ls, le); }
                if cur.is_empty() { ls = *uls; fpos = upos.clone(); }
                le = *ule; if !cur.is_empty() { cur.push('\n'); } cur.push_str(ut);
            }
            flush(&mut cur, &mut fpos, ls, le);
        } else {
            chunk_lines(&d.text, d.units.first().map(|u| u.0).unwrap_or(1), &d.id, &d.title, &wf.rel, scope, &wf.tool, &d.kind, &d.date, &d.series, &ttok, &mut chunks);
        }
        return Some(PreparedFile { file: wf.rel.clone(), sha1, mtime_ns, size, area: wf.area.clone(), sub: wf.sub.clone(), tool: wf.tool.clone(), doc: d.id, chunks, record, edges });
    }
    if wf.area == "log" {
        let (chunks,retry)=history::legacy(cfg,wf,&text,&infer_date(&wf.rel));
        // A missing dependency needs another attempt even if the parent never changes.
        // "?" cannot occur in the hash of the log mount. It does not hide sibling turns.
        let sub=if retry {format!("{}?",wf.sub)} else {wf.sub.clone()};
        return Some(PreparedFile { file: wf.rel.clone(), sha1, mtime_ns, size, area: wf.area.clone(), sub, tool: String::new(), doc: stem, chunks, record, edges });
    }

    let p = shapes::parse_file(&text, &wf.area);
    // Recheck the actual bytes read in case the proposal changed since discovery.
    if wf.area == "proposal" && !target_visible(cfg,&p.fm) {return None;}
    let doc = if wf.area == "manual" || wf.area == "reading" { format!("{}/{}", wf.tool, stem) } else { stem };
    let fm_sit = shapes::fm_str(&p.fm, "situation");
    let title = [shapes::fm_str(&p.fm, "title"), fm_sit.clone(), shapes::fm_str(&p.fm, "name")].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| doc.clone());
    let kind = match wf.area.as_str() {
        "dict" | "playbook" => { let k = shapes::fm_str(&p.fm, "kind"); if k.is_empty() { wf.area.clone() } else { k } }
        "record" => if shapes::record_kind(&p.fm) == shapes::RecordKind::Note { "note".into() } else { "record".into() },
        "memory" => { let st = shapes::fm_str(&p.fm, "status"); if st.is_empty() { "memory".into() } else { format!("memory:{}", st) } }
        o => o.into(),
    };
    let tool = if !wf.tool.is_empty() { wf.tool.clone() } else { shapes::fm_str(&p.fm, "tool") };
    let date = { let d = shapes::fm_str(&p.fm, "date"); if !d.is_empty() { d } else { infer_date(&wf.rel) } };
    let topic = shapes::fm_str(&p.fm, "topic");
    if wf.area == "dict" || wf.area == "playbook" { edges.extend(p.links.iter().map(|l| (wf.rel.clone(), l.clone(), "link".into()))); }
    else if wf.area == "record" {
        let refs=|k:&str| shapes::fm_refs(&p.fm,k);
        let sup=refs("supersedes").join(", ");
        if shapes::fm_str(&p.fm,"status").eq_ignore_ascii_case("superseded") {
            edges.push((wf.rel.clone(),"superseded".into(),"status".into()));
        }
        for k in ["supersedes","extends","amends"] {
            edges.extend(refs(k).into_iter().map(|id|(wf.rel.clone(),id,k.into())));
        }
        let basis = p.sections.get("依据").map(String::as_str).unwrap_or("");
        record = Some(RecordRow {
            file: wf.rel.clone(), doc: doc.clone(), kind: if shapes::record_kind(&p.fm) == shapes::RecordKind::Note { "note".into() } else { "decision".into() },
            tool: tool.clone(), by: shapes::fm_str(&p.fm, "by"), situation: fm_sit.clone(), verdict: shapes::fm_str(&p.fm, "verdict"),
            chosen: shapes::fm_str(&p.fm, "chosen"), outcome: shapes::fm_str(&p.fm, "outcome"), due: shapes::fm_str(&p.fm, "due"),
            supersedes: sup, topic: topic.clone(), date: date.clone(), has_four: i64::from(shapes::has_four_elements(&p.sections)),
            cites_record: i64::from(basis.contains("records/")), rule_refs: serde_json::to_string(&shapes::rule_refs(basis, rule_ids)).unwrap_or_else(|_| "[]".into()), quote_all: quotes::extract_quotes(&p.body).len() as i64,
        });
    }
    let (fm_lines, body_ls, mut seq) = (text.lines().count().saturating_sub(p.body.lines().count()), p.body.lines().collect::<Vec<_>>(), 0usize);
    let scope = if wf.area == "proposal" { "proposals" } else { "tools" };
    let header = format!("{} {} {} {} {} {} {}", title, shapes::fm_list(&p.fm, "aliases").join(" "), fm_sit,
        shapes::fm_str(&p.fm, "verdict"), topic, shapes::fm_str(&p.fm, "chosen"), shapes::fm_str(&p.fm, "outcome"));
    let htt = tokenize::tokenize_text(&header);
    if let Some(r)=&record {
        if !r.chosen.trim().is_empty() || !r.outcome.trim().is_empty() {
            let passage=format!("chosen {}\noutcome {}", r.chosen, r.outcome);
            push_chunk(&mut chunks,format!("{doc}#choice"),&doc,&title,&wf.rel,1,fm_lines.max(1),"chosen/outcome".into(),scope,&tool,&kind,&date,&topic,compact_excerpt(&passage),htt.clone(),tokenize::tokenize_text(&passage));
            chunks.last_mut().unwrap().passage=passage;
        }
    }
    for (h, sb, ls) in shapes::section_blocks(&body_ls) {
        if wf.area == "proposal" && !matches!(shapes::canon_heading(h.split(['（', '(']).next().unwrap_or(&h).trim()), "为什么" | "最强反证") { continue; }
        let bs = ls.join("\n"); let tr = bs.trim();
        if tr.is_empty() && h.is_empty() { continue; }
        // Numeric anchors count sections, as in 0.2. Extra semantic windows live under the section.
        seq+=1;
        let (mut lstart, mut tail, mut window) = (fm_lines+sb+1, bs.as_str(), 0usize);
        loop {
            let cut=tail.char_indices().nth(640).map_or(tail.len(), |(i,_)|i);
            let piece=&tail[..cut];
            let passage=if h.is_empty(){piece.to_string()}else{format!("{h}\n{piece}")};
            let id=if window==0 {format!("{doc}#{seq}")} else {format!("{doc}#{seq}~{window}")};
            let (lexical, lend, toks) = if window==0 { (true, lstart+ls.len().saturating_sub(1), tokenize::tokenize_text(&format!("{}\n{}", h, tr))) } else { (false, lstart+piece.lines().count().saturating_sub(1), String::new()) };
            push_chunk(&mut chunks,id,&doc,&title,&wf.rel,lstart,lend,h.clone(),scope,&tool,&kind,&date,&topic,compact_excerpt(&passage),if seq==1 && lexical {htt.clone()}else{String::new()},toks);
            let chunk=chunks.last_mut().unwrap();
            chunk.lexical=lexical;
            window+=1;
            chunk.passage=if seq==1 && lexical {format!("{}\n{}",header.trim(),passage)}else{passage};
            if cut==tail.len(){break;}
            let next=piece.char_indices().rev().nth(63).unwrap().0;
            lstart+=piece[..next].matches('\n').count();
            tail=&tail[next..];
        }
    }
    if seq==0 && wf.area!="proposal" {
        push_chunk(&mut chunks,format!("{doc}#1"),&doc,&title,&wf.rel,1,text.lines().count().max(1),String::new(),scope,&tool,&kind,&date,&topic,compact_excerpt(&title),htt.clone(),htt);
        chunks.last_mut().unwrap().passage=header;
    }
    Some(PreparedFile { file: wf.rel.clone(), sha1, mtime_ns, size, area: wf.area.clone(), sub: wf.sub.clone(), tool, doc, chunks, record, edges })
}

fn delete_file_rows(con: &Connection, rel: &str, st_tbl: bool) -> Result<(), String> {
    let mut st = con.prepare("SELECT rowid FROM chunks WHERE file = ?1").map_err(|e| e.to_string())?;
    let rids: Vec<i64> = st.query_map([rel], |r| r.get(0)).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    drop(st);
    for rid in rids { con.execute("DELETE FROM fts WHERE rowid = ?1", [rid]).map_err(|e| e.to_string())?; }
    con.execute("DELETE FROM chunks WHERE file = ?1", [rel]).map_err(|e| e.to_string())?;
    con.execute("DELETE FROM files WHERE file = ?1", [rel]).map_err(|e| e.to_string())?;
    if st_tbl {
        con.execute("DELETE FROM log_identity WHERE file = ?1",[rel]).map_err(|e|e.to_string())?;
        con.execute("DELETE FROM records WHERE file = ?1", [rel]).map_err(|e| e.to_string())?;
        con.execute("DELETE FROM edges WHERE src = ?1", [rel]).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn insert_prepared(con: &Connection, pf: &PreparedFile, st_tbl: bool) -> Result<(), String> {
    con.execute("INSERT OR REPLACE INTO files(file, sha1, mtime_ns, size, area, sub, tool, doc) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![pf.file, pf.sha1, pf.mtime_ns, pf.size, pf.area, pf.sub, pf.tool, pf.doc]).map_err(|e| e.to_string())?;
    if st_tbl && matches!(pf.area.as_str(),"archive"|"log") {
        let mut stmt=con.prepare_cached("INSERT OR REPLACE INTO log_identity(doc,file,original,native) VALUES(?,?,?,?)").map_err(|e|e.to_string())?;
        for c in &pf.chunks {
            if let Some(key)=&c.original{stmt.execute(params![c.doc,c.file,key,pf.area=="archive"]).map_err(|e|e.to_string())?;}
        }
    }
    let mut ic = con.prepare_cached("INSERT INTO chunks(id, doc, title, file, lstart, lend, pos, scope, tool, kind, date, series, excerpt, lexical) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)").map_err(|e| e.to_string())?;
    let mut ifts = con.prepare_cached("INSERT INTO fts(rowid, title_tokens, tokens) VALUES(?1, ?2, ?3)").map_err(|e| e.to_string())?;
    let mut ip=con.prepare_cached("INSERT INTO passage_text(rowid,body,digest) VALUES(?1,?2,?3)").map_err(|e|e.to_string())?;
    for c in &pf.chunks {
        ic.execute(params![c.id, c.doc, c.title, c.file, c.lstart as i64, c.lend as i64, c.pos, c.scope, c.tool, c.kind, c.date, c.series, c.excerpt, c.lexical]).map_err(|e| e.to_string())?;
        let rowid=con.last_insert_rowid();
        let digest=passage_digest([&c.file,&c.id,&c.passage,&c.excerpt,&c.title_tokens,&c.tokens]);
        ip.execute(params![rowid,c.passage,digest.as_slice()]).map_err(|e|e.to_string())?;
        if c.lexical { ifts.execute(params![rowid, c.title_tokens, c.tokens]).map_err(|e| e.to_string())?; }
    }
    if st_tbl {
        if let Some(r) = &pf.record {
            con.execute("INSERT OR REPLACE INTO records(file, doc, kind, tool, by, situation, verdict, chosen, outcome, due, supersedes, superseded_by, topic, date, has_four, cites_record, rule_refs, quote_ok, quote_all) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,'',?12,?13,?14,?15,?16,0,?17)",
                params![r.file, r.doc, r.kind, r.tool, r.by, r.situation, r.verdict, r.chosen, r.outcome, r.due, r.supersedes, r.topic, r.date, r.has_four, r.cites_record, r.rule_refs, r.quote_all]).map_err(|e| e.to_string())?;
        }
        let mut ie = con.prepare_cached("INSERT INTO edges(src, dst, kind) VALUES(?1,?2,?3)").map_err(|e| e.to_string())?;
        for (s, d, k) in &pf.edges { ie.execute(params![s, d, k]).map_err(|e| e.to_string())?; }
    }
    Ok(())
}

// Check the projection against its own published fields, even after a same-rowid edit.
// These local checksums detect drift, not an adversary who can rewrite the entire database.
pub(crate) fn passage_digest(fields:[&str;6])->[u8;32] {
    use sha2::{Digest,Sha256};
    let mut hash=Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_le_bytes());
        hash.update(field.as_bytes());
    }
    hash.finalize().into()
}

fn resolve_supersedes(con:&Connection) -> rusqlite::Result<()> {
    let mut st=con.prepare("SELECT file,doc,supersedes FROM records ORDER BY date,file")?;
    let rows=st.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    con.execute("UPDATE records SET superseded_by='' WHERE superseded_by<>''",[])?;
    let mut update=con.prepare_cached("UPDATE records SET superseded_by=? WHERE file=?")?;
    for (i,j) in shapes::supersessions(&rows, |(f,d,s)|(f,d,s)) {
        update.execute(params![rows[i].0,rows[j].0])?;
    }
    Ok(())
}

fn update_meta_counts(con: &Connection) -> Result<(usize, usize), String> {
    let sql = format!("SELECT count(*) FROM (SELECT DISTINCT {} FROM chunks)", store::DOCUMENT_GROUP);
    let docs: i64 = con.query_row(&sql, [], |r| r.get(0)).map_err(|e| e.to_string())?;
    let chunks: i64 = con.query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0)).unwrap_or(0);
    for (k, v) in [("docs_count", docs.to_string()), ("chunks_count", chunks.to_string()), ("built_at", util::now_iso()), ("engine_version", util::VERSION.into())] {
        con.execute("INSERT OR REPLACE INTO meta(key, value) VALUES(?1, ?2)", params![k, v]).map_err(|e| e.to_string())?;
    }
    Ok((docs as usize, chunks as usize))
}

fn dedup_corpus(files: Vec<WalkFile>) -> Vec<WalkFile> {
    let (mut best, mut keep) = (HashMap::<String, usize>::new(), vec![true; files.len()]);
    for (i, f) in files.iter().enumerate() {
        if f.area != "corpus" { continue; }
        let st = f.path.file_stem().and_then(|s| s.to_str()).unwrap_or(&f.rel);
        let key = st.rsplit('_').next().filter(|s| s.starts_with("BV1") && s.len() == 12).unwrap_or(st).to_string();
        if let Some(&prev) = best.get(&key) {
            if f.sub == "clean" && files[prev].sub == "raw" { keep[prev] = false; best.insert(key, i); } else { keep[i] = false; }
        } else { best.insert(key, i); }
    }
    files.into_iter().enumerate().filter_map(|(i, f)| keep[i].then_some(f)).collect()
}

fn sync_db(cfg: &Config, db_path: &Path, files: Vec<WalkFile>, rule_ids: &HashSet<String>, st_tbl: bool, full: bool) -> Result<(Connection, usize, usize, usize, usize, usize), String> {
    // Rebuild only derived tables inside one transaction. A parse failure, out-of-space
    // error or reader on the previous generation cannot destroy the user's pulse ledger.
    let mut con = store::open_rw(db_path)?;
    let tx=con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let initialized:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",[],|r|r.get(0)).map_err(|e|e.to_string())?;
    let version=if initialized {
        tx.query_row("SELECT value FROM meta WHERE key='schema_version'",[],|r|r.get::<_,String>(0)).map_err(|e|e.to_string())?
    }else{String::new()};
    if initialized && !matches!(version.as_str(),"1"|"2"|"3"|"4"|store::SCHEMA_VERSION){return Err("unknown index schema; refusing to downgrade".into());}
    let need_full=full || version!=store::SCHEMA_VERSION;
    if need_full {
        tx.execute_batch("DROP TABLE IF EXISTS fts; DROP TABLE IF EXISTS chunks; DROP TABLE IF EXISTS passage_text;
            DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS log_identity; DROP TABLE IF EXISTS edges; DROP TABLE IF EXISTS records; DROP TABLE IF EXISTS meta;").map_err(|e|e.to_string())?;
    }
    store::init_schema(&tx,st_tbl,!need_full)?;
    let existing: HashMap<String, (i64, i64, String)> = if need_full { HashMap::new() } else {
        let mut st = tx.prepare("SELECT file, mtime_ns, size, sub FROM files WHERE area!='archive'").map_err(|e| e.to_string())?;
        let r = st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?,r.get(3)?)))).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
        r
    };
    let live: HashSet<String> = files.iter().map(|f| f.rel.clone()).collect();
    let removed: Vec<String> = existing.keys().filter(|k| !live.contains(*k)).cloned().collect();
    // Some inputs depend on other files. A policy change can revoke a quoted
    // proposal target or a long-message attachment without touching its parent.
    let policies=cfg.exclude_res.iter().map(|r|r.as_str()).collect::<Vec<_>>().join("\0");
    // Reproject existing v3 records once to include their own retirement status.
    let stamp=format!("2:{}",util::sha256_hex(policies.as_bytes()));
    let prior=tx.query_row("SELECT COALESCE((SELECT value FROM meta WHERE key='projection_policy'),'')",[],|r|r.get::<_,String>(0))
        .map_err(|e|e.to_string())?;
    let stale=stale_spills(cfg,&tx).map_err(|e|e.to_string())?;
    let (mut to_parse, mut skipped) = (Vec::new(), 0);
    for wf in files {
        let recheck=(prior!=stamp && matches!(wf.area.as_str(),"proposal"|"log")) || (!prior.starts_with("2:") && wf.area=="record");
        if !recheck && !stale.contains(&wf.rel) && existing.get(&wf.rel).is_some_and(|(m,n,sub)|(*m,*n)==(wf.mtime_ns,wf.size) && *sub==wf.sub) {skipped+=1;} else {to_parse.push(wf);}
    }
    tx.execute("INSERT OR REPLACE INTO meta VALUES('projection_policy',?)",[stamp]).map_err(|e|e.to_string())?;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8)).build().map_err(|e| e.to_string())?;
    let prepared=pool.install(|| to_parse.par_iter().map(|wf|prepare_file(cfg,wf,rule_ids).ok_or_else(||format!("unreadable input: {}",wf.rel))).collect::<Result<Vec<_>,_>>())?;
    for rel in &removed { delete_file_rows(&tx, rel, st_tbl)?; }
    for pf in &prepared { if !need_full { delete_file_rows(&tx, &pf.file, st_tbl)?; } insert_prepared(&tx, pf, st_tbl)?; }
    let (added,expired)=if st_tbl { resolve_supersedes(&tx).map_err(|e|e.to_string())?; history::project(cfg,&tx)? }else{(0,0)};
    if need_full { store::create_chunk_indexes(&tx)?; }
    if st_tbl && (need_full || added+expired+removed.len()>0 || prepared.iter().any(|f|f.area=="log")){
        history::mark_duplicates(&tx)?;
    }
    let (docs, chunks) = update_meta_counts(&tx)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok((con,prepared.len()+added,skipped,removed.len()+expired,docs,chunks))
}

fn proposal_visible(cfg:&Config,path:&Path) -> bool {
    if cfg.is_excluded(&cfg.rel(path)) {return false;}
    if cfg.exclude_res.is_empty() {return true;}
    fs::read_to_string(path).ok().and_then(|s|shapes::split_frontmatter(&s).0)
        .is_some_and(|fm|target_visible(cfg,&fm))
}
fn target_visible(cfg:&Config,fm:&shapes::Fm) -> bool {
    let target=shapes::fm_str(fm,"target");
    !cfg.is_excluded(&target) && !config::canonical_rel_inside(&cfg.root,&target).is_some_and(|p|cfg.is_excluded(&p))
}

pub(crate) fn walk_indexable(cfg:&Config)->Vec<WalkFile> {scoped_files(cfg,"all")}
pub(super) fn scoped_files(cfg:&Config,scope:&str)->Vec<WalkFile> {
    let off=cfg.plug_off();
    dedup_corpus(config::walk_scoped(cfg,Some(scope)).into_iter().filter(|f|match f.area.as_str(){
        "proposal"=>proposal_visible(cfg,&f.path), "log"=>!off, _=>true,
    }).collect())
}

pub fn build(cfg: &Config, full: bool, include_books_full: bool) -> Result<BuildStats, String> {
    if !cfg.shape_ok() { return Err(format!("unknown shape_version {} (supported: {:?})", cfg.shape_version, config::SUPPORTED_SHAPES)); }
    if cfg.tools.iter().any(|t|!plain_path(&cfg.root,&cfg.rel(&t.dir))) {return Err("unsafe tool root".into());}
    let rule_ids = fs::read_to_string(cfg.self_dir().join("RULES.md")).map(|t| shapes::parse_rules(&t).ids).unwrap_or_default();
    let (mut con, indexed, skipped, removed, total_docs, total_chunks) = sync_db(cfg, &cfg.index_path(), walk_indexable(cfg), &rule_ids, true, full)?;

    let visible=|p:&Path| !cfg.is_excluded(&cfg.rel(p)) && p.symlink_metadata().is_ok_and(|m|m.is_file());
    let mut alias_config=cfg.clone();
    alias_config.aliases_paths.retain(|rel|visible(&cfg.root.join(rel)));
    let mut amap = tokenize::load_standalone_aliases(&alias_config);
    for t in &cfg.tools {
        for ent in fs::read_dir(t.dir.join("dict")).ok().into_iter().flatten().flatten() {
            if visible(&ent.path()) && ent.path().extension().and_then(|s| s.to_str()) == Some("md") {
                if let Some(fm) = fs::read_to_string(ent.path()).ok().and_then(|s| shapes::split_frontmatter(&s).0) {
                    let mut g = vec![shapes::fm_str(&fm, "title")]; g.extend(shapes::fm_list(&fm, "aliases"));
                    tokenize::merge_alias_group(&mut amap, &g);
                }
            }
        }
    }
    let aj: BTreeMap<String, Vec<String>> = amap.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect();
    con.execute("INSERT OR REPLACE INTO meta(key, value) VALUES('aliases', ?1)", [serde_json::to_string(&aj).unwrap_or_else(|_| "{}".into())]).map_err(|e| e.to_string())?;
    let (bi, bc) = if !cfg.books.is_empty() {
        let (_, i, _, _, _, c) = sync_db(cfg, &cfg.books_index_path(), config::walk_books(cfg), &HashSet::new(), false, include_books_full)?; (i, c)
    } else { (0, 0) };
    write_index_md(cfg, &mut con, false)?; write_playbooks_indices(cfg)?; mirror_skills(cfg)?;
    crate::cmd::memory::refresh(cfg)?;
    Ok(BuildStats { indexed_files: indexed, skipped_files: skipped, removed_files: removed, total_docs, total_chunks, books_indexed: bi, books_chunks: bc })
}

pub fn index_one_file(cfg: &Config, rel: &str) -> Result<bool, String> {
    if !cfg.shape_ok() {return Err("unknown shape_version; previous index preserved".into());}
    if cfg.plug_off() || !cfg.index_path().is_file() {return Ok(false);}
    let Some(rel)=config::canonical_rel_inside(&cfg.root,rel) else {return Ok(false)};
    let Some((area,sub,tool))=config::classify_rel(cfg,&rel) else {return Ok(false)};
    if area=="proposal" && sub!="pending" {return Ok(false);}
    let (record,memory)=(area=="record",area=="memory");
    let mut con=store::open_rw(&cfg.index_path())?;
    // A full index or review can be writing independently of the hooks.
    con.busy_timeout(std::time::Duration::from_secs(5)).map_err(|e|e.to_string())?;
    let tx=con.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    if !store::is_v2_schema(&tx) {return Err("outdated or unavailable index".into());}
    let path=cfg.root.join(&rel);
    let prepared=match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && area=="proposal" && !proposal_visible(cfg,&path)=>None,
        Ok(meta) if meta.is_file()=>{
            let (mtime_ns,size)=config::meta_stat(&meta);
            let wf=WalkFile{path,rel:rel.clone(),area,sub,tool,mtime_ns,size};
            let ids=fs::read_to_string(cfg.self_dir().join("RULES.md")).map(|t|shapes::parse_rules(&t).ids).unwrap_or_default();
            Some(prepare_file(cfg,&wf,&ids).ok_or("unreadable file; previous index preserved")?)
        }
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
        _=>return Err("invalid file or metadata unavailable; previous index preserved".into()),
    };
    delete_file_rows(&tx,&rel,true)?;
    if let Some(pf)=prepared {insert_prepared(&tx,&pf,true)?;}
    if record {resolve_supersedes(&tx).map_err(|e|e.to_string())?;}
    update_meta_counts(&tx)?;
    tx.commit().map_err(|e|e.to_string())?;
    if memory {
        crate::cmd::memory::refresh(cfg)?;
        write_index_md(cfg,&mut con,true)?;
    }
    Ok(true)
}

// Configurable reports cannot replace sources or grow through a linked target.
fn check_page(cfg:&Config, path:&Path) -> Result<(),String> {
    let rel=cfg.rel(path);
    if !plain_path(&cfg.root,&rel) || path!=cfg.root.join(&rel) || cfg.is_excluded(&rel) || cfg.memory_key(&rel).is_some() || config::classify_rel(cfg,&rel).is_some()
        || config::is_protected(&cfg.policy(),&rel) || config::is_protected(&cfg.head_policy().0,&rel) {
        return Err("report path is unsafe, protected, excluded or a source file".into());
    }
    Ok(())
}
pub(crate) fn write_page(cfg:&Config, path:&Path, text:&str, append:bool) -> Result<(),String> {
    check_page(cfg,path)?;
    let mut body=if append && path.try_exists().map_err(|e|e.to_string())? {
        fs::read_to_string(path).map_err(|e|e.to_string())?
    } else {String::new()};
    body.push_str(text);
    store::runtime::publish_bytes(path,body.as_bytes()).map_err(|e|e.to_string())
}

pub(crate) const EDITED_PAGE:&str="entryplug: memory indexed, edited or unverified directory page preserved. Review local changes before running plug index.";
fn write_index_md(cfg: &Config, db: &mut Connection, automatic: bool) -> Result<(), String> {
    let path=cfg.index_md_path();
    check_page(cfg,&path)?;
    // Serialize page publication with the projection. A hook may only replace
    // the last generated bytes. Explicit indexing also adopts legacy pages.
    let con=db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|e|e.to_string())?;
    let previous=if automatic {
        let expected=con.query_row("SELECT value FROM meta WHERE key='index_md_sha256'",[],|r|r.get::<_,String>(0)).ok();
        let old=fs::read(&path).map_err(|_|EDITED_PAGE)?;
        if expected!=Some(util::sha256_hex(&old)) {return Err(EDITED_PAGE.into());}
        Some(old)
    }else{None};
    let page=render_index_md(cfg,&con)?;
    if previous.as_deref()!=Some(page.as_bytes()) {
        store::runtime::publish_if(&path,page.as_bytes(),true,||{
            if let Some(old)=&previous {
                if fs::read(&path)?!=*old {return Err(std::io::Error::other(EDITED_PAGE));}
            }
            Ok(())
        }).map_err(|e|e.to_string())?;
        con.execute("INSERT OR REPLACE INTO meta VALUES('index_md_sha256',?)",[util::sha256_hex(page.as_bytes())]).map_err(|e|e.to_string())?;
    }
    con.commit().map_err(|e|e.to_string())
}
fn render_index_md(cfg: &Config, con: &Connection) -> Result<String, String> {
    let mut lines = vec![format!("# {} — Active-Heads Index · entryplug {}", cfg.root.file_name().and_then(|s| s.to_str()).unwrap_or("repo"), util::VERSION), String::new()];
    let mut used = lines[0].len() + 2;
    let mut push = |l: String, force: bool| -> bool {
        if !force && used + l.len() + 1 > INDEX_MD_CAP { return false; }
        used += l.len() + 1; lines.push(l); true
    };
    let mut st = con.prepare("SELECT f.area, f.file, COALESCE(c.title, f.doc), COALESCE(c.kind, f.area) FROM files f LEFT JOIN chunks c ON c.file = f.file AND c.rowid = (SELECT MIN(rowid) FROM chunks WHERE file = f.file) WHERE f.area IN ('dict','playbook','manual','memory') AND COALESCE(c.kind,'') NOT IN ('memory:retired','memory:archived','memory:candidate','memory:pending') ORDER BY f.area, f.file").map_err(|e| e.to_string())?;
    let rows: Vec<(String, String, String, String)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    let rows: Vec<_>=rows.into_iter().filter(|(area,file,_,_)|area!="memory" ||
        (cfg.memory_key(file).is_some_and(config::memory_leaf) && plain_path(&cfg.root,file) && !cfg.is_excluded(file) &&
         fs::read_to_string(cfg.root.join(file)).is_ok_and(|s|crate::cmd::memory::active(&s)))).collect();
    if !rows.is_empty() {
        push("## Knowledge & Equipment".into(), true);
        let mut remaining=rows.len();
        let mut bytes=0;
        for (a, f, t, k) in rows {
            let row=format!("- [{}]({}) `{}`", t,f,k);
            bytes+=row.len()+1;
            if (a=="memory" && bytes>INDEX_MD_CAP/2) || !push(row,false) {break;}
            remaining-=1;
        }
        if remaining>0 {push(format!("_+{remaining} available via plug search._"),true);}
        push(String::new(), true);
    }
    let mut rst = con.prepare(&format!("SELECT file, date, tool, kind, situation, verdict FROM {} WHERE superseded_by = '' AND NOT retired ORDER BY date DESC, file DESC",store::RECORDS)).map_err(|e| e.to_string())?;
    let recs: Vec<(String, String, String, String, String, String)> = rst.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).map_err(|e| e.to_string())?.filter_map(Result::ok).collect();
    if !recs.is_empty() {
        push(format!("## Visible records with no visible replacement ({})", recs.len()), true);
        let mut shown = 0;
        for (f, d, t, k, s, v) in &recs {
            if !push(format!("- {} `{}` [{}] ({}) — {}", d, f, t, k, compact_excerpt(if v.is_empty() { s } else { v })), false) { break; }
            shown += 1;
        }
        if shown < recs.len() { lines.push(format!("\n_... +{} older visible records in `{}` (query via `plug search` / MCP)_", recs.len() - shown, cfg.index_rel)); }
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

fn write_playbooks_indices(cfg: &Config) -> Result<(), String> {
    let pending: Vec<String> = fs::read_dir(cfg.proposals_dir().join("pending")).ok().into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md") && !p.is_symlink() && proposal_visible(cfg,p)).map(|p| cfg.rel(&p)).collect();
    for t in &cfg.tools {
        let pdir = t.dir.join("playbooks");
        let dest=pdir.join("INDEX.md");
        if !plain_path(&cfg.root,&cfg.rel(&dest)) || !pdir.is_dir() || cfg.is_excluded(&cfg.rel(&dest)) { continue; }
        let mut ps: Vec<_> = fs::read_dir(&pdir).ok().into_iter().flatten().flatten().map(|e| e.path()).collect();
        ps.sort();
        let rows: Vec<_> = ps.into_iter().filter_map(|p| {
            let n = p.file_name()?.to_str()?.to_string();
            if !n.ends_with(".md") || n.eq_ignore_ascii_case("INDEX.md") || p.is_symlink() || cfg.is_excluded(&cfg.rel(&p)) { return None; }
            let fm = shapes::split_frontmatter(&fs::read_to_string(&p).ok()?).0.unwrap_or_default();
            let title = shapes::fm_str(&fm, "title");
            Some((n.clone(), if title.is_empty() { n } else { title }, shapes::fm_str(&fm, "stance"), shapes::fm_str(&fm, "situation")))
        }).collect();
        store::runtime::publish_bytes(&dest, entries::render_playbooks_index(&t.name, &rows, &pending).as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

// Reject links in every component, including a dangling destination, before
// resolving the path. A repository mirror must never reach a user's home skills.
pub(crate) fn plain_path(root:&Path, rel:&str) -> bool {
    let regular=|m:&fs::Metadata|{
        #[cfg(windows)]
        {use std::os::windows::fs::MetadataExt; if m.file_attributes()&0x400!=0 {return false;}}
        m.is_file() || m.is_dir()
    };
    if !root.is_absolute() || !root.symlink_metadata().is_ok_and(|m|regular(&m) && m.is_dir()) {return false;}
    let mut path=root.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part.ends_with(['.',' ']) || part.contains([':', '\\']) || part.eq_ignore_ascii_case(".git") {return false;}
        path.push(part);
        match path.symlink_metadata() {
            Ok(m) if regular(&m)=>{},
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
            _=>return false,
        }
    }
    config::canonical_rel_inside(root,rel).as_deref()==Some(rel)
}

pub fn mirror_skills(cfg:&Config) -> Result<Vec<String>,String> { mirror(cfg,true) }
// The install planner checks the same sources, destinations and inventory
// without taking a write lock. Publication repeats validation under its lock.
pub(crate) fn mirror(cfg:&Config, publish:bool) -> Result<Vec<String>,String> {
    let err=|e:std::io::Error|e.to_string();
    let policy=cfg.policy();
    let (head,_)=cfg.head_policy();
    let writable=|rel:&str|plain_path(&cfg.root,rel) && !cfg.is_excluded(rel)
        && !config::is_protected(&policy,rel) && !config::is_protected(&head,rel);
    let dirs:BTreeSet<_>=cfg.pilots.values().filter(|p|!p.skills.is_empty())
        .map(|p|p.skills.replace('\\',"/").trim_end_matches('/').to_string()).collect();
    let manifest=cfg.kb_dir().join("mirrored.json");
    if !writable(&cfg.rel(&manifest)) || dirs.iter().any(|d|!writable(d)) {
        return Err("unsafe skill mirror location".into());
    }
    let mut desired=BTreeMap::new();
    for t in &cfg.tools {
        if t.name.contains(['/', '\\']) || !plain_path(&cfg.root,&t.name) {return Err("invalid skill name".into());}
        let src=t.dir.join("SKILL.md");
        let source=cfg.rel(&src);
        if cfg.is_excluded(&source) {continue;}
        if !plain_path(&cfg.root,&source) {return Err("unsafe skill source".into());}
        if !src.is_file() {continue;}
        let bytes=fs::read(&src).map_err(err)?;
        for dir in &dirs {
            let base=format!("{dir}/{}",t.name);
            if !writable(&base) {return Err("unsafe or protected skill directory".into());}
            desired.insert(format!("{base}/SKILL.md"),bytes.clone());
            if dir.ends_with(".agents/skills") {
                let allow=shapes::split_frontmatter(&String::from_utf8_lossy(&bytes)).0
                    .is_none_or(|f|!shapes::fm_str(&f,"disable-model-invocation").eq_ignore_ascii_case("true"));
                desired.insert(format!("{base}/agents/openai.yaml"),format!("policy:\n  allow_implicit_invocation: {allow}\n").into_bytes());
            }
        }
    }
    if desired.keys().any(|p|!writable(p)) {return Err("unsafe or protected skill destination".into());}
    let lock=cfg.kb_dir().join("mirrors.lock");
    if !writable(&cfg.rel(&lock)) || lock.is_dir() {return Err("unsafe mirror lock".into());}
    let _lock=publish.then(||store::runtime::state_lock(&cfg.kb_dir(),"mirrors.lock")).transpose().map_err(err)?;
    let state=match fs::read(&manifest) {
        Ok(bytes)=>serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|_|"invalid mirror inventory")?,
        Err(e) if e.kind()==std::io::ErrorKind::NotFound=>serde_json::json!({}),
        Err(e)=>return Err(e.to_string()),
    };
    // The old list names directories. It grants no authority to replace or
    // remove anything. Identical installed copies can still be adopted below.
    let mut prior:BTreeMap<String,String>=if let Some(old)=state.as_array() {
        if old.iter().any(|entry|!entry.as_str().is_some_and(|s|desired.contains_key(&format!("{s}/SKILL.md")))) {
            eprintln!("mirror: retained unverified legacy copies for manual review");
        }
        BTreeMap::new()
    } else {serde_json::from_value(state).map_err(|_|"invalid mirror inventory")?};
    let mut next=BTreeMap::new();
    for (rel,bytes) in desired {
        let dest=cfg.root.join(&rel);
        let known=prior.remove(&rel);
        let digest=util::sha256_hex(&bytes);
        let changed=match fs::read(&dest) {
            Ok(old) if old==bytes=>false,
            Ok(old) if known.as_deref()==Some(&util::sha256_hex(&old))=>true,
            Ok(_)=>{eprintln!("mirror: preserved a locally edited skill file");continue;}
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>true,
            Err(e)=>return Err(e.to_string()),
        };
        if publish && changed {store::runtime::publish_bytes(&dest,&bytes).map_err(err)?;}
        next.insert(rel,digest);
    }
    if !publish {return Ok(dirs.into_iter().collect());}
    for (rel,digest) in prior {
        let Some(base)=rel.strip_suffix("/SKILL.md").or_else(||rel.strip_suffix("/agents/openai.yaml")) else {continue};
        let Some((dir,_))=base.rsplit_once('/') else {continue};
        if !dirs.contains(dir) || !writable(base) || !writable(&rel) {continue;}
        let path=cfg.root.join(&rel);
        match fs::read(&path) {
            Ok(old) if util::sha256_hex(&old)==digest=>{
                fs::remove_file(&path).map_err(err)?;
                if rel.ends_with("/agents/openai.yaml") {let _=fs::remove_dir(path.parent().unwrap());}
                let _=fs::remove_dir(cfg.root.join(base)); // empty directories only
            }
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>{},
            _=>eprintln!("mirror: preserved a locally edited or unreadable retired skill file"),
        }
    }
    store::runtime::publish(&manifest,&next).map_err(err)?;
    Ok(dirs.into_iter().collect())
}

pub fn stale_lag(cfg: &Config) -> Option<String> {
    let con = store::open_ro(&cfg.index_path()).ok()?;
    if !store::is_v2_schema(&con) { return Some("older schema (needs rebuild)".into()); }
    if !stale_spills(cfg,&con).is_ok_and(|stale|stale.is_empty()) {return Some("legacy attachment changed or unavailable".into());}
    store::search::source_state(cfg,&con,"all").ok()?.1
}
