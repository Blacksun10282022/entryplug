//! Public, synthetic migration and evidence contracts. No live pilot configuration.
use rusqlite::{params,Connection};
use serde_json::Value;
use std::{fs,path::PathBuf,process::{Command,Output}};

struct Base(PathBuf);
impl Base{
    fn new(name:&str)->Self{
        let p=std::env::temp_dir().join(format!("ep3-{name}-{}-{}",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap()));
        for d in [".kb","self/records","self/memory","logs"]{fs::create_dir_all(p.join(d)).unwrap();}
        fs::write(p.join("plug.yaml"),"machine: entryplug 0.2.0\nshape_version: 2\nlogs: logs\nexclude: ['self/facts/**']\n").unwrap();
        Self(p)
    }
    fn call(&self,args:&[&str])->Output{
        Command::new(env!("CARGO_BIN_EXE_plug")).current_dir(&self.0).env_remove("PLUG_ROOT")
            .env("PLUG_TRACE_SOURCES","").args(args).output().unwrap()
    }
    fn ok(&self,args:&[&str])->String{
        let o=self.call(args);assert!(o.status.success(),"{}",String::from_utf8_lossy(&o.stderr));String::from_utf8(o.stdout).unwrap()
    }
    fn json(&self,args:&[&str])->Value{serde_json::from_str(&self.ok(args)).unwrap()}
    fn db(&self)->Connection{Connection::open(self.0.join(".kb/state.sqlite")).unwrap()}
}
impl Drop for Base{fn drop(&mut self){let _=fs::remove_dir_all(&self.0);}}

#[test]
fn previous_generation_survives_parse_failure_and_unknown_schema(){
    let b=Base::new("upgrade");
    let file=b.0.join("self/records/2026-01-01-delivery.md");
    fs::write(&file,"---\nkind: decision\nsituation: example\nchosen: blueplanet\noutcome: published\n---\n## Basis\nstart\n").unwrap();
    b.ok(&["index"]);
    let installed=env!("CARGO_PKG_VERSION");
    assert_eq!(b.ok(&["--version"]).trim(),format!("entryplug {installed}"));
    let status=b.json(&["status","--json"]);
    assert_eq!(status["version"],installed);
    assert!(status["panel"].as_str().unwrap().contains(installed), "report the executable version even with a legacy machine pin");
    let db=b.db();
    db.execute_batch("UPDATE meta SET value='2' WHERE key='schema_version';
        INSERT INTO topic_pulse VALUES('ships',8,3,'2026-01-01','');").unwrap();
    let version=||db.query_row("SELECT value FROM meta WHERE key='schema_version'",[],|r|r.get::<_,String>(0)).unwrap();
    let old=b.call(&["status"]);
    assert!(!old.status.success());
    assert!(!String::from_utf8_lossy(&old.stdout).contains("schema v1"), "a v2 database is not v1");
    let bad=b.0.join("self/memory/bad.md");
    fs::write(&bad,[255]).unwrap();
    assert!(!b.call(&["index"]).status.success());
    assert_eq!(version(),"2");
    assert_eq!(db.query_row("SELECT chosen FROM records",[],|r|r.get::<_,String>(0)).unwrap(),"blueplanet");
    fs::remove_file(bad).unwrap();
    b.ok(&["index"]);
    assert_eq!(version(),"5");
    for term in ["blueplanet","published"] {
        let hit=b.json(&["search",term,"--json"]);
        assert_eq!(hit["rows"][0]["chosen"],"blueplanet");
        assert_eq!(hit["rows"][0]["outcome"],"published");
    }
    b.ok(&["index","--full"]);
    assert_eq!(db.query_row("SELECT sessions_since FROM topic_pulse WHERE topic='ships'",[],|r|r.get::<_,i64>(0)).unwrap(),8);
    db.execute("UPDATE meta SET value='99' WHERE key='schema_version'",[]).unwrap();
    assert!(!b.call(&["index","--full"]).status.success());
    assert_eq!(version(),"99");
}

#[test]
fn catchup_preserves_short_choice_and_distinguishes_missing_reply(){
    let b=Base::new("catchup");
    b.ok(&["trace","sync"]);
    let db=Connection::open(b.0.join(".kb/archive-v3.sqlite")).unwrap();
    for (i,id,body,role,kind,parent) in [
        (1,"p","Choose a release","user","prompt",""),(2,"options","A early, B late","assistant","final","p"),
        (3,"a","A","user","prompt",""),(4,"note","intermediate","assistant","progress","a"),
        (5,"bot","unrelated","automation","automation",""),(6,"q","the other side","quote","quote",""),
    ]{
        db.execute("INSERT INTO messages(id,pilot,session,at,role,body,status,kind,ordinal,source,turn_id,parent_id)
            VALUES(?,'codex','s','2026-01-02T10:00:00',?,?,'complete',?,?,'fixture','',?)",params![id,role,body,kind,i,parent]).unwrap();
    }
    let a=b.json(&["catchup","--json","-k","2"]);
    assert_eq!(a["turns"][0]["message"]["text"],"A");
    assert_eq!(a["turns"][0]["preceding_context"]["id"],"options");
    assert_eq!(a["turns"][0]["reply_status"],"unknown");
    assert_eq!(a["turns"][1]["reply"]["id"],"options");
    assert_eq!(b.json(&["catchup","--id","options","--full","--json"])["turns"][0]["message"]["text"],"A early, B late");
    b.ok(&["index"]);
    assert!(b.ok(&["search","early","--scope","logs"]).contains("options"));
    for term in ["unrelated","intermediate"]{
        assert_eq!(b.json(&["search",term,"--scope","logs","--json"])["total"],0);
    }
    db.execute("DELETE FROM messages WHERE id='options'",[]).unwrap();
    assert_eq!(b.json(&["search","early","--scope","logs","--json"])["total"],0);
    b.ok(&["index"]);
    assert_eq!(b.db().query_row("SELECT count(*) FROM passage_text WHERE body LIKE '%early%'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    fs::write(b.0.join(".plug-off"),"").unwrap();
    let off=b.json(&["status","--json"]);
    assert_eq!(off["plug_off"],true);
    let index=&off["layers"][0];
    assert_eq!(index["ok"],true);
    assert!(index["detail"].as_str().unwrap().contains("search disabled"));
    assert!(!off["panel"].as_str().unwrap().contains("query failed"));
    assert!(off["due_line"].is_null() && off["review_line"].is_null());
    assert!(!b.call(&["catchup"]).status.success());
    assert!(!b.call(&["search","A"]).status.success());
}

#[test]
fn long_message_spill_and_revoked_pointer(){
    use sha2::{Digest,Sha256};
    let b=Base::new("spill");
    let text=format!("startword {} centerword {} endword","x ".repeat(1350),"y ".repeat(1200));
    let hash=hex::encode(Sha256::digest(text.as_bytes()));
    fs::create_dir(b.0.join("logs/粘贴")).unwrap();
    let file=b.0.join(format!("logs/粘贴/{}.txt",&hash[..12]));
    fs::write(&file,&text).unwrap();
    fs::write(b.0.join("logs/2026-02-01.md"),format!("## 00:00 · codex · 主人\n\nshort preview\n_(长文本全文见 `粘贴/{}.txt`)_\n## 00:00 · codex · 主人\n\nanother\n",&hash[..12])).unwrap();
    b.ok(&["index"]);
    for q in ["startword","centerword","endword"]{
        let hit=b.json(&["search",q,"--scope","logs","--json"]);
        assert!(hit["rows"][0]["pos"].as_str().unwrap().ends_with(&format!("{}.txt",&hash[..12])));
    }
    fs::write(b.0.join("plug.yaml"),"shape_version: 2\nlogs: logs\nexclude: ['logs/粘贴/**']\n").unwrap();
    b.ok(&["index","--full"]);
    assert_eq!(b.json(&["search","centerword","--scope","logs","--json"])["total"],0);
}

#[test]
fn memory_comparison_is_read_only_and_candidate_is_not_a_pointer(){
    let b=Base::new("memory");
    let c=b.0.join("client");fs::create_dir(&c).unwrap();
    fs::write(c.join("one.md"),"client copy").unwrap();
    fs::write(b.0.join("self/memory/one.md"),"shared body").unwrap();
    fs::write(b.0.join("self/memory/two.md"),"---\nstatus: pending\n---\nnew text\n").unwrap();
    let report=b.json(&["memory","--compare","client","--pointers"]);
    assert_eq!(report["counts"]["diverged"],1);
    assert_eq!(report["counts"]["shared_only"],1);
    let refs=fs::read_to_string(b.0.join(".kb/memory-pointers.json")).unwrap();
    assert!(refs.contains("one.md") && !refs.contains("two.md") && !refs.contains("shared body"));
    assert_eq!(fs::read_to_string(c.join("one.md")).unwrap(),"client copy");
    fs::write(b.0.join("self/memory/three.md"),"fresh body").unwrap();
    b.ok(&["index"]);
    let updated=fs::read_to_string(b.0.join(".kb/memory-pointers.json")).unwrap();
    assert!(updated.contains("three.md") && !updated.contains("fresh body"));
    assert!(!c.join("three.md").exists());
    assert_eq!(fs::read_to_string(b.0.join("self/memory/one.md")).unwrap(),"shared body");
}

#[test]
fn init_from_scratch_keeps_private_facts_out_and_no_hooks_until_requested(){
    let b=Base::new("starter");
    b.ok(&["init","new"]);
    let p=b.0.join("new");
    assert!(!p.join(".git").exists()&&!p.join(".kb").exists()&&!p.join(".mcp.json").exists());
    let rules=fs::read(p.join("self/RULES.md")).unwrap();
    assert!(!b.call(&["init","new"]).status.success());
    assert_eq!(fs::read(p.join("self/RULES.md")).unwrap(),rules);
    fs::write(p.join("self/facts/private.md"),"canaryhiddenx9515").unwrap();
    b.ok(&["--root","new","index"]);
    assert_eq!(b.json(&["--root","new","search","canaryhiddenx9515","--json"])["total"],0);
    assert!(b.json(&["--root","new","search","deployment","--json"])["rows"].as_array().unwrap().iter().any(|r|r["file"].as_str().unwrap().contains("records/")));
    b.ok(&["--root","new","check","--no-expire","--no-numbers"]);
}
#[test]
fn identical_daily_export_is_hidden_when_native_evidence_exists(){
    let b=Base::new("native");
    b.ok(&["trace","sync"]);
    fs::write(b.0.join("logs/2026-01-02.md"),"## 10:00 · codex · 主人\n\nnamelesssample\n").unwrap();
    let db=Connection::open(b.0.join(".kb/archive-v3.sqlite")).unwrap();
    db.execute("INSERT INTO messages VALUES ('id','codex','one','2026-01-02T10:00:23','user','namelesssample','complete','prompt',1,'fixture','','')",[]).unwrap();
    b.ok(&["index"]);
    let hit=||b.json(&["search","namelesssample","--scope","logs","--json"]);
    assert_eq!(hit()["rows"][0]["file"],"archive-v3/id.md");
    assert_eq!(hit()["rows"].as_array().unwrap().len(),1);
    db.execute("DELETE FROM messages",[]).unwrap();
    b.ok(&["index"]);
    assert_eq!(hit()["rows"][0]["file"],"logs/2026-01-02.md");
}

// Regression: incremental delete/edit/reprojection must not drift BM25 via stale FTS5 stats.
#[test]
fn fts_bm25_no_drift_after_incremental_rewrite() {
    let put = |b: &Base, rel: &str, s: &str| fs::write(b.0.join(rel), s).unwrap();
    let gamma = format!("# Pier Ledger\n\n{}\n", "tackle pulley winch rope ".repeat(2));
    let active = [
        ("self/records/short.md", "# Harbor Brief\n\nlantern beacon signal\n".to_string()),
        ("self/records/long.md", format!("# Harbor Dossier\n\nlantern {}\n", "ballast timber manifest cargo ".repeat(18))),
        ("self/records/alpha.md", format!("# Wharf Ledger\n\n{}\n", "anchor mooring cable crane ".repeat(10))),
        ("self/records/beta.md", format!("# Berth Ledger\n\n{}\n", "rudder compass sextant keel ".repeat(10))),
        ("self/records/gamma.md", gamma.clone()),
        ("self/memory/memo.md", "# Dock Memo\n\nquay tide channel\n".to_string()),
    ];
    let (drifted, clean) = (Base::new("fts-drift"), Base::new("fts-clean"));
    for (rel, body) in &active { put(&drifted, rel, body); put(&clean, rel, body); }
    put(&drifted, "self/records/extra.md", &format!("# Old Manifest\n\n{}\n", "freight invoice ledger vessel ".repeat(30)));
    put(&drifted, "self/records/gamma.md", &format!("# Pier Ledger\n\n{}\n", "tackle pulley winch rope ".repeat(24)));
    drifted.ok(&["index"]);
    fs::remove_file(drifted.0.join("self/records/extra.md")).unwrap();
    put(&drifted, "self/records/gamma.md", &gamma);
    drifted.db().execute("DELETE FROM meta WHERE key='projection_policy'", params![]).unwrap();
    drifted.ok(&["index"]);
    clean.ok(&["index"]);
    let bm25 = |b: &Base| -> Vec<f64> {
        let db = b.db();
        let mut st = db.prepare("SELECT bm25(fts,20.0,1.0) AS s FROM fts WHERE fts MATCH ?1 ORDER BY s").unwrap();
        let rows: Vec<f64> = st.query_map(params!["lantern"], |r| r.get::<_, f64>(0)).unwrap().map(Result::unwrap).collect();
        rows
    };
    let (got, want) = (bm25(&drifted), bm25(&clean));
    assert!(want.len() >= 2 && want.windows(2).all(|w| (w[1] - w[0]).abs() > 1e-3), "need distinct BM25 matches: {want:?}");
    assert!(got.len() == want.len() && got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 1e-6), "BM25 score drift after incremental delete/edit/reprojection: got={got:?} want={want:?}");
}

// A whole-section lexical hit must point to its evidence even after an overlapping
// semantic splitter is enabled. The extra windows must not renumber later sections.
#[test]
fn long_record_exposes_a_bounded_line_and_keeps_legacy_section_ids() {
    let b=Base::new("long-line");
    let file=b.0.join("self/records/anchor.md");
    let body=format!("---\r\nkind: note\r\nsituation: bluebucket\r\n---\r\n## Details\r\nFirst draft.\r\n{}\r\nDo not apply this example.\r\nThe sample COLDHARBOR limit is 17 kg.\r\n## Next\r\nloopbackanchor\r\n","row ".repeat(600));
    fs::write(&file,&body).unwrap();
    b.ok(&["index"]);
    let hit=|q:&str| b.json(&["search",q,"--json"])["rows"][0].clone();
    let row=hit("coldharbor");
    assert_eq!((&row["lstart"],&row["lend"]),(&serde_json::json!(6),&serde_json::json!(9)));
    assert_eq!(row["preview"]["kind"],"match");
    assert_eq!(row["preview"]["line"],9);
    assert_eq!(row["preview"]["text"],"The sample COLDHARBOR limit is 17 kg.");
    assert_eq!(row["preview"]["previous"],"Do not apply this example.");
    assert_eq!(row["document_end"]["line"],11);
    assert_eq!(row["document_end"]["text"],"loopbackanchor");
    assert_eq!(hit("bluebucket")["preview"]["kind"],"section end");
    assert_eq!(hit("loopbackanchor")["id"],"anchor#2");
    assert!(b.json(&["search","loopbackanchor","--json"]).get("next_view").is_none());
    let n:i64=b.db().query_row("SELECT count(*) FROM chunks WHERE id LIKE 'anchor#1~%' AND NOT lexical",[],|r|r.get(0)).unwrap();
    assert!(n>=2);
    // Simulate a v4 cache with old numbering and no per-row digests.
    b.db().execute_batch("ALTER TABLE passage_text DROP COLUMN digest;
        UPDATE chunks SET id='anchor#77' WHERE id='anchor#2';
        UPDATE meta SET value='4' WHERE key='schema_version';").unwrap();
    b.ok(&["index"]);
    assert_eq!(hit("loopbackanchor")["id"],"anchor#2");
    assert_eq!(hit("coldharbor"),row);
    let mut hidden=body.replace("17 kg","99 kg");
    let ts=fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file,&hidden).unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(ts).unwrap();
    let changed=hit("coldharbor");
    assert!(changed["preview"].is_null() && changed["document_end"].is_null(),"must not expand modified source bytes");
    hidden.push_str("\r\n");
    fs::write(file,hidden).unwrap();
    assert!(hit("coldharbor").is_null());
}

#[test]
fn later_amendments_need_no_repeated_keyword_and_are_not_automatically_choices() {
    let b=Base::new("endings");
    let dir=b.0.join("self/records");
    fs::write(dir.join("revoked.md"),"---\nkind: decision\nchosen: original\n---\n## Initial\ncedarproject active\n## Status\ncedarproject still active\n## Amendment\nAll approvals withdrawn.\n\n  \n").unwrap();
    fs::write(dir.join("inline.md"),format!("---\nkind: note\n---\n## Initial\nlongentry OLD {}最后改为星期五。\n","说明🌿".repeat(700))).unwrap();
    fs::write(dir.join("unrelated.md"),"---\nkind: note\n---\n## First\ndraftlimit is 17\nA neutral observation about the surroundings that fills the remainder of this truncated excerpt without any changes.\n## Calibration\nSample only, 91\n").unwrap();
    fs::write(dir.join("empty.md"),"---\nkind: note\ntitle: emptybody\n---\n").unwrap();
    b.ok(&["index"]);
    let hits=|q:&str| b.json(&["search",q,"--json"])["rows"].as_array().unwrap().clone();
    let rows=hits("cedarproject");
    assert_eq!(rows.len(),2);
    assert_eq!(rows.iter().filter(|r|r.get("document_end").is_some()).count(),1);
    assert_eq!(rows[0]["document_end"]["text"],"All approvals withdrawn.");
    assert_eq!(rows[0]["document_end"]["line"],10);
    assert!(rows[0]["lend"].as_i64().unwrap()<10);
    assert_eq!(rows[0]["chosen"],"original");
    let output=b.ok(&["search","cedarproject"]);
    assert_eq!(output.matches("file end #L10 · All approvals withdrawn.").count(),1);
    let inline=hits("longentry");
    let end=&inline[0]["document_end"];
    assert_eq!(end["line"],5);
    let text=end["text"].as_str().unwrap();
    assert!(text.ends_with("最后改为星期五。") && text.chars().count()<=160);
    let other=hits("draftlimit");
    assert_eq!(other[0]["document_end"]["kind"],"file end");
    assert_eq!(other[0]["preview"]["line"],5);
    assert_eq!(other[0]["preview"]["text"],"draftlimit is 17");
    assert!(b.ok(&["search","draftlimit"]).contains("match #L5 · draftlimit is 17 | file end #L8 · Sample only, 91"));
    assert_eq!(other[0]["chosen"],"");
    let choices=hits("original");
    let choice=choices.iter().find(|r|r["id"].as_str().unwrap().ends_with("#choice")).unwrap();
    assert!(choice["document_end"].is_null());
    assert_eq!(choice["amendments"][0]["text"],"All approvals withdrawn.");
    assert_eq!(choice["amendments"][0]["line"],10);
    for q in ["emptybody","calibration"] {
        let rows=hits(q);
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|r|r["document_end"].is_null()));
    }
}

#[test]
fn long_utf8_lines_keep_the_real_match_and_respect_word_boundaries() {
    let b=Base::new("preview-utf8");
    let file=b.0.join("self/records/marker.md");
    fs::write(file,format!("---\nkind: note\n---\n## Notes\n{}\n{} 熔断阈值 15% FineCode 934\nFineCode2 999\n", "a ".repeat(400),"🌿".repeat(790))).unwrap();
    b.ok(&["index"]);
    for (q,txt) in [("熔断阈值","15%"),("finecode","934")] {
        let hit=b.json(&["search",q,"--json"]);
        let p=&hit["rows"][0]["preview"];
        assert_eq!(p["line"],6);
        let text=p["text"].as_str().unwrap();
        assert!(text.contains(txt) && text.chars().count()<=160);
    }
}

// A follow-up is a disjoint second look. A rare old source stays in the first set.
// Never fill remaining slots with withdrawn, future, or excluded documents.
#[test]
fn supplementary_documents_cannot_replace_or_reopen_primary_evidence() {
    let b=Base::new("more");
    for (i,day) in ["01","04","08","11","16","20","29"].iter().enumerate() {
        let status=if i==5 {"status: superseded\n"}else{""};
        let p=b.0.join(format!("self/records/2026-02-{day}-d{i}.md"));
        fs::write(p,format!("---\nkind: decision\n{status}---\n## Point\npinestone test {i}\n## Two\npinestone\n")).unwrap();
    }
    b.ok(&["index"]);
    let run=|v:&str| b.json(&["search","pinestone","--date-to","2026-02-22","--per-doc","1","-k","3","--json","--view",v]);
    let first=run("compact");
    let more=run("more");
    let mut files=std::collections::HashSet::new();
    for result in [&first,&more] {
        let rows=result["rows"].as_array().unwrap();
        assert!(rows.len()<=3);
        for r in rows {
            assert!(files.insert(r["file"].as_str().unwrap()));
            assert!(r["date"].as_str().unwrap()<"2026-02-20");
        }
    }
    assert_eq!(files.len(),5);
    assert_eq!(first["next_view"],"more");
    assert!(more.get("next_view").is_none());
    assert!(b.ok(&["search","pinestone","-k","3"]).contains("view=\"more\""));
    assert!(!b.ok(&["search","pinestone","-k","3","--view","more"]).contains("view=\"more\""));
    assert_eq!(first,run("compact"));
    fs::write(b.0.join(".plug-off"),"").unwrap();
    assert!(!b.call(&["search","pinestone","--view","more"]).status.success());
}
