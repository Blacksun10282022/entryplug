use crate::config::Config;
use crate::store::search::{self, SearchOpts};
use crate::util;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn tool_schema() -> Value {
    json!({
        "name": "search",
        "description": "Search active sources. When offered and needed, repeat once with view=more and the same arguments. Keep both sets. Repeating unchanged calls adds no evidence. Check original lines and choices. For decisions use the project identifier with kind=record. File ends and possible revisions can be unrelated. Verify subject, date and scope. Check shared memory before relying on client hints. If both lexical passes lack evidence and local vectors are configured, try vector mode with compact and more. Check the active source before answering. Set history=true for historical evidence only.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "query": {"anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}}]},
                "scope": {"type": "string", "enum": search::SCOPES, "default": "tools"},
                "mode": {"type": "string", "enum": ["lexical", "hybrid", "vector"], "default": "lexical", "description":"Local vectors require a prebuilt cache. Falls back to lexical if unavailable."},
                "format": {"type": "string", "enum": ["text", "json"], "default": "text"},
                "tool": {"type": "string"}, "kind": {"type": "string"}, "date_from": {"type": "string"},
                "date_to": {"type": "string"}, "series": {"type": "string"},
                "history": {"type": "boolean", "default": false},
                "view": {"type": "string", "enum": ["compact", "spine", "more"], "default": "compact", "description": "compact first. more returns additional documents once, favoring dates near date_to or today. spine shows a timeline."},
                "k": {"type": "integer", "default": 8, "minimum": 1, "maximum": 60},
                "per_doc": {"type": "integer", "default": 2, "minimum": 1, "maximum": 5}
            },
            "required": ["query"]
        }
    })
}

pub fn handle_message(cfg: &Config, msg: &Value) -> (Option<Value>, Option<Value>) {
    let m = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let p = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    match m {
        "initialize" => (Some(json!({"protocolVersion": p.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or("2025-06-18"), "capabilities": {"tools": {}}, "serverInfo": {"name": "entryplug", "version": util::VERSION}})), None),
        x if x.starts_with("notifications/") => (None, None),
        "ping" => (Some(json!({})), None),
        "tools/list" if super::handoff::bound().is_some() => (Some(json!({"tools":[{
            "name":"catchup","description":"Read only the assigned owner brief for independent review.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}}]})),None),
        "tools/call" if super::handoff::bound().is_some() => {
            let result=if p["name"]=="catchup" && (p["arguments"].is_null() || p["arguments"].as_object().is_some_and(|a|a.is_empty())){
                crate::config::load(&cfg.root).and_then(|c|super::handoff::brief(&c,&super::handoff::bound().unwrap_or_default()))
            }else{Err("independent review permits only the assigned brief".into())};
            let (text,error)=match result{Ok(v)=>(v.to_string(),false),Err(e)=>(e,true)};
            (Some(json!({"content":[{"type":"text","text":text}],"isError":error})),None)
        }
        "tools/list" => (Some(json!({"tools": [tool_schema(), super::catchup::schema(),
            {"name":"memory","description":"Refresh a known shared Markdown key relative to project memory. Treat native memory as a hint. Discard stale copies on change or withdrawal.",
             "inputSchema":{"type":"object","properties":{"key":{"type":"string"},"expect":{"type":"string"}},"required":["key"]}}]})), None),
        "tools/call" => {
            if p["name"]=="memory" {
                let a=&p["arguments"];
                let result=crate::config::load(&cfg.root).and_then(|cfg|super::memory::resolve(&cfg,a["key"].as_str().ok_or("missing key")?,a["expect"].as_str()));
                let (text,error)=match result {Ok(v)=>(v.to_string(),false),Err(e)=>(e,true)};
                return (Some(json!({"content":[{"type":"text","text":text}],"isError":error})),None);
            }
            if p["name"]=="catchup" {
                let (text,error)=match crate::config::load(&cfg.root).and_then(|fresh|super::catchup::get(&fresh,&p["arguments"])){
                    Ok(v)=>(v.to_string(),false), Err(e)=>(e,true)
                };
                return (Some(json!({"content":[{"type":"text","text":text}],"isError":error})),None);
            }
            if p.get("name").and_then(|v| v.as_str()) != Some("search") {
                return (None, Some(json!({"code": -32602, "message": "unknown tool; supported: search, catchup, memory"})));
            }
            let a = p.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if a.get("scope").is_some_and(|s|s.as_str().is_none_or(|name|!search::SCOPES.contains(&name))) {
                return (Some(json!({"content":[{"type":"text","text":search::BAD_SCOPE}],"isError":true})),None);
            }
            let queries: Vec<String> = match a.get("query") {
                Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().into()],
                Some(Value::Array(arr)) => arr.iter().filter_map(|v| v.as_str().map(|s| s.trim().into())).filter(|s: &String| !s.is_empty()).collect(),
                _ => Vec::new(),
            };
            if queries.is_empty() { return (Some(json!({"content": [{"type": "text", "text": "query must not be empty"}], "isError": true})), None); }
            let gs = |k: &str| a.get(k).and_then(|v| v.as_str()).map(String::from);
            let opts = SearchOpts {
                queries, scope: gs("scope").unwrap_or_else(|| "tools".into()), tool: gs("tool"), kind: gs("kind"),
                date_from: gs("date_from"), date_to: gs("date_to"), series: gs("series"),
                history: a.get("history").and_then(|v| v.as_bool()).unwrap_or(false),
                view: gs("view").unwrap_or_else(|| "compact".into()),
                k: a.get("k").and_then(|v| v.as_u64()).unwrap_or(8) as usize,
                per_doc: a.get("per_doc").and_then(|v| v.as_u64()).unwrap_or(2) as usize,
                check_stale: true, record_telemetry: true, mode: gs("mode").unwrap_or_else(|| "lexical".into()),
            };
            // A long-running server must honor new exclusions and index locations immediately.
            match crate::config::load(&cfg.root).and_then(|fresh| search::search(&fresh, &opts)) {
                Ok(res) => {
                    let text = if a["format"] == "json" { json!(res).to_string() } else { search::format_rows(&res) };
                    (Some(json!({"content": [{"type": "text", "text": text}], "isError": false})), None)
                }
                Err(e) => (Some(json!({"content": [{"type": "text", "text": e}], "isError": true})), None),
            }
        }
        other => (None, Some(json!({"code": -32601, "message": format!("no such method: {}", other)}))),
    }
}

pub fn serve(cfg: &Config) -> i32 {
    let (stdin, stdout) = (io::stdin(), io::stdout());
    let (mut reader, mut out, mut line) = (stdin.lock(), io::BufWriter::new(stdout.lock()), String::new());
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            match serde_json::from_str::<Value>(trimmed) {
                Err(_) => { let _ = writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "not JSON"}})); }
                Ok(msg) => {
                    let (res, err) = handle_message(cfg, &msg);
                    if let Some(id) = msg.get("id").filter(|v| !v.is_null()) {
                        let resp = if let Some(e) = err { json!({"jsonrpc": "2.0", "id": id, "error": e}) } else { json!({"jsonrpc": "2.0", "id": id, "result": res.unwrap_or_else(|| json!({}))}) };
                        let _ = writeln!(out, "{}", resp);
                    }
                }
            }
            let _ = out.flush();
        }
        line.clear();
    }
    0
}
