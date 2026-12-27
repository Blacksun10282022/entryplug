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
