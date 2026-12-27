//! Only revisit the visible winners. No resident text cache.
use super::{Config, Connection, SearchRow, store, tokenize};
use crate::domain::shapes::parse_day;
use chrono::NaiveDate;
use serde::Serialize;

// A second request with identical parameters can only expand the first set.
// Keep the caller's k bound. Diverse sources matter more than multiple sections
// of the same record on this pass. Rank and age have short grace periods.
pub(super) fn additional(rows: Vec<(usize,&SearchRow)>, anchor: NaiveDate, k:usize, mut current:impl FnMut(&SearchRow)->bool) -> Vec<(usize,&SearchRow)> {
    let mut ranked: Vec<_>=rows.into_iter().enumerate().map(|(i,item)| {
        let days=parse_day(&item.1.date).map(|d| (anchor-d).num_days()).filter(|&n| n>=0).unwrap_or(30);
        ((i as i64+k as i64+5)*(days+4),item)
    }).collect();
    ranked.sort_by_key(|r| r.0);
    let mut docs=std::collections::HashSet::new();
    ranked.into_iter().map(|(_,r)|r).filter(|(_,row)|docs.insert(row.group()) && current(row)).take(k).collect()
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
    let query=decision_subject(q).unwrap_or(q).trim().to_ascii_lowercase();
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
    let previous=(!previous.is_empty() && previous.chars().count()<=64 && (high!=1 || high>terms.len())).then(||previous.to_string());
    let kind=if high==0 { "section end" } else if high>terms.len() {"match"} else {"term"};
    Some(Preview {line,kind,text:window(raw,pos),previous})
}

// A same-length edit can preserve the timestamp. Reuse the verified bytes for
// previews. Large records are still searchable but never expanded into previews.
pub(super) fn verified(cfg:&Config, db:&Connection, file:&str, area:&str) -> Option<String> {
    use std::io::Read;
    use sha1::{Digest, Sha1};
    let (hash,size):(String,u64)=db.query_row("SELECT sha1,size FROM files WHERE file=? AND area=?",
        [file,area],|r|Ok((r.get(0)?,r.get(1)?))).ok()?;
    if !store::index::plain_path(&cfg.root,file) {return None;}
    let mut input=std::fs::File::open(cfg.root.join(file)).ok()?.take(size.saturating_add(1));
    if size>2_097_152 {
        let mut digest=Sha1::new();
        let n=std::io::copy(&mut input,&mut digest).ok()?;
        return (n==size && hex::encode(digest.finalize())==hash).then(String::new);
    }
    let mut text=String::new();
    input.read_to_string(&mut text).ok()?;
    (text.len() as u64==size && crate::util::sha1_hex(text.as_bytes())==hash).then_some(text)
}

pub(super) fn preview(cfg:&Config, db:&Connection, row:&mut SearchRow, query:&str, endings:&mut super::HashSet<String>, verified_record:Option<&str>) -> Option<Preview> {
    let truncated=row.excerpt.ends_with('…');
    let choice=row.id.ends_with("#choice");
    let need_endings=row.record_status.is_some() && !endings.contains(&row.file);
    // Some databases contain excerpts only, redactions, partial proposals, or generated
    // headers. Never expand these, or a semantic subwindow that starts within a line.
    if row.scope!="tools" || !(matches!(row.kind.as_str(),"record"|"note"|"memory") || row.kind.starts_with("memory:"))
        || (!need_endings && (choice || !truncated)) || row.id.contains('~')
        || row.lstart<1 || row.lend<row.lstart { return None; }
    let memory;
    let text=if let Some(text)=verified_record {text} else {
        memory=verified(cfg,db,&row.file,"memory")?;
        &memory
    };
    if text.is_empty() { return None; }
    if !choice && row.lstart==1 && text.trim_start_matches('\u{feff}').starts_with("---") { return None; }
    let first=row.lstart as usize;
    let preview=(!choice && truncated).then(||focus(text.lines().take(row.lend as usize).skip(first-1),first,query)).flatten();
    // A later amendment may omit the query entirely. Keep it outside the matched
    // range, once per record, and never infer that the final line is authoritative.
    if row.record_status.is_some() && endings.insert(row.file.clone()) {
        let body=text.trim_end();
        row.amendments=amendments(body, &row.excerpt, preview.as_ref(), choice);
        let body_has_tail={
            let mut ls=body.trim_start_matches('\u{feff}').lines();
            if ls.next().is_some_and(|l|l.trim()=="---") { ls.skip_while(|l|l.trim()!="---").nth(1).is_some() } else { true }
        };
        if !choice && body_has_tail {
            let tail=body.rsplit('\n').next()?.trim();
            let end=window(tail,tail.len());
            let suffix=end.trim_start_matches('…');
            if !suffix.is_empty() && !row.excerpt.ends_with(suffix) && !preview.as_ref().is_some_and(|p|p.text.ends_with(suffix)) {
                row.document_end=Some(Preview{line:body.lines().count(),kind:"file end",text:end,previous:None});
            }
        }
    }
    let mut p=preview?;
    if p.previous.as_ref().is_some_and(|s|row.excerpt.contains(s)) { p.previous=None; }
    // When the file end concerns something else, the excerpt's broad range
    // alone is insufficient to cite the actual match.
    (p.kind=="match" || !row.excerpt.contains(&p.text) || p.previous.is_some()).then_some(p)
}


fn fence_marker(s:&str, i:usize, open:Option<(char,usize)>) -> Option<(char,usize)> {
    if s=="---" && (i==0 || open==Some(('-',3))) { return Some(('-',3)); }
    let ch=s.chars().next()?;
    if !matches!(ch,'`'|'~') { return None; }
    let len=s.bytes().take_while(|&b| b==ch as u8).count();
    if len<3 { return None; }
    let rest=&s[len..];
    if let Some((och,olen))=open {
        (och==ch && len>=olen && rest.trim().is_empty()).then_some((ch,len))
    } else {
        (ch=='~' || !rest.contains('`')).then_some((ch,len))
    }
}

fn plain_mask(s:&str) -> Vec<bool> {
    let bytes=s.as_bytes();
    let mut plain=vec![false; bytes.len()];
    let mut stack=Vec::new();
    let mut i=0;
    while i<bytes.len() {
        let ch=s[i..].chars().next().unwrap();
        let clen=ch.len_utf8();
        if ch=='`' {
            let run=bytes[i..].iter().take_while(|&&b| b==b'`').count();
            let mut j=i+run;
            let mut close=None;
            while j<bytes.len() {
                if bytes[j]==b'`' {
                    let k=bytes[j..].iter().take_while(|&&b| b==b'`').count();
                    if k==run { close=Some(j+k); break; }
                    j+=k;
                } else {
                    j+=1;
                }
            }
            i=close.unwrap_or(bytes.len());
            continue;
        }
        if ch=='\\' && stack.last()==Some(&'"') && matches!(bytes.get(i+1), Some(b'"'|b'\\')) {
            i+=2;
            continue;
        }
        if let Some(close_ch)=match ch { '“'=>Some('”'), '‘'=>Some('’'), '「'=>Some('」'), '『'=>Some('』'), _=>None } {
            stack.push(close_ch);
            i+=clen;
            continue;
        }
        if matches!(ch,'”'|'’'|'」'|'』') {
            if let Some(pos)=stack.iter().rposition(|&c| c==ch) { stack.truncate(pos); }
            i+=clen;
            continue;
        }
        if ch=='"' {
            if let Some(pos)=stack.iter().rposition(|&c| c=='"') { stack.truncate(pos); }
            else { stack.push('"'); }
            i+=1;
            continue;
        }
        if ch=='\'' {
            let prev_alnum=s[..i].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric());
            let next_alnum=s[i+1..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
            if stack.last()==Some(&'\'') {
                if !next_alnum { stack.pop(); }
                i+=1;
                continue;
            }
            if !prev_alnum {
                let has_close=s[i+1..].match_indices('\'').any(|(off,_)| {
                    s[i+1+off+1..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric())
                });
                if has_close {
                    stack.push('\'');
                    i+=1;
                    continue;
                }
            }
        }
        if stack.is_empty() { plain[i..i+clen].fill(true); }
        i+=clen;
    }
    plain
}

fn valid_cue(s:&str, m:regex::Match<'_>, plain:&[bool]) -> bool {
    if !plain[m.start()] { return false; }
    let bytes=m.as_str().as_bytes();
    if !bytes[0].is_ascii_alphabetic() { return true; }
    let left_ok=s[..m.start()].chars().next_back()
        .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c,'_'|'/'|'\\'));
    let last=bytes[bytes.len()-1];
    let right_ok=if last.is_ascii_alphabetic() {
        s[m.end()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric() && c!='_')
    } else if last==b'.' {
        s[m.end()..].chars().next().is_none_or(|c| !c.is_ascii_alphanumeric())
    } else {
        true
    };
    left_ok && right_ok
}

// These are leads, not instructions or proof of approval. Keep the direct hit,
// and preserve qualifiers with the last two distinct revision lines.
fn amendments(text:&str, excerpt:&str, matched:Option<&Preview>,choice:bool)->Vec<Preview>{
    static CUE:std::sync::OnceLock<regex::Regex>=std::sync::OnceLock::new();
    let cue=CUE.get_or_init(||regex::Regex::new(r"(?i)(?:更正|改口|改成|改为|撤回|取消|作废|纠正|修正|最终决定|以此为准|补充说明|correction|corrected|update[.: ：]|amended|retracted|withdrawn|revised|instead)").unwrap());
    let mut out=Vec::new();
    let mut fence=None;
    let mut prior="";
    let mut lines=text.trim_start_matches('\u{feff}').lines().enumerate().peekable();
    if lines.peek().is_some_and(|(_,s)|s.trim()=="---") {
        lines.next();
        if !lines.by_ref().any(|(_,s)|s.trim()=="---"){return out;}
    }
    while let Some((i,raw))=lines.next(){
        let s=raw.trim();
        let before=std::mem::replace(&mut prior,s);
        if let Some(marker)=fence_marker(s,i,fence){
            fence=if fence.is_none(){Some(marker)}else{None};
            prior="";
            continue;
        }
        if fence.is_some() || s.starts_with(['>','#']) || s.is_empty() || excerpt.contains(s) || !cue.is_match(s){continue;}
        let plain=plain_mask(s);
        let Some(m)=cue.find_iter(s).find(|&m| valid_cue(s,m,&plain)) else {continue;};
        let visible=window(s,m.start());
        if !choice && lines.peek().is_none() && window(s,s.len()).trim_start_matches('…').contains(visible.trim_matches('…')){continue;}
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
