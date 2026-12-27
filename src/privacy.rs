//! A client prompt and the native importer interpret the same controls.
//! Only complete leading directives count. Quoted examples stay inert.
use serde::{Deserialize,Serialize};

#[derive(Clone,Copy,Debug,Default,PartialEq,Eq,Deserialize,Serialize)]
#[serde(default)]
pub(crate) struct Mode {
    pub isolated: bool,
    pub paused: bool,
}

impl Mode {
    pub(crate) fn observe(&mut self, prompt:&str)->bool {
        let mut recognized=false;
        let prompt=prompt.trim_start_matches(['\u{feff}',' ','\n','\r','\t']);
        for clause in prompt.split(['，',',','。','.','!','！','：',':','；',';','\n']).map(str::trim).filter(|s|!s.is_empty()) {
            let mut s=clause;
            for prefixes in [&["请","麻烦"][..], &["这次","这段对话","这段","这轮","本次","本轮","本会话","这个对话","这个窗口"][..], &["也","并且","并","先"][..]] {
                if let Some(rest)=prefixes.iter().find_map(|p|s.strip_prefix(p)){s=rest.trim_start();}
            }
            match s {
                "不用素体"|"不要用素体"|"不使用素体"|"停用素体"=>self.isolated=true,
                "恢复素体"|"重新启用素体"|"启用素体"=>self.isolated=false,
                "不要记录"|"别记录"|"不记录"|"暂停记录"=>self.paused=true,
                "恢复记录"|"继续记录"=>self.paused=false,
                _ if s.eq_ignore_ascii_case("/base off")=>self.isolated=true,
                _ if s.eq_ignore_ascii_case("/base on")=>self.isolated=false,
                _ if s.eq_ignore_ascii_case("/record off")=>self.paused=true,
                _ if s.eq_ignore_ascii_case("/record on")=>self.paused=false,
                _=>break,
            }
            recognized=true;
        }
        recognized
    }
}

// Legacy day exports have no session keys. On overlap, use only native
// evidence on that day. Never let an unreadable policy revive a stale export.
pub(crate) fn legacy_omit(cfg:&crate::config::Config)->Option<std::collections::HashSet<String>> {
    if !cfg.kb_dir().join("archive-v3.sqlite").try_exists().ok()? {return Some(Default::default());}
    let db=crate::store::open_archive_ro(&cfg.readable_archive().ok()?).ok()?;
    let mut q=db.prepare("SELECT DISTINCT substr(m.at,1,10) FROM trace_controls c
        JOIN messages m USING(id) WHERE c.isolated OR c.paused").ok()?;
    let rows=q.query_map([],|r|r.get::<_,String>(0)).ok()?;
    rows.collect::<Result<_,_>>().ok()
}

// Legacy files lack session IDs. Check the speaker, not arbitrary mentions.
pub(crate) fn controlled_export(text:&str)->bool {
    let mut owner=false;
    for line in text.lines().map(str::trim).filter(|s|!s.is_empty()) {
        if line.starts_with("## ") && line.contains(" · ") {
            owner=line.ends_with(" · 主人");
        } else if owner {
            let input=line.strip_prefix("<USER_REQUEST>").unwrap_or(line).split("</USER_REQUEST>").next().unwrap();
            if Mode::default().observe(input){return true;}
            owner=false;
        }
    }
    false
}
