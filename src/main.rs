mod cmd;
mod config;
mod domain;
mod gates;
mod pilots;
mod store;
mod util;

use crate::store::search::{self, SearchOpts};
use std::path::Path;
use std::process;

const USAGE: &str = include_str!("usage.txt");
fn usage_for(verb: &str) -> Option<&'static str> {
    let name = if verb == "outbound" { "gate" } else { verb };
    USAGE.lines().find(|line| line.split_ascii_whitespace().nth(1) == Some(name))
}

fn flag_val<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    args.iter().position(|a| names.contains(&a.as_str())).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() || raw[0] == "-h" || raw[0] == "--help" {
        println!("plug {} — single-binary local cognitive kernel\nUsage: plug [--root <dir>] <command> [args]\n{USAGE}", util::VERSION);
        return;
    }
    if raw[0] == "-V" || raw[0] == "--version" { println!("entryplug {}", util::VERSION); return; }

    let (mut root_arg, mut args, mut i) = (None, Vec::new(), 0);
    while i < raw.len() {
        if raw[i] == "--root" && i + 1 < raw.len() { root_arg = Some(raw[i + 1].clone()); i += 2; }
        else { args.push(raw[i].clone()); i += 1; }
    }
    if args.is_empty() { return; }
    let (verb, rest) = (args[0].as_str(), &args[1..]);
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        println!("usage: {}", usage_for(verb).unwrap_or(USAGE)); return;
    }

    let code = match verb {
        "init" if rest.first().is_some_and(|s|!s.starts_with('-'))=>cmd::starter::run(rest),
        "outbound" => gates::run_pretool(),
        "gate" => match rest.first().map(String::as_str) {
            Some("pretool") | Some("outbound") => gates::run_pretool(), Some("posttool") => gates::run_posttool(),
            Some("prompt") => gates::run_prompt(), Some("precommit") => gates::run_precommit(),
            Some("precompact") => gates::run_precompact(rest.iter().any(|a| a == "--emit")), Some("stop") => gates::run_stop(),
            other => { eprintln!("gate: unknown gate {:?}", other); 1 }
        },
        "hash" => match rest.first().map(std::fs::read) {
            Some(Ok(b)) => { println!("{}", util::blob_short_hash(&b)); 0 }
            Some(Err(e)) => { eprintln!("hash: {}", e); 1 }
            None => { eprintln!("usage: plug hash <file>"); 1 }
        },
        _ => {
            let loaded = root_arg.as_deref().map_or_else(|| config::load_from_hint(None), |s| config::load(Path::new(s)));
            let cfg = match loaded { Ok(c) => c, Err(e) => { eprintln!("plug: {}", e); process::exit(1); } };
            if cfg.plug_off() && matches!(verb,"handoff"|"catchup"|"memory"|"search"|"vectors"|"trace"|"review"|"eval") {
                eprintln!("plug is out; local retrieval and capture are disabled");process::exit(1);
            }
            if let Some(ticket)=cmd::handoff::bound(){
                match verb {
                    "mcp"=>(),
                    "status"=>{println!("Independent review. Only the assigned owner brief is available.");return;}
                    "catchup" if rest.iter().all(|s|s=="--json")=>match cmd::handoff::brief(&cfg,&ticket){
                        Ok(v)=>{println!("{v}");return;},Err(e)=>{eprintln!("{e}");process::exit(1);}
                    },
                    "handoff" if rest==["compare",&ticket]=>(),
                    _=>{eprintln!("independent review only: use catchup or compare the assigned ticket");process::exit(1);}
                }
            }
            match verb {
                "doctor"=>cmd::doctor::run(&cfg,rest),
                "handoff" if matches!(rest.first().map(String::as_str), Some("open"|"compare"))=>cmd::handoff::run(&cfg,rest),
                "catchup"=>cmd::catchup::run(&cfg,rest),
                "memory"=>cmd::memory::run(&cfg,rest),
                "handoff" => gates::pin::resolve(&cfg,rest),
                "index" => match store::index::build(&cfg, rest.iter().any(|a| a == "--full"), rest.iter().any(|a| a == "--books")) {
                    Ok(st) => { println!("indexed {} file(s) (skipped {}, removed {}) · total {} docs / {} chunks{}", st.indexed_files, st.skipped_files, st.removed_files, st.total_docs, st.total_chunks, if st.books_chunks > 0 { format!(" · books {} ({} chunks)", st.books_indexed, st.books_chunks) } else { String::new() }); 0 }
                    Err(e) => { eprintln!("index: {}", e); 1 }
                },
                "vectors" => search::vectors::run(&cfg, rest),
                "search" => {
                    let (mut opts, mut as_json, mut j) = (SearchOpts { record_telemetry: true, ..Default::default() }, false, 0);
                    while j < rest.len() {
                        match rest[j].as_str() {
                            "--scope" if j + 1 < rest.len() => { opts.scope = rest[j + 1].clone(); j += 2; }
                            "--mode" => { opts.mode = rest.get(j + 1).cloned().unwrap_or_default(); j += 2; }
                            "--tool" if j + 1 < rest.len() => { opts.tool = Some(rest[j + 1].clone()); j += 2; }
                            "--kind" if j + 1 < rest.len() => { opts.kind = Some(rest[j + 1].clone()); j += 2; }
                            "--date-from" if j + 1 < rest.len() => { opts.date_from = Some(rest[j + 1].clone()); j += 2; }
                            "--date-to" if j + 1 < rest.len() => { opts.date_to = Some(rest[j + 1].clone()); j += 2; }
                            "--series" if j + 1 < rest.len() => { opts.series = Some(rest[j + 1].clone()); j += 2; }
                            "--view" if j + 1 < rest.len() => { opts.view = rest[j + 1].clone(); j += 2; }
                            "-k" | "--k" if j + 1 < rest.len() => { opts.k = rest[j + 1].parse().unwrap_or(8); j += 2; }
                            "--per-doc" if j + 1 < rest.len() => { opts.per_doc = rest[j + 1].parse().unwrap_or(2); j += 2; }
                            "--history" => { opts.history = true; j += 1; } "--no-stale" => { opts.check_stale = false; j += 1; }
                            "--json" => { as_json = true; j += 1; } q => { opts.queries.push(q.into()); j += 1; }
                        }
                    }
                    if opts.queries.is_empty() { eprintln!("usage: plug search <query...>"); process::exit(1); }
                    match search::search(&cfg, &opts) {
                        Ok(res) => { println!("{}", if as_json { serde_json::to_string_pretty(&res).unwrap() } else { search::format_rows(&res) }); 0 }
                        Err(e) => { eprintln!("search: {}", e); 1 }
                    }
                }
                "mcp" => cmd::mcp::serve(&cfg),
                "status" => cmd::status::run(&cfg, rest.iter().position(|a| a == "--emit").map(|idx| rest.get(idx + 1).filter(|s| !s.starts_with('-')).map(String::as_str).unwrap_or("claude-code")), rest.iter().any(|a| a == "--json")),
                "check" => cmd::check::run(&cfg, rest),
                "apply" => cmd::apply::run(&cfg, rest),
                "init" => cmd::init::run(&cfg, flag_val(rest, &["--pilot"]).unwrap_or("all"), rest.iter().any(|a| a == "--link-skills"), rest.iter().any(|a| a == "--print")),
                "eval" => match rest.iter().enumerate().find(|(idx, a)| !a.starts_with('-') && (*idx == 0 || !matches!(rest[idx - 1].as_str(), "-k" | "--k" | "--scope"))).map(|(_, a)| a.as_str()) {
                    Some(p) => cmd::eval::run(&cfg, Path::new(p), flag_val(rest, &["-k", "--k"]).and_then(|s| s.parse().ok()).unwrap_or(10), flag_val(rest, &["--scope"])),
                    None => { eprintln!("usage: plug eval [--scope <scope>] [-k N] <goldset>"); 1 }
                },
                "trace" => {
                    let dry=rest.iter().any(|a|a=="--dry-run");
                    let res=match rest.first().map(|s|s.as_str()){
                        Some("sync")|None=>pilots::trace::sync(&cfg,flag_val(rest,&["--pilot"]).unwrap_or("all"),dry),
                        Some("backfill")=>match flag_val(rest,&["--from"]).map(Path::new){
                            Some(origin) if origin.is_absolute() && origin.is_dir()=>pilots::trace::backfill(&cfg,origin,dry),
                            _=>Err("backfill requires --from <existing absolute project directory>".into()),
                        },
                        _=>Err("expected sync or backfill".into()),
                    };
                    match res{
                        Ok(st)=>{println!("trace {}{}: scanned {} file(s), {} turns across {} day(s), masked {} secret(s)",rest.first().map_or("sync",String::as_str),if dry{" (dry run)"}else{""},st.files_scanned,st.turns_written,st.days_touched,st.masked_hits);0}
                        Err(e)=>{eprintln!("trace: {e}");1}
                    }
                }
                "review" if rest.first().is_some_and(|s|s=="--recheck")=>cmd::review::recheck::run(&cfg,&rest[1..]),
                "review" => cmd::review::run(&cfg, flag_val(rest, &["--since"]).unwrap_or("7d"), flag_val(rest, &["--topic"]), rest.iter().any(|a| a == "--json"), rest.iter().any(|a| a == "--otel"), rest.iter().any(|a| a == "--full"), rest.iter().any(|a| a == "--mark-reviewed")),
                other => { eprintln!("plug: unknown command '{}'", other); 1 }
            }
        }
    };
    search::vectors::shutdown();
    process::exit(code);
}
