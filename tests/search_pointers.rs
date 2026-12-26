//! Search points to the record's own declared predecessors. No graph walk or topic expansion.
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); }
}
impl Fixture {
    fn run(&self, args:&[&str]) -> String {
        let mut cmd=Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.current_dir(self.0.join("base")).env_remove("PLUG_ROOT").args(args);
        for (key,path) in [("ENCODER","encoder.py"),("MODEL","model"),("TOKENIZER","tokenizer")] {
            cmd.env(format!("ENTRYPLUG_{key}"),self.0.join(path));
        }
        if let Ok(python)=fs::read_to_string(self.0.join("interpreter")) {
            cmd.env("ENTRYPLUG_PYTHON",python.trim()).env("ENTRYPLUG_DEVICE","cpu");
        }
        let out=cmd.output().unwrap();
        assert!(out.status.success(), "{}",String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn check_self_retired(&self, mode:&str) {
        for history in [false,true] {
            let mut args=vec!["search","retirenow","--mode",mode,"--json"];
            if history {args.push("--history");}
            let result:Value=serde_json::from_str(&self.run(&args)).unwrap();
            assert_eq!(result["mode"],mode,"{result}");
            let found=result["rows"].as_array().unwrap().iter().find(|r|r["doc"]=="2026-01-01-retired");
            assert_eq!(found.is_some(),history,"{result}");
            if let Some(row)=found {
                assert_eq!(row["record_status"],"superseded");
                assert_eq!(row["superseded_by"],"");
            }
        }
    }
    fn check(&self, mode:&str) {
        let history:Value=serde_json::from_str(&self.run(&["search","olderbody","--mode",mode,"--history","--json"])).unwrap();
        let old=history["rows"].as_array().unwrap().iter().find(|r|r["doc"]=="2026-01-01-old").unwrap();
        assert_eq!(old["superseded_by"],"self/records/2026-01-03-current.md");
        assert_eq!(old["record_status"],"superseded");
        for view in ["compact","spine"] {
            let text=self.run(&["search","olderbody","--mode",mode,"--history","--view",view]);
            assert!(text.contains(" | superseded_by: self/records/2026-01-03-current.md"),"{text}");
        }
        let got:Value=serde_json::from_str(&self.run(&["search","anchorword","--mode",mode,"--date-from","2026-01-03","--per-doc","1","--json"])).unwrap();
        assert_eq!(got["mode"],mode,"{got}");
        assert_eq!(got["rows"].as_array().unwrap().len(),1);
        let row=&got["rows"][0];
        for (field,value) in [("supersedes","2026-01-01-old.md"),("extends","2026-01-02-context.md"),
            ("verdict","start"),("chosen","pause"),("outcome","done")] {
            assert_eq!(row[field],value,"{field} in {mode}");
        }
        for view in ["compact","spine"] {
            let text=self.run(&["search","anchorword","--mode",mode,"--date-from","2026-01-03","--per-doc","1","--view",view]);
            assert!(text.contains(" | supersedes: 2026-01-01-old.md | extends: 2026-01-02-context.md"),"{text}");
            assert!(!text.contains("indirect.md") && !text.contains("contextbody"));
        }
    }
}

#[test]
fn direct_predecessors_survive_every_projection() {
    let dir=std::env::temp_dir().join(format!("plug-pointers-{}-{}",std::process::id(),chrono::Local::now().timestamp_micros()));
    fs::create_dir(&dir).unwrap();
    let f=Fixture(dir);
    let base=f.0.join("base");
    let records=base.join("self/records");
    fs::create_dir_all(&records).unwrap();
    fs::create_dir(base.join("books")).unwrap();
    fs::write(base.join("plug.yaml"),include_str!("../example-en/plug.yaml").to_string()+"\nbooks: books\n").unwrap();
    fs::write(base.join("books/volume.md"),"volumeonly\n").unwrap();
    fs::write(records.join("2026-01-01-old.md"),"---\nkind: note\nsituation: original\n---\nolderbody\n").unwrap();
    fs::write(records.join("2026-01-02-context.md"),"---\nkind: note\nextends: indirect.md\n---\ncontextbody\n").unwrap();
    fs::write(records.join("2026-01-03-current.md"),"---\ntool: adr\nsituation: test\nverdict: start\nchosen: pause\noutcome: done\nsupersedes: 2026-01-01-old.md\nextends: 2026-01-02-context.md\n---\n## Basis\nanchorword\n").unwrap();
    let retired="2026-01-01-retired.md";
    fs::write(records.join(retired),"---\nkind: decision\ntool: adr\nstatus: Superseded\nverdict: withdrawn\n---\nretirenow\n").unwrap();
    f.run(&["index","--books"]);
    f.check_self_retired("lexical");
    for mode in ["compact","spine"] {
        let result=f.run(&["search","retirenow","--history","--view",mode]);
        assert!(result.contains("status: superseded") && !result.contains("superseded_by"),"{result}");
    }
    assert!(!fs::read_to_string(base.join("index.md")).unwrap().contains(retired));
    // A pre-upgrade schema-3 cache has no explicit status projection yet.
    let db=rusqlite::Connection::open(base.join(".kb/state.sqlite")).unwrap();
    db.execute_batch("DROP INDEX idx_edges_status; DELETE FROM edges WHERE kind='status';UPDATE meta SET value='old' WHERE key='projection_policy'").unwrap();
    drop(db);
    let outdated:Value=serde_json::from_str(&f.run(&["search","retirenow","--json"])).unwrap();
    assert!(outdated["stale"].is_string() && outdated["rows"].as_array().unwrap().is_empty());
    f.run(&["index"]);
    f.check_self_retired("lexical");
    // Existing schema-3 stores may already contain valid status edges. Reading
    // one does not migrate it. A normal refresh adds the index without a rebuild.
    let db=rusqlite::Connection::open(base.join(".kb/state.sqlite")).unwrap();
    let query=["search","retirenow","--history","--json"];
    let expected=f.run(&query);
    db.execute_batch("DROP INDEX idx_edges_status").unwrap();
    let count=||db.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name='idx_edges_status'",[],|r|r.get::<_,usize>(0)).unwrap();
    assert_eq!(f.run(&query),expected);
    assert_eq!(count(),0);
    for _ in 0..2 {
        f.run(&["index"]);
        assert_eq!(count(),1);
        assert_eq!(f.run(&query),expected);
    }
    drop(db);
    f.check("lexical");
    assert!(f.run(&["search","olderbody"]).contains("showing 0/0"));
    for view in ["compact","spine"] {
        let context=f.run(&["search","contextbody","--view",view]);
        assert!(context.contains(" | extends: indirect.md") && !context.contains(" | supersedes:"));
        for text in [f.run(&["search","volumeonly","--scope","books","--view",view]),f.run(&["search","olderbody","--history","--view",view])] {
            assert!(text.contains("showing 1/1") && !text.contains(" | supersedes:") && !text.contains(" | extends:"),"{text}");
        }
    }
    // An old hit cannot grant access to an excluded, changed or deleted successor.
    let config=base.join("plug.yaml");
    let original=fs::read_to_string(&config).unwrap();
    let successor=records.join("2026-01-03-current.md");
    let bytes=fs::read(&successor).unwrap();
    let check_private=||{
        for args in [vec!["--json"],vec!["--view","compact"],vec!["--view","spine","--no-stale"]] {
            let text=f.run(&[&["search","olderbody","--history"][..],args.as_slice()].concat());
            assert!(text.contains("unverified") && !text.contains("2026-01-03-current") && !text.contains("anchorword"),"{text}");
        }
    };
    fs::write(&config,format!("{original}\nexclude: [self/records/2026-01-03-current.md]\n")).unwrap();
    check_private();
    // Fresh and incremental projections must agree on the visible record set.
    // The predecessor itself is not rewritten or tagged when the successor is excluded.
    let old=records.join("2026-01-01-old.md");
    let source=fs::read(&old).unwrap();
    for args in [vec!["index"],vec!["index","--full"]] {
        f.run(&args);
        let result:Value=serde_json::from_str(&f.run(&["search","olderbody","--json"])).unwrap();
        assert_eq!(result["rows"][0]["record_status"],"visible");
        assert!(result["stale"].is_null());
        assert!(!result.to_string().contains("2026-01-03-current"));
        assert_eq!(fs::read(&old).unwrap(),source);
        let con=rusqlite::Connection::open(base.join(".kb/state.sqlite")).unwrap();
        for sql in [
            "SELECT count(*) FROM records WHERE file LIKE '%-current.md' OR superseded_by<>''",
            "SELECT count(*) FROM edges WHERE src LIKE '%-current.md' OR src LIKE '%-old.md'",
        ] {
            assert_eq!(con.query_row(sql,[],|r|r.get::<_,i64>(0)).unwrap(),0);
        }
    }
    fs::write(&config,original).unwrap();
    let result:Value=serde_json::from_str(&f.run(&["search","olderbody","--json"])).unwrap();
    assert!(result["stale"].is_string());
    f.run(&["index"]);
    f.check("lexical");
    fs::write(&successor,"changed").unwrap();
    check_private();
    fs::remove_file(&successor).unwrap();
    check_private();
    fs::write(&successor,bytes).unwrap();
    // The optional encoder fixture uses the actual isolated subprocess protocol, without weights.
    let Some(py)=["python","python3"].iter().find_map(|bin|Command::new(bin).args(["-I","-c","import sys;print(sys.executable)"]).output().ok().filter(|o|o.status.success())) else { return; };
    fs::write(f.0.join("interpreter"),py.stdout).unwrap();
    fs::write(f.0.join("encoder.py"),"import sys,json\nfor line in sys.stdin:\n print(json.dumps({'vectors':[[1,0] for _ in json.loads(line)['texts']],'device':'cpu'}),flush=True)\n").unwrap();
    for name in ["model","tokenizer"] { fs::write(f.0.join(name),"synthetic").unwrap(); }
    f.run(&["vectors","build","--history"]);
    f.check("vector");
    f.check("hybrid");
    f.check_self_retired("vector");
    f.check_self_retired("hybrid");
}
