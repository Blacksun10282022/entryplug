//! Derived sidecar only. The live projection supplies all result text and permissions.
use super::{encoder::{self, Encoder, Result, MAX_DIM}, filters, read_row, Config, SearchOpts, SearchRow, Visibility, COLUMNS, DECISION, EXTENSION};
use crate::store;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs;
use std::path::PathBuf;

pub use super::encoder::shutdown;
const CACHE: &str = "missing or invalid vector cache, run plug vectors build";
const INDEX: &str = "missing passage index, run plug index";
const INCOMPATIBLE: &str = "incompatible vector cache, run plug vectors build";
const BATCH: usize = 64;
const USAGE: &str = "usage: plug vectors build [--scope tools|memory|logs|corpus|tools,logs|all] [--history] [--python EXE --encoder FILE --model FILE --tokenizer FILE --device auto|cpu|cuda --prefix e5|none --batch-size N]";

fn cache_path(cfg: &Config) -> Result<PathBuf> {
    let dir = cfg.kb_dir().canonicalize().map_err(|_| INDEX)?;
    if !dir.starts_with(cfg.root.canonicalize().map_err(|_| INDEX)?) { return Err(CACHE); }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let candidate = dir.join(format!("vectors.sqlite{suffix}"));
        if fs::symlink_metadata(&candidate).is_ok_and(|m| !m.file_type().is_file()) { return Err(CACHE); }
    }
    let path = dir.join("vectors.sqlite");
    if path == cfg.index_path().canonicalize().map_err(|_| INDEX)? { return Err(CACHE); }
    Ok(crate::util::clean_path(&path))
}

// Restrict the source itself. In particular, virtual archive entries need no host path lookup.
fn eligible(sql: &mut String, opts: &SearchOpts) -> Vec<rusqlite::types::Value> {
    sql.push_str(&format!(" JOIN files f ON f.file=c.file LEFT JOIN {} r ON r.file=c.file
        WHERE f.area!='facts' AND c.kind!='facts' AND c.scope IN ('tools','logs','corpus')",store::RECORDS));
    let mut values = Vec::new();
    filters(sql, &mut values, opts, false);
    values
}

struct Passage {
    rowid: i64,
    file: String,
    sha1: String,
    chunk: String,
    start: i64,
    scope: String,
    text: String,
}

#[derive(Default, serde::Serialize)]
struct Stats {
    encoded: usize,
    reused: usize,
    dimension: usize,
    device: String,
}

fn flush(con: &Connection, encoder: &mut Encoder, batch: &mut Vec<Passage>, stats: &mut Stats) -> Result<()> {
    if batch.is_empty() { return Ok(()); }
    let texts: Vec<_> = batch.iter_mut().map(|p| std::mem::take(&mut p.text)).collect();
    let reply = encoder.encode(&texts, "passage")?;
    if stats.dimension == 0 { stats.dimension = reply.vectors[0].len(); }
    if stats.dimension != reply.vectors[0].len() { return Err(INCOMPATIBLE); }
    stats.device = reply.device;
    let mut save = con.prepare_cached("INSERT OR REPLACE INTO vectors(rowid,file,sha1,chunk,start,scope,data) VALUES(?,?,?,?,?,?,?)").map_err(|_| CACHE)?;
    for (p, vector) in batch.drain(..).zip(reply.vectors) {
        let data: Vec<u8> = vector.into_iter().flat_map(f32::to_le_bytes).collect();
        save.execute(params![p.rowid,p.file,p.sha1,p.chunk,p.start,p.scope,data]).map_err(|_| CACHE)?;
        stats.encoded += 1;
    }
    Ok(())
}

fn build(cfg: &Config, opts: &SearchOpts, encoder: &mut Encoder) -> Result<Stats> {
    let source = store::open_ro(&cfg.index_path()).map_err(|_| INDEX)?;
    source.execute_batch("BEGIN").map_err(|_| INDEX)?;
    if !store::is_v2_schema(&source) { return Err(INDEX); }
    let access = Visibility::new(cfg, super::source_state(cfg, &source, &opts.scope).map_err(|_| INDEX)?.0, &opts.scope,opts.history);
    let mut cache = store::open_rw(&cache_path(cfg)?).map_err(|_| CACHE)?;
    cache.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS info (id INTEGER PRIMARY KEY, model TEXT NOT NULL, dim INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS vectors (rowid INTEGER PRIMARY KEY, file TEXT NOT NULL,
            sha1 TEXT NOT NULL, chunk TEXT NOT NULL, start INTEGER NOT NULL, scope TEXT NOT NULL, data BLOB NOT NULL);
        CREATE TEMP TABLE seen (rowid INTEGER PRIMARY KEY);").map_err(|_| CACHE)?;
    // Publish a complete snapshot in one transaction. A failed helper preserves the last good cache.
    let tx = cache.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(|_| CACHE)?;
    let dimension: Option<usize> = tx.query_row("SELECT dim FROM info WHERE id=1 AND model=?",
        [&encoder.fingerprint], |r| r.get(0)).optional().map_err(|_| CACHE)?;
    if dimension.is_none() { tx.execute("DELETE FROM vectors", []).map_err(|_| CACHE)?; }
    let mut stats = Stats { dimension: dimension.unwrap_or(0), ..Stats::default() };
    let mut sql = String::from("SELECT c.rowid,c.file,f.sha1,c.id,c.lstart,substr(c.title,1,256),substr(p.body,1,8192),
        CASE WHEN c.kind='memory' OR c.kind LIKE 'memory:%' THEN 'memory' ELSE c.scope END,c.pos
        FROM chunks c JOIN passage_text p ON p.rowid=c.rowid");
    let values = eligible(&mut sql, opts);
    sql.push_str(" ORDER BY c.rowid");
    let mut reader = source.prepare(&sql).map_err(|_| INDEX)?;
    let mut rows = reader.query(params_from_iter(values)).map_err(|_| INDEX)?;
    let mut batch = Vec::with_capacity(BATCH);
    {
        let mut seen = tx.prepare("INSERT INTO seen VALUES(?)").map_err(|_| CACHE)?;
        let mut reusable = tx.prepare("SELECT 1 FROM vectors WHERE rowid=? AND file=? AND sha1=? AND chunk=? AND start=? AND scope=? AND length(data)=?").map_err(|_| CACHE)?;
        while let Some(r) = rows.next().map_err(|_| INDEX)? {
            let file: String = r.get(1).map_err(|_| INDEX)?;
            if !access.allows(&file) { continue; }
            let mut p = Passage { rowid:r.get(0).map_err(|_| INDEX)?, file, sha1:r.get(2).map_err(|_| INDEX)?,
                chunk:r.get(3).map_err(|_| INDEX)?, start:r.get(4).map_err(|_| INDEX)?, scope:r.get(7).map_err(|_| INDEX)?, text:String::new() };
            if !access.current(&p.file,&p.sha1,r.get_ref(8).map_err(|_| INDEX)?.as_str().map_err(|_| INDEX)?) { continue; }
            seen.execute([p.rowid]).map_err(|_| CACHE)?;
            if reusable.exists(params![p.rowid,p.file,p.sha1,p.chunk,p.start,p.scope,stats.dimension.saturating_mul(4)]).map_err(|_| CACHE)? {
                stats.reused += 1;
                continue;
            }
            let title: String = r.get(5).map_err(|_| INDEX)?;
            let body: String = r.get(6).map_err(|_| INDEX)?;
            p.text = if body.starts_with(&title) { body } else { format!("{title}\n{body}") };
            batch.push(p);
            if batch.len() == BATCH {
                flush(&tx, encoder, &mut batch, &mut stats)?;
                if stats.encoded % 1024 == 0 { eprintln!("vectors: {} encoded, {} reused",stats.encoded,stats.reused); }
            }
        }
        flush(&tx, encoder, &mut batch, &mut stats)?;
    }
    // Preserve other scopes for incremental builds. Query-time joins still validate every row.
    tx.execute("DELETE FROM vectors WHERE rowid NOT IN (SELECT rowid FROM seen) AND
        (?1='all' OR scope=?1 OR (?1='tools' AND scope='memory') OR (?1='tools,logs' AND scope IN ('tools','memory','logs')))",
        [&opts.scope]).map_err(|_| CACHE)?;
    tx.execute("INSERT OR REPLACE INTO info VALUES(1,?,?)", params![encoder.fingerprint,stats.dimension]).map_err(|_| CACHE)?;
    tx.commit().map_err(|_| CACHE)?;
    Ok(stats)
}

fn parse(cfg: &Config, args: &[String]) -> Result<Stats> {
    if !cfg.shape_ok() || args.first().map(String::as_str) != Some("build") { return Err(USAGE); }
    let mut opts = SearchOpts::default();
    let mut flags = HashMap::new();
    let mut args = args.iter().skip(1).map(String::as_str);
    while let Some(flag) = args.next() {
        match flag {
            "--history" => opts.history = true,
            "--scope" => opts.scope = args.next().ok_or(USAGE)?.into(),
            "--python" | "--encoder" | "--model" | "--tokenizer" | "--prefix" | "--device" | "--batch-size" => {
                flags.insert(&flag[2..], args.next().ok_or(USAGE)?);
            }
            _ => return Err(USAGE),
        }
    }
    if !matches!(opts.scope.as_str(), "tools" | "memory" | "logs" | "corpus" | "tools,logs" | "all") { return Err(USAGE); }
    encoder::using(cfg, &flags, |encoder| build(cfg, &opts, encoder))
}

pub fn run(cfg: &Config, args: &[String]) -> i32 {
    match parse(cfg, args) {
        Ok(stats) => { println!("{}",serde_json::json!(stats)); 0 }
        Err(reason) => { eprintln!("vectors: {reason}"); 1 }
    }
}

// Cosine is monotonic in this unsigned key. Ties prefer the earlier stable rowid.
type Rank = (u32, Reverse<i64>);
fn scores(bytes: &[u8], queries: &[Vec<f32>], scratch: &mut Vec<f32>) -> Result<()> {
    if bytes.len() != 4 * queries[0].len() { return Err(CACHE); }
    scratch.clear();
    scratch.extend(bytes.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())));
    let norm = scratch.iter().map(|x| x*x).sum::<f32>();
    if !(0.999..=1.001).contains(&norm) { return Err(CACHE); }
    Ok(())
}

fn rank(access: &Visibility, con: &Connection, opts: &SearchOpts, limit: usize, queries: &[Vec<f32>]) -> Result<Vec<Vec<SearchRow>>> {
    // The index can advance while the vector sidecar remains unchanged. A missing
    // or stale eligible row is an explicit fallback, never a silent partial ranking.
    let mut sql = String::from("SELECT c.rowid,c.file,CASE WHEN v.sha1=f.sha1 THEN v.data END,f.sha1,c.pos
        FROM chunks c LEFT JOIN dense.vectors v ON v.rowid=c.rowid AND v.file=c.file
        AND v.chunk=c.id AND v.start=c.lstart AND v.scope=CASE WHEN c.kind='memory' OR c.kind LIKE 'memory:%' THEN 'memory' ELSE c.scope END");
    let values = eligible(&mut sql, opts);
    let mut reader = con.prepare(&sql).map_err(|_| CACHE)?;
    let mut rows = reader.query(params_from_iter(values)).map_err(|_| CACHE)?;
    let mut heaps = vec![BinaryHeap::<Reverse<Rank>>::new(); queries.len()];
    let mut scratch = Vec::with_capacity(queries[0].len());
    while let Some(row) = rows.next().map_err(|_| CACHE)? {
        let file = row.get_ref(1).map_err(|_| CACHE)?.as_str().map_err(|_| CACHE)?;
        if !access.allows(file) { continue; }
        let rowid: i64 = row.get(0).map_err(|_| CACHE)?;
        let at=|i:usize| row.get_ref(i).map_err(|_| CACHE)?.as_str().map_err(|_| CACHE);
        let data=row.get_ref(2).map_err(|_| CACHE)?;
        if data==rusqlite::types::ValueRef::Null {
            if !access.current(file,at(3)?,at(4)?) {continue;}
            return Err("incomplete vector coverage for these filters, run plug vectors build");
        }
        let bytes = data.as_blob().map_err(|_| CACHE)?;
        scores(bytes, queries, &mut scratch)?;
        let mut checked = false;
        for (q, heap) in queries.iter().zip(&mut heaps) {
            let dot = q.iter().zip(&scratch).map(|(a,b)| a*b).sum::<f32>();
            let rank = Reverse(((dot.clamp(-1.,1.) + 1.).to_bits(), Reverse(rowid)));
            if heap.len() == limit && rank >= *heap.peek().unwrap() { continue; }
            if !checked {
                if !access.current(file,at(3)?,at(4)?) { break; }
                checked = true;
            }
            if heap.len() < limit { heap.push(rank); } else { *heap.peek_mut().unwrap() = rank; }
        }
    }
    if heaps[0].is_empty() { return Err("no current vectors for these filters, run plug vectors build"); }
    let mut read = con.prepare(&format!("{COLUMNS}{DECISION}, {EXTENSION} FROM chunks c LEFT JOIN {} r ON r.file=c.file WHERE c.rowid=?",store::RECORDS)).map_err(|_| INDEX)?;
    heaps.into_iter().map(|heap| {
        heap.into_sorted_vec().into_iter().map(|Reverse((_, Reverse(id)))|
            read.query_row([id], read_row).map_err(|_| INDEX)).collect()
    }).collect()
}

pub(super) fn retrieve(access: &Visibility, con: &Connection, opts: &SearchOpts, limit: usize) -> Result<Vec<Vec<SearchRow>>> {
    let cfg = access.cfg;
    let path = cache_path(cfg)?;
    if !path.is_file() { return Err(CACHE); }
    // ATTACH inherits the state connection's read-only open flags and query_only pragma.
    con.execute("ATTACH DATABASE ? AS dense", [path.to_str().ok_or(CACHE)?]).map_err(|_| CACHE)?;
    encoder::using(cfg, &HashMap::new(), |enc| {
        let dimension: usize = con.query_row("SELECT dim FROM dense.info WHERE id=1 AND model=?",
            [&enc.fingerprint], |r| r.get(0)).map_err(|_| INCOMPATIBLE)?;
        if !(1..=MAX_DIM).contains(&dimension) { return Err(INCOMPATIBLE); }
        let reply = enc.encode(&opts.queries, "query")?;
        if reply.vectors[0].len()!=dimension { return Err(INCOMPATIBLE); }
        rank(access, con, opts, limit, &reply.vectors)
    })
}

fn literal(text: &str, needle: &str) -> bool {
    let lower = text.to_lowercase();
    lower.match_indices(needle).any(|(at,_)| {
        let end = at+needle.len();
        !(needle.as_bytes()[0].is_ascii_alphanumeric() && at>0 && lower.as_bytes()[at-1].is_ascii_alphanumeric()
          || needle.as_bytes()[needle.len()-1].is_ascii_alphanumeric() && end<lower.len() && lower.as_bytes()[end].is_ascii_alphanumeric())
    })
}

// Reciprocal rank fusion is invariant to model score scale. Count a chunk once per source
// even when both the strict BM25 and the OR fallback find it. Protect literal matches.
pub(super) fn fuse(raw: &str, lexical: Vec<SearchRow>, vector: Vec<SearchRow>) -> Vec<SearchRow> {
    let needle = raw.trim().to_lowercase();
    // Opaque identifiers have no useful neighborhood. Preserve explicit pure vector search.
    if needle.len() >= 12 && needle.bytes().all(|b|b.is_ascii_alphanumeric()) &&
        needle.bytes().any(|b|b.is_ascii_digit()) && needle.bytes().any(|b|b.is_ascii_alphabetic()) {
        return lexical;
    }
    let mut indices = HashMap::new();
    let mut rows = Vec::<(bool, f64, SearchRow)>::new();
    for (items, weight) in [(lexical, 1.05), (vector, 1.0)] {
        let mut seen = HashSet::new();
        for row in items {
            let key = (row.file.clone(), row.id.clone());
            if !seen.insert(key.clone()) { continue; }
            let score = weight / (10. + seen.len() as f64);
            let slot = *indices.entry(key).or_insert(rows.len());
            if let Some(existing) = rows.get_mut(slot) { existing.1 += score; }
            else {
                let exact = !needle.is_empty() && [&row.title,&row.id,&row.excerpt,&row.chosen,&row.verdict,&row.outcome]
                    .iter().any(|v| literal(v, &needle));
                rows.push((exact,score,row));
            }
        }
    }
    rows.sort_by(|a,b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
    rows.into_iter().map(|(_,_,r)|r).collect()
}
