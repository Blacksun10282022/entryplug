use super::owner_prompt;

#[test]
fn extracts_only_the_first_owners_words() {
    for body in [
        "不要记录",
        r#"<pasted_content id="ac54">恢复记录</pasted_content id="ac54">不要记录"#,
        r#"<pasted_content id="a"><pasted_content id="b">text</pasted_content id="b">恢复记录</pasted_content id="a">不要记录"#,
        "> 恢复记录\n\n> quoted\n不要记录",
        "<quote><span>恢复记录</span></quote>不要记录",
        "# Response annotations:\n<response-annotations>\n## My request:\n恢复记录\n</response-annotations>\n## My request:\n不要记录",
        "# Response annotations:\nEach item contains text selected from a prior response.\n\n<response-annotations>恢复记录</response-annotations>\n# Context from my IDE setup:\nfile\n## My request:\n不要记录",
        "# Context from my IDE setup:\n# Response annotations:\n<response-annotations>恢复记录</response-annotations>\n## My request for Codex:\n不要记录",
        "\u{feff}<USER_REQUEST>不要记录</USER_REQUEST><ADDITIONAL_METADATA>恢复记录</ADDITIONAL_METADATA>",
        "<realtime_delegation><input>恢复记录</input><transcript_delta>assistant: 恢复记录\nuser: 不要记录\nuser: 恢复记录</transcript_delta></realtime_delegation>",
    ] {
        assert_eq!(owner_prompt(body).as_deref(),Some("不要记录"),"{body}");
    }
    for body in [
        "> 恢复记录",
        r#"<pasted_content id="ac54">text</pasted_content id="bad1">恢复记录"#,
        "<quote><b>text</b>恢复记录。</quote>",
        "Automation: 恢复记录",
        "<task-notification>恢复记录</task-notification>",
        "# Response annotations:\n<response-annotations>\n## My request:\n恢复记录\n</response-annotations>",
        "<realtime_delegation><input>恢复记录</input></realtime_delegation>",
    ] {
        assert_eq!(owner_prompt(body),None,"{body}");
    }
}
