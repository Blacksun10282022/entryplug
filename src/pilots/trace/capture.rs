//! Resolve controls only after native ownership, wrapper stripping and mirror
//! matching. A restrictive route replaces the public row before any SQL write.
use super::{parse,Archive,Cursor,Fallible,Mode};
use rusqlite::{params,OptionalExtension};

fn read(r:&rusqlite::Row<'_>)->rusqlite::Result<Mode> {
    Ok(Mode{isolated:r.get(0)?,paused:r.get(1)?})
}
fn restrict(mode:&mut Mode,other:Mode){
    mode.isolated|=other.isolated;
    mode.paused|=other.paused;
}

impl Archive<'_>{
    // Until a matching item verifies a releasing event, its body is withheld.
    // The envelope can include both a directive and untrusted free text.
    pub(super) fn confirm(&self,id:&str,row:&parse::Row)->Fallible<()> {
        let allowed=self.db.prepare_cached("SELECT t.isolated FROM trace_controls t JOIN messages m USING(id)
            WHERE id=? AND directive AND NOT paused AND m.kind='scope_break'")?
            .query_row([id],|r|r.get::<_,bool>(0)).optional()?;
        if let Some(isolated)=allowed {
            let body=super::mask_sensitive(&row.text).0;
            if isolated {self.isolate(id,&body,row,row.kind,false)?;}
            else {
                self.db.execute("UPDATE messages SET role='user',kind=?,body=?,status=? WHERE id=?",
                    params![row.kind,body,row.status,id])?;
            }
        }
        Ok(())
    }

    // An event can arrive first, before its source and role are known. Undo
    // the provisional control when the richer item establishes non-ownership.
    pub(super) fn disown(&self,pilot:&str,c:&mut Cursor,id:&str,row:&parse::Row)->Fallible<()> {
        if self.db.prepare_cached("DELETE FROM trace_controls WHERE id=? AND directive")?.execute([id])?==0 {
            return Ok(())
        }
        c.mode=None;
        let (mode,_,_)=self.policy(pilot,c,row,id)?;
        c.automated_parent=row.role=="automation";
        if mode.isolated || mode.paused {
            self.db.execute("UPDATE messages SET body='',kind='scope_break',role='automation',status='unknown' WHERE id=?",[id])?;
            self.route(pilot,c,id,mode,false)?;
            if !mode.paused {self.isolate(id,&super::mask_sensitive(&row.text).0,row,row.kind,true)?;}
        } else {
            self.db.execute("DELETE FROM trace_isolated WHERE id=?",[id])?;
        }
        Ok(())
    }

    pub(super) fn policy(&self,pilot:&str,c:&mut Cursor,row:&parse::Row,id:&str)->Fallible<(Mode,bool,bool)> {
        // Use the session's last control on a new file or a resumed cursor.
        // A replay starts at the state preceding the first known message.
        let mut mode=c.mode.unwrap_or_default();
        if c.mode.is_none() || c.replay_prefix {
            let known=self.db.prepare_cached("SELECT rowid FROM messages WHERE id=? AND session=?")?
                .query_row(params![id,c.session],|r|r.get(0)).optional()?;
            c.replay_prefix=known.is_some();
            // A rotated file may repeat only the public preamble. Recheck the
            // current session before allowing the first genuinely new item.
            if c.mode.is_none() || !c.replay_prefix {
                // Another stream cannot inherit an unconfirmed release. Until
                // its native item arrives, this event has neither a public
                // message nor an isolated body nor an explicit pause.
                let prior=self.db.prepare_cached("SELECT isolated,paused FROM trace_controls t CROSS JOIN messages m USING(id)
                    WHERE t.pilot=? AND t.session=? AND directive AND m.rowid<?
                    AND (paused OR m.kind<>'scope_break' OR EXISTS(SELECT 1 FROM trace_isolated i WHERE i.id=t.id))
                    ORDER BY m.rowid DESC LIMIT 1")?
                    .query_row(params![pilot,c.session,known.unwrap_or(i64::MAX)],read).optional()?.unwrap_or_default();
                restrict(&mut mode,prior);
            }
        }
        let before=mode;
        let directive=row.role=="user" && mode.observe(&row.text);
        let provisional=row.event && directive && (before.paused && !mode.paused || before.isolated && !mode.isolated);
        c.mode=Some(mode);
        // A quote and the owner's annotation belong to the same input.
        // A release in the annotation cannot release the preceding quote.
        restrict(&mut mode,row.cover);
        if row.role=="assistant" {
            // A delayed reply may follow a release in a different branch.
            let inherited=if !c.parent.is_empty() {
                self.db.prepare_cached("SELECT isolated,paused FROM trace_controls WHERE id=?")?
                    .query_row([&c.parent],read).optional()?
            } else if pilot=="codex" && !c.turn.is_empty() {
                self.db.prepare_cached("SELECT coalesce(isolated,0),coalesce(paused,0)
                    FROM messages m LEFT JOIN trace_controls USING(id)
                    WHERE m.pilot='codex' AND m.session=? AND turn_id=? ORDER BY m.ordinal DESC LIMIT 1")?
                    .query_row(params![c.session,c.turn],read).optional()?
            } else if pilot=="claude-code" {
                // A dangling parent may be a delayed private branch. Its text
                // cannot be entered first and withdrawn once the edge arrives.
                self.db.prepare_cached("SELECT max(isolated),max(paused) FROM trace_controls
                    WHERE pilot='claude-code' AND session=? AND directive HAVING count(*)>0")?
                    .query_row([&c.session],read).optional()?
            } else {None};
            if let Some(prior)=inherited {restrict(&mut mode,prior);}
        }
        Ok((mode,directive,provisional))
    }

    pub(super) fn route(&self,pilot:&str,c:&Cursor,id:&str,mode:Mode,directive:bool)->Fallible<()>{
        // Neither an old projection nor a copied branch can undo a restriction.
        self.db.prepare_cached("INSERT INTO trace_controls SELECT id,pilot,session,?1,?2,?3
            FROM messages WHERE id=?4 AND pilot=?5 AND session=?6
            ON CONFLICT(id) DO UPDATE SET isolated=isolated OR excluded.isolated,
            paused=paused OR excluded.paused, directive=directive OR excluded.directive")?
            .execute(params![mode.isolated,mode.paused,directive,id,pilot,c.session])?;
        if mode.paused {
            self.db.prepare_cached("DELETE FROM trace_isolated WHERE id=?")?.execute([id])?;
        }
        Ok(())
    }

    pub(super) fn isolate(&self,id:&str,body:&str,row:&parse::Row,kind:&str,projection:bool)->Fallible<()>{
        self.db.prepare_cached("INSERT INTO trace_isolated SELECT id,?1,?2,?3,?4
            FROM trace_controls WHERE id=?5 AND isolated AND NOT paused
            ON CONFLICT(id) DO UPDATE SET body=excluded.body,kind=excluded.kind,status=excluded.status WHERE ?6")?
            .execute(params![body,row.role,kind,row.status,id,projection])?;
        Ok(())
    }
}
