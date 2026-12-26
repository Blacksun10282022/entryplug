//! A conservative write tripwire. Treat an executable token differently from
//! a path component. This does not execute, expand, or attempt to model a shell.
use crate::config::{self, Config,Policy};
use regex::Regex;
use std::sync::OnceLock;

pub(super) fn protected(cfg:&Config,policy:&Policy,rel:&str)->Option<&'static str>{
    let rel=rel.trim_end_matches('/');
    let folded=if cfg!(windows){rel.to_ascii_lowercase()}else{rel.into()};
    let hooks=if cfg!(windows){cfg.hooks_rel.to_ascii_lowercase()}else{cfg.hooks_rel.clone()};
    let hooks=hooks.trim_matches('/');
    if !rel.is_empty() && (hooks.starts_with(&format!("{folded}/")) || folded==hooks || folded.starts_with(&format!("{hooks}/"))){return Some("hooks");}
    if !config::is_protected(policy,rel) && !config::contains_protected(policy,rel){return None;}
    Some(if rel.eq_ignore_ascii_case("plug.yaml") {"config"}
        else if rel.starts_with(&format!("{}/facts/",cfg.self_rel)) {"facts"}
        else if rel.ends_with("RULES.md") {"rules"}
        else if rel.ends_with("style.md") {"style"}
        else if cfg.tools.iter().any(|t|rel.starts_with(&format!("{}/",t.path))) {"tool"}
        else {"custom"})
}

pub(super) fn target(cfg:&Config,policy:&Policy,cwd:Option<&str>,raw:&str)->Option<&'static str>{
    let check=|s:&str|config::canonical_rel_inside(&cfg.root,s).and_then(|rel|protected(cfg,policy,&rel));
    if let Some(class)=check(raw){return Some(class);}
    let base=std::path::Path::new(cwd?);
    if base==cfg.root || !base.is_absolute(){return None;}
    check(&crate::util::posix_str(&base.join(raw)))
}

pub(super) fn detect(cfg:&Config,cwd:Option<&str>,cmd:&str)->Option<String>{
    static NO_OUTPUT:OnceLock<Regex>=OnceLock::new();
    static MUTATION:OnceLock<Regex>=OnceLock::new();
    static REDIRECT:OnceLock<Regex>=OnceLock::new();
    static TOKENS:OnceLock<Regex>=OnceLock::new();
    let clean=NO_OUTPUT.get_or_init(||Regex::new(r"(?i)\d?>&\d|\d?>>?\s*(?:/dev/null|\$null|nul)(?:\s|$)").unwrap()).replace_all(cmd," ");
    // Keep script-level indicators even inside quotes. A quoted interpreter may contain
    // the whole program. A hyphen, slash or dot does not end an executable name.
    let mutator=MUTATION.get_or_init(||Regex::new(r#"(?ix)
        (?P<script>write_text|write_bytes|shutil\.|\.unlink\(|\.rename\(|\.writeall(?:text|bytes)\()
        |(?P<git>\bgit\s+(?:checkout\s+--|restore\b|rm\b|mv\b))
        |(?P<edit>\bsed\s+-[a-z]*i)
        |(?:^|[\s;|&(){}'"<>])(?:[^\s;|&(){}'"<>]*/|[^\s;|&(){}'"<>]*\\)?
            (?P<cmd>rm|mv|cp|remove-item|move-item|copy-item|rename-item|clear-content|new-item|del|erase)
            (?:\.exe)?(?:[\s;|&(){}'"<>]|$)"#).unwrap());
    let mut spans=vec![];
    if let Some(m)=mutator.captures(&clean){
        let verb=if let Some(c)=m.name("cmd"){
            match c.as_str().to_ascii_lowercase().as_str(){
                "rm"|"remove-item"|"del"|"erase"=>"delete","mv"|"move-item"|"rename-item"=>"move",
                "cp"|"copy-item"=>"copy",_=>"write"
            }
        } else if m.name("git").is_some(){"git"}else if m.name("edit").is_some(){"edit"}else{"script"};
        spans.push((&*clean,verb));
    } else {
        let redir=REDIRECT.get_or_init(||Regex::new(r#"(?i)(?:>>?\s*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s;&|\r\n]+)|\b(?:tee|out-file|set-content|add-content)\b[^;&|\r\n]*)"#).unwrap());
        spans.extend(redir.find_iter(&clean).map(|m|(m.as_str(),"redirect")));
    }
    if spans.is_empty(){return None;}
    let (policy,_)=cfg.head_policy();
    let tokens=TOKENS.get_or_init(||Regex::new(r#""([^"\r\n]+)"|'([^'\r\n]+)'|([^\s"';|&()<>]+)"#).unwrap());
    for (span,verb) in spans{
        // Probe both quoted paths with spaces and literal paths nested in a script string.
        let words=span.split(|c:char|c.is_whitespace()||"\"';|&()<>".contains(c));
        let quoted=tokens.captures_iter(span).filter_map(|c|c.get(1).or(c.get(2)).map(|v|v.as_str()));
        for raw in words.chain(quoted).filter(|s|!s.is_empty()&&!s.starts_with('-')){
            let norm=raw.replace('\\',"/");
            if norm.contains(&format!("{}/",cfg.hooks_rel.trim_matches('/'))){return Some(format!("hooks/{verb}"));}
            if let Some(class)=target(cfg,&policy,cwd,&norm){return Some(format!("{class}/{verb}"));}
        }
    }
    None
}
