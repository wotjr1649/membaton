mod common;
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
