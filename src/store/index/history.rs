//! Read-only projection of native messages and pre-v3 human-readable daily exports.
use super::*;
use crate::pilots::trace::mask_sensitive;
use regex::Regex;
use std::sync::OnceLock;

fn message_chunks(file:&str, doc:&str, title:&str, date:&str, series:&str, kind:&str, text:&str, first:usize) -> Vec<ChunkRow> {
    let mut out=Vec::new();
    let title_tok=tokenize::tokenize_text(title);
    let mut start=0;
    let mut line=first;
    // Windows are measured in characters so an unbroken CJK paragraph is searchable throughout.
    let chars:Vec<_>=text.char_indices().map(|(n,_)|n).chain([text.len()]).collect();
    while start+1<chars.len() {
        let end=(start+640).min(chars.len()-1);
        let piece=&text[chars[start]..chars[end]];
        let n=out.len()+1;
        let end_line=line+piece.lines().count().saturating_sub(1);
        push_chunk(&mut out,format!("{doc}#{n}"),doc,title,file,line,end_line,series.into(),"logs","",kind,date,series,
            compact_excerpt(piece),if n==1 {title_tok.clone()}else{String::new()},tokenize::tokenize_text(piece));
        out.last_mut().unwrap().passage=piece.into();
        if end==chars.len()-1 {break;}
        let next=end-64;
        line+=text[chars[start]..chars[next]].matches('\n').count();
        start=next;
    }
    if let Some(first)=out.first_mut(){
        let role=if kind=="log:user" || title.contains("· reported-user "){ "user" }else{ "assistant" };
        // Only collapse between export and native source. Two identical native messages
        // in one minute are still two separately addressable pieces of evidence.
        let stamp=if let Some(t)=title.get(..16).filter(|s|s.is_ascii()){
            t.replace('T'," ")
        }else{String::new()};
        if !stamp.is_empty() {
            first.original=Some(util::sha256_hex(format!("{series}\0{stamp}\0{role}\0{}",text.replace("\r\n","\n").trim()).as_bytes()));
        }
    }
    out
}

fn spill_hash(text:&str)->Option<&str>{
    static SPILL:OnceLock<Regex>=OnceLock::new();
    let re=SPILL.get_or_init(||Regex::new(r"(?m)^_\(长文本全文见 .粘贴/([a-f0-9]{12})\.txt.\)_\s*$").unwrap());
    Some(re.captures(text)?.get(1)?.as_str())
}

// A copied preview is part of the attachment, even if the original disappeared.
pub(crate) fn spill(cfg:&Config,pos:&str)->Option<String>{
    use std::io::Read;
    const MAX:u64=64*1024*1024;
    let hash=pos.strip_prefix("logs/粘贴/")?.strip_suffix(".txt")?;
    if hash.len()!=12 || !hash.bytes().all(|b|b.is_ascii_hexdigit()) || cfg.plug_off() || cfg.is_excluded(pos) {return None;}
    let root=cfg.logs_dir()?;
    let rel=format!("粘贴/{hash}.txt");
    let path=root.join(&rel);
    if cfg.is_excluded(&cfg.rel(&path)) || !plain_path(&root,&rel) || !path.is_file(){return None;}
    let mut body=String::new();
    fs::File::open(path).ok()?.take(MAX+1).read_to_string(&mut body).ok()?;
    (body.len() as u64<=MAX && (util::sha256_hex(body.as_bytes()).starts_with(hash) ||
        body.contains("\r\n") && util::sha256_hex(body.replace("\r\n","\n").as_bytes()).starts_with(hash))).then_some(body)
}

pub(crate) fn stale_spills(cfg:&Config,db:&Connection)->rusqlite::Result<HashSet<String>> {
    let mut st=db.prepare("SELECT DISTINCT file,pos FROM chunks WHERE file GLOB 'logs/*' AND pos GLOB 'logs/粘贴/*'")?;
    let mut stale=HashSet::new();
    let mut rows=st.query([])?;
    while let Some(r)=rows.next()? {
        if spill(cfg,&r.get::<_,String>(1)?).is_none() {stale.insert(r.get(0)?);}
    }
    Ok(stale)
}

pub(super) fn legacy(cfg:&Config,wf:&WalkFile,text:&str,date:&str)->(Vec<ChunkRow>,bool){
    let mut retry=false;
    static HEADER:OnceLock<Regex>=OnceLock::new();
    let re=HEADER.get_or_init(|| Regex::new(r"(?m)^## (\d\d:\d\d) · (claude-code|codex|antigravity) · ([^\r\n]+)").unwrap());
    let heads:Vec<_>=re.captures_iter(text).collect();
    let mut result=Vec::new();
    let mut line=1;
    let mut cursor=0;
    for (i,cap) in heads.iter().enumerate() {
        let start=cap.get(0).unwrap().end();
        let end=heads.get(i+1).map_or(text.len(), |x|x.get(0).unwrap().start());
        line+=text[cursor..start].matches('\n').count();
        cursor=start;
        let raw=text[start..end].trim();
        if raw.is_empty(){continue;}
        let spill=if let Some(hash)=spill_hash(raw) {
            let pos=format!("logs/粘贴/{hash}.txt");
            let Some(body)=spill(cfg,&pos) else {retry=true;continue;};
            Some((body,pos))
        }else{None};
        let raw=spill.as_ref().map_or(raw,|(text,_)|text.as_str());
        let raw=raw.strip_prefix("<USER_REQUEST>").and_then(|x|x.split_once("</USER_REQUEST>")).map(|(v,_)|v.trim()).unwrap_or(raw);
        if &cap[3]=="主人" && crate::privacy::Mode::default().observe(raw){return (Vec::new(),retry);}
        let automated=raw.starts_with("Another Claude session sent a message:") ||
            raw.starts_with("[Request interrupted") || raw.starts_with("<command-") || raw.starts_with("Base directory for this skill:") ||
            (raw.starts_with(['[','【'])&&["定时","我自己设的","scheduled","check-in","一次性","到点","巡检","轮询","闹钟触发","自动检查"].iter().any(|w|raw.chars().take(64).collect::<String>().contains(w)));
        let role=if automated {"automation"} else if &cap[3]=="主人" {"reported-user"} else {"reported-assistant"};
        let kind=if automated {"log:legacy"} else {"log"};
        let title=format!("{} {} · {} · {} [legacy]",date,&cap[1],&cap[2],role);
        let doc=format!("{}@{}",date,line);
        let (body,_)=mask_sensitive(raw);
        let mut chunks=message_chunks(&wf.rel,&doc,&title,date,&cap[2],kind,&body,line+2);
        if let Some((_,locator))=spill{
            for c in &mut chunks { c.lstart=line; c.lend=line+1; c.pos=locator.clone(); }
        }
        result.extend(chunks);
    }
    if heads.is_empty() && spill_hash(text).is_none(){
        result.extend(message_chunks(&wf.rel,date,date,date,"legacy","log",&mask_sensitive(text).0,1));
    }
    (result,retry)
}

pub(super) fn project(cfg:&Config, db:&Connection)->Result<(usize,usize),String>{
    let mut existing:HashMap<String,String>={
        let mut st=db.prepare("SELECT file,sha1 FROM files WHERE area='archive'").map_err(err)?;
        let rows=st.query_map([],|r|Ok((r.get(0)?,r.get(1)?))).map_err(err)?;
        rows.collect::<Result<_,_>>().map_err(err)?
    };
    let mut n=0;
    if let Some(path)=cfg.readable_archive().ok().filter(|p| p.is_file()) {
        let a=store::open_archive_ro(&path)?;
        let mut stmt=a.prepare("SELECT id,pilot,at,role,kind,body,status FROM messages WHERE role IN ('user','assistant') AND kind NOT IN ('progress','quote','automation','unattributed') AND body<>'' ORDER BY rowid").map_err(err)?;
        let mut rows=stmt.query([]).map_err(err)?;
        while let Some(r)=rows.next().map_err(err)? {
            let [id,pilot,at,role,kind,body,status]=[0,1,2,3,4,5,6].map(|i|r.get::<_,String>(i).unwrap_or_default());
            let file=format!("archive-v3/{id}.md");
            if cfg.is_excluded(&file){continue;}
            let title=format!("{at} · {pilot} · {role} · {kind} [{status}]");
            let hash=util::sha1_hex(format!("{title}\n{body}").as_bytes());
            let old=existing.remove(&file);
            if old.as_ref()==Some(&hash){continue;}
            if old.is_some(){delete_file_rows(db,&file,true)?;}
            let chunks=message_chunks(&file,&id,&title,at.get(..10).unwrap_or(""),&pilot,&format!("log:{role}"),&body,1);
            insert_prepared(db,&PreparedFile{file,sha1:hash,mtime_ns:0,size:body.len() as i64,area:"archive".into(),sub:pilot,tool:String::new(),doc:id,chunks,record:None,edges:vec![]},true)?;
            n+=1;
        }
    }
    for rel in existing.keys(){delete_file_rows(db,rel,true)?;}
    Ok((n,existing.len()))
}
fn err(e:rusqlite::Error)->String{e.to_string()}

// A legacy transcript remains a fallback. Exact matches become history-only. Recompute
// this reversible classification when either side changes, including a native deletion.
pub(super) fn mark_duplicates(db:&Connection)->Result<(),String>{
    db.execute_batch("UPDATE chunks SET kind='log' WHERE kind='log:duplicate' AND doc IN (
        SELECT l.doc FROM log_identity l WHERE l.native=0 AND NOT EXISTS(
        SELECT 1 FROM log_identity n WHERE n.native=1 AND n.original=l.original));
        UPDATE chunks SET kind='log:duplicate' WHERE kind='log' AND doc IN (
        SELECT l.doc FROM log_identity l WHERE l.native=0 AND EXISTS(
        SELECT 1 FROM log_identity n WHERE n.native=1 AND n.original=l.original));").map_err(err)
}
