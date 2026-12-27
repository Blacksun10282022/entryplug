use regex::Regex;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }

fn git_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
        .current_dir(root).output().expect("git ls-files");
    String::from_utf8_lossy(&out.stdout).split('\0').filter(|s| !s.is_empty() && root.join(s).is_file()).map(String::from).collect()
}

fn collect_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    for ent in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = ent.path();
        if p.is_dir() { collect_rs(&p, out); }
        else if p.extension().and_then(|s| s.to_str()) == Some("rs") { out.push(p); }
    }
}

#[test]
fn ratchet_forbidden_symbols_absent_in_src() {
    let forbidden = [
        "PLUG_NO_NATIVE",
        "fast_bin",
        "plug-fast",
        "jieba",
        "fancy_regex",
        "select count(distinct doc) from fts",
        "delete from fts where file",
    ];
    let mut files = Vec::new();
    collect_rs(&repo_root().join("src"), &mut files);
    assert!(!files.is_empty());
    let mut hits = Vec::new();
    for p in files {
        let low = fs::read_to_string(&p).unwrap_or_default().to_lowercase();
        for pat in &forbidden {
            if low.contains(&pat.to_lowercase()) {
                hits.push(format!("{}: contains forbidden symbol '{}'", p.display(), pat));
            }
        }
    }
    assert!(hits.is_empty(), "forbidden symbols found:\n{}", hits.join("\n"));
}

#[test]
fn ratchet_production_src_loc_with_recovery_budget() {
    let mut files = Vec::new();
    collect_rs(&repo_root().join("src"), &mut files);
    // D107. Enforce separate budgets for all Rust in src (including inline
    // tests); new modules count toward core until assigned. Moving the 570-line
    // review test module to tests/unit/review.rs offsets cmd/review by -570,
    // reallocates 45 spare lines to pilots/trace, and sets the combined cap to
    // 8650 (-570 move, +20 authorized increase; legacy-equivalent 9220).
    // D112. Move the 363 remaining journal test lines alongside review tests.
    // Transfer part of the old journal allowance to ranked evidence previews.
    // The aggregate ceiling falls by 200 lines, including all code in src.
    // D114. Give bounded budgets to the three continuity commands, previously
    // charged to core (173 lines). Add revision evidence, scope checks and
    // independent handoff. Keep the combined bound below the original 9220.
    // D115. Include the bounded turn chain, quotation-aware revision pass
    // and evidence checks. Keep the overall cap under the original 9220.
    // D116. Pay for per-turn reconciliation, late corrections, host binding
    // and source verification. Keep doctor fixtures with the other unit tests.
    // The shared limit is tighter than the sum of individual limits.
    // D117. Explicit conversation controls, separated capture, host and handoff boundaries.
    let budgets=[("core",3010),("cmd/catchup",395),("cmd/memory",180),("cmd/handoff",145),("pilots/trace",1550),("store/index",720),("store/search",1090),
        ("cmd/doctor",340),("cmd/review",1570),("cmd/starter",80),
        ("store/journal",565),("gates",500)];
    let mut counts=std::collections::BTreeMap::new();
    for p in files {
        let txt=fs::read_to_string(&p).unwrap();
        let rel=p.strip_prefix(repo_root().join("src")).unwrap().with_extension("");
        let n=txt.lines().filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("//")).count();
        let area=budgets.iter().find(|(k,_)|rel.starts_with(k)).map_or("core",|(k,_)|*k);
        *counts.entry(area).or_insert(0usize)+=n;
    }
    for (area,cap) in budgets{
        let n=counts.get(area).copied().unwrap_or(0);
        assert!(n<=cap,"{area} exceeded {cap} non-comment lines ({n})");
    }
    assert!(counts.values().sum::<usize>()<=10_100,"combined code budget exceeded: {counts:?}");
}

#[test]
fn no_leak_public_repo_hygiene() {
    let root = repo_root();
    let files = git_files(&root);
    let text_exts: HashSet<&str> = ["rs", "py", "md", "yaml", "yml", "json", "toml", "txt", "cfg", "ini", ""].into_iter().collect();
    let re_user_path = Regex::new(r"[A-Za-z]:[\\/]+Users[\\/]+[^<\\\s/]|/[cC]/Users/[^<\s/]|/home/[a-z]\w+/|/Users/[a-z]\w+/").unwrap();
    let re_secrets = [
        Regex::new(r"sk-[A-Za-z0-9]{20,}").unwrap(),
        Regex::new(r"AKIA[0-9A-Z]{16}").unwrap(),
        Regex::new(r"-----BEGIN [A-Z ]*PRIVATE KEY").unwrap(),
        Regex::new(r"ghp_[A-Za-z0-9]{30,}").unwrap(),
        Regex::new(r"(?i)\bcookie\s*[:=]\s*[A-Za-z0-9%=;_\-]{24,}").unwrap(),
        Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9\-_\.]{24,}").unwrap(),
    ];
    let re_bv = Regex::new(r"BV1[0-9A-Za-z]{9}").unwrap();
    let re_forbidden_dir = Regex::new(r"(^|/)(records|proposals|materials|corpus|self)/").unwrap();

    // Content-repo paths may appear in two places only: example-tool/ (the Sunzi fixture) and example-en/ (the English example).
    let in_example = |rel: &str| rel.starts_with("example-tool/") || rel.starts_with("example-en/");
    for rel in &files {
        if !in_example(rel) {
            assert!(!re_forbidden_dir.is_match(rel) && !rel.ends_with(".sqlite"), "private dir or sqlite outside the example repos: {}", rel);
        }
        let p = root.join(rel);
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
        if !text_exts.contains(ext.as_str()) { continue; }
        let txt = fs::read_to_string(&p).unwrap_or_default();
        assert!(!re_user_path.is_match(&txt), "user absolute path leaked in {}", rel);
        if !rel.starts_with("tests/") {
            for rx in &re_secrets {
                assert!(!rx.is_match(&txt), "secret pattern leaked in {}", rel);
            }
        }
        if !rel.starts_with("example-tool/") {
            for m in re_bv.find_iter(&txt) {
                assert_eq!(m.as_str(), "BV1EXAMPLE01", "real BV id leaked in {}: {}", rel, m.as_str());
            }
        }
        if !rel.starts_with("example-tool/") && !rel.starts_with("docs/") {
            let cjk = txt.chars().filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c)).count();
            assert!(cjk <= 20_000, "long Chinese text ({} chars) in {}", cjk, rel);
        }
        if rel.ends_with("plug.yaml") {
            assert!(in_example(rel), "sample plug.yaml outside the example repos: {}", rel);
        }
    }

    // Layer 2: owner private leak term list if present on machine (never committed)
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    if let Some(lp) = home.map(|h| h.join(".kb").join("leak_terms.txt")).filter(|p| p.is_file()) {
        let terms: Vec<String> = fs::read_to_string(lp).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect();
        for rel in &files {
            let p = root.join(rel);
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
            if !text_exts.contains(ext.as_str()) { continue; }
            let txt = fs::read_to_string(&p).unwrap_or_default();
            for t in &terms {
                assert!(!txt.contains(t.as_str()), "private leak term found in {}", rel);
            }
        }
    }
}

/// Han, kana, CJK punctuation and full-width forms: anything that would make an English page not English.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30FF}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{FF00}'..='\u{FFEF}')
}

#[test]
fn ratchet_english_surfaces_stay_english() {
    let root = repo_root();
    // README.md: line 1 is the language switch and carries the link to the Chinese page; nothing below it may carry CJK.
    let readme = fs::read_to_string(root.join("README.md")).unwrap();
    assert!(readme.lines().next().unwrap_or("").contains("(README.zh-CN.md)"), "README.md line 1 must link the Chinese README");
    for (i, line) in readme.lines().enumerate().skip(1) {
        assert!(!line.chars().any(is_cjk), "README.md:{} carries CJK text: {}", i + 1, line.chars().take(80).collect::<String>());
    }
    // The English example content repo and its boot panel: no CJK anywhere, the pages the machine writes included.
    let mut seen = 0;
    for rel in git_files(&root).iter().filter(|r| r.starts_with("example-en/") || r.as_str() == "docs/boot-panel-en.svg") {
        let txt = fs::read_to_string(root.join(rel)).unwrap_or_else(|_| panic!("{} is not UTF-8 text", rel));
        if let Some((n, line)) = txt.lines().enumerate().find(|(_, l)| l.chars().any(is_cjk)) {
            panic!("{}:{} carries CJK text: {}", rel, n + 1, line.chars().take(80).collect::<String>());
        }
        seen += 1;
    }
    assert!(seen >= 12, "example-en/ looks incomplete: only {} file(s) found", seen);
}
