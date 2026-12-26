//! Only revisit the visible winners. No resident text cache.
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
        row.amendments=amendments(body, &row.excerpt, preview.as_ref());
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


// These are leads, not instructions or proof of approval. Keep the direct hit,
// and preserve qualifiers with the last two distinct revision lines.
fn amendments(text:&str, excerpt:&str, matched:Option<&Preview>)->Vec<Preview>{
    static CUE:std::sync::OnceLock<regex::Regex>=std::sync::OnceLock::new();
    let cue=CUE.get_or_init(||regex::Regex::new(r"(?i)(?:更正|改口|改成|改为|撤回|取消|作废|纠正|修正|最终决定|以此为准|补充说明|(?:^|[\s。；：，、.!,;:*-])(?:correction\b|corrected\b|update[.: ]|amended\b|retracted\b|withdrawn\b|revised\b|instead\b))").unwrap());
    let mut out=Vec::new();
    let mut fence=None;
    let mut prior="";
    let mut lines=text.lines().enumerate().peekable();
    while let Some((i,raw))=lines.next(){
        let s=raw.trim();
        let before=std::mem::replace(&mut prior,s);
        if let Some(marker)=["---","~~~","```"].into_iter().find(|m|s.starts_with(m) && (*m!="---" || i==0 || fence==Some("---"))){
            if fence.is_none(){fence=Some(marker);}else if fence==Some(marker){fence=None;}
            continue;
        }
        if fence.is_some() || s.starts_with(['>','#']) || s.is_empty() || lines.peek().is_none() || excerpt.contains(s){continue;}
        let Some(m)=cue.find(s) else {continue;};
        if s[..m.start()].contains(['“','"','`']) {continue;}
        let visible=window(s,m.start());
        if matched.is_some_and(|p| p.line==i+1 && p.text==visible){continue;}
        let previous=(!before.is_empty() && before.chars().count()<=64 && !before.starts_with('>')).then(||before.to_string());
        if out.len()==2 {out.remove(0);}
        out.push(Preview{line:i+1,kind:"possible revision",text:visible,previous});
    }
    out
}

pub(super) fn decision_subject(query:&str)->Option<&str>{
    let q=query.trim().trim_end_matches(['?','？','。']).trim_end();
    for suffix in ["最后是怎么定的","最终怎么定的","最后怎么定的","最终决定是什么","最后选了什么","最终选了什么","怎么拍板的","的最终决定","最后定了什么","怎么定的"] {
        if let Some(name)=q.strip_suffix(suffix) {
            let name=name.trim_end_matches([' ', '，',',','的']);
            if name!="项目" && name.chars().count()>=2 && !["不是","不要","别查","进度","进展"].iter().any(|v|name.contains(v)){return Some(name);}
        }
    }
    for prefix in ["what did we decide about ","what did we decide on ","final decision on ","what was decided for "]{
        if q.to_ascii_lowercase().starts_with(prefix){return Some(q[prefix.len()..].trim()).filter(|s|!s.is_empty());}
    }
    None
}
