//! V3 uses native sources only. The private archive and its source cursors commit together.
//! A searchable index can be dropped and rebuilt without resetting ingestion.
mod capture;
mod files;
mod lineage;
mod mask;
mod parse;
mod scope;
mod sources;

pub use mask::mask_sensitive;
pub(crate) use parse::owner_prompt;
use crate::{config::Config, privacy::Mode, store::runtime, util};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

const PILOTS: [&str;3]=["claude-code","codex","antigravity"];
type Fallible<T> = Result<T,Box<dyn std::error::Error>>;

#[derive(Debug, Default)]
pub struct TraceStats {
    pub files_scanned: usize, pub turns_written: usize, pub days_touched: usize, pub masked_hits: usize
}

const SCHEMA:&str="
CREATE TABLE IF NOT EXISTS messages(
  id TEXT PRIMARY KEY, pilot TEXT NOT NULL, session TEXT NOT NULL, at TEXT NOT NULL,
  role TEXT NOT NULL, body TEXT NOT NULL, status TEXT NOT NULL, kind TEXT NOT NULL,
  ordinal INTEGER NOT NULL, source TEXT NOT NULL, turn_id TEXT NOT NULL, parent_id TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS session_order ON messages(pilot,session,ordinal);
CREATE INDEX IF NOT EXISTS message_at ON messages(at,id);
CREATE INDEX IF NOT EXISTS reply_parent ON messages(parent_id) WHERE role='assistant' AND kind='final';
CREATE INDEX IF NOT EXISTS by_turn ON messages(pilot,session,turn_id);
CREATE TABLE IF NOT EXISTS trace_isolated(
  id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  body TEXT NOT NULL, role TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS trace_controls(
  id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
  pilot TEXT NOT NULL, session TEXT NOT NULL, isolated INTEGER NOT NULL, paused INTEGER NOT NULL, directive INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS session_controls ON trace_controls(pilot,session) WHERE directive;
CREATE TABLE IF NOT EXISTS trace_interruptions(parent_id TEXT PRIMARY KEY, at TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS trace_sources(key TEXT PRIMARY KEY,cursor TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS trace_checks(pilot TEXT PRIMARY KEY, report TEXT NOT NULL);";

#[derive(Default,Serialize,Deserialize)]
#[serde(default)]
struct Cursor {
    offset: u64, anchor:String, line:u64, session:String, turn:String, parent:String,
    automation:bool, ordinal:u64, gaps:usize, seen:usize, stamp:String, outside:bool, nested:bool, segment:u64,
    // Older Codex rollouts omit turn directories. Once provided, each new turn must prove its scope.
    scoped:bool, turn_cwd:bool, awaiting_cwd:bool,
    // Unverified voice turns can outlive the active cursor after a transport gap.
    #[serde(skip_serializing_if="BTreeSet::is_empty")] pending_voice:BTreeSet<String>,
    // An event can precede a richer response item in the same rollout.
    pending:String, last:String, automated_parent:bool,
    // Persist only row IDs and the normalized digest, never unmasked transcripts.
    mirrors:std::collections::VecDeque<Vec<String>>,
    // Keep the active Claude node digest for implicit continuations. Only
    // rows inserted here may be withdrawn when an ancestor proves to be a child.
    active_node:Option<[u8;32]>,
    // Replay pre-marker sources once, including previously admitted voice turns.
    scope_markers:bool,
    // Durable state is per pilot/session, never per path, turn or caller.
    #[serde(skip)] mode:Option<Mode>,
    #[serde(skip)] replay_prefix:bool,
    #[serde(skip)] replaying:bool,
    #[serde(skip)] reply:Vec<(String,&'static str)>,
    // Track an immediately preceding quote from the same message so an annotation links to it
    // without promoting quotes to user prompts or marking pure quotes as automation.
    #[serde(skip)] quote:Option<(String,String)>,
}
impl Cursor {
    fn begin(&mut self,turn:String){
        self.turn=turn;self.parent.clear();self.automated_parent=false;self.active_node=None;self.mirrors.clear();self.quote=None;
    }
}
#[derive(Default)]
struct Coverage { sources:usize, checked:usize, gaps:usize, children:usize, database:usize, partial:usize }

struct Archive<'a> {
    db:&'a Connection,
    stats:TraceStats, days:BTreeSet<String>, coverage:Coverage,
    dry:bool, fixture:bool, legacy:Option<std::path::PathBuf>,
    recheck:Option<std::collections::HashSet<String>>,
}

fn safe_id(raw:&str)->String {
    if raw.len()<=160 && raw.chars().all(|c|c.is_ascii_alphanumeric() || "-_.".contains(c)) && mask_sensitive(raw).1==0 {
        raw.into()
    } else { util::sha256_hex(raw.as_bytes()) }
}

impl Archive<'_> {
    fn cursor(&self,key:&str)->Fallible<Cursor>{
        let s:Option<String>=self.db.query_row("SELECT cursor FROM trace_sources WHERE key=?",[key],|r|r.get(0)).optional()?;
        Ok(match s {Some(s)=>serde_json::from_str(&s)?,None=>Cursor::default()})
    }

    fn save(&mut self,key:&str,c:&Cursor)->Fallible<()>{
        self.coverage.sources+=1;
        self.coverage.gaps+=c.gaps;
        self.coverage.checked+=c.seen;
        if !self.dry {
            self.db.execute("INSERT OR REPLACE INTO trace_sources VALUES(?,?)",params![key,serde_json::to_string(c)?])?;
        }
        Ok(())
    }

    fn insert(&mut self, pilot:&str, c:&mut Cursor, row:&parse::Row, source:&str, mirror:Option<&str>)->Fallible<String>{
        // A stop marker cannot establish who asked across a workspace boundary.
        let kind=if row.role!="assistant" {row.kind} else if c.automated_parent || c.automation {"automation"}
            else if c.parent.is_empty() && (pilot!="codex" || c.segment!=0) {"unattributed"} else {row.kind};
        if let Some(id)=mirror {
            // A richer item confirms the existing event, including one from an earlier sync.
            // Preserve the original identity, ordinal and links to the owner's prompt.
            if !self.dry {
                if matches!(row.role,"automation"|"quote") {self.disown(pilot,c,id,row)?;}
                if row.role=="user" {self.confirm(id,row)?;}
                let role:Option<String>=self.db.prepare_cached("UPDATE messages SET
                    role=CASE WHEN role='automation' OR (role='quote' AND ?1='user') THEN role ELSE ?1 END,
                    kind=CASE WHEN kind='automation' OR (role='quote' AND ?1='user') OR ?2='unknown' THEN kind ELSE ?2 END,
                    status=CASE WHEN ?3='unknown' OR status='interrupted' THEN status ELSE ?3 END,
                    source=CASE WHEN source LIKE 'thread_history_1.sqlite#%' THEN source ELSE ?4 END,
                    at=CASE WHEN at='' THEN ?5 ELSE at END WHERE id=?6 AND session=?7 AND kind<>'scope_break' RETURNING role")?
                    .query_row(params![row.role,kind,row.status,source,row.at,id,c.session],|r|r.get(0)).optional()?;
                let Some(role)=role else {
                    self.db.prepare_cached("UPDATE trace_isolated SET
                        kind=CASE WHEN kind='automation' OR ?1='unknown' THEN kind ELSE ?1 END,
                        status=CASE WHEN ?2='unknown' OR status='interrupted' THEN status ELSE ?2 END WHERE id=?3")?
                        .execute(params![kind,row.status,id])?;
                    return Ok(id.into())
                };
                match role.as_str() {
                    "user"=>{c.automated_parent=false;}
                    "automation"=>{
                        c.automated_parent=true;
                        if c.parent.as_str()!=id {
                            if c.turn.is_empty() || row.new_turn { c.turn=id.into(); }
                            c.parent=id.into();
                        }
                    }
                    "quote" if c.automated_parent=>{
                        if c.turn==c.parent { c.turn.clear(); }
                        c.parent.clear();
                        c.automated_parent=false;
                    }
                    _=>{}
                }
            }
            return Ok(id.into())
        }
        // A Claude fork copies transcript rows under a new session, retaining their UUID.
        let scope=if pilot=="claude-code" && row.identity.split_once(':').is_some_and(|(x,_)|x.len()==36 && x.matches('-').count()==4) {""} else {&c.session};
        let mut id=util::sha256_hex(format!("{pilot}\0{scope}\0{}\0{}",row.identity,row.role).as_bytes());
        let projection=source.starts_with("thread_history_1.sqlite#");
        let msg_key=row.identity.rsplit_once(':').map_or(row.identity.as_str(),|(k,_)|k);
        // A quote stays unattributed unless a valid user parent already owns the turn;
        // keep existing user attribution intact and clear only stale automation ownership.
        if row.role=="quote" && c.automated_parent {
            if c.turn==c.parent { c.turn.clear(); }
            c.parent.clear();
            c.automated_parent=false;
        }
        // A projected Codex user item can have a different ID from its rollout.
        // Reconcile only across backends. Two real identical messages still count twice.
        if pilot=="codex" && !c.turn.is_empty() {
            let alternate=self.db.prepare_cached(
                "SELECT m.id,coalesce(i.body,m.body),coalesce(t.paused,0)
                 FROM messages m LEFT JOIN trace_isolated i USING(id) LEFT JOIN trace_controls t USING(id)
                 WHERE m.pilot='codex' AND m.session=? AND turn_id=? AND (source LIKE 'thread_history_1.sqlite#%')<>?
                 AND ordinal=? AND (coalesce(i.role,m.role)=? OR t.paused) LIMIT 1")?
                .query_row(params![c.session,c.turn,projection,c.ordinal+1,row.role],|r|
                    Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,bool>(2)?))).optional()?;
            if let Some((original,saved,paused))=alternate {
                if paused || saved==mask_sensitive(&row.text).0 {id=original;}
            }
        }
        let (mode,directive,provisional)=self.policy(pilot,c,row,&id)?;
        let hidden=mode.isolated || mode.paused || provisional;
        let (body,n)=if mode.paused || provisional {(String::new(),0)} else {mask_sensitive(&row.text)};
        let previous=c.parent.clone();
        let quoted=if row.role=="quote" {
            c.quote=Some((msg_key.into(),id.clone()));
            None
        } else {
            c.quote.take().filter(|(k,_)|k.as_str()==msg_key).map(|(_,q)|q)
        };
        if matches!(row.role,"user"|"automation") {
            c.automated_parent=row.role!="user";
            if c.turn.is_empty() || row.new_turn { c.turn=id.clone(); }
            c.parent=id.clone();
        }
        let parent=if row.kind=="annotation" {
            quoted.as_deref().unwrap_or(previous.as_str())
        } else if row.role=="assistant" {
            previous.as_str()
        } else { "" };
        c.ordinal+=1;
        c.seen+=1;
        if row.at.is_empty() { c.gaps+=1; }
        let (public_role,public_body,public_status,public_kind)=if hidden {
            ("automation","","unknown","scope_break")
        } else {(row.role,body.as_str(),row.status,kind)};
        if pilot=="codex" && self.recheck.as_mut().is_some_and(|old|old.remove(&id)) && !self.dry {
            // A rejected segment may previously have owned an in-scope reply.
            self.db.prepare_cached("UPDATE messages SET ordinal=?,turn_id=?,parent_id=?,
                kind=CASE WHEN ?='unattributed' AND kind<>'scope_break' THEN 'unattributed' ELSE kind END WHERE id=?")?
                .execute(params![c.ordinal,c.turn,parent,public_kind,id])?;
        }
        let added=if self.dry {
            !self.db.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE id=?)",[&id],|r|r.get::<_,bool>(0))?
        } else {
            self.db.prepare_cached("INSERT INTO messages(id,pilot,session,at,role,body,status,kind,ordinal,source,turn_id,parent_id)
                VALUES (?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                    role=excluded.role,status=excluded.status,kind=excluded.kind,body=excluded.body
                WHERE messages.kind<>'scope_break' AND messages.session=excluded.session AND (excluded.kind='scope_break'
                  OR (messages.source LIKE 'thread_history_1.sqlite#%' AND excluded.source LIKE 'thread_history_1.sqlite#%'
                    AND (messages.status<>excluded.status OR messages.kind<>excluded.kind OR messages.body<>excluded.body)))")?
                .execute(params![id,pilot,c.session,row.at,public_role,public_body,public_status,public_kind,c.ordinal,source,c.turn,parent])?>0
        };
        if !self.dry && (directive || hidden) {
            self.route(pilot,c,&id,mode,directive)?;
            if mode.isolated && !mode.paused && !provisional && (added || projection) {self.isolate(&id,&body,row,kind,projection)?;}
        }
        // Replay matching source rows without counting an existing message twice.
        let rebuilt=!added && c.replaying && !self.dry && self.db.prepare_cached(
            "UPDATE messages SET turn_id=?,parent_id=?,kind=?,status=?,ordinal=?
             WHERE id=? AND session=? AND source=? AND body=? AND pilot=? AND (kind<>'scope_break' OR ?='scope_break')")?
            .execute(params![c.turn,parent,public_kind,public_status,c.ordinal,id,c.session,source,public_body,pilot,public_kind])?==1;
        if added || rebuilt {
            if rebuilt && row.role=="user"{self.db.execute("DELETE FROM trace_interruptions WHERE parent_id=?",[&id])?;}
            if pilot=="claude-code" {c.reply.push((id.clone(),if row.role=="assistant"{row.kind}else if row.role=="quote"{"part"}else{"root"}));}
            if rebuilt {return Ok(id)}
            if !self.dry && self.legacy.is_some() && !public_body.is_empty(){self.db.execute("INSERT INTO mirrored VALUES(?)",[&id])?;}
            self.stats.turns_written+=1;
            self.stats.masked_hits+=n;
            if let Some(day)=row.at.get(..10) { self.days.insert(day.to_string()); }
        } else if pilot=="claude-code" {
            let existing:Option<(String,String)>=self.db.prepare_cached("SELECT session,coalesce(i.body,m.body)
                FROM messages m LEFT JOIN trace_isolated i USING(id) WHERE m.id=?")?
                .query_row([&id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if let Some((session,stored))=existing {
                let conflict=stored!=body;
                if conflict {c.reply.push((String::new(),"ambiguous"));}
                // A copied fork prompt or conflicting UUID reuse cannot claim this turn.
                if c.parent==id && (session!=c.session || conflict) {c.begin(String::new());}
            }
        }
        Ok(id)
    }

    fn finish_turn(&self,pilot:&str,c:&Cursor,turn:&str,status:&str,at:&str)->Fallible<()> {
        if !self.dry && !turn.is_empty() {
            self.db.execute("UPDATE messages SET status=? WHERE pilot=? AND session=? AND turn_id=? AND role='assistant'
                             AND status<>? AND status<>'interrupted' AND (kind='final' OR ?='interrupted')",
                             params![status,pilot,c.session,turn,status,status])?;
            self.db.prepare_cached("UPDATE trace_isolated SET status=?1 WHERE role='assistant' AND status<>'interrupted'
                AND (kind='final' OR ?1='interrupted') AND id IN
                (SELECT id FROM messages WHERE pilot=?2 AND session=?3 AND turn_id=?4 AND kind='scope_break')")?
                .execute(params![status,pilot,c.session,turn])?;
            // An explicit cancellation before any assistant text is evidence of a stop,
            // not a reason to synthesize an empty message or modify the owner's prompt.
            if status=="interrupted" {
                self.db.execute("INSERT OR REPLACE INTO trace_interruptions SELECT id,? FROM messages
                    WHERE pilot=? AND session=? AND turn_id=? AND role='user' ORDER BY ordinal DESC LIMIT 1",
                    params![at,pilot,c.session,turn])?;
            }
        }
        Ok(())
    }

    fn report(&self,pilot:&str)->Fallible<()>{
        if self.dry {return Ok(())}
        let (total,breaks):(i64,i64)=self.db.query_row(
            "SELECT count(*), count(*) FILTER(WHERE kind='scope_break') FROM messages WHERE pilot=?",
            [pilot],|r|Ok((r.get(0)?,r.get(1)?)))?;
        let v=&self.coverage;
        let gaps=v.gaps + v.partial;
        let mut report=json!({"name":pilot,"messages":total,"gaps":gaps,
            "verified":v.checked>=total as usize && total>breaks && gaps==0 && !self.fixture,
            "sources":v.sources,"checked_messages":v.checked,"skipped_children":v.children,
            "database_sessions":v.database,"partial_lines":v.partial,"checked_at":util::now_iso()});
        if !self.fixture {report["scope_breaks"]=json!(breaks);}
        if pilot=="codex" && !self.fixture {
            report["turn_scope"]=json!(1);
            report["quarantined"]=json!(scope::quarantined(self.db)?);
        }
        self.db.execute("INSERT OR REPLACE INTO trace_checks VALUES(?,?)",params![pilot,report.to_string()])?;
        Ok(())
    }

    fn publish(&self,cfg:&Config)->Fallible<()>{
        let mut pilots=Vec::new();
        for name in PILOTS {
            let saved:Option<String>=self.db.query_row("SELECT report FROM trace_checks WHERE pilot=?",[name],|r|r.get(0)).optional()?;
            pilots.push(if let Some(s)=saved {serde_json::from_str::<Value>(&s)?}
                else {json!({"name":name,"messages":0,"gaps":0,"verified":false})});
        }
        runtime::publish(&cfg.kb_dir().join("trace-health.json"),&json!({"pilots":pilots}))?;
        // Only explicitly supplied synthetic fixtures have a Markdown compatibility mirror.
        if let Some(dir)=&self.legacy {
            files::fixture_mirror(self.db,dir,&self.days)?;
        }
        Ok(())
    }
}

fn run(cfg:&Config,root:&Path,filter:&str,dry:bool,fixtures:Option<String>)->Fallible<TraceStats>{
    if root.join(".plug-off").try_exists()? {return Err("plug is out at source; capture is disabled".into())}
    let filter=if filter=="all" {"all"} else {super::PilotKind::from_str(filter).ok_or("unknown pilot")?.name()};
    let path=cfg.kb_dir().join("archive-v3.sqlite");
    let _guard=if dry {None} else {Some(runtime::state_lock(&cfg.kb_dir(),"trace-v3.lock")?)};
    // Old preview archives may contain misattributed messages. Replaying just
    // their cursors cannot remove those rows. Check before any writable open.
    const ARCHIVE_VER:i64=37;
    let mut upgrade_links=false;
    let mut preview_existing=false;
    if path.is_file() {
        let saved=crate::store::open_ro(&path)?;
        let ver:i64=saved.query_row("PRAGMA user_version",[],|r|r.get(0))?;
        if ver>ARCHIVE_VER || ver<0 {
            return Err(format!("unsupported archive schema version {ver}; keep it intact and upgrade plug").into())
        }
        let (has_msgs,has_links,cols):(bool,bool,i64)=saved.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='messages'),
             EXISTS(SELECT 1 FROM sqlite_schema WHERE name='trace_links'),
             (SELECT count(*) FROM pragma_table_info('trace_links') WHERE name IN ('parent','reply','phase'))",
            [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        let old=has_msgs && cols!=3;
        upgrade_links=has_links && cols!=3;
        let private=ver==ARCHIVE_VER && saved.query_row("SELECT count(*)=2 FROM sqlite_schema
            WHERE type='table' AND name IN ('trace_controls','trace_isolated')",[],|r|r.get::<_,bool>(0))?;
        preview_existing=private;
        let unverified=old || upgrade_links || (has_msgs || has_links) && !private;
        let stale_links=unverified && has_links && saved.query_row("SELECT EXISTS(SELECT 1 FROM trace_links)",[],|r|r.get(0))?;
        if stale_links || unverified && has_msgs && saved.query_row(if !private {
            "SELECT EXISTS(SELECT 1 FROM messages)"
        } else if old {
            "SELECT EXISTS(SELECT 1 FROM messages WHERE pilot IN ('claude-code','antigravity'))"
        } else {
            "SELECT EXISTS(SELECT 1 FROM messages WHERE pilot='claude-code')"
        },[],|r|r.get::<_,bool>(0))? {
            return Err("unverified preview archive; keep it intact and run trace backfill --from <original-project-root> in a fresh workspace".into())
        }
    }
    let db=if dry && preview_existing {
        crate::store::open_ro(&path)?
    } else {
        let db=if dry {Connection::open_in_memory()?} else {Connection::open(&path)?};
        db.execute_batch("PRAGMA busy_timeout=5000; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
        db.execute_batch(SCHEMA)?;
        db
    };
    let legacy=fixtures.as_ref().and_then(|_|cfg.logs_dir()).filter(|p|p.file_name().is_some_and(|n|n=="logs"));
    let mut a=Archive{db:&db,stats:TraceStats::default(),days:BTreeSet::new(),coverage:Coverage::default(),dry,fixture:fixtures.is_some(),legacy,recheck:None};
    if !dry {
        db.execute_batch("BEGIN IMMEDIATE")?;
        if upgrade_links {db.execute_batch("ALTER TABLE trace_links ADD COLUMN parent BLOB;
            ALTER TABLE trace_links ADD COLUMN reply TEXT; ALTER TABLE trace_links ADD COLUMN phase TEXT;")?;}
        if db.query_row("PRAGMA user_version",[],|r|r.get::<_,i64>(0))?<ARCHIVE_VER {
            db.execute_batch(&format!("PRAGMA user_version={ARCHIVE_VER};"))?;
            db.execute_batch("DELETE FROM trace_sources; DELETE FROM trace_checks")?;
        }
        if a.legacy.is_some(){db.execute_batch("CREATE TEMP TABLE mirrored(id TEXT PRIMARY KEY)")?;}
    }
    lineage::prepare(&db,dry)?;
    let root=sources::norm(&util::posix_str(root));
    for pilot in PILOTS {
        if filter!="all" && filter!=pilot {continue}
        a.coverage=Coverage::default();
        if let Some(list)=&fixtures {
            for (p,f) in list.split(';').filter_map(|pair|pair.split_once('=')) {
                if super::PilotKind::from_str(p.trim()).is_some_and(|x|x.name()==pilot) {
                    files::ingest(&mut a,pilot,Path::new(f.trim()),"",files::Session::Unknown,false)?;
                }
            }
        } else {
            sources::native(&mut a,pilot,&root)?;
        }
        a.report(pilot)?;
    }
    if !dry {db.execute_batch("COMMIT")?;a.publish(cfg)?;}
    a.stats.days_touched=a.days.len();
    Ok(a.stats)
}

pub fn sync(cfg:&Config,pilot_filter:&str,dry_run:bool)->Result<TraceStats,String>{
    run(cfg,&cfg.root,pilot_filter,dry_run,std::env::var("PLUG_TRACE_SOURCES").ok()).map_err(|e|e.to_string())
}

pub fn backfill(cfg:&Config,original_root:&Path,dry_run:bool)->Result<TraceStats,String>{
    run(cfg,original_root,"all",dry_run,None).map_err(|e|e.to_string())
}
