use regex::Regex;
use std::sync::OnceLock;
fn luhn_ok(digits: &str) -> bool {
    digits.chars().rev().enumerate().try_fold(0u32, |s, (i, c)| {
        let mut n = c.to_digit(10)?; if i % 2 == 1 { n *= 2; if n > 9 { n -= 9; } } Some(s + n)
    }).map(|s| s % 10 == 0).unwrap_or(false)
}

pub fn mask_sensitive(input: &str) -> (String, usize) {
    static RE_KEY: OnceLock<Regex> = OnceLock::new(); static RE_PEM: OnceLock<Regex> = OnceLock::new();
    static RE_PWD: OnceLock<Regex> = OnceLock::new(); static RE_NUM: OnceLock<Regex> = OnceLock::new();
    let mut n = 0;
    let s1 = RE_KEY.get_or_init(|| Regex::new(r"sk-[A-Za-z0-9_\-]{20,}|ghp_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{30,}|AKIA[0-9A-Z]{16}|xox[bap]-[A-Za-z0-9\-]{20,}|eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}(?:\.[A-Za-z0-9_\-]+)?").unwrap()).replace_all(input, |_: &regex::Captures| { n += 1; "〔已遮：密钥〕" }).into_owned();
    let s2 = RE_PEM.get_or_init(|| Regex::new(r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)").unwrap()).replace_all(&s1, |_: &regex::Captures| { n += 1; "〔已遮：私钥〕" }).into_owned();
    let s3 = RE_PWD.get_or_init(|| Regex::new(r#"(?i)((?:password|passwd|pwd|密码)\s*(?:是|为|[:：=])\s*)([^\s"\x27]{4,})"#).unwrap()).replace_all(&s2, |c: &regex::Captures| { n += 1; format!("{}〔已遮：密码〕", &c[1]) }).into_owned();
    static HEADERS: OnceLock<Regex> = OnceLock::new();
    static ASSIGN: OnceLock<Regex> = OnceLock::new();
    static URL: OnceLock<Regex> = OnceLock::new();
    let s3 = HEADERS.get_or_init(|| Regex::new(r#"(?i)((?:\b(?:set-)?cookie\s*[:=]|\bauthorization\s*[:=])\s*)[^\r\n]+|(\b(?:bearer|basic)\s+)[a-z0-9._+/\-=]{5,}"#).unwrap()).replace_all(&s3, |c: &regex::Captures| {
        n += 1; format!("{}〔已遮：密钥〕", c.get(1).or(c.get(2)).unwrap().as_str())
    });
    let s3 = ASSIGN.get_or_init(|| Regex::new(r#"(?i)((?:[a-zA-Z0-9_-]{0,40}(?:api[_-]?key|token|secret|password|passwd|pwd|session[_-]?id|access[_-]?key)|密码|密钥)["']?\s*(?:[:：=]|是|为)\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s&;,"']+)"#).unwrap()).replace_all(&s3, |c: &regex::Captures| {
        if c[0].ends_with("〔已遮：密码〕") || c[0].ends_with("〔已遮：密钥〕") { return c[0].to_string(); }
        n += 1; format!("{}〔已遮：密钥〕", &c[1])
    });
    let s3 = URL.get_or_init(|| Regex::new(r"(?i)([a-z][a-z0-9+.-]*://)[^\s/:@]+:[^@\s]+@").unwrap()).replace_all(&s3, |c: &regex::Captures| {
        n += 1; format!("{}〔已遮：密钥〕@", &c[1])
    });
    let (mut out, mut last, b) = (String::with_capacity(s3.len()), 0, s3.as_bytes());
    for m in RE_NUM.get_or_init(|| Regex::new(r"(?:[0-9]{4}[ \-]?){3}[0-9]{4}(?:[ \-]?[0-9]{1,3})?[Xx]?").unwrap()).find_iter(&s3) {
        let prev_ok = m.start() == 0 || !matches!(b[m.start() - 1], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'/' | b'=' | b'_' | b'-' | b':');
        let next_ok = m.end() == b.len() || !matches!(b[m.end()], b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'/' | b'=' | b'_' | b'-');
        let compact: String = m.as_str().chars().filter(|c| *c != ' ' && *c != '-').collect();
        let body = compact.trim_end_matches(&['X', 'x'][..]);
        let is_id = compact.len() == 18 && body.len() >= 12 && matches!(&body[6..8], "19" | "20") && (&body[8..10] >= "01" && &body[8..10] <= "12") && (&body[10..12] >= "01" && &body[10..12] <= "31");
        out.push_str(&s3[last..m.start()]);
        if prev_ok && next_ok && (is_id || (compact.chars().all(|c| c.is_ascii_digit()) && (16..=19).contains(&compact.len()) && luhn_ok(&compact))) { n += 1; out.push_str("〔已遮：卡号或证件号形状〕"); }
        else { out.push_str(m.as_str()); }
        last = m.end();
    }
    out.push_str(&s3[last..]);
    (out, n)
}

