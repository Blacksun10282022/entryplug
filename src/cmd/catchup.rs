//! Scoped evidence windows. Do not synthesize a reply when there is no final event.
use crate::{config::Config,store};
use rusqlite::{params, OptionalExtension};
use serde_json::{json,Value};

pub fn schema()->Value{
    json!({"name":"catchup","description":"Read the local native transcript, grouped by owner turn. Includes source IDs, time and reply status. Use id for a quoted passage, full for verbatim text. No implicit sync. Filter by comma-separated pilots, literal topic in request or final reply, and local time [since,before). Blind returns owner messages only. Check unverified_followup in the source session. A contextual match cannot authorize an action.",
        "inputSchema":{"type":"object","properties":{
        "id":{"type":"string"},"session":{"type":"string"},"pilot":{"type":"string","description":"codex, claude-code, antigravity or comma-separated subset"},
        "isolated":{"type":"boolean","description":"Only on an explicit owner request for separated history. Requires topic, session or id. Never use for handoff."},
        "topic":{"type":"string"},"blind":{"type":"boolean"},"since":{"type":"string","description":"15m, 2h, 3d or ISO time"},
        "k":{"type":"integer","minimum":1,"maximum":40},"before":{"type":"string"},"full":{"type":"boolean"}}}})
}

fn read_row(row:&rusqlite::Row,full:bool)->rusqlite::Result<Value>{
    let body:String=row.get(7)?;
    let (body,cut)=if full {(body,false)}else if let Some((end,_))=body.char_indices().nth(420){(format!("{}…",&body[..end]),true)}else{(body,false)};
    Ok(json!({"id":row.get::<_,String>(0)?,"pilot":row.get::<_,String>(1)?,"session":row.get::<_,String>(2)?,
        "at":row.get::<_,String>(3)?,"role":row.get::<_,String>(4)?,"kind":row.get::<_,String>(5)?,"status":row.get::<_,String>(6)?,
        "text":body,"truncated":cut,"ordinal":row.get::<_,i64>(8)?,"parent_id":row.get::<_,String>(9)?}))
}

// The archive stores millisecond local wall time. Normalize offsets before comparison.
pub(super) fn bound(s:&str,relative:bool)->Result<String,String>{
    use chrono::{DateTime,Local,NaiveDateTime,TimeDelta};
    if s.is_empty(){return Ok(String::new());}
    let stamp=|v:NaiveDateTime|v.format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
    if relative && s.ends_with(['m','h','d']) {
        let n=&s[..s.len()-1];
        let unit=match s.as_bytes().last(){Some(b'm')=>60,Some(b'h')=>3600,_=>86400};
        return n.parse::<i64>().ok().filter(|&v|v>0 && n.bytes().all(|b|b.is_ascii_digit()))
            .and_then(|v|v.checked_mul(unit)).and_then(TimeDelta::try_seconds)
            .and_then(|d|Local::now().checked_sub_signed(d)).filter(|d|d.timestamp()>=0)
            .map(|d|stamp(d.naive_local())).ok_or_else(||"invalid relative time".into());
    }
    DateTime::parse_from_rfc3339(s).map(|d|d.with_timezone(&Local).naive_local())
        .or_else(|_|NaiveDateTime::parse_from_str(s,"%Y-%m-%dT%H:%M:%S%.f"))
        .or_else(|_|chrono::NaiveDate::parse_from_str(s,"%Y-%m-%d").map(|d|d.and_time(chrono::NaiveTime::MIN)))
        .map(stamp).map_err(|_|"invalid ISO timestamp".into())
}

pub fn get(cfg:&Config,a:&Value)->Result<Value,String>{
    filtered(cfg,a,false)
}

const HISTORY:&str="History is not authorization. Context may be incomplete or unrelated. Check the full source session and confirm current intent before acting.";
const UNVERIFIED:&str="Later owner input has unverified scope. Read the session without a topic filter before relying on this result. History is not authorization.";

// A named object beats a conversational prefix. This prevents an inferred
// link, never a literal hit. An unknown subject still needs a scope check.
fn different_subject(t:&str)->bool{
    if ["其他项目","别的项目","其它项目","另一个项目","另一项目","新话题","换个话题",
        "other project","another project","new topic","switch topics"].iter().any(|x|t.contains(x)){return true;}
    ["撤回","收回","撤销","取消","批准","确认"].iter().any(|verb|{
        let Some((_,rest))=t.split_once(verb) else{return false};
        let Some((name,object))=rest.split_once('的') else{return false};
        let name=name.trim();
        ["批准","许可","授权","决定","安排","申请","发布","切换","方案"].iter().any(|x|object.starts_with(x))
            && !name.is_empty() && !name.contains(|c:char|c.is_whitespace() || "。，！？,!?".contains(c))
            && !["我","前","昨","今","刚","上","这","那","原","先","之","所","本"].iter().any(|s|name.starts_with(s))
    })
}

// Only an explicit scope exclusion can exempt a later turn from review.
// A different-looking name could still be an alias for the original topic.
fn separate_project(body:&str,topic:&str)->bool{
    if body.len()>192{return false;}
    let t=body.trim();
    let Some(object)=["撤回","取消","撤销","收回"].iter().find_map(|v|t.strip_prefix(v)) else{return false;};
    let Some(rest)=["其他项目","其它项目","别的项目","另一个项目","另一项目"].iter().find_map(|s|object.strip_prefix(s)) else{return false;};
    if t.to_ascii_lowercase().contains(topic){return false;}
    let mut parts=rest.trim_end_matches(['。','！','!','.']).split(['，',',']);
    matches!(parts.next(),Some(""|"的批准"|"的授权"|"的安排"|"的申请"))
        && parts.all(|p|matches!(p.trim(),"别发了"|"先别发了"|"先别发"|"先不发"|"先不要发"))
}

// A contextual match is a lead, never an inferred decision.
fn continuation(raw:&str)->bool{
    let text=raw.trim().trim_matches(|ch:char|ch.is_ascii_punctuation() || "。！？，、；".contains(ch)).trim();
    if text.is_empty() || text.chars().count()>48{return false;}
    let t=text.to_ascii_lowercase();
    if different_subject(&t){return false;}
    // Limit Latin-script inferences to short standalone responses. An initial
    // article or imperative can introduce a new object, also in a mixed sentence.
    if t.is_ascii() {
        return matches!(t.as_str(),"a"|"b"|"c"|"d"|"ok"|"okay"|"yes"|"no"|"stop"|"cancel"|"withdraw"|"retract"|"approved"|"approve"|"revoke"|"wait"|"undo"|"proceed"|"hold"
            |"go ahead"|"do it"|"don't"|"do not"|"never mind"|"scratch that"|"hold on"|"i changed my mind")
            || (t.len()<=2 && t.bytes().all(|c|c.is_ascii_digit()));
    }
    if t.split(|c:char|!c.is_ascii_alphabetic()).any(|word|word.len()>1){return false;}
    t.split(['。','！','？','，',',','!','?','；',';']).any(|part|{
            let clause=part.trim().trim_start_matches(['我','请','先','您','你']);
            ["反悔","不算","暂停","暂时","停一","别","等我","等会","等下","缓一","再等等","不发","不做","不切","不动","不急"].iter().any(|s|clause.starts_with(s))
                || (["刚","这","那","上"].iter().any(|s|clause.starts_with(s)) && clause.contains("不算"))
        })
        || ["你也","你再","你看","你觉得","那就","然后","按刚才","先不","上一条","你刚才","刚刚说的"].iter().any(|s|t.starts_with(s))
        || ["我想了","想了一下","重新考虑","刚刚","先等一下","请","刚才","还是","那条","这条","把它","我决定"].iter().any(|s|t.starts_with(s))
            && ["撤回","撤销","取消发布","别发了","不许发","先别发"].iter().any(|s|t.contains(s))
        || ["刚才不算","追加","补充","更正","改口","刚才那条","先撤回","以这个为准","我改主意","同意","就按","批准","确认","选","允许","不行","别发","可以","就它","撤回","收回","取消","先停","先别","不要","不许","作废","改成","改为","算了","等一下"].iter().any(|s|t.starts_with(s))
        || matches!(t.as_str(),"好"|"好的"|"行"|"是"|"对"|"不"|"继续"|"发吧"|"没问题"|"就这样")
}

pub(super) fn filtered(cfg:&Config,a:&Value,owner_only:bool)->Result<Value,String>{
    if !a.is_null() && !a.is_object(){return Err("expected an object".into());}
    for (name,value) in a.as_object().into_iter().flatten() {
        let ok=match name.as_str(){
            "k"=>value.as_u64().is_some_and(|k|(1..=40).contains(&k)),
            "isolated" if !owner_only=>value.is_boolean(),
                "full"|"blind"=>value.is_boolean(),
            "pilot"|"topic"|"session"|"id"|"since"|"before"=>value.as_str().is_some_and(|s|!s.trim().is_empty() && s.len()<=1024 && !s.contains('\0')),
            _=>false,
        };
        if !ok{return Err("invalid catchup filter".into());}
    }
    let path=cfg.readable_archive()?;
    let db=store::open_archive_ro(&path)?;
    let s=|k:&str|a[k].as_str().unwrap_or("");
    let (pilot,session,id,before)=(s("pilot"),s("session"),s("id"),s("before"));
    let pilots:Vec<_>=pilot.split(',').map(str::trim).collect();
    if !pilot.is_empty() && pilots.iter().any(|p|!matches!(*p,"codex"|"claude-code"|"antigravity")){return Err("unknown pilot".into());}
    let pilot=format!(",{},",pilots.join(","));
    let (since,before,topic)=(bound(s("since"),true)?,bound(before,false)?,s("topic").trim().to_ascii_lowercase());
    if !before.is_empty() && since>=before {return Err("empty time range".into());}
    let blind=a["blind"].as_bool().unwrap_or(false);
    if blind && !id.is_empty(){return Err("blind mode does not accept an event id".into());}
    let full=a["full"].as_bool().unwrap_or(false);
    let k=a["k"].as_u64().unwrap_or(6).clamp(1,40) as i64;
    if a["isolated"]==true {
        if topic.is_empty() && id.is_empty() && session.is_empty(){return Err("isolated recall requires a topic, session or id".into());}
        let err=|e:rusqlite::Error|e.to_string();
        let mut q=db.prepare("SELECT m.id,m.pilot,m.session,m.at,i.role,i.kind,i.status,i.body,m.ordinal,''
            FROM trace_isolated i JOIN messages m USING(id) JOIN trace_controls c USING(id)
            WHERE c.isolated=1 AND c.paused=0 AND c.session=m.session AND c.pilot=m.pilot
            AND m.kind='scope_break' AND m.body='' AND i.role IN ('user','assistant')
            AND (?1=',,' OR instr(?1,','||m.pilot||',')) AND (?2='' OR m.session=?2)
            AND (?3='' OR m.at<?3) AND (?4='' OR m.id=?4) AND m.at>=?5
            AND (?6='' OR instr(lower(i.body),?6)) AND (NOT ?7 OR i.role='user')
            ORDER BY m.at DESC,m.rowid DESC").map_err(err)?;
        let rows=q.query_map(params![&pilot,session,&before,id,&since,&topic,blind],|r|read_row(r,full)).map_err(err)?;
        let mut out=vec![];
        for row in rows {
            let row=row.map_err(err)?;
            if cfg.is_excluded(&format!("archive-v3/{}.md",row["id"].as_str().unwrap_or(""))){continue;}
            out.push(json!({"message":row}));
            if out.len()>=k as usize {break;}
        }
        return Ok(json!({"source":"isolated","blind":blind,"turns":out,
            "scope_note":"Separated transcript excerpts only. No implied reply pairing or permission to act."}));
    }
    let columns="SELECT id,pilot,session,at,role,kind,status,body,ordinal,parent_id FROM messages ";
    let mut out=vec![];
    let err=|e:rusqlite::Error|e.to_string();
    let allowed_id=|id:&str| !cfg.is_excluded(&format!("archive-v3/{id}.md"));
    let allowed=|v:&Value| v["kind"]!="scope_break" && allowed_id(v["id"].as_str().unwrap_or(""));
    let has_win=!since.is_empty() || !before.is_empty();
    let owner_only_scope=blind || owner_only;
    let allow_assistant=!owner_only_scope && id.is_empty();
    let allow_cross_day=allow_assistant && !since.is_empty();

    let exists=|kind,name|db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type=? AND name=?)",[kind,name],|r|r.get::<_,bool>(0)).map_err(err);
    let has_stops=exists("table","trace_interruptions")?;
    // Pre-3.0 archives can be read before their first sync, without the
    // parent index. Use one pass over replies for those archives.
    let reply_match=if allow_assistant && !topic.is_empty() && exists("index","reply_parent")?{
        "EXISTS(SELECT 1 FROM messages r WHERE r.parent_id=messages.id AND r.role='assistant' AND r.kind='final'
          AND r.at>=?5 AND (?3='' OR r.at<?3) AND (?9=0 OR r.at<>'') AND instr(lower(r.body),?6)>0)"
    }else{
        "id IN (SELECT parent_id FROM messages WHERE at>=?5 AND (?3='' OR at<?3) AND (?9=0 OR at<>'')
          AND role='assistant' AND kind='final' AND instr(lower(body),?6)>0)"
    };
    let mut q=db.prepare(&format!("{columns} WHERE at>=?5 AND (?1=',,' OR instr(?1,','||pilot||',')) AND (?2='' OR session=?2)
         AND (?9=0 OR (at>'' AND trim(at)<>'' AND (?3='' OR at<?3))) AND (
             (?4<>'' AND id=?4 AND (?6='' OR instr(lower(body),?6)>0))
             OR (?8 AND role='user' AND (
                 ?6='' OR instr(lower(body),?6)>0 OR kind='annotation'
                 OR length(trim(body,char(9,10,13,32)))<=48 OR (?7 AND {reply_match})))
             OR (?10 AND role='assistant' AND kind='final' AND parent_id<>'' AND EXISTS (
                 SELECT 1 FROM messages p WHERE p.id=messages.parent_id AND p.pilot=messages.pilot AND p.session=messages.session
                   AND p.role='user' AND p.at>'' AND trim(p.at)<>'' AND p.at<?5))
         ) ORDER BY at DESC,ordinal DESC,id DESC")).map_err(err)?;
    let filters=params![&pilot,session,&before,id,&since,&topic,allow_assistant,id.is_empty(),has_win,allow_cross_day];
    let rows=q.query_map(filters,|r|Ok((read_row(r,full)?,r.get::<_,String>(7)?))).map_err(err)?;
    // Look back only through short choices in the same pilot and session.
    // Excluded rows, automation, quotations and unrelated prompts end this chain.
    // On upgrade, a boundary may be inserted after both original messages.
    // Its native ordinal, not its insertion order, severs the link.
    let earlier="WHERE pilot=?1 AND session=?2 AND ordinal<?3 AND (kind='scope_break' OR rowid<(SELECT rowid FROM messages WHERE id=?4))";
    let mut prior=db.prepare(&format!("SELECT id,at,role,kind,body,ordinal FROM messages {earlier}
        AND role IN ('user','quote','automation') ORDER BY ordinal DESC,rowid DESC LIMIT 4")).map_err(err)?;
    // A rotated source restarts at ordinal one. Do not interleave obsolete
    // rows with the current sequence. Replayed scope breaks still take priority.
    let mut history=db.prepare(&format!("{columns} {earlier} AND (kind='scope_break' OR rowid>=coalesce((
        SELECT max(rowid) FROM messages WHERE pilot=?1 AND session=?2 AND ordinal=1 AND rowid<(SELECT rowid FROM messages WHERE id=?4)
        ),0)) ORDER BY ordinal DESC,rowid DESC")).map_err(err)?;
    // Claude can resolve a child's explicit parent after ingesting its reply.
    let mut replies=db.prepare(&format!("{columns} WHERE pilot=?1 AND session=?2 AND parent_id=?4 AND (ordinal>?3 OR pilot='claude-code')
        AND at>=?6 AND ((?5='' AND ?6='') OR at<>'') AND (?5='' OR at<?5) AND role='assistant' AND
        (kind='final' OR (kind IN ('progress','unknown') AND status IN ('partial','interrupted')))
        ORDER BY (kind='final') DESC,ordinal DESC LIMIT 1")).map_err(err)?;
    // Peer text can only veto a link, never supply an owner-only match.
    let mut prompts=db.prepare("SELECT id,body FROM messages WHERE pilot=?1 AND session=?2
        AND ordinal>?3 AND ordinal<?4 AND role='assistant' AND kind='final' AND (?5='' OR at<?5)
        ORDER BY ordinal").map_err(err)?;
    let mut seen=std::collections::HashSet::new();
    // Most requests finish in a few rows. Only scan for candidate sessions
    // when a sparse topic would otherwise force thousands of chain lookups.
    let mut topic_sessions=std::collections::HashSet::new();
    for (scanned,row) in rows.enumerate(){
        // A short recent history often contains dozens of nonmatching turns.
        if scanned==128 && !topic.is_empty() && id.is_empty(){
            let mut sq=db.prepare("SELECT DISTINCT pilot,session FROM messages
                 WHERE (?1=',,' OR instr(?1,','||pilot||',')) AND (?2='' OR session=?2)
                   AND (?5=0 OR (at>'' AND trim(at)<>'' AND (?3='' OR at<?3)))
                   AND (role='user' OR (?6 AND (role='quote' OR (role='assistant' AND kind='final'))))
                   AND instr(lower(body),?4)>0").map_err(err)?;
            topic_sessions=sq.query_map(params![&pilot,session,&before,&topic,has_win,!owner_only_scope],|r|{
                Ok(format!("{}\0{}",r.get::<_,String>(0)?,r.get::<_,String>(1)?))
            }).map_err(err)?.collect::<rusqlite::Result<_>>().map_err(err)?;
            if topic_sessions.is_empty(){break;}
        }
        let (turn,body)=row.map_err(err)?;
        if !allowed(&turn){continue;}
        let (p,t,n,key)=(&turn["pilot"],&turn["session"],&turn["ordinal"],&turn["id"]);
        let mut direct=topic.is_empty() || body.to_ascii_lowercase().contains(&topic);
        if !direct && turn["role"]=="user" && separate_project(&body,&topic){continue;}
        let mut item=json!({"context_note":HISTORY});
        if !topic_sessions.is_empty() && !topic_sessions.contains(&format!("{}\0{}",p.as_str().unwrap(),t.as_str().unwrap())){continue;}
        if turn["role"]=="assistant" && id.is_empty(){
            let parent=turn["parent_id"].as_str().unwrap_or("");
            if !allowed_id(parent) || !seen.insert(parent.to_owned()){continue;}
            if !direct && !db.query_row("SELECT instr(lower(body),?)>0 FROM messages WHERE id=?",
                params![topic,parent],|r|r.get::<_,bool>(0)).map_err(err)?{continue;}
            item["prompt_outside_window"]=json!(true);
            item["window_note"]=json!("Earlier prompt omitted; only the final reply was in this window.");
        }
        let anchor=params![p.as_str(),t.as_str(),n.as_i64(),key.as_str()];
        let short=turn["role"]=="user" && (turn["kind"]=="annotation" || body.trim().chars().count()<=48);
        let followup=short && (turn["kind"]=="annotation" || continuation(&body));
        let mut pivot=false;
        if followup && !direct && id.is_empty(){
            let mut candidates=prior.query(anchor).map_err(err)?;
            while let Some(r)=candidates.next().map_err(err)?{
                let get=|i:usize|r.get::<_,String>(i).map_err(err);
                let (prev,stamp,text)=(get(0)?,get(1)?,get(4)?);
                if get(2)?!="user" || !allowed_id(&prev) ||
                    (has_win && stamp.is_empty()) || (!before.is_empty() && stamp>=before) ||
                    (turn["kind"]=="annotation" && turn["parent_id"]!=prev){break;}
                if text.to_ascii_lowercase().contains(&topic){
                    let anchor=r.get::<_,i64>(5).map_err(err)?;
                    let mut replies=prompts.query(params![p.as_str(),t.as_str(),anchor,n.as_i64(),before]).map_err(err)?;
                    let mut first=true;
                    while let Some(reply)=replies.next().map_err(err)?{
                        if !allowed_id(&reply.get::<_,String>(0).map_err(err)?){pivot=true;break;}
                        let answer=reply.get::<_,String>(1).map_err(err)?.to_ascii_lowercase();
                        let has=|target|answer.split(|c:char|!c.is_ascii_alphanumeric()).any(|w|w==target);
                        let menu=(has("a") && has("b")) || (has("1") && has("2"));
                        let new_question=answer.contains(['？','?']) && ["另外","换到","再说","呢？","呢?","what about","next project"].iter().any(|s|answer.contains(s));
                        if different_subject(&answer) || (!first && (menu || new_question)) {pivot=true;break;}
                        first=false;
                    }
                    if pivot{break;}
                    direct=true;
                    item["topic_match"]=json!("preceding owner message");
                    if stamp<since {item["context_outside_window"]=json!(true);}
                    break;
                }
                if get(3)?=="annotation" || !continuation(&text){break;}
            }
        }
        if owner_only_scope && !direct {continue;}
        // The preceding question can explain a short choice. Independently,
        // a literal topic hit can be an example qualified by earlier owner text.
        // Stop on the first gap, hidden row, quotation or workspace boundary.
        // Only the question can supply an ordinary non-blind topic match.
        let question=!blind && short && (topic.is_empty() || (followup && !pivot));
        let context=direct && !topic.is_empty() && id.is_empty() && turn["role"]=="user";
        if question || context {
            let rows=history.query_map(anchor,|r|read_row(r,full)).map_err(err)?;
            for (ordinal,row) in (0..n.as_i64().unwrap()).rev().zip(rows) {
                let v=row.map_err(err)?;
                let at=v["at"].as_str().unwrap();
                if v["ordinal"]!=ordinal || !allowed(&v) || at<since.as_str() || (has_win && at.trim().is_empty())
                    || (!before.is_empty() && at>=before.as_str()) || v["kind"]=="automation" {break;}
                if question && item["preceding_context"].is_null() && (v["role"]!="assistant" || v["kind"]=="final"){
                    item["preceding_context"]=v.clone();
                    if !context {break;}
                }
                if v["role"]=="assistant"{continue;}
                if v["role"]!="user"{break;}
                if item["owner_context"].is_null(){item["owner_context"]=v;continue;}
                item["owner_context"]["earlier_owner_id"]=v["id"].clone();
                if owner_only{item["earlier_owner_sha256"]=crate::util::sha256_hex(v.to_string().as_bytes()).into();}
                break;
            }
        }
        if !blind && turn["role"]=="user" {
            let reply=replies.query_row(params![p.as_str(),t.as_str(),n.as_i64(),key.as_str(),before,since],|r|read_row(r,full))
                .optional().map_err(err)?.filter(allowed);
            item["reply_status"]=reply.as_ref().map_or(json!("unknown"),|r|r["status"].clone());
            if reply.is_none() && has_stops && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM trace_interruptions WHERE parent_id=?1 AND at>=?3 AND ((?2='' AND ?3='') OR at<>'') AND (?2='' OR at<?2))",
                params![key.as_str(),before,since],|r|r.get::<_,bool>(0)).map_err(err)? {
                item["reply_status"]=json!("interrupted");
            }
            item["reply"]=json!(reply.filter(|r|r["kind"]=="final"));
            if !direct {
                let Some(source)=db.query_row("SELECT CASE WHEN id=?2 THEN 'reply' ELSE 'preceding_context' END FROM messages
                    WHERE id IN (?2,?3) AND instr(lower(body),?1)>0 ORDER BY (id=?2) DESC LIMIT 1",
                    params![topic,item["reply"]["id"].as_str(),item["preceding_context"]["id"].as_str()],
                    |r|r.get::<_,String>(0)).optional().map_err(err)? else {continue;};
                item["topic_match"]=json!(source);
            }
        }
        item["message"]=turn;
        out.push(item);
        if out.len()>=k as usize {break;}
    }
    // Check the session tail independently of the topic matcher and its
    // length/chain limits. The indexed seek uses the same archive snapshot.
    // Only the source pointer is public. A review also binds the raw tail.
    if !topic.is_empty() && id.is_empty() && !out.is_empty(){
        use sha2::{Digest,Sha256};
        // A rotated native file restarts its cursor, reusing ordinal values.
        // Check later imports within this snapshot even on a timestamp tie.
        // Do not surface old high ordinals again after a fresh topic anchor.
        let mut later=db.prepare("SELECT id,at,kind,body FROM messages
            WHERE pilot=?1 AND session=?2 AND rowid>(SELECT rowid FROM messages WHERE id=?3)
            AND ((kind='scope_break' AND ordinal>?7) OR (role='user' AND (ordinal>?7 OR at>=?8 OR at='')
                AND at>=?4 AND (?5='' OR at<?5) AND (?6=0 OR trim(at)<>'')))
            ORDER BY rowid").map_err(err)?;
        let mut checked=std::collections::HashSet::new();
        for item in &mut out {
            let msg=&item["message"];
            let (p,s)=(msg["pilot"].as_str().unwrap(),msg["session"].as_str().unwrap());
            if !checked.insert((p.to_owned(),s.to_owned())){continue;}
            let mut rows=later.query(params![p,s,msg["id"].as_str(),since,before,has_win,msg["ordinal"].as_i64(),msg["at"].as_str()]).map_err(err)?;
            let mut pending=None;
            let mut hash=Sha256::new();
            while let Some(row)=rows.next().map_err(err)?{
                if row.get::<_,String>(2).map_err(err)?=="scope_break"{break;}
                let key=row.get::<_,String>(0).map_err(err)?;
                if !allowed_id(&key){continue;}
                let body=row.get_ref(3).map_err(err)?.as_str().map_err(|e|e.to_string())?;
                if separate_project(body,&topic){continue;}
                let at=row.get::<_,String>(1).map_err(err)?;
                if pending.is_none(){pending=Some(json!({"at":at,"id":key}));}
                if !owner_only{break;}
                for field in [key.as_str(),at.as_str(),body]{hash.update((field.len() as u64).to_le_bytes());hash.update(field);}
            }
            if let Some(input)=pending {
                item["unverified_followup"]=input;
                item["context_note"]=json!(UNVERIFIED);
                if owner_only{item["tail_sha256"]=hex::encode(hash.finalize()).into();}
            }
        }
    }
    let warning=if out.iter().any(|i|i.get("unverified_followup").is_some()){UNVERIFIED}else{HISTORY};
    let mut result=json!({"source":"archive-v3","order":"newest first","turns":out,"blind":blind,"since":since,"before":before,"context_note":warning});
    if !topic.is_empty() && out.len()==k as usize {
        result["scope_note"]=json!("Result limit reached. Follow-up checks cover only the sessions shown. Earlier sessions may be missing.");
    }
    Ok(result)
}

pub fn run(cfg:&Config,args:&[String])->i32{
    let (mut a,mut json_out,mut iter)=(json!({}),false,args.iter());
    while let Some(k)=iter.next(){
        match k.as_str(){
            "--pilot"|"--since"|"--topic"|"--id"|"--before"|"--session"=>if let Some(v)=iter.next(){a[&k[2..]]=json!(v)}else{return 2},
            "-k"|"--k"=>if let Some(v)=iter.next().and_then(|v|v.parse::<u64>().ok()){a["k"]=json!(v)}else{return 2},
            "--isolated"=>a["isolated"]=json!(true),"--blind"=>a["blind"]=json!(true),"--full"=>a["full"]=json!(true),"--json"=>json_out=true,_=>{eprintln!("unknown catchup flag");return 2;}
        }
    }
    match get(cfg,&a){
        Err(e)=>{eprintln!("catchup: {e}");1},
        Ok(v)=>{
            if json_out{println!("{v}");return 0;}
            if let Some(note)=v["scope_note"].as_str(){println!("[{note}]");}
            let turns=v["turns"].as_array().unwrap();
            if !turns.is_empty() && v["context_note"]==HISTORY {println!("[{HISTORY}]");}
            for item in turns{
                if let Some(at)=item["unverified_followup"]["at"].as_str(){
                    println!("[{UNVERIFIED} {} · {} · {at}]",item["message"]["pilot"].as_str().unwrap(),item["message"]["session"].as_str().unwrap());
                }
                for key in ["owner_context","preceding_context","message","reply"] {
                    let row=&item[key];if row.is_null(){continue;}
                    if key=="preceding_context" && row["id"]==item["owner_context"]["id"] {continue;}
                    if key=="owner_context"{println!("[Previous owner message, context only]");}
                    let s=|k:&str|row[k].as_str().unwrap_or("");
                    println!("{} · {} · {} · {} [{}]  {}\n{}",s("at"),s("pilot"),s("role"),s("kind"),s("status"),s("id"),s("text"));
                }
                if let Some(note)=item["window_note"].as_str(){println!("[{note}]");}
                if v["source"]!="isolated" && v["blind"]!=true && item["message"]["role"]=="user" && item["reply"].is_null(){
                    println!("[no verified final reply · {}]",item["reply_status"].as_str().unwrap_or("unknown"));
                }
                println!();
            }
            0
        }
    }
}
