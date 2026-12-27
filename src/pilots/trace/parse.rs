use super::{safe_id, util, Archive, Cursor, Fallible, Mode};
use chrono::{DateTime, Local, NaiveDateTime};
use serde_json::Value;

pub(super) struct Row {
    pub text:String, pub role:&'static str, pub kind:&'static str, pub status:&'static str,
    pub at:String, pub identity:String, pub new_turn:bool, pub cover:Mode, pub event:bool,
}
pub(super) fn field<'a>(v:&'a Value,k:&str)->&'a str {v[k].as_str().unwrap_or("")}
fn flag(v:&Value,k:&str)->bool {v[k].as_bool()==Some(true)}
pub(super) fn date(ts:&str)->String {
    if let Ok(d)=DateTime::parse_from_rfc3339(ts) { return d.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S%.3f").to_string() }
    NaiveDateTime::parse_from_str(ts,"%Y-%m-%dT%H:%M:%S%.f").map(|d|d.format("%Y-%m-%dT%H:%M:%S%.3f").to_string()).unwrap_or_default()
}
fn content(v:&Value,owner:bool)->String {
    if let Some(s)=v.as_str(){return s.into()}
    v.as_array().into_iter().flatten().filter_map(|b|{
        if matches!(field(b,"type"),"text"|"input_text"|"output_text"|"Text"|"OutputText") {
            b["text"].as_str().filter(|s|!owner || !harness(s))
        } else {None}
    }).collect::<Vec<_>>().join("\n")
}
pub(super) fn has_text(p:&Value)->bool {
    let text=content(p.get("content").or_else(||p.get("message")).unwrap_or(&p["text"]),true);
    !text.trim().is_empty() && !harness(&text)
}
fn tag<'a>(s:&'a str,name:&str)->Option<&'a str>{
    s.split_once(&format!("<{name}>")).and_then(|(_,x)|x.split_once(&format!("</{name}>"))).map(|(t,_)|t.trim())
}
fn starts(s:&str,prefixes:&[&str])->bool {prefixes.iter().any(|p|s.starts_with(p))}

pub(super) fn is_child(p:&Value)->bool{
    p["source"].get("subagent").is_some() || matches!(field(p,"thread_source"),"subagent"|"sub_agent")
        || flag(p,"isSidechain") || !field(p,"parent_conversation_id").is_empty()
}
pub(super) fn is_job(s:&str)->bool{
    matches!(s,"exec"|"automation"|"scheduled"|"cron"|"background"|"subagent"|"agent"|"hook"|"scheduler"|"scheduled_task"|"automation_run"|"agent_spawn"|"automated")
}

type Piece=(&'static str,&'static str,String);
fn realtime(text:&str)->Vec<Piece>{
    // input is a synthesized delegation header, not an additional human turn.
    let mut parts:Vec<Piece>=Vec::new();
    for l in tag(text,"transcript_delta").unwrap_or_default().lines() {
        let line=l.trim();
        let who=line.split_once([':', '：']).map(|(w,b)|(w.trim().to_ascii_lowercase(),b.trim()));
        match who {
            Some((w,b)) if w=="user"=>parts.push(("user","prompt",b.into())),
            Some((w,b)) if w=="assistant"=>parts.push(("assistant","unknown",b.into())),
            Some((w,_)) if matches!(w.as_str(),"system"|"tool"|"developer")=>parts.push(("","","".into())),
            _=>if let Some((_,_,body))=parts.last_mut(){body.push('\n');body.push_str(l);}
        }
    }
    parts.retain(|(r,_,t)|!r.is_empty() && !t.is_empty());
    if parts.is_empty() {
        if let Some(input)=tag(text,"input") {parts.push(("automation","automation",input.into()))}
    }
    parts
}

fn scheduled(s:&str)->bool{
    if !s.starts_with(['[','【']) {return false}
    let heading=s.split([']','】','\n']).next().unwrap_or_default().chars().take(96).collect::<String>();
    ["定时","一次性","到点","巡检","轮询","闹钟触发","自动检查"].iter().any(|x|heading.contains(x))
        || (heading.contains("落地") && heading.contains(" · "))
}
fn harness(text:&str)->bool {
    let s=text.trim().trim_start_matches('\u{feff}').trim();
    starts(s,&["# AGENTS.md instructions","<environment_context","<system-reminder","<local-command-","<bash-stdout",
        "<bash-stderr","<user-prompt-submit-hook","<command-message","<command-name","<persisted-output",
        "<available-deferred-tools","<skills_instructions","<permissions instructions","<turn_aborted","<tool_result","<system_message",
        "[SYSTEM NOTIFICATION","Stop hook feedback","[Request interrupted by user","This session is being continued from a previous conversation"])
}
// Return a complete leading excerpt and the text still outside it. Markup
// inside the selection must never be able to turn a quote into a command.
fn envelope<'a>(s:&'a str,names:&[&str])->Option<(&'a str,&'a str)> {
    let (head,body)=s.strip_prefix('<')?.split_once('>')?;
    let name=head.split_whitespace().next()?;
    if !names.contains(&name){return None}
    let open=format!("<{name}");
    let close=format!("</{name}>");
    // Claude pastes can repeat the opening ID in the closing tag.
    // Match it at the current nesting level. A mismatched ID cannot release a quote.
    let mut stack=vec![head];
    for (i,_) in body.match_indices('<') {
        let here=&body[i..];
        let matched=here.strip_prefix(&close).or_else(||{
            if name!="pasted_content" {return None;}
            here.strip_prefix("</")?.strip_prefix(*stack.last()?)?.strip_prefix('>')
        });
        if let Some(rest)=matched {
            stack.pop();
            if stack.is_empty(){return Some((&body[..i],rest))}
        } else if here.strip_prefix(&open).is_some_and(|r|r.starts_with(['>',' ','\t','\r','\n'])) {
            if stack.len()>=64 {break;}
            if let Some((inner,_))=here[1..].split_once('>'){stack.push(inner);}
        }
    }
    // An unterminated wrapper does not prove that any of its text is outside.
    Some((s,""))
}
fn excerpt(s:&str)->Option<(&str,&str)> {
    if s.starts_with("> ") || s.starts_with('>') && s.contains('\n') {
        let end=s.split_inclusive('\n').take_while(|l|l.trim().is_empty() || l.trim_start().starts_with('>')).map(str::len).sum();
        return Some((s[..end].trim_end(),&s[end..]))
    }
    envelope(s,&["quote","quoted_text","quoted_message","selected_text","user_selection","pasted_content"])
}
fn agy_request(s:&str)->&str {
    let raw=s.trim_start().trim_start_matches('\u{feff}').trim_start();
    if let Some((body,_))=envelope(raw,&["USER_REQUEST"]) {
        if body!=raw {return body.trim()}
    }
    raw.split_once("<ADDITIONAL_METADATA>").map_or(raw,|(before,_)|before)
}
const ANNOTATIONS:&str="# Response annotations:";
fn request_body(mut s:&str)->Option<&str> {
    loop {
        if let Some(markup)=s.strip_prefix(ANNOTATIONS) {
            // Some clients describe the annotations before the XML block.
            let start=markup.find("<response-annotations")?;
            let (_,tail)=envelope(&markup[start..],&["response-annotations"])?;
            s=tail.trim_start();
            continue
        }
        if let Some(body)=["## My request for Codex:","## My request:","# My request:"].iter().find_map(|h|s.strip_prefix(h)) {
            return Some(body)
        }
        s=s.split_once('\n')?.1;
    }
}
fn prompt(text:&str,job:bool)->Vec<Piece>{
    fn clean(s:&str)->&str {s.trim().trim_start_matches('\u{feff}').trim()}
    let mut s=clean(text);
    while starts(s,&["# Files mentioned by the user:","# Context from my IDE setup:",ANNOTATIONS]) {
        let Some(body)=request_body(s) else {return vec![("quote","quote",s.into())]};
        s=clean(body);
    }
    if harness(s) {return vec![]}
    if job || scheduled(s) || starts(s,&["Another Claude session sent a message:","Another Codex session sent a message:",
        "<cross-session-message","<cross_session_message","<task-notification","<teammate-message","<subagent_notification","<agent_message","<scheduled",
        "<agent-notification","<task_notification","<subagent_message","<agent-message","<cron-task",
        "<automation","<cron","<hook_","You are a scheduled","This is an automated","Automation:","Automation ID:",
        "[Scheduled","[Automated","[scheduled","[automated","[cron","[CRON","[Automation","[SCHEDULED","[AUTOMATED","[AGENT","Message Type: NEW_TASK","Message Type: MESSAGE","Message Type: FINAL_ANSWER",
        "You are running in an automation","You are an automated","This is a scheduled","<system_notification"]) {
        return vec![("automation","automation",s.into())]
    }
    if s.starts_with("<realtime_delegation>") {return realtime(s)}
    if let Some(q)=tag(s,"send_user_message_question_reply").filter(|_|s.starts_with("<send_user_message_question_reply>")){
        let mut out=Vec::new();
        if let Ok(items)=serde_json::from_str::<Vec<Value>>(q){
            for item in items {
                out.push(("quote","quote",field(&item,"question").into()));
                out.push(("user","annotation",field(&item,"answer").into()));
            }
        }
        if out.is_empty() {out.push(("quote","quote",q.into()))}
        return out
    }
    let markdown=s.starts_with('>');
    let mut quoted=Vec::new();
    while let Some((q,rest))=excerpt(s) {
        quoted.push(q);
        s=clean(rest);
    }
    if !quoted.is_empty() {
        if markdown {
            // Keep CRLF and LF mirrors equivalent, as for the original line parser.
            return vec![("quote","quote",quoted.join("\n").replace("\r\n","\n")),("user","annotation",s.replace("\r\n","\n"))]
        }
        return vec![("quote","quote",quoted.join("\n")),("user","annotation",s.into())]
    }
    vec![("user","prompt",s.into())]
}

pub(crate) fn owner_prompt(text:&str)->Option<String> {
    let text=text.trim_start().trim_start_matches('\u{feff}').trim_start();
    let text=if text.starts_with("<USER_REQUEST>"){agy_request(text)}else{text};
    prompt(text,false).into_iter().find_map(|(role,_,s)|(role=="user" && !s.trim().is_empty()).then_some(s))
}

#[cfg(test)]
#[path = "../../../tests/unit/trace_owner.rs"]
mod owner_tests;

pub(super) fn status(s:&str)->&'static str {
    match s.trim().to_ascii_lowercase().as_str() {
        "interrupted"|"aborted"|"cancelled"|"canceled"|"failed"|"error"|"timeout"|"timed_out"=>"interrupted",
        "completed"|"complete"|"done"|"end_turn"|"stop_sequence"=>"complete",
        "inprogress"|"in_progress"|"incomplete"|"partial"|"max_tokens"|"tool_use"|"running"=>"partial",
        _=>"unknown"
    }
}

pub(super) fn consume(a:&mut Archive<'_>, pilot:&str, c:&mut Cursor,v:&Value,locator:&str)->Fallible<()>{
    let p=v.get("payload").unwrap_or(v);
    let ty=field(v,"type");
    let mut job=c.automation;
    let mut event=false;
    let (who,text,phase,state,id)=match pilot {
        "claude-code"=>{
            if !matches!(ty,"user"|"assistant") || flag(v,"isCompactSummary") || flag(v,"isApiErrorMessage") || is_child(v) {return Ok(())}
            let m=&v["message"];
            job|=is_job(field(v,"userType")) || is_job(field(v,"entrypoint")) || is_job(field(v,"rowSource"));
            if flag(v,"isMeta") && !job {return Ok(())}
            let stop=field(m,"stop_reason");
            let phase=match stop {"end_turn"|"stop_sequence"=>"final_answer","tool_use"=>"commentary",_=>""};
            (ty,content(&m["content"],ty=="user"),phase,stop,field(v,"uuid"))
        }
        "antigravity"=>{
            let role=match ty {"USER_INPUT"=>"user","PLANNER_RESPONSE"=>"assistant",_=>return Ok(())};
            let mut t=content(&v["content"],role=="user");
            if role=="user"{
                t=agy_request(&t).into();
                job|=!matches!(field(v,"source"),""|"USER_EXPLICIT"|"USER");
            }
            let tool=v["tool_calls"].as_array().is_some_and(|t|!t.is_empty());
            let phase=if tool {"commentary"} else if field(v,"status")=="DONE" {"final_answer"} else {""};
            (role,t,phase,field(v,"status"),field(v,"id"))
        }
        _=>{
            if ty=="event_msg" {
                match field(p,"type") {
                    "task_started"|"turn_started"=>{
                        c.begin(safe_id(field(p,"turn_id")));return Ok(())
                    }
                    "turn_aborted"|"task_aborted"|"task_failed"|"turn_failed"|"task_complete"|"turn_completed"=>{
                        let specified=safe_id(field(p,"turn_id"));
                        let turn=if specified.is_empty(){&c.turn}else{&specified};
                        if turn==&c.turn {c.mirrors.clear();}
                        let state=if !matches!(field(p,"type"),"task_complete"|"turn_completed") {"interrupted"}
                            else if p.get("status").is_none() || p["status"]=="" {"complete"} else {status(field(p,"status"))};
                        return a.finish_turn(pilot,c,turn,state,&date(field(v,"timestamp")))
                    }
                    "user_message"|"agent_message"=>event=true,
                    _=>return Ok(())
                }
            }
            if ty=="turn_context" {
                let turn=safe_id(field(p,"turn_id"));
                if !turn.is_empty() && turn!=c.turn {c.begin(turn);}
                return Ok(())
            }
            if ty=="session_meta" {return Ok(())}
            if !matches!(field(p,"type"),"message"|"user_message"|"agent_message"|"userMessage"|"agentMessage"|"") {return Ok(())}
            let role=match field(p,"type") {"user_message"|"userMessage"=>"user","agent_message"|"agentMessage"=>"assistant",_=>field(p,"role")};
            if !matches!(role,"user"|"assistant"){return Ok(())}
            let text=content(p.get("content").or_else(||p.get("message")).unwrap_or(&p["text"]),role=="user");
            job|=is_job(field(p,"source")) || is_job(field(p,"origin")) || flag(p,"automated");
            (role,text,field(p,"phase"),field(p,"status"),field(p,"id"))
        }
    };
    let at=date(if pilot=="antigravity"{field(v,"created_at")}else{field(v,"timestamp")});
    if text.trim().is_empty() && who=="assistant" && status(state)=="interrupted" {
        if pilot=="claude-code" {
            // A stop is an event on the Claude branch, not a final answer. Resolve
            // its owner through the same graph as text, including late child flags.
            let key=if id.is_empty(){format!("stop-{locator}")}else{id.into()};
            a.insert(pilot,c,&Row{text:String::new(),role:"assistant",kind:"progress",status:"interrupted",
                identity:format!("{key}:0"),at,new_turn:false,cover:Mode::default(),event:false},locator,None)?;
            return Ok(())
        }
        return a.finish_turn(pilot,c,&c.turn,"interrupted",&at)
    }
    if text.trim().is_empty() {return Ok(())}
    let mut pieces=if who=="user" {
        let mut parts=prompt(&text,job);
        // Keep the original annotated message and its identity for ordinary
        // requests. A control, especially a release, must exclude its excerpts.
        if let [("user","prompt",body)]=parts.as_mut_slice() {
            if text.trim_start().starts_with(ANNOTATIONS) && !Mode::default().observe(body){*body=text.trim().into();}
        }
        parts
    } else {
        let kind=match phase {"final_answer"|"finalAnswer"|"final"=>"final","commentary"|"progress"=>"progress",_=>"unknown"};
        vec![("assistant",kind,text)]
    };
    pieces.retain(|p|!p.2.trim().is_empty());
    if pieces.is_empty(){return Ok(())}
    // Pair opposite encodings one-to-one, after stripping IDE and harness wrappers.
    // Two equal owner messages in the same millisecond still have separate identities.
    let pairable=pilot=="codex" && matches!(ty,"event_msg"|"response_item");
    let mut mirror=None;
    if pairable {
        let texts=pieces.iter().map(|p|p.2.trim()).collect::<Vec<_>>();
        let signature=util::sha256_hex(&serde_json::to_vec(&(who,texts))?);
        let side=if event {"event"}else{"item"};
        if c.last!=signature {c.mirrors.clear();}
        if c.pending!=side {mirror=c.mirrors.pop_front();}
        if mirror.is_some() && event && !(who=="user" && job) {return Ok(())}
        if mirror.is_none(){c.last=signature;c.pending=side.into();}
    }
    let mut ids=Vec::new();
    let key=if !id.is_empty(){id.to_string()}else if let Some(i)=v["step_index"].as_u64(){format!("step-{i}")}
        else {format!("{}:{}:{}",at,c.line,util::sha256_hex(pieces.first().map_or("",|p|&p.2).as_bytes()))};
    let mut parts=pieces.into_iter().enumerate().peekable();
    while let Some((i,(role,kind,text)))=parts.next() {
        let st=if role!="assistant" {"complete"} else if who=="user" {"unknown"}
            else if kind=="progress" && status(state)!="interrupted" {"partial"}
            else {status(state)};
        let new_turn=pilot!="codex" || c.turn.is_empty() || c.turn==c.parent;
        let mut cover=Mode::default();
        if role=="quote" {
            if let Some((_,("user","annotation",annotation)))=parts.peek() {cover.observe(annotation);}
        }
        let row=Row{text,role,kind,status:st,identity:format!("{key}:{i}"),at:at.clone(),new_turn,cover,event};
        ids.push(a.insert(pilot,c,&row,locator,mirror.as_ref().and_then(|v|v.get(i)).map(String::as_str))?);
    }
    if pairable && mirror.is_none(){c.mirrors.push_back(ids);}
    if !a.dry && who=="user" && locator.starts_with("thread_history_1.sqlite#") {
        if status(state)=="interrupted" {
            a.db.execute("INSERT OR REPLACE INTO trace_interruptions VALUES(?,?)",[&c.parent,&at])?;
        } else if status(state)!="unknown" {a.db.execute("DELETE FROM trace_interruptions WHERE parent_id=?",[&c.parent])?;}
    }
    Ok(())
}
