//! End-to-end decision recall on disposable inputs only.
use serde_json::Value;
use std::{fs, path::PathBuf, process::Command};

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); }
}
impl Fixture {
    fn new(name:&str) -> Self {
        let dir=std::env::temp_dir().join(format!("plug-recall-{name}-{}-{}",std::process::id(),chrono::Local::now().timestamp_micros()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir_all(dir.join("base/self/records")).unwrap();
        fs::write(dir.join("base/plug.yaml"),include_str!("../example-en/plug.yaml")).unwrap();
        Self(dir)
    }
    fn put(&self,name:&str,s:&str)->PathBuf {
        let path=self.0.join("base/self/records").join(name);
        fs::write(&path,s).unwrap();
        path
    }
    fn run(&self,args:&[&str])->String {
        let mut cmd=Command::new(env!("CARGO_BIN_EXE_plug"));
        cmd.current_dir(self.0.join("base")).args(args).env_remove("PLUG_ROOT")
            .env("HOME",&self.0).env("USERPROFILE",&self.0);
        for key in ["PYTHON","ENCODER","MODEL","TOKENIZER","DEVICE","PREFIX","BATCH_SIZE"] {
            cmd.env_remove(format!("ENTRYPLUG_{key}"));
        }
        if let Ok(py)=fs::read_to_string(self.0.join("python-path")) {
            cmd.env("ENTRYPLUG_PYTHON",py.trim()).env("ENTRYPLUG_DEVICE","cpu")
                .env("ENTRYPLUG_ENCODER",self.0.join("peer.py"))
                .env("ENTRYPLUG_MODEL",self.0.join("model")).env("ENTRYPLUG_TOKENIZER",self.0.join("tokenizer"));
        }
        let out=cmd.output().unwrap();
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    }
    fn json(&self,args:&[&str])->Value { serde_json::from_str(&self.run(args)).unwrap() }
}

// A fragment shared with a different topic must not inherit its nonempty choice.
#[test]
fn shared_bigram_does_not_promote_an_unrelated_choice() {
    let f=Fixture::new("subject");
    f.put("dock.md","---\nkind: decision\nsituation: 码头施工管理\n---\n## Evidence\n本月不施工\n");
    f.put("other.md","---\nkind: decision\nsituation: 人员管理\nchosen: red\n---\n## Evidence\n管理会议\n");
    f.run(&["index"]);
    let query="码头施工管理最后怎么定的？";
    let first=f.json(&["search",query,"--json","-k","1"]);
    assert_eq!(first["rows"][0]["doc"],"dock");
    assert_eq!(first["rows"][0]["chosen"],"");
    let fallback=f.json(&["search",query,"--mode","hybrid","-k","1","--json"]);
    assert_eq!(fallback["mode"],"lexical");
    assert!(fallback["fallback"].is_string());
    assert_eq!(fallback["rows"],first["rows"]);
}

// The first page stays intact. A changed second document cannot consume the
// only free slot on the follow-up page, even if a third match ranks below it.
#[test]
fn follow_up_refills_a_stale_slot_without_repeating_the_first_page() {
    let f=Fixture::new("more");
    for (name,n) in [("one.md",1),("two.md",10),("three.md",35)] {
        f.put(name,&format!("---\nkind: decision\n---\n## Evidence\ncabletest old {}\n","padding ".repeat(n)));
    }
    f.run(&["index"]);
    let page=|view|f.json(&["search","cabletest","--json","--view",view,"-k","1"]);
    let first=page("compact")["rows"][0]["file"].clone();
    let more=page("more")["rows"][0]["file"].clone();
    assert_ne!(first,more);
    let file=f.0.join("base").join(more.as_str().unwrap());
    let stamp=file.metadata().unwrap().modified().unwrap();
    fs::write(&file,fs::read_to_string(&file).unwrap().replace("old","new")).unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(stamp).unwrap();
    assert_eq!(page("compact")["rows"][0]["file"],first);
    let after=page("more");
    assert_eq!(after["total"],2);
    let last=&after["rows"][0]["file"];
    assert!(last.is_string() && *last!=first && *last!=more,"{after}");
}

// A snapshot restore may retain both timestamp and size. Never return an old
// choice or excerpt, even on the follow-up page or when warnings are suppressed.
#[test]
fn restored_timestamp_cannot_reopen_an_edited_decision() {
    let f=Fixture::new("restore");
    let source="---\r\nkind: decision\r\nsituation: Birchgrove\r\nchosen: approved\r\n---\r\n## Initial\r\nwharfschedule\r\n## Status\r\nCorrection: withdraw the draft.\r\n## End\r\nNo action\r\n";
    let file=f.put("harbor.md",source);
    f.put("other.md","---\nkind: note\n---\n## Other\nwooden bridge\n");
    f.run(&["index"]);
    let first=f.json(&["search","What did we decide about Birchgrove?","--json","-k","1"]);
    let change=&first["rows"][0]["amendments"][0];
    assert_eq!(change["line"],9);
    assert_eq!(change["text"],source.lines().nth(8).unwrap());
    let mut modes=vec!["lexical"];
    let python=["python","python3"].iter().find_map(|exe|Command::new(exe)
        .args(["-I","-c","import sys;print(sys.executable)"]).output().ok().filter(|out|out.status.success()));
    if let Some(py)=python {
        fs::write(f.0.join("python-path"),py.stdout).unwrap();
        fs::write(f.0.join("peer.py"),"import sys,json\nfor line in sys.stdin:\n print(json.dumps(dict(device='cpu',vectors=[[1,0] if 'wharfschedule' in s else [0,1] for s in json.loads(line)['texts']])),flush=True)\n").unwrap();
        for name in ["model","tokenizer"] {fs::write(f.0.join(name),"fixture").unwrap();}
        f.run(&["vectors","build"]);
        modes.extend(["hybrid","vector"]);
    }
    for mode in &modes {
        let v=f.json(&["search","wharfschedule","--mode",mode,"--json","-k","1"]);
        assert_eq!(v["mode"],*mode);
        assert_eq!(v["rows"][0]["chosen"],"approved");
    }
    let stamp=file.metadata().unwrap().modified().unwrap();
    fs::write(&file,source.replace("approved","declined")).unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(stamp).unwrap();
    for mode in modes {
        let v=f.json(&["search","wharfschedule","--mode",mode,"--json","-k","1"]);
        assert_eq!(v["mode"],mode);
        assert!(v["stale"].as_str().unwrap().contains("--full"));
        assert!(!v.to_string().contains("harbor.md"));
        if mode=="lexical" {assert_eq!(v["total"],0);} else {assert_eq!(v["rows"][0]["doc"],"other");}
        for view in ["more","spine"] {
            let text=f.run(&["search","wharfschedule","--mode",mode,"--view",view,"--history","--no-stale","-k","1"]);
            assert!(!text.contains("approved") && !text.contains("harbor.md"),"{text}");
        }
    }
    f.run(&["index","--full"]);
    assert_eq!(f.json(&["search","wharfschedule","--json"])["rows"][0]["chosen"],"declined");
}
