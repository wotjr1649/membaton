//! First-line task controls (0017 P8d2, U122): the exact vocabulary in Korean and English, the operands, and every rejection. Pure.
use membaton::control::{Action, Control, Target, is_pure, parse};
use membaton::hook::HookRequest;

fn c(a: Action, target: Option<Target>, second: Option<Target>, text: Option<&str>) -> Option<Control> {
    Some(Control { action: a, target, second, text: text.map(String::from), work: false })
}
/// The same control of a prompt that also carries actual work.
fn cw(a: Action) -> Option<Control> {
    Some(Control { action: a, target: None, second: None, text: None, work: true })
}
fn t(n: i64) -> Option<Target> {
    Some(Target::Task(n))
}
fn name(s: &str) -> Option<Target> {
    Some(Target::Name(s.into()))
}

#[test]
fn every_documented_form_parses_to_its_typed_action_in_both_languages() {
    use Action::*;
    let table: Vec<(&str, Option<Control>)> = vec![
        ("새 작업", c(New, None, None, None)),
        ("new task", c(New, None, None, None)),
        ("New Task", c(New, None, None, None)),
        ("이어서", c(Resume, None, None, None)),
        ("이전 기억을 읽고 진행", c(Resume, None, None, None)),
        ("continue", c(Resume, None, None, None)),
        ("resume", c(Resume, None, None, None)),
        ("continue task", c(Resume, None, None, None)),
        ("resume task", c(Resume, None, None, None)),
        ("이어서 T3", c(Resume, t(3), None, None)),
        ("continue task t3", c(Resume, t(3), None, None)),
        ("resume T12", c(Resume, t(12), None, None)),
        ("이어서 \"로그인 개선\"", c(Resume, name("로그인 개선"), None, None)),
        ("resume task “Fix login”", c(Resume, name("Fix login"), None, None)),
        ("작업 목록", c(List, None, None, None)),
        ("list tasks", c(List, None, None, None)),
        ("작업 목록 T5 이후", c(List, t(5), None, None)),
        ("list tasks after T5", c(List, t(5), None, None)),
        ("작업 이름 T3 \"새 이름\"", c(Rename, t(3), None, Some("새 이름"))),
        ("rename task \"old\" \"new\"", c(Rename, name("old"), None, Some("new"))),
        ("작업 닫기 T3", c(Close, t(3), None, None)),
        ("close task T3", c(Close, t(3), None, None)),
        ("close task \"Fix login\"", c(Close, name("Fix login"), None, None)),
        ("작업 분리 T3", c(Split, t(3), None, None)),
        ("split task T3", c(Split, t(3), None, None)),
        ("작업 묶기 T3 T5", c(Group, t(3), t(5), None)),
        ("group tasks T3 \"b\"", c(Group, t(3), name("b"), None)),
        ("작업 묶기 해제 T3", c(Ungroup, t(3), None, None)),
        ("ungroup task T3", c(Ungroup, t(3), None, None)),
        ("이전 세션을 분석해", c(Analyze, None, None, None)),
        ("이전 세션을 분석해 T3", c(Analyze, t(3), None, None)),
        ("analyze previous session", c(Analyze, None, None, None)),
        ("analyze previous session T3", c(Analyze, t(3), None, None)),
        ("작업 이력 T3", c(Timeline, t(3), None, None)),
        ("task timeline T3", c(Timeline, t(3), None, None)),
        ("task timeline \"Fix login\"", c(Timeline, name("Fix login"), None, None)),
        ("작업 이력 T3 57 이후", c(Timeline, t(3), t(57), None)),
        ("task timeline T3 after 57", c(Timeline, t(3), t(57), None)),
        ("작업 이력 T3 #57", c(Detail, t(3), t(57), None)),
        ("task timeline T3 #57", c(Detail, t(3), t(57), None)),
        ("task timeline \"Fix login\" #57", c(Detail, name("Fix login"), t(57), None)),
    ];
    for (text, want) in table {
        assert_eq!(parse(text), want, "{text:?}");
    }
}

#[test]
fn a_clear_previous_session_request_is_pure_alone_and_carries_work_only_after_a_bounded_connector() {
    use Action::{Analyze, Resume};
    // the whole line is the request
    for text in [
        "이전 기억을 읽고 진행", "이전 기억을 읽고 진행해줘", "이어서 작업해줘", "이어서 작업해줘.", "이어서 진행해줘", "이어서 진행해 줘", "이어서 진행하라",
        "이전 세션의 작업을 이어서 해줘", "Continue the previous session", "Please continue the work from the previous session.", "resume the previous work!",
    ] {
        assert_eq!(parse(text), c(Resume, None, None, None), "{text:?}");
    }
    for text in [
        "이전 세션을 분석해줘", "이전 세션을 분석해 줘", "이전 세션을 분석만 해", "이전 세션을 분석만 해줘", "이전 세션을 분석하라", "analyze the previous session", "analyse previous session",
    ] {
        assert_eq!(parse(text), c(Analyze, None, None, None), "{text:?}");
    }
    // trailing work: after a mark, a connector or a finished ending; the control is the same and `work` tells it apart
    for text in [
        "Continue the work from the previous session and finish it.",
        "continue the previous session, then run the tests",
        "Resume the work from the previous session: fix the failing test",
        "pick up the work from the previous session and finish it",
        "이전 기억을 읽고 진행하고 테스트를 고쳐줘",
        "이어서 진행해주세요, 테스트까지",
        "이어서 작업해줘 테스트도 돌려줘",
        "이어서 작업해줘\n그리고 테스트도",
    ] {
        assert_eq!(parse(text), cw(Resume), "{text:?}");
    }
    assert_eq!(parse("Analyze the previous session and list the open bugs"), cw(Analyze));
    // a space and then anything else, a negation, a quotation, a description, an unfinished operand: not a request, so no body is exposed
    for text in [
        "continue the previous session is an example", "continue the previous sessions list", "continue the work from the previous session's bug in parser",
        "Don't continue the work from the previous session", "so continue the work from the previous session", "continued from the previous session",
        "continue the refactor of the previous module", "continue the previous session  T3", "analyze previous session  T3 T4", "analyze previous session T3 T4",
        "analyze the previous session T3 \"x", "이어서  T3", "이어서 T3 T4", "이전 작업을 이어서 하지 마", "이전 작업을 이어서 마무리해줘", "이전 기억을 읽고 진행중인 항목",
        "이어서 작업해달라는 표현", "이어서 작업해 달라는 표현", "이어서 작업하지 마", "이어서 진행하지 마", "이전 기억을 읽고 진행하지 마", "이전 기억을 읽고 진행해달라는 표현",
        "이전 세션을 분석하지 마", "이전 세션을 분석해달라는 표현", "이전 세션을 분석해 T3 T4", "\"이어서 작업해줘\"", "> 이어서 작업해줘", "- 이전 세션을 분석해줘",
        "'Continue the work from the previous session'", "analyze the previous sessions", "analyze the previous session's logs", "never analyze the previous session",
        "이어서 작업", "이전 세션을 분석",
    ] {
        assert_eq!(parse(text), None, "{text:?}");
    }
}

#[test]
fn only_the_first_physical_line_counts_after_trimming_lf_or_crlf() {
    use Action::*;
    assert_eq!(parse("  새 작업  "), c(New, None, None, None));
    let work = |mut x: Option<Control>| {
        x.as_mut().unwrap().work = true;
        x
    };
    assert_eq!(parse("\t작업 닫기 T3\t\r\nand explain why"), work(c(Close, t(3), None, None)));
    assert_eq!(parse("이어서\nfix CANARYTASK"), work(c(Resume, None, None, None)));
    for text in ["do it first\n새 작업", "\n새 작업", "\r\n새 작업", ""] {
        assert_eq!(parse(text), None, "{text:?}");
    }
}

#[test]
fn a_sentence_a_quotation_a_negation_a_prefix_or_a_bad_operand_is_never_a_control() {
    for text in [
        "continue the refactor", "resume the migration", "continue working on it", "new tasks", "new task please",
        "새 작업은 하지 마", "not a new task", "no, 새 작업", "> 새 작업", "- 이어서", "* new task", "\"이어서\"", "'continue'", "`new task`",
        "close task", "close task 3", "close task T3 T4", "close the task T3", "작업 닫기", "작업 닫기 T0", "작업 닫기 T-1",
        "작업 닫기 T3 그리고", "작업 닫기 \"\"", "작업 닫기 \"unterminated", "group tasks T3", "group tasks T3 T3", "group tasks \"a\" \"a\"",
        "ungroup task", "split task", "작업 분리", "rename task T3", "rename task T3 new name", "작업 이름 T3 \"\"", "작업 이름 T3 \"  \"",
        "list tasks after", "list tasks after T0", "memory off", "이번에는 기억 없이", "analyze", "analyze previous session T3 T4",
    ] {
        assert_eq!(parse(text), None, "{text:?}");
    }
    let long = "가".repeat(121);
    assert_eq!(parse(&format!("작업 이름 T3 \"{long}\"")), None, "an over-long name is refused, never cut");
    assert_eq!(parse(&format!("작업 닫기 \"{long}\"")), None);
    assert!(parse(&format!("작업 이름 T3 \"{}\"", "가".repeat(120))).is_some());
}

#[test]
fn pure_means_the_first_physical_line_is_the_whole_control_and_nothing_else_follows() {
    use membaton::control::is_pure;
    for text in ["새 작업", "  작업 닫기 T3  ", "이어서 작업해줘", "이전 세션을 분석해줘.", "analyze the previous session", "이어서\r\n", "새 작업\n\n  \n"] {
        assert!(is_pure(text), "{text:?}");
    }
    for text in [
        "새 작업\nfix CANARYTASK", "이어서 진행해줘, 테스트까지", "Continue the work from the previous session and finish it.", "analyze the previous session and list bugs",
        "작업 닫기 T3\n그리고 설명해줘", "그냥 문장", "",
        // a leading blank line makes the first physical line empty: no control, and never a pure one by trimming the whole prompt
        "\n새 작업", "\r\n작업 닫기 T3", "  \n새 작업",
    ] {
        assert!(!is_pure(text), "{text:?}");
    }
}

#[test]
fn a_task_number_is_any_positive_stored_identifier_and_never_overflows() {
    assert_eq!(parse("이어서 T999999999"), c(Action::Resume, t(999_999_999), None, None));
    assert_eq!(parse("이어서 T1234567890123"), c(Action::Resume, t(1_234_567_890_123), None, None));
    assert_eq!(parse("이어서 T9223372036854775807"), c(Action::Resume, t(i64::MAX), None, None));
    for text in ["이어서 T9223372036854775808", "이어서 T99999999999999999999", "작업 닫기 T00000000001", "작업 닫기 T01", "작업 닫기 T0", "작업 닫기 T-1"] {
        assert_eq!(parse(text), None, "{text:?}");
    }
}

#[test]
fn a_long_line_is_refused_at_once_and_a_third_operand_is_never_collected() {
    let long = format!("작업 묶기 T1 T2 {}", "T3 ".repeat(5000));
    assert_eq!(parse(&long), None);
    assert_eq!(parse(&format!("이어서 {}", "x".repeat(100_000))), None);
    assert_eq!(parse(&format!("Continue the previous session, {}", "word ".repeat(50_000))), cw(Action::Resume));
}

#[test]
fn the_wire_carries_the_typed_control_only_and_an_absent_one_changes_nothing() {
    let ctl = parse("작업 이름 T3 \"새 이름\"\nSECRETCANARY later line");
    let body = serde_json::to_string(&HookRequest { ctl, ..Default::default() }).unwrap();
    assert!(body.contains("\"ctl\"") && body.contains("rename") && !body.contains("SECRETCANARY") && !body.contains("작업 이름"), "{body}");
    assert!(!serde_json::to_string(&HookRequest::default()).unwrap().contains("ctl"), "the field is additive");
    let back: HookRequest = serde_json::from_str(&body).unwrap();
    assert_eq!(back.ctl, parse("작업 이름 T3 \"새 이름\"\nSECRETCANARY later line"));
    assert!(body.contains("\"work\":true") && back.ctl.is_some_and(|c| c.work), "the wire says there is work, never what it is");
}

#[test]
fn the_summary_input_leaves_out_a_control_alone_and_the_answer_to_an_administrative_one_and_flags_a_switch_after_work() {
    use membaton::control::Flow;
    // a pure control and what answers a list or an analysis are no work; the answer to a plain resume or new task is
    let mut f = Flow::default();
    assert!(!f.keep("User: 작업 목록") && !f.keep("Assistant: Open tasks: T1, T2") && !f.keep("Tool: read a file"));
    assert!(f.keep("User: fix the parser") && f.keep("Assistant: done"));
    assert!(!f.mixed);
    let mut f = Flow::default();
    assert!(!f.keep("User: 새 작업") && f.keep("Assistant: starting") && f.keep("User: add a test") && !f.mixed);
    // a resume or new task with real work after it stays, its answer too; an analysis is read-only whatever words follow it: neither its
    // prompt nor its answer is work, and the next plain prompt is
    let mut f = Flow::default();
    assert!(f.keep("User: 이어서 작업해줘, then list the bugs") && f.keep("Assistant: the bugs are") && !f.mixed);
    for analysis in ["User: 이전 세션을 분석해줘, then list the bugs", "User: Analyze the previous session and list the open bugs", "User: analyze previous session\nand be brief"] {
        let mut f = Flow::default();
        assert!(!f.keep(analysis) && !f.keep("Assistant: the stored state says") && !f.keep("Tool: read a stored task"), "{analysis}");
        assert!(f.keep("User: now fix the parser") && f.keep("Assistant: fixed") && !f.mixed, "{analysis}");
    }
    // a switch after work: the range spans two pieces of work
    let mut f = Flow::default();
    assert!(f.keep("User: fix the parser") && f.keep("Assistant: fixed"));
    assert!(!f.keep("User: 새 작업") && f.mixed);
    // a switch first, or after only controls, is not mixed; an administrative control after work is not a switch
    let mut f = Flow::default();
    assert!(!f.keep("User: 이어서") && !f.keep("User: new task") && !f.mixed);
    let mut f = Flow::default();
    assert!(f.keep("User: fix the parser") && !f.keep("User: 작업 닫기 T3") && !f.mixed);
    // a polite pure request ends in no work
    let mut f = Flow::default();
    assert!(!f.keep("User: Continue the work from the previous session, please.") && f.keep("Assistant: resumed"));
}

#[test]
fn a_polite_ending_after_a_clear_request_is_no_work() {
    assert!(is_pure("Continue the work from the previous session, please."));
    assert!(is_pure("이어서 작업해줘, please"));
    assert!(!is_pure("Continue the work from the previous session, please fix the parser."));
}


#[test]
fn a_later_text_block_follows_its_message_and_is_neither_a_control_nor_the_end_of_a_quiet_stretch() {
    use membaton::control::Flow;
    // an analysis message: every later block is part of it, and what answers it stays out until a real new message
    let mut f = Flow::default();
    assert!(!f.keep("User: analyze previous session") && !f.keep_more() && !f.keep_more());
    assert!(!f.keep("Assistant: the stored state says") && f.keep("User: fix the parser") && f.keep("Assistant: fixed"));
    // an ordinary message: a later block that reads as a control starts nothing and quiets nothing
    let mut f = Flow::default();
    assert!(f.keep("User: fix the parser tests") && f.keep_more() && f.keep("Assistant: fixed") && !f.mixed);
}


#[test]
fn the_first_text_of_a_message_with_later_text_blocks_is_a_control_with_work_unless_it_is_an_analysis() {
    use membaton::control::Flow;
    let mut f = Flow::default();
    assert!(f.keep_with("User: list tasks", true) && f.keep_more() && f.keep("Assistant: fixed"));
    // without later text it is a control alone and its answer is no work; an analysis stays read-only whatever follows
    let mut f = Flow::default();
    assert!(!f.keep_with("User: list tasks", false) && !f.keep("Assistant: Open tasks: T1"));
    let mut f = Flow::default();
    assert!(!f.keep_with("User: analyze previous session", true) && !f.keep_more() && !f.keep("Assistant: the stored state says"));
    // a switch with later work is a switch after work only once work came before it
    let mut f = Flow::default();
    assert!(f.keep("User: fix the parser") && f.keep_with("User: new task", true) && f.mixed);
}

/// The heads of a clear request, polite or plain, in both languages, for an analysis and for a resume.
const ANALYSIS_HEADS: [&str; 12] = [
    "이전 세션을 분석해줘", "이전 세션을 분석해 줘", "이전 세션을 분석해주세요", "이전 세션을 분석하세요", "이전 세션을 분석해라", "이전 세션을 분석하라", "이전 세션을 분석만 해줘",
    "analyze the previous session", "Analyze the previous session", "analyse previous session", "please analyze the previous session", "analyze the last session",
];
const RESUME_HEADS: [&str; 6] = ["이어서 작업해줘", "이전 작업을 이어서 해줘", "이전 세션을 이어서 해주세요", "continue the previous session", "please resume the previous session", "resume the last session"];

#[test]
fn a_target_after_a_mark_or_a_connector_is_never_dropped_for_a_default_and_real_work_stays_work() {
    // an analysis may name its one target after exactly one comma or colon, with optional white space around the mark (U128)
    let accepted: [(&str, Option<Target>); 12] = [
        (", T4", t(4)), (": T4", t(4)), (",T4", t(4)), (":T4", t(4)), (" , T4", t(4)), (" : T4", t(4)), (",  T4", t(4)), (", t4", t(4)),
        (", \"api\"", name("api")), (": \"build\"", name("build")), (": “api”", name("api")), (" : \"api\"", name("api")),
    ];
    for head in ANALYSIS_HEADS {
        for (tail, want) in &accepted {
            assert_eq!(parse(&format!("{head}{tail}")), c(Action::Analyze, want.clone(), None, None), "{head}{tail}");
        }
    }
    // the Korean forms that end in the bare "해" take it too; the connector "하고" keeps only its direct form
    assert_eq!(parse("이전 세션을 분석해, T4"), c(Action::Analyze, t(4), None, None));
    assert_eq!(parse("이전 세션을 분석해 , \"api\""), c(Action::Analyze, name("api"), None, None));
    assert_eq!(parse("이전 세션을 분석만 해: T4"), c(Action::Analyze, t(4), None, None));
    // what follows names a task in any other form (another or a repeated mark, a malformed or doubled operand, text after it, a connector): no control at all
    let refused = [
        ". T4", "! T4", "? T4", "; T4", ".\tT4", ",,T4", ", ,T4", ",:T4", ":,T4", "::T4", ", : T4", ", T-1", ", T+4", ", T 4", ", t 4", ": T  4", ", T-4", ", T +4", ", T+ 4", ", T -4", ", T- 4", ", T + 4", ": t - 4", ",T +4", ", T", ", T0", ", T04", ", T4x", ": T4 T5", ", T4 T4", ", T4, T5", ", T4 and T5",
        ", T4 \"api\"", ", T4 fix the parser", ", T4.", ", T4,", ", T4 .", ", \"api\".", ", \"\"", ", \"  \"", ", \"unterminated", ", \"a\" \"b\"", ", \"a“b\"", ": “api", ": T",
        " and T4", " then T4", ", and T4", ": and T4", ", then \"api\"", " and then T4", " 그리고 T4", ", 그리고 T4", " 그리고 \"api\"",
    ];
    for head in ANALYSIS_HEADS.iter().chain(RESUME_HEADS.iter()) {
        for tail in refused {
            assert_eq!(parse(&format!("{head}{tail}")), None, "{head}{tail}");
        }
    }
    // a resume never takes a target after a mark (no new syntax), with or without the mark
    for head in RESUME_HEADS {
        for tail in [", T4", ": T4", ",T4", " : T4", ", \"api\"", ": “api”", " T4", " \"api\""] {
            assert_eq!(parse(&format!("{head}{tail}")), None, "{head}{tail}");
        }
    }
    for text in ["이어서, T4", "이어서: T4", "continue, T4", "resume: \"api\"", "continue the previous session, T4"] {
        assert_eq!(parse(text), None, "a resume is never read as a default after a named target: {text}");
    }
    // the Korean connector and the bare "해" with a refused tail
    for text in ["이전 세션을 분석하고, T4", "이전 세션을 분석하고 , \"api\"", "이전 세션을 분석해,, T4", "이전 세션을 분석해. T4", "이전 세션을 분석해, T4 T5"] {
        assert_eq!(parse(text), None, "{text}");
    }
    // the direct connector form is an accepted exact form, as before
    assert_eq!(parse("이전 세션을 분석하고 T4"), c(Action::Analyze, t(4), None, None));
    assert_eq!(parse("이전 세션을 분석하고 \"api\""), c(Action::Analyze, name("api"), None, None));
    // true work after a mark or a connector is still work, with no target (nothing a task could be named by)
    let work = [
        ", then fix the parser", ". Fix the parser", ": list the bugs", "! now test it", ", Tab 4", ", tomorrow", ", to the end", " and list the bugs", " then test it", ", and then fix it",
        ", 그리고 테스트해", ", 버그를 고쳐줘", ", Tests first", ", table of contents", ", t is a variable", ", T and more",
    ];
    for head in ANALYSIS_HEADS {
        for tail in work {
            let got = parse(&format!("{head}{tail}")).unwrap_or_else(|| panic!("{head}{tail}"));
            assert_eq!((got.action, got.target, got.work), (Action::Analyze, None, true), "{head}{tail}");
        }
    }
    // a Korean connector after a Korean request goes on with work
    for head in ANALYSIS_HEADS.iter().filter(|h| h.starts_with("이전")) {
        let got = parse(&format!("{head} 그리고 버그를 정리해")).unwrap_or_else(|| panic!("{head}"));
        assert_eq!((got.action, got.target, got.work), (Action::Analyze, None, true), "{head}");
    }
    for head in RESUME_HEADS {
        for tail in work {
            let got = parse(&format!("{head}{tail}")).unwrap_or_else(|| panic!("{head}{tail}"));
            assert_eq!((got.action, got.target, got.work), (Action::Resume, None, true), "{head}{tail}");
        }
    }
    // the pure forms, a closing mark or a polite end, and the exact direct forms are as before
    for head in ANALYSIS_HEADS {
        assert_eq!(parse(head).map(|c| (c.action, c.target, c.work)), Some((Action::Analyze, None, false)), "{head}");
        for end in [".", "!", " please", ", please."] {
            assert_eq!(parse(&format!("{head}{end}")).map(|c| (c.action, c.target, c.work)), Some((Action::Analyze, None, false)), "{head}{end}");
        }
    }
    assert_eq!(parse("이전 세션을 분석해줘 T4"), c(Action::Analyze, t(4), None, None));
    assert_eq!(parse("이전 세션을 분석해줘 \"api\""), c(Action::Analyze, name("api"), None, None));
    assert_eq!(parse("analyze the previous session T4"), None, "no exact English form with a target is accepted");
    assert_eq!(parse("이어서 T4"), c(Action::Resume, t(4), None, None));
    assert_eq!(parse("analyze the previous session\nT4").map(|c| (c.action, c.target, c.work)), Some((Action::Analyze, None, true)), "a later line is the prompt's own work");
}

#[test]
fn a_polite_analysis_followed_by_a_task_is_that_targeted_analysis_and_never_drops_to_a_default() {
    // the advertised Korean example and every polite ending of an analysis: an exact number or a quoted name is the target
    for head in ["이전 세션을 분석해줘", "이전 세션을 분석해 줘", "이전 세션을 분석해주세요", "이전 세션을 분석해 주세요", "이전 세션을 분석하세요", "이전 세션을 분석해라", "이전 세션을 분석하라", "이전 세션을 분석만 해줘", "이전 세션을 분석하고"] {
        assert_eq!(parse(&format!("{head} T4")), c(Action::Analyze, t(4), None, None), "{head}");
        assert_eq!(parse(&format!("{head} \"api\"")), c(Action::Analyze, name("api"), None, None), "{head}");
        assert_eq!(parse(&format!("{head} “api”")), c(Action::Analyze, name("api"), None, None), "{head}");
        // a target that is missing, invalid, doubled or followed by more words is no control at all: no default is ever chosen for it
        for tail in [" T", " T0", " T04", " T-1", " T+4", " T 4", " T +4", " T+ 4", " T - 4", " t", " T4 T5", " T4 T4", " \"a\" \"a\"", " \"\"", " \"unterminated", " T4 fix the parser", " T4,", " \"api\" please",
            "  T4", "   T4", " \t T4", "  \"api\"", "  “api”", "  T", "  T-1"] {
            assert_eq!(parse(&format!("{head}{tail}")), None, "{head}{tail}");
        }
    }
    // true trailing work after a polite request is still work, whatever its first letter and however it is spaced
    for tail in [" then fix the parser", " test it too", " table of contents", "  then fix the parser", " tomorrow", " Tab 4", " to the end"] {
        let got = parse(&format!("이전 세션을 분석해줘{tail}")).unwrap_or_else(|| panic!("{tail:?}"));
        assert_eq!((got.action, got.target, got.work), (Action::Analyze, None, true), "{tail:?}");
    }
    // the exact forms and the accepted phrases are as before
    assert_eq!(parse("이전 세션을 분석해 T4"), c(Action::Analyze, t(4), None, None));
    assert_eq!(parse("이전 세션을 분석해줘"), c(Action::Analyze, None, None, None));
    assert_eq!(parse("이전 세션을 분석해줘, then list the bugs").map(|c| (c.action, c.target, c.work)), Some((Action::Analyze, None, true)));
    assert_eq!(parse("이전 세션을 분석해줘 그리고 버그를 정리해").map(|c| (c.action, c.target, c.work)), Some((Action::Analyze, None, true)));
    assert_eq!(parse("analyze the previous session and list the bugs").map(|c| (c.action, c.work)), Some((Action::Analyze, true)));
    // real independent work on the following lines stays work of the prompt
    let with_work = parse("이전 세션을 분석해줘 T4\nthen fix the parser").unwrap();
    assert_eq!((with_work.action, with_work.target, with_work.work), (Action::Analyze, t(4).unwrap().into(), true));
    // a polite resume followed by a task is no control either (a resume names no target this way), and a plain one is as before
    for head in ["이어서 작업해줘", "이어서 진행해줘", "이전 작업을 이어서 해줘", "이전 세션의 작업을 이어서 해줘", "이어서 작업해 주세요"] {
        assert_eq!(parse(&format!("{head} T4")), None, "{head}");
        assert_eq!(parse(&format!("{head} \"api\"")), None, "{head}");
        assert!(parse(head).is_some(), "{head}");
    }
    assert_eq!(parse("이어서 T4"), c(Action::Resume, t(4), None, None));
}

#[test]
fn a_polite_analysis_followed_by_a_marked_target_keeps_the_prompts_own_work_and_the_resume_boundaries() {
    // the one marked target is the analysis target and later lines stay the prompt's own work
    let got = parse("이전 세션을 분석해줘, T4\nthen fix the parser").unwrap();
    assert_eq!((got.action, got.target, got.work), (Action::Analyze, t(4).unwrap().into(), true));
    let got = parse("analyze the previous session: \"build\"\nthen fix the parser").unwrap();
    assert_eq!((got.action, got.target, got.work), (Action::Analyze, name("build"), true));
    // the target is the whole tail: work after it makes the request no control, and a target never moves a request to another action
    for text in ["이전 세션을 분석해줘, T4 그리고 버그를 정리해", "analyze the previous session: T4 and list the bugs", "analyze the previous session, \"build\" then fix it"] {
        assert_eq!(parse(text), None, "{text}");
    }
    // a quoted or negated sentence around a marked target is no request
    for text in ["\"이전 세션을 분석해줘, T4\"", "> analyze the previous session: T4", "- 이전 세션을 분석해줘, T4", "never analyze the previous session, T4", "이전 세션을 분석하지 마, T4", "이전 세션을 분석해달라는 표현, T4", "so analyze the previous session: T4"] {
        assert_eq!(parse(text), None, "{text}");
    }
    // a marked target is used only by an analysis: the task mutations keep their own exact forms
    for text in ["작업 닫기, T3", "close task: T3", "작업 분리, T3", "list tasks, T3", "새 작업, T3", "new task: T3"] {
        assert_eq!(parse(text), None, "{text}");
    }
}

#[test]
fn the_plural_previous_memories_request_is_the_same_resume_as_its_singular_form_and_never_all_tasks() {
    use Action::Resume;
    // every ending and boundary of the singular Korean and English request holds for the plural one
    for text in [
        "이전 기억들을 읽고 진행", "이전 기억들을 읽고 진행해줘", "이전 기억들을 읽고 진행해 줘", "이전 기억들을 읽고 진행해주세요", "이전 기억들을 읽고 진행하세요", "이전 기억들을 읽고 진행하라",
        "이전 기억들을 읽고 진행해라", "이전 기억들을 읽고 진행해", "이전 기억들을 읽고 진행.", "이전 기억들을 읽고 진행해줘!", "  이전 기억들을 읽고 진행해줘  ",
        "read previous memories and continue", "Read previous memories and continue", "READ PREVIOUS MEMORIES AND CONTINUE.", "please read previous memories and continue", "read previous memories and continue, please.",
    ] {
        assert_eq!(parse(text), c(Resume, None, None, None), "{text:?}");
        assert!(is_pure(text), "{text:?}");
    }
    // trailing work after a mark, a connector or a finished ending; later lines are the prompt's own work
    for text in [
        "이전 기억들을 읽고 진행하고 테스트를 고쳐줘", "이전 기억들을 읽고 진행해줘 테스트도 돌려줘", "이전 기억들을 읽고 진행해줘, 테스트까지", "이전 기억들을 읽고 진행\n그리고 테스트도",
        "read previous memories and continue and finish it.", "read previous memories and continue, then run the tests", "read previous memories and continue: fix the failing test",
    ] {
        assert_eq!(parse(text), cw(Resume), "{text:?}");
        assert!(!is_pure(text), "{text:?}");
    }
    // the singular boundaries: a negation, a quotation, a description, a prefix, a longer word, a different noun
    for text in [
        "이전 기억들을 읽고 진행하지 마", "이전 기억들을 읽고 진행해달라는 표현", "이전 기억들을 읽고 진행 중인 항목", "이전 기억들을 읽고 진행중인 항목", "\"이전 기억들을 읽고 진행해줘\"", "> 이전 기억들을 읽고 진행해줘",
        "- 이전 기억들을 읽고 진행해줘", "'read previous memories and continue'", "so read previous memories and continue", "Don't read previous memories and continue", "never read previous memories and continue",
        "read previous memories and continue is an example", "read previous memories and continued", "read previous memories and continue's list", "read previous memories and continuer",
        "do it first\n이전 기억들을 읽고 진행", "이전 기억들을 읽고", "read previous memories", "read all previous memories and continue", "이전 기억들 모두를 읽고 진행",
    ] {
        assert_eq!(parse(text), None, "{text:?}");
    }
    // the plural names no task: a target after it, with or without a mark, is never dropped for a default, and the wording never widens the request
    for text in [
        "이전 기억들을 읽고 진행 T4", "이전 기억들을 읽고 진행해줘 T4", "이전 기억들을 읽고 진행해줘, T4", "이전 기억들을 읽고 진행해줘: \"api\"", "이전 기억들을 읽고 진행해줘 T4 T5",
        "read previous memories and continue T4", "read previous memories and continue, T4", "read previous memories and continue: T +4", "이전 기억들을 읽고 진행해줘, T+ 4", "read previous memories and continue: \"api\"", "read previous memories and continue and T4",
    ] {
        assert_eq!(parse(text), None, "{text:?}");
    }
    // the singular forms stay as they were
    assert_eq!(parse("이전 기억을 읽고 진행해줘"), c(Resume, None, None, None));
    assert_eq!(parse("read the previous memory and continue"), c(Resume, None, None, None));
    assert_eq!(parse("read previous memory and continue"), c(Resume, None, None, None));
}

#[test]
fn a_timeline_names_exactly_one_task_and_at_most_one_numeric_position() {
    for bad in [
        "task timeline", "작업 이력", "task timeline T3 after", "task timeline T3 after T5", "task timeline T3 T4", "task timeline T3 after 0", "task timeline T3 after 057",
        "task timeline T3 after 5 6", "작업 이력 T3 이후", "작업 이력 T3 T4", "task timeline T3 after -1", "task timelines T3", "the task timeline T3", "task timeline: T3",
        "task timeline T3 #", "task timeline T3 #0", "task timeline T3 #057", "task timeline T3 # 57", "task timeline T3 #57 58", "task timeline T3 #-1", "task timeline T3 #x",
        "task timeline T3 #57 after 5", "task timeline #57", "작업 이력 T3 #057", "작업 이력 T3 #57 이후",
    ] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
}

#[test]
fn a_timeline_control_travels_as_typed_fields_only() {
    let ctl = parse("task timeline T3 after 57").unwrap();
    let wire = serde_json::to_value(&ctl).unwrap();
    assert_eq!(wire, serde_json::json!({"action": "timeline", "target": {"task": 3}, "second": {"task": 57}}));
    assert_eq!(serde_json::from_value::<Control>(wire).unwrap(), ctl);
    assert!(ctl.valid());
    for bad in [Control { second: Some(Target::Name("x".into())), ..ctl.clone() }, Control { target: None, ..ctl.clone() }, Control { text: Some("x".into()), ..ctl.clone() }] {
        assert!(!bad.valid(), "{bad:?}");
    }
}

#[test]
fn a_detail_control_travels_as_its_own_action_and_never_as_a_position() {
    let ctl = parse("task timeline T3 #57").unwrap();
    let wire = serde_json::to_value(&ctl).unwrap();
    assert_eq!(wire, serde_json::json!({"action": "detail", "target": {"task": 3}, "second": {"task": 57}}));
    assert_eq!(serde_json::from_value::<Control>(wire).unwrap(), ctl);
    assert!(ctl.valid() && ctl.action.administrative());
    for bad in [Control { second: None, ..ctl.clone() }, Control { second: Some(Target::Name("x".into())), ..ctl.clone() }, Control { target: None, ..ctl.clone() }, Control { text: Some("x".into()), ..ctl.clone() }] {
        assert!(!bad.valid(), "{bad:?}");
    }
    assert_ne!(ctl, parse("task timeline T3 after 57").unwrap());
}
