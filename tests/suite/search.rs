use crate::common;
use common::*;
use membaton::db;
use membaton::search::{Params, search};
use rusqlite::Connection;

struct Fixture {
    conn: Connection, // declared before the directory so the database closes first
    _dir: TempDir,
    n: i64,
}

impl Fixture {
    fn new(docs: &[&str]) -> Fixture {
        let dir = TempDir::new("search");
        let conn = db::open(&dir.path().join("m.db")).unwrap();
        let mut f = Fixture { conn, _dir: dir, n: 0 };
        for d in docs {
            f.add("p", d, i64::MAX);
        }
        f
    }
    fn add(&mut self, project: &str, text: &str, expires: i64) -> i64 {
        self.n += 1;
        insert_decision(&self.conn, project, self.n, &format!("k{}", self.n), text, "", expires)
    }
    fn find(&self, q: &str) -> Vec<String> {
        let p = Params { project_id: "p", now_ms: 1000, limit: 10 };
        search(&self.conn, q, &p).unwrap().into_iter().map(|h| h.title).collect()
    }
}

#[test]
fn particle_stripped_query_finds_the_stem() {
    let f = Fixture::new(&["인증에서 토큰 검증", "서버 설정"]);
    assert_eq!(f.find("인증을"), ["인증에서 토큰 검증"]);
}

#[test]
fn compound_word_does_not_match_reordered_words() {
    let f = Fixture::new(&["서버 인증서 갱신", "인증서버 배포"]);
    assert_eq!(f.find("인증서버"), ["인증서버 배포"]);
}

#[test]
fn two_syllable_words_ending_in_a_particle_shape_find_their_own_document() {
    let words = ["결과", "경로", "추가", "속도", "회의", "평가"];
    let docs: Vec<String> = words.iter().map(|w| format!("{w} 메모")).collect();
    let f = Fixture::new(&docs.iter().map(String::as_str).collect::<Vec<_>>());
    for (w, d) in words.iter().zip(&docs) {
        assert_eq!(f.find(w), std::slice::from_ref(d), "query {w}");
    }
}

#[test]
fn latin_with_attached_particle_and_mixed_queries() {
    let f = Fixture::new(&["Redis 캐시 설정", "Postgres 백업"]);
    assert_eq!(f.find("Redis를 캐시"), ["Redis 캐시 설정"]);
    assert_eq!(f.find("Redis에서는 캐시"), ["Redis 캐시 설정"]);
    assert_eq!(f.find("redis"), ["Redis 캐시 설정"]);
}

#[test]
fn particle_chain_is_stripped_twice() {
    let f = Fixture::new(&["인증 정책"]);
    assert_eq!(f.find("인증에서는"), ["인증 정책"]);
}

#[test]
fn phrase_does_not_cross_an_eojeol_boundary() {
    let f = Fixture::new(&["가나 나다"]);
    assert!(f.find("가나다").is_empty());
    let g = Fixture::new(&["가나다"]);
    assert_eq!(g.find("가나다"), ["가나다"]);
}

#[test]
fn identifiers_are_split() {
    let f = Fixture::new(&["HTTPServer timeout", "parse_json_body failed", "see src/search/mod.rs"]);
    assert_eq!(f.find("http server"), ["HTTPServer timeout"]);
    assert_eq!(f.find("parseJsonBody"), ["parse_json_body failed"]);
    assert_eq!(f.find("search/mod.rs"), ["see src/search/mod.rs"]);
}

#[test]
fn single_syllable_query_uses_instr() {
    let f = Fixture::new(&["캐시 설정", "서버 배포"]);
    // FTS5 holds only the bigram 캐시, so a hit on 캐 can only come from instr
    assert_eq!(f.find("캐"), ["캐시 설정"]);
    assert_eq!(f.find("배"), ["서버 배포"]);
}

#[test]
fn inexpressible_query_uses_instr() {
    let f = Fixture::new(&["say \"hi\" * now", "plain"]);
    assert_eq!(f.find("\"hi\" *"), ["say \"hi\" * now"]);
    assert_eq!(f.find("\""), ["say \"hi\" * now"]);
    assert!(f.find("   ").is_empty());
}

#[test]
fn and_then_or_retry() {
    let f = Fixture::new(&["캐시 설정", "배포 절차"]);
    // AND finds nothing (no document has both); OR finds both
    let mut got = f.find("캐시 배포");
    got.sort();
    assert_eq!(got, ["배포 절차", "캐시 설정"]);
    // AND wins when it matches
    assert_eq!(Fixture::new(&["캐시 배포", "캐시 설정"]).find("캐시 배포"), ["캐시 배포"]);
}

#[test]
fn outer_filters_scope_state_expiry_and_limit() {
    let mut f = Fixture::new(&[]);
    f.add("p", "캐시 live", 5000);
    f.add("p", "캐시 expired", 1000); // expires_ms == now: not live
    f.add("other", "캐시 elsewhere", 5000);
    let gone = f.add("p", "캐시 forgotten", 5000);
    f.conn.execute("UPDATE memory SET state='forgotten' WHERE id=?1", [gone]).unwrap();
    assert_eq!(f.find("캐시"), ["캐시 live"]);
    assert_eq!(f.find("캐"), ["캐시 live"]); // the instr path is filtered too
    for i in 0..5 {
        f.add("p", &format!("캐시 more{i}"), 5000);
    }
    let p = Params { project_id: "p", now_ms: 1000, limit: 3 };
    assert_eq!(search(&f.conn, "캐시", &p).unwrap().len(), 3);
}

#[test]
fn norm_text_is_case_folded_for_instr() {
    let f = Fixture::new(&["Redis"]);
    assert_eq!(f.find("R"), ["Redis"]);
}

// ---- P8f (U124): exact identifiers and corrections rank before the page is cut ----

fn top(f: &Fixture, q: &str, limit: usize) -> Vec<String> {
    let p = Params { project_id: "p", now_ms: 1000, limit };
    search(&f.conn, q, &p).unwrap().into_iter().map(|h| h.title).collect()
}

const LONG: &str = "a long note about the worker pool and its startup where the cache layer is used in many places and more words follow";

#[test]
fn an_exact_identifier_ranks_before_separated_decoys_and_longer_identifiers_even_past_the_page() {
    let target = format!("{LONG} getUser called");
    let longer = format!("{LONG} getUserName called");
    let mut docs: Vec<String> = (0..8).map(|i| format!("get user {i}")).collect();
    docs.push(longer.clone());
    docs.push(target.clone());
    let f = Fixture::new(&docs.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(top(&f, "getUser", 3)[0], target, "the exact identifier is first although eight shorter decoys match the same words");
    assert_ne!(top(&f, "getUser", 3)[1], longer, "a longer identifier is not an exact match");
    // an identifier next to a Korean particle is the same identifier
    assert_eq!(top(&f, "getUser를", 3)[0], target);
    // the word limit and the AND-then-OR order are unchanged: a second word is still required first
    assert_eq!(top(&f, "getUser called", 3), [target.clone(), longer.clone()]);
}

#[test]
fn a_path_or_snake_identifier_is_exact_only_as_a_whole_token() {
    let target = format!("{LONG} see src/search/mod.rs today");
    let longer = format!("{LONG} see src/search/mod.rs.bak today");
    let mut docs: Vec<String> = (0..6).map(|i| format!("src search mod rs {i}")).collect();
    docs.push(longer.clone());
    docs.push(target.clone());
    docs.push(format!("{LONG} parse_json_body failed"));
    docs.push(format!("{LONG} parse_json_body_twice failed"));
    docs.extend((0..6).map(|i| format!("parse json body {i}")));
    let f = Fixture::new(&docs.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!(top(&f, "src/search/mod.rs", 2)[0], target);
    assert_eq!(top(&f, "parse_json_body", 2)[0], format!("{LONG} parse_json_body failed"));
}

#[test]
fn a_current_correction_ranks_before_an_equally_relevant_row() {
    let mut f = Fixture::new(&[]);
    let corrected = f.add("p", "cache policy alpha", i64::MAX);
    f.add("p", "cache policy beta", i64::MAX);
    f.conn.execute("UPDATE memory SET revision = 2 WHERE id = ?1", [corrected]).unwrap();
    assert_eq!(top(&f, "cache policy", 5), ["cache policy alpha", "cache policy beta"]);
}

#[test]
fn query_free_listing_stays_newest_first_and_a_plain_word_keeps_its_text_order() {
    let mut f = Fixture::new(&[]);
    for t in ["redis one", "redis two long long long text here", "redis three"] {
        f.add("p", t, i64::MAX);
    }
    let p = Params { project_id: "p", now_ms: 1000, limit: 10 };
    let all = membaton::search::list(&f.conn, &p, &Default::default()).unwrap();
    assert_eq!(all.iter().map(|h| h.title.as_str()).collect::<Vec<_>>(), ["redis three", "redis two long long long text here", "redis one"]);
    assert_eq!(top(&f, "redis", 10)[2], "redis two long long long text here", "no identifier, task or correction: relevance then the newer row");
}

// ---- U143: query-side variants of whole technology terms and Korean endings ----

#[test]
fn a_korean_or_english_technology_term_reaches_the_other_spelling_and_the_split_and_lowercase_forms() {
    let f = Fixture::new(&["GitHub Actions 설정 메모", "깃허브 권한 설정", "JavaScript 번들 설정", "자바스크립트 린트 설정", "Kubernetes 배포"]);
    let mut got = f.find("깃허브 설정");
    got.sort();
    assert_eq!(got, ["GitHub Actions 설정 메모", "깃허브 권한 설정"]);
    assert_eq!(f.find("github").len(), 2);
    assert_eq!(f.find("Github 권한"), ["깃허브 권한 설정"]);
    assert_eq!(f.find("자바스크립트 설정").len(), 2);
    assert_eq!(f.find("javascript 린트"), ["자바스크립트 린트 설정"]);
    assert_eq!(f.find("쿠버네티스를"), ["Kubernetes 배포"], "a particle is stripped first, then the term is looked up");
    assert_eq!(f.find("Kubernetes에서"), ["Kubernetes 배포"]);
}

#[test]
fn a_one_syllable_alias_a_part_of_an_identifier_a_path_or_a_number_gets_no_variant() {
    let f = Fixture::new(&["깃 사용법", "Git usage notes", "get git hub call", "깃허브 설정", "v2 notes", "src/github/mod.rs 변경"]);
    let git = f.find("Git");
    assert!(git.contains(&"Git usage notes".to_string()) && !git.contains(&"깃 사용법".to_string()), "the one-syllable Korean spelling is not an alias: {git:?}");
    assert_eq!(f.find("깃"), ["깃허브 설정", "깃 사용법"], "a one-character query is the existing instr fallback, newest first");
    assert_eq!(f.find("getGitHub"), ["get git hub call"], "a code identifier is never expanded");
    assert_eq!(f.find("src/github/mod.rs"), ["src/github/mod.rs 변경"], "a path is never expanded");
    assert_eq!(f.find("v2"), ["v2 notes"]);
}

#[test]
fn a_known_ending_is_removed_once_when_two_syllables_remain_and_the_literal_query_stays() {
    let f = Fixture::new(&["배포 완료 메모", "함 메모", "검증했다 기록", "서버 배포했던 기록"]);
    let mut got = f.find("배포했다");
    got.sort();
    assert_eq!(got, ["배포 완료 메모", "서버 배포했던 기록"]);
    assert!(f.find("함했다").is_empty(), "a one-syllable stem is no stem");
    assert_eq!(f.find("검증했다"), ["검증했다 기록"], "the literal word is still searched");
    // AND comes before OR: a second word is still required
    assert_eq!(f.find("배포했다 완료"), ["배포 완료 메모"]);
}

#[test]
fn a_derived_noun_ending_reaches_its_stem_only_beside_another_term_in_the_project_in_either_insertion_order() {
    for order in [[0, 1, 2, 3], [3, 2, 1, 0]] {
        let docs = ["낙찰 공고 확인", "근무 정책 문서", "낙찰자 명단", "PK-2481 공고"];
        let mut f = Fixture::new(&[]);
        order.iter().for_each(|i| {
            f.add("p", docs[*i], i64::MAX);
        });
        f.add("other", "낙찰 공고 비공개", i64::MAX);
        assert_eq!(f.find("낙찰자 공고"), ["낙찰 공고 확인"], "{order:?}: the stem, AND with the second term, this project only");
        assert_eq!(f.find("낙찰자가 공고"), ["낙찰 공고 확인"], "{order:?}: through the stripped particle");
        assert_eq!(f.find("근무일 정책"), ["근무 정책 문서"], "{order:?}");
        assert_eq!(f.find("낙찰자"), ["낙찰자 명단"], "{order:?}: alone, a derived ending is only the literal word");
        assert_eq!(f.find("PK-2481 공고"), ["PK-2481 공고"], "{order:?}: an identifier keeps its exact match");
    }
}

#[test]
fn the_literal_recipient_query_finds_the_long_row_first_in_both_insert_orders() {
    for order in [[0, 1, 2], [2, 1, 0]] {
        // The shorter rows repeat a query term and match only the stem of 수신자.
        let long = format!("수신자 목록 {}", "메모 설정 로그 배포 검증 ".repeat(60));
        let docs = ["수신 목록 목록 목록 목록", "수신 목록 목록 목록", long.as_str()];
        let mut f = Fixture::new(&[]);
        order.iter().for_each(|i| {
            f.add("p", docs[*i], i64::MAX);
        });
        assert_eq!(f.find("수신자 목록")[0], long,  "{order:?}: the literal row first, the stem rows after it");
        assert_eq!(f.find("수신자 목록").len(), 3, "{order:?}: the variant rows are still found");
        // a particle or a symbol is no second term: the derived ending then stays off
        for q in ["수신자 를", "수신자 ?", "수신자 에서"] {
            assert_eq!(f.find(q).len(), 1, "{q}");
        }
    }
}

#[test]
fn variants_never_widen_scope_or_resurrect_rows_and_do_not_depend_on_insertion_order() {
    for order in [[0, 1, 2], [2, 1, 0]] {
        let docs = ["깃허브 설정", "GitHub 설정", "Gitlab 설정"];
        let mut f = Fixture::new(&[]);
        let ids: Vec<i64> = order.iter().map(|i| f.add("p", docs[*i], i64::MAX)).collect();
        f.add("other", "깃허브 설정 비공개", i64::MAX);
        let mut got = f.find("깃허브 설정");
        got.sort();
        assert_eq!(got, ["GitHub 설정", "깃허브 설정"], "{order:?}: another project and the unrelated term are out");
        let korean = ids[order.iter().position(|i| *i == 0).unwrap()];
        f.conn.execute("UPDATE memory SET state = 'forgotten' WHERE id = ?1", [korean]).unwrap();
        assert_eq!(f.find("깃허브 설정"), ["GitHub 설정"], "a forgotten target is gone, the other spelling stays");
    }
}

/// 0044 spec 4: an English word is searched in its other number too.
#[test]
fn an_english_query_word_finds_its_other_grammatical_number() {
    let docs = ["array bounds", "delay budget", "database schema", "release notes", "response body", "cache size", "cookie jar", "file list", "commit hook", "queries run", "boxes stacked", "arrays kept", "userfile map", "status page", "class list", "new feed parser", "http proxy", "https certificate", "len check", "menu order", "test runner", "logs kept", "statuses seen", "shell aliases"];
    let f = Fixture::new(&docs);
    let found = |q: &str| {
        let mut v = f.find(q);
        v.sort();
        v
    };
    for (q, want) in [
        ("arrays", vec!["array bounds", "arrays kept"]),
        ("array", vec!["array bounds", "arrays kept"]),
        ("delays", vec!["delay budget"]),
        ("databases", vec!["database schema"]),
        ("releases", vec!["release notes"]),
        ("responses", vec!["response body"]),
        ("caches", vec!["cache size"]),
        ("cookies", vec!["cookie jar"]),
        ("files?", vec!["file list"]),
        ("(Files)", vec!["file list"]),
        ("commits를", vec!["commit hook"]),
        ("query", vec!["queries run"]),
        ("stacked boxes", vec!["boxes stacked"]),
        ("statuses", vec!["status page", "statuses seen"]),
        ("status", vec!["status page", "statuses seen"]),
        ("classes", vec!["class list"]),
        ("menus", vec!["menu order"]),
        ("alias", vec!["shell aliases"]),
        ("schemas", vec!["database schema"]),
        // four words that look like plurals gain no form
        ("news", vec![]),
        ("lens", vec![]),
        ("http", vec!["http proxy"]),
        ("https", vec!["https certificate"]),
        // a word of fewer than four letters, and one with a path separator
        ("log", vec![]),
        ("tests/", vec![]),
        (r"tests\", vec![]),
    ] {
        assert_eq!(found(q), want, "{q}");
    }
    // not for a short word, a word with a later capital, or a path
    for q in ["map_s", "FILES", "userFiles", "src/files", "jars"] {
        let got = found(q);
        assert!(!got.iter().any(|t| t == "file list" || t == "userfile map"), "{q}: {got:?}");
    }
}
