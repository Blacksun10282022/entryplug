//! Codex can change its working directory without starting a new session.
//! Session metadata gates admission. A turn can narrow that grant, never widen it.
use super::{parse, safe_id, sources, util, Archive, Cursor, Fallible};
use rusqlite::{params, Connection};
use serde_json::Value;

// An old cursor at EOF proves nothing about the directories of earlier turns.
// Reconcile against a full replay once, in the same transaction as the cursors.
pub(super) fn start(a:&mut Archive)->Fallible<()> {
    if !a.db.query_row("SELECT EXISTS(SELECT 1 FROM trace_checks WHERE pilot='codex'
        AND json_extract(report,'$.turn_scope')=1)",[],|r|r.get::<_,bool>(0))? {
        let mut q=a.db.prepare("SELECT id FROM messages WHERE pilot='codex' AND (kind<>'scope_break'
            OR EXISTS(SELECT 1 FROM trace_isolated i WHERE i.id=messages.id))")?;
        let ids=q.query_map([],|r|r.get(0))?.collect::<Result<std::collections::HashSet<String>,_>>()?;
        if !ids.is_empty(){a.recheck=Some(ids);}
    }
    Ok(())
}

pub(super) fn finish(a:&mut Archive)->Fallible<()> {
    if let Some(ids)=a.recheck.take().filter(|ids|!ids.is_empty()) {
        let action=if a.dry {"would isolate"} else {"isolated"};
        eprintln!("trace: {action} {} previously imported Codex message(s) without matching project evidence in trace_quarantine",ids.len());
        if !a.dry {
            // Keep the original masked rows and IDs, including history that has
            // rotated out of the native sources. No read API projects this table.
            a.db.execute_batch("CREATE TABLE IF NOT EXISTS trace_quarantine AS SELECT * FROM messages WHERE 0;
                CREATE UNIQUE INDEX IF NOT EXISTS quarantine_id ON trace_quarantine(id)")?;
            let mut keep=a.db.prepare("INSERT OR IGNORE INTO trace_quarantine SELECT * FROM messages WHERE id=?")?;
            let mut hide=a.db.prepare("DELETE FROM messages WHERE id=? AND body=(SELECT body FROM trace_quarantine WHERE id=messages.id)")?;
            for id in ids {
                keep.execute([&id])?;
                if hide.execute([&id])?!=1 {return Err("conflicting Codex quarantine row; archive unchanged".into())}
            }
        }
    }
    Ok(())
}

pub(super) fn quarantined(db:&Connection)->Fallible<usize>{
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='trace_quarantine' AND type='table')",
        [],|r|r.get::<_,bool>(0))? {return Ok(0)}
    Ok(db.query_row("SELECT count(*) FROM trace_quarantine",[],|r|r.get(0))?)
}

// The marker has no transcript or directory. It severs topic continuation
// even if the next in-project message is just a short acknowledgement.
pub(super) fn leave(a:&mut Archive,c:&mut Cursor,locator:&str,turn:&str,at:&str)->Fallible<()> {
    // A projection or an earlier copy of this rollout may predate a corrected
    // directory. Reassess its suffix and any prompt preceding a late first context.
    let prefix=locator.rsplit_once("#L").map(|(s,_)|format!("{s}#L"));
    // A previous turn proving its directory says nothing about the pending
    // voice delegation. Retract its pieces only for a matching turn ID.
    let pending=c.pending_voice.remove(turn) || (!c.turn_cwd && !turn.is_empty() && turn==c.turn);
    let mut q=a.db.prepare_cached("SELECT id FROM messages WHERE pilot='codex' AND session=?1
        AND (ordinal>?2 OR (?3 AND turn_id=?4)) AND (kind<>'scope_break'
        OR EXISTS(SELECT 1 FROM trace_isolated i WHERE i.id=messages.id))
        AND (source LIKE 'thread_history_1.sqlite#%' OR substr(source,1,length(?5))=?5)")?;
    for row in q.query_map(params![c.session,c.ordinal,pending,turn,prefix],|r|r.get(0))? {
        a.recheck.get_or_insert_with(Default::default).insert(row?);
    }
    c.begin(String::new());
    c.segment=c.line.max(1);
    marker(a,c,"codex",locator,turn,at)
}

// The same marker is understood by every reader. Preserve existing Codex IDs.
pub(super) fn marker(a:&mut Archive,c:&mut Cursor,pilot:&str,locator:&str,turn:&str,at:&str)->Fallible<()> {
    c.ordinal+=1;
    c.seen+=1;
    if !a.dry {
        let salt=if pilot=="codex"{""}else{pilot};
        let id=util::sha256_hex(format!("scope-break{salt}\0{}\0{locator}",c.session).as_bytes());
        a.db.prepare_cached("INSERT OR IGNORE INTO messages VALUES
            (?,?,?,?,'automation','','unknown','scope_break',?,?,?,'')")?
            .execute(params![id,pilot,c.session,at,c.ordinal,locator,turn])?;
    }
    Ok(())
}

// A voice-only delegation can have its own start and completion but no turn
// context. Its native item metadata must bind it to this exact active turn.
// This exception admits one item, never another message or a mixed session.
fn realtime(c:&Cursor,v:&Value,p:&Value)->bool {
    let meta=&p["internal_chat_message_metadata_passthrough"];
    if c.segment!=0 || c.turn.is_empty() || v["type"]!="response_item" || p["type"]!="message" || p["role"]!="user"
        || safe_id(parse::field(meta,"turn_id"))!=c.turn || meta["content_item_kinds"]!=serde_json::json!(["user.text"]) {return false}
    let Some([piece])=p["content"].as_array().map(Vec::as_slice) else{return false};
    let text=parse::field(piece,"text").trim();
    piece["type"]=="input_text" && text.starts_with("<realtime_delegation>") && text.ends_with("</realtime_delegation>")
        && text.contains("<transcript_delta>") && text.contains("<input>")
}

pub(super) fn allows(a:&mut Archive,c:&mut Cursor,v:&Value,root:&str,locator:&str,trusted:&mut bool)->Fallible<bool> {
    let p=v.get("payload").unwrap_or(v);
    let start=v["type"]=="event_msg" && matches!(parse::field(p,"type"),"task_started"|"turn_started");
    let context=v["type"]=="turn_context";
    let turn=safe_id(parse::field(p,"turn_id"));
    let cwd=p.get("cwd").or_else(||v.get("cwd"));
    if start && cwd.is_none() {
        if turn.is_empty() || turn!=c.turn {
            c.begin(turn);
            c.awaiting_cwd=c.turn_cwd;
        }
        return Ok(false)
    }
    if context || start {
        let local=match cwd {
            Some(s)=>s.as_str().is_some_and(|s|sources::norm(s)==root),
            None=>*trusted && !c.turn_cwd,
        };
        if local {c.pending_voice.remove(&turn);}
        else if *trusted || c.pending_voice.contains(&turn) {leave(a,c,locator,&turn,&parse::date(parse::field(v,"timestamp")))?;}
        c.awaiting_cwd=false;
        c.turn_cwd|=cwd.is_some();
        if c.turn_cwd && cwd.and_then(Value::as_str).is_none_or(|s|s.trim().is_empty()) {c.gaps+=1;}
        if !local || !*trusted || turn.is_empty() || turn!=c.turn {c.begin(turn);}
        *trusted=local;
        return Ok(false)
    }
    if !*trusted {return Ok(false)}
    // Raw voice segments can precede turn_context or follow task_complete.
    // They carry speaker labels, but only the scoped message/delegation is imported.
    if v["type"]=="realtime_item" && p["type"]=="transcript_segment" {return Ok(false)}
    let message=matches!(parse::field(p,"role"),"user"|"assistant")
        || matches!(parse::field(p,"type"),"user_message"|"agent_message"|"userMessage"|"agentMessage");
    if message && cwd.is_some_and(|s|s.as_str().is_none_or(|s|sources::norm(s)!=root)) {
        leave(a,c,locator,&turn,&parse::date(parse::field(v,"timestamp")))?;
        *trusted=false;
        return Ok(false)
    }
    if c.awaiting_cwd && (turn.is_empty() || turn==c.turn) && realtime(c,v,p) {
        c.pending_voice.insert(c.turn.clone());return Ok(true)
    }
    if c.awaiting_cwd || message && !turn.is_empty() && turn!=c.turn {
        if message && parse::has_text(p) {
            c.gaps+=1;
            if c.awaiting_cwd {
                leave(a,c,locator,"",&parse::date(parse::field(v,"timestamp")))?;
                *trusted=false;
            }
        }
        return Ok(false)
    }
    Ok(true)
}
