use super::{parse, safe_id, sources, util, Archive, Cursor, Fallible};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{self,File};
use std::io::{BufRead,BufReader,Read,Seek,SeekFrom,Write};
use std::path::Path;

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

// Large tool outputs, API request dumps, and binary media are common. Skip their
// tails in the reader. Never load a whole file, even if its last line is broken.
fn disposable(pilot:&str,b:&[u8])->bool{
    let Ok(s)=std::str::from_utf8(b.get(..b.len().min(512)).unwrap_or(b)) else{return false};
    let s=s.trim_start();
    match pilot{
        "claude-code"=>s.starts_with(r#"{"type":"api-"#) || s.starts_with(r#"{"type":"file-history-"#)
            || s.starts_with(r#"{"type":"data-flow-"#) || s.starts_with(r#"{"type":"progress""#)
            || s.starts_with(r#"{"type":"queue-operation""#)
            || (s.starts_with(r#"{"parentUuid":"#) && s.contains(r#","attachment":{"#) && !s.contains(r#""message":{"#)),
        "codex"=>s.contains(r#""type":"compacted","payload":{"#) || s.split_once(r#""payload":{"type":""#).is_some_and(|(_,t)|{
            ["reasoning\"","function_call\"","function_call_output\"","custom_tool_call","token_count\"",
             "item_completed\"","item_started\"","web_search_call\"","image_generation_call\"","mcp_tool_call","exec_command_"]
            .iter().any(|p|t.starts_with(p))
        }),
        _=>false
    }
}

enum Record { Json(Value), Skip, Malformed, Incomplete, End }
fn next(reader:&mut impl BufRead, pilot:&str, buf:&mut Vec<u8>)->std::io::Result<(Record,u64)>{
    buf.clear();
    let mut n=Read::by_ref(reader).take(PREFIX).read_until(b'\n',buf)? as u64;
    if n==0{return Ok((Record::End,0))}
    // A progress envelope can change workspace or session even though it
    // contributes no message. Preserve those headers before filtering content.
    let skip=disposable(pilot,buf) && !(pilot=="claude-code" &&
        (buf.windows(5).any(|x|x==b"\"cwd\"") || buf.windows(11).any(|x|x==b"\"sessionId\"")));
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
pub(super) fn ingest(a:&mut Archive<'_>,pilot:&str,path:&Path,root:&str,session:Session<'_>,job:bool)->Fallible<()>{
    let (known,mapped)=match session {
        Session::Unknown=>(None,false), Session::Candidate(id)=>(Some(id),false), Session::Mapped(id)=>(Some(id),true)
    };
    let Ok(mut file)=File::open(path) else {a.coverage.gaps+=1;return Ok(())};
    let meta=file.metadata()?;
    let length=meta.len();
    let stamp=format!("{:?}",meta.modified().ok());
    // Do not share a cursor with older readers that assume a saved offset implies trust.
    let version=if pilot=="claude-code" {"v3.3"}else{"v3.1"};
    let key=util::sha256_hex(format!("{version}\0{root}\0{pilot}\0{}",util::posix_str(path)).as_bytes());
    let mut c=a.cursor(&key)?;
    let mismatch=known.is_some_and(|id|safe_id(id)!=c.session);
    if pilot=="antigravity" && mismatch && c.seen>0 {
        return Err("ambiguous Antigravity session cursor; keep this archive and run trace backfill in a fresh workspace".into())
    }
    let same=!mismatch && c.offset>0 && length>=c.offset && (length!=c.offset || stamp==c.stamp)
        && anchor(&mut file,c.offset)?==c.anchor;
    if same && length==c.offset {
        a.coverage.sources+=1;a.coverage.checked+=c.seen;a.coverage.gaps+=c.gaps;
        return Ok(())
    }
    let stem=path.file_stem().and_then(|s|s.to_str()).unwrap_or("");
    if !same {
        c=Cursor{session:known.map(safe_id).unwrap_or_else(||if root.is_empty(){key.clone()}else{safe_id(stem)}),automation:job,..Cursor::default()};
    }
    file.seek(SeekFrom::Start(c.offset))?;
    let mut rd=BufReader::with_capacity(128*1024,Read::by_ref(&mut file).take(length-c.offset));
    let mut buf=Vec::new();
    let mut trusted=(same && !c.outside) || root.is_empty() || mapped;
    let name=safe_id(stem);
    let mut scanned=false;
    loop{
        let (item,n)=next(&mut rd,pilot,&mut buf)?;
        match item {
            Record::End=>break,
            Record::Incomplete=>{if trusted || c.seen>0 {a.coverage.partial+=1;}break}
            _=>{c.offset+=n;c.line+=1;}
        }
        let v=match item{
            Record::Json(v)=>v,
            Record::Malformed=>{c.gaps+=1;if pilot=="claude-code" && !root.is_empty(){trusted=false;c.begin(String::new());}continue},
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
                c.session=safe_id(id);
            }
            if parse::is_child(p){a.coverage.children+=1;return Ok(())}
            c.automation|=parse::is_job(parse::field(p,"source")) || parse::is_job(parse::field(p,"thread_source"));
            trusted=true;
        }
        if pilot=="claude-code" {
            let id=parse::field(&v,"sessionId");
            let switched=!id.is_empty() && safe_id(id)!=c.session;
            // A lossy slug only selects a candidate. A foreign row revokes
            // inheritance, even across restarts, until a new exact match.
            if !root.is_empty() {
                trusted=v["cwd"].as_str().filter(|s|!s.is_empty())
                    .map_or(trusted && !switched,|cwd|sources::norm(cwd)==root);
                if !trusted {c.begin(String::new());continue}
            }
            if switched {c.session=safe_id(id);c.begin(String::new());}
        }
        if !trusted {
            if pilot=="antigravity" && sources::agy_metadata(&v,root){
                if parse::is_child(&v) || v["nesting_depth"].as_u64().unwrap_or(0)>0 {a.coverage.children+=1;return Ok(())}
                trusted=true
            }
            else {return Ok(())}
        }
        if !scanned {a.stats.files_scanned+=1;scanned=true;}
        let locator=format!("{name}.jsonl#L{}",c.line);
        parse::consume(a,pilot,&mut c,&v,&locator)?;
    }
    if !trusted && c.seen==0 {return Ok(())}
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
