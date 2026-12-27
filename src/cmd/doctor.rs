//! Local evidence only. The report accepts static labels and counts, never paths,
//! message bodies, SQL errors, or strings copied from the workspace.
use crate::{config::{self, Config, WalkFile}, pilots, store, util};
use chrono::{Local, NaiveDateTime};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::{collections::HashMap, fs, io::{self, Write}, path::Path};

type Label = &'static str;
const OK: Label = "verified";
const BAD: Label = "failed";
const NA: Label = "unknown";
const PILOTS: [Label; 3] = ["claude-code", "codex", "antigravity"];
const TRACE_MINUTES: i64 = 24 * 60;

#[derive(Serialize)]
struct Metric { label: Label, value: usize }
#[derive(Serialize)]
struct Check {
    id: Label, title: Label, status: Label, warning: bool, evidence: Vec<Metric>, remediation: Label,
}
#[derive(Serialize)]
struct Pilot {
    name: Label, status: Label, config_wired: bool, config_ok: bool, map_ok: bool, source_verified: bool,
    messages: Option<usize>, actual_messages: Option<usize>, gaps: Option<usize>, age_minutes: Option<i64>,
    checked_messages: Option<usize>, sources: Option<usize>,
}

fn check(id: Label, title: Label, status: Label, evidence: &[(Label,usize)], remedy: Label) -> Check {
    Check { id, title, status, warning:status==NA, remediation:remedy,
        evidence:evidence.iter().map(|&(label,value)| Metric{label,value}).collect() }
}
fn state(failure: bool, incomplete: bool) -> Label {
    if failure { BAD } else if incomplete { NA } else { OK }
}
fn read_json(path: &Path) -> Option<Value> {
    if !path.is_file() || path.is_symlink() || path.metadata().ok()?.len()>4*1024*1024 { return None; }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}
fn database(path: &Path) -> Option<Connection> {
    if path.is_symlink() { return None; }
    let db=store::open_ro(path).ok()?;
    db.execute_batch("PRAGMA trusted_schema=OFF; BEGIN").ok()?;
    Some(db)
}
fn count(db:&Connection, sql:&str) -> rusqlite::Result<usize> { db.query_row(sql,[],|r|r.get(0)) }
fn age(stamp:&str) -> Option<i64> {
    let t=NaiveDateTime::parse_from_str(stamp,"%Y-%m-%dT%H:%M:%S").ok()?;
    Some((Local::now().naive_local()-t).num_seconds().div_euclid(60))
}
pub(super) fn recent_hook(stamp:&str)->bool {
    age(stamp.trim()).is_some_and(|m|(0..=30*1440).contains(&m))
}
fn digest(path:&Path) -> io::Result<String> {
    let mut hasher=Sha1::new();
    io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

fn excluded(db:&Connection, sql:&str, denied:&impl Fn(&str)->bool) -> rusqlite::Result<usize> {
    let mut stmt=db.prepare(sql)?;
    let mut rows=stmt.query([])?;
    let mut leaks=0;
    while let Some(row)=rows.next()? {
        let path:String=row.get(0)?;
        if denied(&path) { leaks+=1; }
    }
    Ok(leaks)
}

fn altered_passages(db:&Connection)->rusqlite::Result<usize> {
    let mut stmt=db.prepare("SELECT c.file,c.id,p.body,c.excerpt,COALESCE(f.title_tokens,''),COALESCE(f.tokens,''),p.digest
        FROM chunks c JOIN passage_text p ON p.rowid=c.rowid LEFT JOIN fts f ON f.rowid=c.rowid")?;
    let mut rows=stmt.query([])?;
    let mut altered=0;
    while let Some(r)=rows.next()? {
        let text=|i| r.get_ref(i)?.as_str().map_err(|_|rusqlite::Error::InvalidQuery);
        let actual=store::index::passage_digest([text(0)?,text(1)?,text(2)?,text(3)?,text(4)?,text(5)?]);
        if r.get_ref(6)?.as_blob().ok()!=Some(actual.as_slice()) { altered+=1; }
    }
    Ok(altered)
}

// Always hash the original bytes. Size and mtime cannot detect a same-length rewrite.
fn projection(cfg:&Config, db:&Connection, files:Vec<WalkFile>, books:bool) -> rusqlite::Result<Vec<Check>> {
    let rebuild=if books { "Rebuild the books index with plug index --books." } else { "Refresh the local index with plug index." };
    let actual=count(db,"SELECT COUNT(*) FROM chunks")?;
    let searchable=count(db,"SELECT COUNT(*) FROM fts")?;
    count(db,"SELECT COUNT(*) FROM fts WHERE fts MATCH 'entryplug'")?;
    let passages=count(db,"SELECT COUNT(*) FROM passage_text")?;
    let missing=count(db,"SELECT COUNT(*) FROM chunks c LEFT JOIN passage_text p ON p.rowid=c.rowid
        LEFT JOIN files f ON f.file=c.file WHERE p.body IS NULL OR p.body='' OR f.file IS NULL")?;
    let unsearchable=count(db,"SELECT COUNT(*) FROM chunks c FULL JOIN fts ON c.rowid=fts.rowid WHERE c.lexical IS NOT (fts.rowid IS NOT NULL)")?;
    let duplicates=count(db,"SELECT COUNT(*) FROM (SELECT 1 FROM chunks GROUP BY file,id HAVING COUNT(*)>1)")?;
    let off=cfg.plug_off();
    let hide_archive=off || cfg.is_excluded("archive-v3/messages.md");
    let denied=|s:&str| {
        let path=s.trim_start_matches("./");
        cfg.is_excluded(path) || (hide_archive && path.starts_with("archive-v3/")) || (off && path.starts_with("logs/"))
    };
    let mut leaks=excluded(db,"SELECT file FROM files UNION SELECT file FROM chunks UNION SELECT pos FROM chunks WHERE pos LIKE 'logs/粘贴/%'",&denied)?;
    let mut unchecked=0;
    if !books {
        leaks+=excluded(db,"SELECT file FROM records",&denied)?;
        let md=cfg.index_md_path();
        if let Some(text)=md.symlink_metadata().ok().filter(|m|m.is_file()).and_then(|_|fs::read_to_string(&md).ok()) {
            let link=regex::Regex::new(r"\]\(([^)\r\n]+)\)|\x60([^\x60\r\n]+\.md)\x60").unwrap();
            leaks+=link.captures_iter(&text).filter(|m|denied(m.get(1).or_else(||m.get(2)).unwrap().as_str())).count();
        } else { unchecked+=1; }
        let cache=cfg.kb_dir().join("vectors.sqlite");
        match cache.symlink_metadata() {
            Err(e) if e.kind()==io::ErrorKind::NotFound=>{},
            Ok(m) if m.is_file()=>match database(&cache).and_then(|v|excluded(&v,"SELECT DISTINCT file FROM vectors",&denied).ok()) {
                Some(n)=>leaks+=n, None=>unchecked+=1,
            },
            _=>unchecked+=1,
        }
    }
    let sql=if books { "SELECT file,sha1,sub FROM files" } else { "SELECT file,sha1,sub FROM files WHERE area!='archive'" };
    let mut stmt=db.prepare(sql)?;
    let mut expected=stmt.query_map([],|r|Ok((r.get::<_,String>(0)?,(r.get::<_,String>(1)?,r.get::<_,String>(2)?))))?.collect::<rusqlite::Result<HashMap<_,_>>>()?;
    let (disk,indexed)=(files.len(),expected.len());
    let (mut absent,mut changed,mut unreadable)=(0,0,0);
    let spills=store::index::stale_spills(cfg,db)?;
    for file in files {
        let Some((hash,sub))=expected.remove(&file.rel) else { absent+=1; continue; };
        if file.area=="log" && (sub.trim_end_matches('?')!=file.sub || spills.contains(&file.rel)) {changed+=1;continue;}
        match digest(&file.path) { Ok(raw)=>changed+=usize::from(raw!=hash), Err(_)=>unreadable+=1 }
    }
    let altered=if store::is_v2_schema(db) {altered_passages(db)?} else {0};
    let corrupt=!store::is_v2_schema(db) || actual!=passages || missing+unsearchable+altered>0;
    let repair=if books {"Rebuild with plug index --books --full."} else {"Rebuild with plug index --full."};
    Ok(vec![
        check(if books {"books_usability"}else{"index_usability"},if books {"Book passages"}else{"Search passages"},state(corrupt,false),
            &[("chunks",actual),("searchable",searchable),("passages",passages),("broken links",missing+unsearchable),("changed passages",altered)], repair),
        check(if books {"books_parity"}else{"index_parity"},if books {"Book sources"}else{"Source files"},
            state(absent+expected.len()+changed>0,unreadable>0),
            &[("on disk",disk),("indexed",indexed),("missing",absent),("removed",expected.len()),("digest changes",changed),("unreadable",unreadable)], rebuild),
        check(if books {"books_duplicates"}else{"duplicate_chunk_ids"},if books {"Book chunk IDs"}else{"Chunk IDs"},
            state(duplicates>0,false),&[("duplicate groups",duplicates)],"Check repeated IDs within a file before rebuilding."),
        check(if books {"books_excluded"}else{"excluded_leakage"},if books {"Book exclusions"}else{"Excluded sources"},
            state(leaks>0,unchecked>0),&[("excluded references",leaks),("unchecked sources",unchecked)],"Review exclusion rules and refresh affected indexes and vectors."),
    ])
}

fn add_index(cfg:&Config, db:Option<&Connection>, books:bool, checks:&mut Vec<Check>) {
    let files=if books { config::walk_books(cfg) } else { store::index::walk_indexable(cfg) };
    let result=db.and_then(|con|projection(cfg,con,files,books).ok());
    if let Some(mut section)=result { checks.append(&mut section); }
    else {
        let (id,title,fix)=if books { ("books_usability","Book index","Run plug index --books and inspect the result.") }
            else { ("index_usability","Search index","Run plug index and inspect the result.") };
        checks.push(check(id,title,BAD,&[],fix));
    }
}

// These checks compare the workspace against the same templates as init. A valid
// template is evidence of configuration only, never proof a pilot ran a hook.
fn contains(actual:&Value, expected:&Value) -> bool {
    match expected {
        Value::Array(a)=>a.iter().all(|v|actual.as_array().is_some_and(|xs|xs.iter().any(|x|contains(x,v)))),
        Value::Object(m)=>m.iter().all(|(k,v)|contains(&actual[k],v)),
        _=>actual==expected,
    }
}
fn wiring(cfg:&Config, name:Label) -> (bool,bool,bool) {
    let (file,mcp,map)=match name {
        "claude-code"=>(".claude/settings.json",".mcp.json","CLAUDE.md"),
        "codex"=>(".codex/hooks.json",".codex/config.toml","AGENTS.md"),
        _=>(".agents/plugins/entryplug/hooks.json",".agents/plugins/entryplug/mcp_config.json","GEMINI.md"),
    };
    let read=|p:&str|read_json(&cfg.root.join(p)).unwrap_or(Value::Null);
    let installed=cfg.root.join(file).is_file();
    let hooks=read(file);
    let server=if name=="codex" {
        let toml=fs::read_to_string(cfg.root.join(mcp)).ok().and_then(|s|toml::from_str::<toml::Value>(&s).ok());
        json!(toml)["mcp_servers"]["entryplug"].clone()
    } else { read(mcp)["mcpServers"]["entryplug"].clone() };
    let command=server["command"].as_str().unwrap_or("");
    let routed=server["args"]==json!(["mcp"]) || server["args"]==json!(["--root",util::posix_str(&cfg.root),"mcp"]);
    let ok=!command.trim().is_empty() && routed && match name {
        "claude-code"=>contains(&hooks["hooks"],&pilots::claude_hooks_json(cfg,command))
            && contains(&hooks["permissions"]["deny"], &json!(pilots::deny_rules(cfg))),
        "codex"=>pilots::codex_bin(command).is_ok() && contains(&hooks,&pilots::codex_hooks_json(cfg,command)),
        _=>contains(&hooks,&pilots::antigravity_plugin_files(cfg,command)[file]) && read(".agents/plugins/entryplug/plugin.json")["name"]=="entryplug",
    };
    let valid_map=|rel:&str|fs::read_to_string(cfg.root.join(rel)).is_ok_and(|s|s.contains("plug status") &&
        regex::Regex::new(r"(?m)(?:\x60|!\s|^\s*)plug\s+([a-z][\w-]*)").unwrap().captures_iter(&s).all(|m|crate::usage_for(&m[1]).is_some()));
    (installed,ok,valid_map(map) && (name!="antigravity" || valid_map("AGENTS.md")))
}

fn traces(cfg:&Config) -> Vec<Pilot> {
    let db=database(&cfg.kb_dir().join("archive-v3.sqlite"));
    let saved=db.as_ref().filter(|con|count(con,"SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='trace_checks'")==Ok(1));
    let path=cfg.kb_dir().join("trace-health.json");
    let health=read_json(&path).unwrap_or(Value::Null);
    let rows=health["pilots"].as_array();
    PILOTS.into_iter().map(|name|{
        let mut matches=rows.into_iter().flatten().filter(|row|row["name"]==name);
        let item=matches.next();
        let row=item.unwrap_or(&Value::Null);
        let num=|key:&str|row[key].as_u64().and_then(|n|usize::try_from(n).ok());
        let (messages,gaps,checked_messages,sources)=(num("messages"),num("gaps"),num("checked_messages"),num("sources"));
        let actual_messages=db.as_ref().and_then(|db|db.query_row("SELECT COUNT(*) FROM messages WHERE pilot=?",[name],|r|r.get::<_,usize>(0)).ok());
        let age_minutes=row["checked_at"].as_str().and_then(age);
        let reported=row["verified"].as_bool()==Some(true);
        let inconsistent=item.is_some() && saved.is_some_and(|con|{
            let raw=con.query_row("SELECT report FROM trace_checks WHERE pilot=?",[name],|r|r.get::<_,String>(0)).ok();
            raw.map_or(reported,|s|serde_json::from_str::<Value>(&s).ok().as_ref()!=item)
        });
        let bad=inconsistent || (path.exists() && rows.is_none()) || matches.next().is_some() || gaps.is_some_and(|g|g>0)
            || messages.zip(actual_messages).is_some_and(|(m,n)|m!=n)
            || item.is_some() && (messages.is_none() || gaps.is_none() || !row["verified"].is_boolean());
        // Standalone health JSON can outlive a replaced or pre-check archive.
        let source_verified=reported && saved.is_some() && !bad
            && actual_messages.is_some_and(|n|n>0) && sources.is_some_and(|n|n>0)
            && checked_messages.zip(messages).is_some_and(|(checked,n)|checked>=n)
            && age_minutes.is_some_and(|m|(0..=TRACE_MINUTES).contains(&m));
        let (config_wired,config_ok,map_ok)=wiring(cfg,name);
        Pilot { name,status:state(bad,!source_verified),config_wired,config_ok,map_ok,source_verified,messages,actual_messages,gaps,age_minutes,checked_messages,sources }
    }).collect()
}

fn setup(cfg:&Config, pilots:&[Pilot], checks:&mut Vec<Check>) {
    let n=|pred:fn(&Pilot)->bool|pilots.iter().filter(|p|pred(p)).count();
    let installed=n(|p|p.config_wired);
    let wired=n(|p|p.config_wired && p.config_ok);
    let mapped=n(|p|p.config_wired && p.map_ok);
    let git=cfg.root.join(".git").exists();
    let pre=git && pilots::precommit_hook_ok(&pilots::precommit_path(&cfg.root));
    let bypass=std::env::var("KB_APPROVE").ok().as_deref()==Some("1");
    checks.push(check("map_wiring","Pilot instructions",state(mapped<installed,installed==0),
        &[("installed",installed),("valid maps",mapped)],"Review missing maps or commands for installed pilots."));
    checks.push(check("hooks_wiring","Hook configuration",state(wired<installed || (git && !pre) || bypass || cfg.outbound.is_empty(),!git || installed==0 || cfg.plug_off()),
        &[("configured",wired),("installed",installed),("pre-commit",pre as usize),("bypass",bypass as usize)],"Verify local hook commands, policy and pre-commit settings."));
    let evidence=["precommit","outbound","precompact","stop"].iter().filter(|hook|
        fs::read_to_string(cfg.hooks_dir().join(hook)).is_ok_and(|s|recent_hook(&s))).count();
    checks.push(check("hook_evidence","Recent hook activity",state(false,evidence<4),
        &[("seen in 30 days",evidence),("expected stamps",4)],"Confirm missing hook events in the corresponding interactive clients."));
    let (verified,failed)=(n(|p|p.status==OK),n(|p|p.status==BAD));
    checks.push(check("pilot_trace_health","Archive coverage",state(failed>0,verified<3),
        &[("verified pilots",verified),("failed pilots",failed),("unknown pilots",3-verified-failed)],"Run plug trace sync and verify gaps against the original sessions."));
    let untracked=git.then(||util::git_ro(&cfg.root,&["-c","core.fsmonitor=false","ls-files","-z","--others","--exclude-standard"])).flatten();
    let mut files=0;
    let mut data=0;
    for path in untracked.as_deref().unwrap_or_default().split_terminator('\0') {
        files+=1;
        if path=="plug.yaml" || config::classify_rel(cfg,path).is_some() || path.starts_with(&format!("{}/",cfg.self_rel)) { data+=1; }
    }
    let mut metrics=vec![];
    if untracked.is_some() { metrics.extend([("untracked",files),("knowledge files",data)]); }
    let mut item=check("untracked_data","Version control",state(false,untracked.is_none()),
        &metrics,"Review local files before moving or replacing this workspace.");
    item.warning|=files>0;
    checks.push(item);
}

fn reminders(cfg:&Config,db:&Connection) -> rusqlite::Result<[Check;2]> {
    let stats=super::review::reminder_stats(cfg);
    let records=stats.active_records;
    let due=stats.explicit_due_active+stats.implicit_overdue_decisions;
    let hot=db.query_row("SELECT COUNT(*) FROM topic_pulse WHERE sessions_since>=? OR fragments_since>=?",
        [cfg.topic_pulse_sessions,cfg.topic_pulse_fragments],|r|r.get::<_,usize>(0))?;
    // journal::last_review_ts can publish a repaired inventory. A diagnostic must stay read-only.
    let saved=read_json(&cfg.kb_dir().join("last-review.json")).unwrap_or(Value::Null);
    let manifest=read_json(&cfg.kb_dir().join("telemetry-state.json")).unwrap_or(Value::Null);
    let days=[&saved,&manifest["last_review"]].into_iter().filter_map(|x|x.as_str()?.get(..10)?.parse::<chrono::NaiveDate>().ok())
        .map(|d|(util::today()-d).num_days()).filter(|d|*d>=0).min();
    let pending=records>0 && days.is_none_or(|d|d>=cfg.review_interval_days);
    let mut outcomes=check("unchecked_outcomes","Decision outcomes",OK,
        &[("due",due),("explicit",stats.explicit_due_active),("due notes",stats.explicit_due_notes),("implicit",stats.implicit_overdue_decisions)],
        "Review overdue records and ask the owner for missing outcomes.");
    outcomes.warning=due>0;
    let mut metrics=vec![("hot topics",hot),("review due",pending as usize)];
    if let Some(d)=days { metrics.push(("days since review",d as usize)); }
    let mut review=check("review_state","Review schedule",state(false,records>0 && days.is_none()),&metrics,"Inspect the review history and run plug review when due.");
    review.warning|=pending || hot>0;
    Ok([outcomes,review])
}

fn number(n:Option<usize>) -> String { n.map(|n|n.to_string()).unwrap_or_else(||"—".into()) }
fn render_html(checks:&[Check], pilots:&[Pilot], summary:&Value) -> String {
    let mut cards=String::new();
    for c in checks {
        let mut counts=String::new();
        for m in &c.evidence { counts+=&format!("<div><dt>{}</dt><dd>{}</dd></div>",m.label,m.value); }
        let (mode,extra)=if c.status==BAD || c.warning { (" open",format!("<p>{}</p>",c.remediation)) } else { ("",String::new()) };
        cards+=&format!("<details{mode}><summary><span>{}</span><b class='{}'>{}</b></summary><dl>{counts}</dl>{extra}</details>",c.title,c.status,c.status);
    }
    let mut rows=String::new();
    for p in pilots {
        rows+=&format!("<tr><th>{}</th><td><b class='{}'>{}</b></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            p.name,p.status,p.status,number(p.messages),number(p.actual_messages),number(p.gaps),
            number(p.age_minutes.and_then(|m|m.try_into().ok())),if p.config_ok {"Yes"} else {"—"});
    }
    include_str!("doctor.html").replace("{{overall}}",summary["overall"].as_str().unwrap_or(NA))
        .replace("{{verified}}",&summary["verified"].to_string()).replace("{{failed}}",&summary["failed"].to_string())
        .replace("{{unknown}}",&summary["unknown"].to_string()).replace("{{warnings}}",&summary["warnings"].to_string())
        .replace("{{pilots}}",&rows).replace("{{checks}}",&cards)
}

pub fn run(cfg:&Config,args:&[String]) -> i32 {
    let html=match args {
        []=>None, [flag] if flag=="--json"=>None,
        [flag,path] if flag=="--html" && !path.is_empty() && !path.starts_with('-')=>Some(path),
        _=>{eprintln!("usage: plug doctor [--json | --html <new-file>]");return 1;}
    };
    let mut checks=Vec::new();
    let db=database(&cfg.index_path());
    add_index(cfg,db.as_ref(),false,&mut checks);
    if !cfg.books.is_empty() {
        add_index(cfg,database(&cfg.books_index_path()).as_ref(),true,&mut checks);
    } else if cfg.books_index_path().is_file() {
        checks.push(check("books_inactive","Detached book cache",NA,&[],"Book search is disabled. The old local cache remains on disk."));
    }
    let pilots=traces(cfg);
    setup(cfg,&pilots,&mut checks);
    let ready=!cfg.plug_off() && ["index_usability","index_parity"].iter()
        .all(|id|checks.iter().any(|c|c.id==*id && c.status==OK));
    if let Some(prompts)=db.as_ref().filter(|_|ready).and_then(|db|reminders(cfg,db).ok()) { checks.extend(prompts); }
    else {
        checks.push(check("unchecked_outcomes","Decision outcomes",NA,&[],"Restore the local index to inspect outcomes."));
        checks.push(check("review_state","Review schedule",NA,&[],"Restore the local index to inspect reviews."));
    }
    let n=|status:Label|checks.iter().filter(|c|c.status==status).count();
    let (failed,unknown)=(n(BAD),n(NA));
    let overall=state(failed>0,unknown>0);
    let exit_code=i32::from(failed>0);
    let summary=json!({"overall":overall,"verified":n(OK),"failed":failed,"unknown":unknown,
        "warnings":checks.iter().filter(|c|c.warning).count(),"exit_code":exit_code});
    if let Some(path)=html {
        let report=render_html(&checks,&pilots,&summary);
        if fs::File::create_new(path).and_then(|mut f|f.write_all(report.as_bytes()).and_then(|_|f.flush())).is_err() {
            eprintln!("doctor: could not create the report. Choose a new writable file."); return 1;
        }
        println!("Doctor report created. {overall} · {failed} failed · {unknown} unknown");
    } else if !args.is_empty() {
        println!("{}",json!({"schema":"entryplug.doctor.v1","version":util::VERSION,"read_only":true,
            "plug_off":cfg.plug_off(),"summary":summary,"checks":checks,"pilots":pilots}));
    } else {
        println!("Entry Plug · {overall} · {} verified · {failed} failed · {unknown} unknown",n(OK));
        for p in pilots {
            println!("{} · {} · reported {} · archived {} · gaps {}",p.name,p.status,number(p.messages),number(p.actual_messages),number(p.gaps));
        }
        for c in &checks {
            println!("{} · {} · {}",c.status,c.title,c.evidence.iter().map(|m|format!("{} {}",m.label,m.value)).collect::<Vec<_>>().join(" · "));
            if c.status==BAD || c.warning { println!("  {}",c.remediation); }
        }
    }
    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_verification_requires_a_recent_matching_source_check() {
        let mut cfg=Config::default();
        cfg.root=std::env::temp_dir().join(format!("entryplug-doctor-{}-{}",std::process::id(),Local::now().timestamp_micros()));
        cfg.index_rel=".kb/state.sqlite".into();
        fs::create_dir(&cfg.root).unwrap();
        fs::create_dir(cfg.kb_dir()).unwrap();
        let path=cfg.kb_dir().join("trace-health.json");
        let db=Connection::open(cfg.kb_dir().join("archive-v3.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE messages(pilot TEXT); INSERT INTO messages VALUES('codex');
            CREATE TABLE trace_checks(pilot TEXT PRIMARY KEY, report TEXT)").unwrap();
        assert!(traces(&cfg).iter().all(|pilot|pilot.status==NA));
        let mut row=json!({"name":"codex","messages":1,"sources":1,"checked_messages":1,"gaps":0,"verified":true,"checked_at":util::now_iso()});
        let publish=|row:&Value| {
            db.execute("INSERT OR REPLACE INTO trace_checks VALUES ('codex',?)",[row.to_string()]).unwrap();
            fs::write(&path,json!({"pilots":[row,{"name":"nonpublic-text"}]}).to_string()).unwrap();
            let p=traces(&cfg);
            assert!(!json!(p).to_string().contains("nonpublic-text"));
            p[1].status
        };
        assert_eq!(publish(&row),OK);
        row["checked_at"]=json!((util::today()-chrono::Duration::days(2)).format("%Y-%m-%dT00:00:00").to_string());
        assert_eq!(publish(&row),NA);
        row["checked_at"]=json!(util::now_iso());
        row["gaps"]=json!(1);
        assert_eq!(publish(&row),BAD);
        row["gaps"]=json!(0);
        db.execute("DELETE FROM messages",[]).unwrap();
        assert_eq!(publish(&row),BAD);
        drop(db);
        fs::remove_dir_all(&cfg.root).unwrap();
    }
}
