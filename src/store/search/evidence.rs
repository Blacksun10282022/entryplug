//! Only revisit the visible winners. No resident text cache or changes to the default ranking.
use super::{Config, Connection, SearchRow, store, tokenize};
use crate::domain::shapes::parse_day;
use chrono::NaiveDate;
use serde::Serialize;

// A second request with identical parameters can only expand the first set.
// Keep the caller's k bound. Diverse sources matter more than multiple sections
// of the same record on this pass. Rank and age have short grace periods.
pub(super) fn additional(rows: Vec<(usize,&SearchRow)>, anchor: NaiveDate, k:usize) -> Vec<(usize,&SearchRow)> {
    let mut ranked: Vec<_>=rows.into_iter().enumerate().map(|(i,item)| {
        let days=parse_day(&item.1.date).map(|d| (anchor-d).num_days()).filter(|&n| n>=0).unwrap_or(30);
        ((i as i64+k as i64+5)*(days+4),item)
    }).collect();
    ranked.sort_by_key(|r| r.0);
    let mut docs=std::collections::HashSet::new();
    ranked.into_iter().map(|(_,r)|r).filter(|(_,row)|docs.insert(&row.doc)).take(k).collect()
}

#[derive(Debug,Clone,Serialize)]
pub struct Preview {
    pub line: usize,
    pub kind: &'static str,
    pub text: String,
    #[serde(skip_serializing_if="Option::is_none")]
    pub previous: Option<String>,
}

// ASCII identifiers are whole words. CJK phrases may start inside a longer run.
// ASCII-only folding keeps the offsets usable on the original UTF-8 slice.
fn locate(line: &str, term: &str) -> Option<usize> {
    let boundary = |ch: Option<char>| ch.is_none_or(|c| !c.is_ascii_alphanumeric());
    line.rmatch_indices(term).find_map(|(i,_)| {
        let left = !term.as_bytes().first()?.is_ascii_alphanumeric() || boundary(line[..i].chars().next_back());
        let right = !term.as_bytes().last()?.is_ascii_alphanumeric() || boundary(line[i+term.len()..].chars().next());
        (left && right).then_some(i)
    })
}

fn window(line:&str, pos:usize) -> String {
    let left=if pos==line.len() {157} else {49};
    let start=line[..pos].char_indices().rev().nth(left).map_or(0,|(i,_)|i);
    let end=line[start..].char_indices().nth(158).map_or(line.len(),|(i,_)|start+i);
    format!("{}{}{}",if start>0 {"…"} else {""}, &line[start..end], if end<line.len() {"…"} else {""})
}

fn focus<'a>(lines: impl Iterator<Item=&'a str>, first:usize, q:&str) -> Option<Preview> {
    let query=q.trim().to_ascii_lowercase();
    if query.is_empty() { return None; }
    let tokens=tokenize::tokenize_text(&query);
    let mut terms=Vec::new();
    for word in tokens.split_whitespace().take(40) {
        if !terms.contains(&word) { terms.push(word); }
    }
    let mut best=None;
    let mut high=0;
    let mut prior="";
    for (offset,raw) in lines.enumerate() {
        let raw=raw.trim();
        let previous=std::mem::replace(&mut prior,raw);
        if raw.is_empty() { continue; }
        let line=raw.to_ascii_lowercase();
        let direct=locate(&line,&query);
        let mut hits=terms.iter().filter_map(|term| locate(&line,term));
        let (score,pos)=if let Some(i)=direct { (terms.len()+1,i) }
            else if let Some(i)=hits.next() { (1+hits.count(),i) }
            else { (0,raw.len()) };
        if score>=high {
            high=score;
            best=Some((first+offset,raw,pos,previous));
        }
    }
    let (line,raw,pos,previous)=best?;
    // Keep short qualifiers on the line immediately above a match, including negations.
    let previous=(!previous.is_empty() && previous.chars().count()<=64 && high!=1).then(||previous.to_string());
    let kind=if high==0 { "section end" } else if high>terms.len() {"match"} else {"term"};
    Some(Preview {line,kind,text:window(raw,pos),previous})
}

pub(super) fn preview(cfg:&Config, db:&Connection, row:&mut SearchRow, query:&str, endings:&mut super::HashSet<String>) -> Option<Preview> {
    let truncated=row.excerpt.ends_with('…');
    // Some databases contain excerpts only, redactions, partial proposals, or generated
    // headers. Never expand these, or a semantic subwindow that starts within a line.
    if row.scope!="tools" || !(matches!(row.kind.as_str(),"record"|"note"|"memory") || row.kind.starts_with("memory:"))
        || (!truncated && (row.record_status.is_none() || endings.contains(&row.file))) || row.id.ends_with("#choice") || row.id.contains('~')
        || row.lstart<1 || row.lend<row.lstart { return None; }
    let hash:String=db.query_row("SELECT sha1 FROM files WHERE file=? AND area IN ('record','memory') AND size<=2097152",
        [&row.file],|r|r.get(0)).ok()?;
    if !store::index::plain_path(&cfg.root,&row.file) { return None; }
    // A replacement after the stat can be much larger than the indexed file.
    use std::io::Read;
    let mut text=String::new();
    std::fs::File::open(cfg.root.join(&row.file)).ok()?.take(2_097_153).read_to_string(&mut text).ok()?;
    if text.len()>2_097_152 { return None; }
    if row.lstart==1 && text.trim_start_matches('\u{feff}').starts_with("---") { return None; }
    if crate::util::sha1_hex(text.as_bytes())!=hash { return None; }
    let first=row.lstart as usize;
    let preview=truncated.then(||focus(text.lines().take(row.lend as usize).skip(first-1),first,query)).flatten();
    // A later amendment may omit the query entirely. Keep it outside the matched
    // range, once per record, and never infer that the final line is authoritative.
    if row.record_status.is_some() && endings.insert(row.file.clone()) {
        let body=text.trim_end();
        let tail=body.rsplit('\n').next()?.trim();
        let end=window(tail,tail.len());
        let suffix=end.trim_start_matches('…');
        if !suffix.is_empty() && !row.excerpt.ends_with(suffix) && !preview.as_ref().is_some_and(|p|p.text.ends_with(suffix)) {
            row.document_end=Some(Preview{line:body.lines().count(),kind:"file end",text:end,previous:None});
        }
    }
    let mut p=preview?;
    if p.previous.as_ref().is_some_and(|s|row.excerpt.contains(s)) { p.previous=None; }
    // When the file end concerns something else, the excerpt's broad range
    // alone is insufficient to cite the actual match.
    (p.kind=="match" || !row.excerpt.contains(&p.text) || p.previous.is_some()).then_some(p)
}
