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
    fn check(&self, mode:&str) {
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
    f.run(&["index","--books"]);
    f.check("lexical");
    assert!(f.run(&["search","olderbody"]).contains("showing 0/0"));
    for view in ["compact","spine"] {
        let context=f.run(&["search","contextbody","--view",view]);
        assert!(context.contains(" | extends: indirect.md") && !context.contains(" | supersedes:"));
        for text in [f.run(&["search","volumeonly","--scope","books","--view",view]),f.run(&["search","olderbody","--history","--view",view])] {
            assert!(text.contains("showing 1/1") && !text.contains(" | supersedes:") && !text.contains(" | extends:"),"{text}");
        }
    }
    // The optional encoder fixture uses the actual isolated subprocess protocol, without weights.
    let Some(py)=["python","python3"].iter().find_map(|bin|Command::new(bin).args(["-I","-c","import sys;print(sys.executable)"]).output().ok().filter(|o|o.status.success())) else { return; };
    // The standalone v2 development branch predates passage_text. Never synthesize it on v3.
    let db=rusqlite::Connection::open(base.join(".kb/state.sqlite")).unwrap();
    if db.query_row("SELECT value FROM meta WHERE key='schema_version'",[],|r|r.get::<_,String>(0)).unwrap()=="2" {
        db.execute_batch("CREATE TABLE passage_text AS SELECT rowid,excerpt AS body FROM chunks").unwrap();
    }
    drop(db);
    fs::write(f.0.join("interpreter"),py.stdout).unwrap();
    fs::write(f.0.join("encoder.py"),"import sys,json\nfor line in sys.stdin:\n print(json.dumps({'vectors':[[1,0] for _ in json.loads(line)['texts']],'device':'cpu'}),flush=True)\n").unwrap();
    for name in ["model","tokenizer"] { fs::write(f.0.join(name),"synthetic").unwrap(); }
    f.run(&["vectors","build"]);
    f.check("vector");
    f.check("hybrid");
}
