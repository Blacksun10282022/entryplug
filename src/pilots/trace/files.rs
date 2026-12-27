use super::{lineage::Links, parse, safe_id, scope, sources, util, Archive, Cursor, Fallible};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self,File};
use std::io::{BufRead,BufReader,Read,Seek,SeekFrom,Write};
use std::path::{Path,PathBuf};

const PREFIX:u64=4096;
const MAX_LINE:u64=32*1024*1024;
const SAMPLE:u64=4096;

fn anchor(f:&mut File,end:u64)->std::io::Result<String>{
    let len=end.min(SAMPLE) as usize;
    let mut buf=vec![0;len*2];
    f.seek(SeekFrom::Start(0))?;f.read_exact(&mut buf[..len])?;
    f.seek(SeekFrom::Start(end-len as u64))?;f.read_exact(&mut buf[len..])?;
    Ok(util::sha256_hex(&buf))
}

// Only Codex has disposable payloads whose tails cannot change project identity.
fn disposable_codex(b:&[u8])->bool{
    // The prefix can end halfway through an unrelated UTF-8 payload character.
    let s=String::from_utf8_lossy(&b[..b.len().min(256)]);
    let s=s.trim_start();
    // Only use a canonical top-level tag. Nested examples in turn metadata
    // must never make the outer workspace change look disposable.
    let Some(mut s)=s.strip_prefix('{') else{return false};
    if let Some(stamp)=s.strip_prefix(r#""timestamp":""#) {
        let Some((_,rest))=stamp.split_once("\",") else{return false};
        s=rest;
    }
    if let Some(number)=s.strip_prefix(r#""ordinal":"#) {
        let Some((n,rest))=number.split_once(',') else{return false};
        if n.parse::<u64>().is_err() {return false}
        s=rest;
    }
    let Some(s)=s.strip_prefix(r#""type":""#) else{return false};
    s.starts_with(r#"compacted","payload":{"#) || ["response_item","event_msg"].iter().any(|kind|
        s.strip_prefix(kind).and_then(|s|s.strip_prefix(r#"","payload":{"type":""#)).is_some_and(|t|{
        ["reasoning\"","function_call\"","function_call_output\"","custom_tool_call","token_count\"",
         "item_completed\"","item_started\"","web_search_call\"","image_generation_call\"","mcp_tool_call","exec_command_"]
        .iter().any(|p|t.starts_with(p))
    }))
}

enum Record { Json(Value), Skip, Malformed, Incomplete, End }
fn next(reader:&mut impl BufRead, pilot:&str, buf:&mut Vec<u8>)->std::io::Result<(Record,u64)>{
    buf.clear();
    let mut n=Read::by_ref(reader).take(PREFIX).read_until(b'\n',buf)? as u64;
    if n==0{return Ok((Record::End,0))}
    // Claude scope keys can be escaped or follow a large progress payload.
    // Parse the complete bounded row or revoke trust on a malformed/oversize row.
    let skip=pilot=="codex" && disposable_codex(buf);
    if buf.last()!=Some(&b'\n') && !skip {
        n+=Read::by_ref(reader).take(MAX_LINE-PREFIX).read_until(b'\n',buf)? as u64;
    }
    if buf.last()!=Some(&b'\n'){
        loop{
            let available=reader.fill_buf()?;
            if available.is_empty(){return Ok((Record::Incomplete,n))}
            let end=available.iter().position(|b|*b==b'\n');
            let used=end.map_or(available.len(),|i|i+1);
            reader.consume(used);n+=used as u64;
            if end.is_some(){return Ok((if skip{Record::Skip}else{Record::Malformed},n))}
        }
    }
    if skip || buf.iter().all(|b|b.is_ascii_whitespace()){return Ok((Record::Skip,n))}
    let data=buf.strip_prefix(&[239,187,191]).unwrap_or(buf);
    Ok((serde_json::from_slice(data).map(Record::Json).unwrap_or(Record::Malformed),n))
}

// A directory name identifies the conversation, never its workspace.
pub(super) enum Session<'a> {Unknown, Candidate(&'a str), Mapped(&'a str)}

// A rollout can be split between active and archived directories. A path,
// directory order or catalog row order is not a chronology. Queue only files
// with new bytes, keep independent sessions in discovery order, and inspect
// timestamps only when multiple changed files name the same native session.
struct Pending {path:PathBuf,mapped:Option<String>,job:bool,offset:u64}
#[derive(Default)]
pub(super) struct Batch {
    index:std::collections::HashMap<String,usize>,
    groups:Vec<Vec<Pending>>,
}
impl Batch {
    pub fn scan(&mut self,a:&mut Archive,pilot:&str,path:&Path,root:&str,session:Session<'_>,job:bool)->Fallible<()>{
        stream(a,pilot,path,root,session,job,Some(self))
    }
    pub fn finish(self,a:&mut Archive,pilot:&str,root:&str)->Fallible<()>{
        for mut group in self.groups {
            if group.len()>1 {group.sort_by_cached_key(|p|p.first_time(pilot));}
            for p in group {
                let session=p.mapped.as_deref().map_or(Session::Unknown,Session::Mapped);
                ingest(a,pilot,&p.path,root,session,p.job)?;
            }
        }
        Ok(())
    }
}
impl Pending {
    fn first_time(&self,pilot:&str)->Option<(std::time::SystemTime,Option<std::time::SystemTime>)>{
        let mut f=File::open(&self.path).ok()?;
        let fallback=f.metadata().ok().and_then(|m|m.created().or_else(|_|m.modified()).ok());
        f.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut input=BufReader::new(f.take(MAX_LINE));
        let mut buf=Vec::new();
        for _ in 0..32 {
            match next(&mut input,pilot,&mut buf).ok()?.0 {
                Record::Json(v) if v["type"]!="session_meta"=> {
                    if let Ok(t)=chrono::DateTime::parse_from_rfc3339(parse::field(&v,"timestamp")) {return Some((t.into(),fallback))}
                }
                Record::End|Record::Incomplete=>break,
                _=>{}
            }
        }
        fallback.map(|at|(at,fallback))
    }
}

pub(super) fn ingest(a:&mut Archive<'_>,pilot:&str,path:&Path,root:&str,session:Session<'_>,job:bool)->Fallible<()>{
    stream(a,pilot,path,root,session,job,None)
}
fn stream(a:&mut Archive<'_>,pilot:&str,path:&Path,root:&str,session:Session<'_>,job:bool,batch:Option<&mut Batch>)->Fallible<()>{
    let (known,mapped)=match session {
        Session::Unknown=>(None,false), Session::Candidate(id)=>(Some(id),false), Session::Mapped(id)=>(Some(id),true)
    };
    let Ok(mut file)=File::open(path) else {a.coverage.gaps+=1;return Ok(())};
    let meta=file.metadata()?;
    let length=meta.len();
    let stamp=format!("{:?}",meta.modified().ok());
    // Do not share a cursor with older readers that assume a saved offset implies trust.
    let version=if pilot=="claude-code" {"v3.5"}else{"v3.1"};
    let key=util::sha256_hex(format!("{version}\0{root}\0{pilot}\0{}",util::posix_str(path)).as_bytes());
    let mut c=a.cursor(&key)?;
    let mismatch=known.is_some_and(|id|safe_id(id)!=c.session);
    if pilot=="antigravity" && mismatch && c.seen>0 {
        return Err("ambiguous Antigravity session cursor; keep this archive and run trace backfill in a fresh workspace".into())
    }
    let codex=pilot=="codex" && !root.is_empty();
    let claude=pilot=="claude-code";
    let same=c.scope_markers && (!codex || c.scoped && a.recheck.is_none()) && !mismatch && c.offset>0 && length>=c.offset && (length!=c.offset || stamp==c.stamp)
        && anchor(&mut file,c.offset)?==c.anchor;
    if same && length==c.offset {
        a.coverage.sources+=1;a.coverage.checked+=c.seen;a.coverage.gaps+=c.gaps;
        return Ok(())
    }
    let stem=path.file_stem().and_then(|s|s.to_str()).unwrap_or("");
    if !same {
        c=Cursor{session:known.map(safe_id).unwrap_or_else(||if root.is_empty(){key.clone()}else{safe_id(stem)}),automation:job,scoped:codex,
            scope_markers:true,replaying:pilot!="codex" && c.offset>0,..Cursor::default()};
    }
    file.seek(SeekFrom::Start(c.offset))?;
    let mut rd=BufReader::with_capacity(128*1024,Read::by_ref(&mut file).take(length-c.offset));
    let mut buf=Vec::new();
    if let Some(batch)=batch {
        let mut id=c.session.clone();
        if !same && !mapped {
            if let Record::Json(v)=next(&mut rd,pilot,&mut buf)?.0 {
                if codex && v["type"]=="session_meta" {
                    if sources::norm(parse::field(&v["payload"],"cwd"))!=root {return Ok(())}
                    if parse::is_child(&v["payload"]) {a.coverage.children+=1;return Ok(())}
                }
                let native=if codex {parse::field(&v["payload"],"id")} else {parse::field(&v,"sessionId")};
                if !native.is_empty(){id=safe_id(native);}
            }
        }
        let idx=*batch.index.entry(id).or_insert_with(||{batch.groups.push(Vec::new());batch.groups.len()-1});
        batch.groups[idx].push(Pending{path:path.into(),mapped:known.map(String::from),job,offset:c.offset});
        return Ok(())
    }
    let mut trusted=if same {!c.outside} else {root.is_empty() || mapped};
    let mut admitted=same || mapped;
    let links=Links(hex::decode(&key)?);
    if pilot=="claude-code" {links.begin(a,same,c.segment)?;}
    let name=safe_id(stem);
    let mut scanned=false;
    loop{
        let (item,n)=next(&mut rd,pilot,&mut buf)?;
        match item {
            Record::End=>break,
            Record::Incomplete=>{if trusted || c.seen>0 {a.coverage.partial+=1;}break}
            _=>{c.offset+=n;c.line+=1;}
        }
        let locator=format!("{name}.jsonl#L{}",c.line);
        let v=match item{
            Record::Json(v)=>v,
            Record::Malformed=>{
                c.gaps+=1;
                if !root.is_empty() {
                    if codex && trusted {scope::leave(a,&mut c,&locator,"","")?;}
                    if !codex && trusted && c.seen>0 {scope::marker(a,&mut c,pilot,&locator,"","")?;}
                    c.segment=c.line;
                    trusted=false;c.begin(String::new());
                }
                continue
            },
            _=>continue
        };
        if pilot=="codex" && v["type"]=="session_meta"{
            let p=&v["payload"];
            if !root.is_empty() && sources::norm(parse::field(p,"cwd"))!=root {
                if known.is_some(){a.coverage.gaps+=1;}
                return Ok(())
            }
            let id=parse::field(p,"id");
            if !id.is_empty(){
                if known.is_some_and(|k|k!=id){a.coverage.gaps+=1;return Ok(())}
                if codex && admitted && safe_id(id)!=c.session {a.coverage.gaps+=1;return Ok(())}
                if c.session!=safe_id(id) {c.mode=None;}
                c.session=safe_id(id);
            }
            if parse::is_child(p){a.coverage.children+=1;return Ok(())}
            c.automation|=parse::is_job(parse::field(p,"source")) || parse::is_job(parse::field(p,"thread_source"));
            if !admitted {trusted=true;}
            admitted=true;
        }
        if codex {
            if !admitted {return Ok(())}
            if !scope::allows(a,&mut c,&v,root,&locator,&mut trusted)? {continue}
        }
        if claude {
            links.consume(a,&mut c,&v,&locator,root,&mut trusted)?;
            if !trusted {continue}
        } else {
            if pilot=="antigravity" && !root.is_empty(){
                let was=trusted;
                trusted=sources::agy_metadata(&v,root).unwrap_or(trusted);
                if let Some(depth)=v.get("nesting_depth"){c.nested=depth.as_u64()!=Some(0);}
                if parse::is_child(&v){c.nested=true;}
                if c.nested {a.coverage.children+=1;trusted=false;}
                if was && !trusted && c.seen>0 {scope::marker(a,&mut c,pilot,&locator,"","")?;}
                if !trusted {c.begin(String::new());continue}
            }
            if !trusted {return Ok(())}
            parse::consume(a,pilot,&mut c,&v,&locator)?;
        }
        if !scanned {a.stats.files_scanned+=1;scanned=true;}
    }
    if !trusted && c.seen==0 {
        if pilot=="claude-code"{links.begin(a,false,c.segment)?;}
        return Ok(())
    }
    c.outside=!trusted;
    drop(rd);
    let after=file.metadata()?;
    if after.len()<length || (after.len()==length && after.modified().ok()!=meta.modified().ok()) {
        return Err("native trace changed during import; retry".into())
    }
    c.stamp=stamp;
    c.anchor=anchor(&mut file,c.offset)?;
    a.save(&key,&c)
}

pub(super) fn fixture_mirror(db:&Connection,dir:&Path,days:&BTreeSet<String>)->Fallible<()>{
    fs::create_dir_all(dir)?;
    for day in days{
        let path=dir.join(format!("{day}.md"));
        let mut f=fs::OpenOptions::new().create(true).append(true).open(&path)?;
        if f.metadata()?.len()==0 { writeln!(f,"# {day}\n")?; }
        let mut q=db.prepare("SELECT at,pilot,role,body FROM messages JOIN mirrored USING(id) WHERE at LIKE ? ORDER BY at,ordinal")?;
        let mut rows=q.query([format!("{day}%")])?;
        while let Some(r)=rows.next()? {
            let t=r.get::<_,String>(0)?;
            let title=format!("## {} · {} · {}",t.get(11..16).unwrap_or("?"),r.get::<_,String>(1)?,r.get::<_,String>(2)?);
            let body=r.get::<_,String>(3)?;
            let chunk=format!("{title}\n\n{body}\n\n");
            f.write_all(chunk.as_bytes())?;
        }
    }
    Ok(())
}
