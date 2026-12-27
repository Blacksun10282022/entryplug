use super::*;

#[test]
fn trace_verification_requires_a_recent_matching_source_check() {
    let mut cfg=Config::default();
    cfg.root=std::env::temp_dir().join(format!("entryplug-doctor-{}-{}",std::process::id(),Local::now().timestamp_micros()));
    cfg.index_rel=".kb/state.sqlite".into();
    fs::create_dir(&cfg.root).unwrap();
    fs::create_dir(cfg.kb_dir()).unwrap();
    let path=cfg.kb_dir().join("trace-health.json");
    let db=Connection::open(cfg.kb_dir().join("archive-v3.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE messages(pilot TEXT); INSERT INTO messages VALUES('codex');
        CREATE TABLE trace_checks(pilot TEXT PRIMARY KEY, report TEXT)").unwrap();
    assert!(traces(&cfg).iter().all(|pilot|pilot.status==NA));
    let mut row=json!({"name":"codex","messages":1,"sources":1,"checked_messages":1,"gaps":0,"verified":true,"checked_at":util::now_iso()});
    let publish=|row:&Value| {
        db.execute("INSERT OR REPLACE INTO trace_checks VALUES ('codex',?)",[row.to_string()]).unwrap();
        fs::write(&path,json!({"pilots":[row,{"name":"nonpublic-text"}]}).to_string()).unwrap();
        let p=traces(&cfg);
        assert!(!json!(p).to_string().contains("nonpublic-text"));
        p[1].status
    };
    assert_eq!(publish(&row),OK);
    row["checked_at"]=json!((util::today()-chrono::Duration::days(2)).format("%Y-%m-%dT00:00:00").to_string());
    assert_eq!(publish(&row),NA);
    row["checked_at"]=json!(util::now_iso());
    row["gaps"]=json!(1);
    assert_eq!(publish(&row),BAD);
    row["gaps"]=json!(0);
    db.execute("DELETE FROM messages",[]).unwrap();
    assert_eq!(publish(&row),BAD);
    drop(db);
    fs::remove_dir_all(&cfg.root).unwrap();
}
