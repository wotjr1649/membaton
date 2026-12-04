//! Index tokens and query grammar (spec section 11).

use unicode_normalization::UnicodeNormalization;

const SEP: &str = "zzsep";
/// Trailing particles, longest first so `에서` is tried before `에` and `으로` before `로`.
const PARTICLES: &[&str] = &[
    "에서", "으로", "까지", "부터", "에게", "한테", "처럼", "은", "는", "이", "가", "을", "를", "에", "로",
    "와", "과", "의", "도", "만",
];
const MAX_QUERY_WORDS: usize = 32; // shortcut: later words are ignored, raise if long queries matter

/// NFC, then lowercase. Used for `norm_text` (instr search) and for the instr query.
pub fn normalize(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase().nfc().collect()
}

fn is_hangul(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

enum Seg {
    Word(String),
    /// `attached`: the run directly follows a non-Hangul alphanumeric character (`Redis를`).
    Hangul { chars: Vec<char>, attached: bool },
}

/// Splits one text into Latin-like words (identifier splitting: CamelCase, snake_case, paths,
/// punctuation) and Hangul runs. Words are lowercased.
fn segments(text: &str) -> Vec<Seg> {
    let text: String = text.nfc().collect();
    let cs: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if is_hangul(c) {
            let start = i;
            while i < cs.len() && is_hangul(cs[i]) {
                i += 1;
            }
            let attached = start > 0 && cs[start - 1].is_alphanumeric();
            out.push(Seg::Hangul { chars: cs[start..i].to_vec(), attached });
        } else if c.is_alphanumeric() {
            let start = i;
            while i < cs.len() && cs[i].is_alphanumeric() && !is_hangul(cs[i]) {
                i += 1;
            }
            split_camel(&cs[start..i], &mut out);
        } else {
            i += 1;
        }
    }
    out
}

/// `HTTPServer` -> http, server; `getUser` -> get, user. Digits stay with their word (`v2`).
fn split_camel(run: &[char], out: &mut Vec<Seg>) {
    let mut start = 0;
    for i in 1..run.len() {
        let (p, c) = (run[i - 1], run[i]);
        let next_lower = run.get(i + 1).is_some_and(|n| n.is_lowercase());
        if (p.is_lowercase() && c.is_uppercase()) || (p.is_uppercase() && c.is_uppercase() && next_lower) {
            out.push(Seg::Word(run[start..i].iter().collect::<String>().to_lowercase()));
            start = i;
        }
    }
    out.push(Seg::Word(run[start..].iter().collect::<String>().to_lowercase()));
}

fn bigrams(chars: &[char]) -> Vec<String> {
    if chars.len() == 1 {
        return vec![chars[0].to_string()];
    }
    chars.windows(2).map(|w| w.iter().collect()).collect()
}

/// Space-separated index tokens: syllable bigrams plus `zzsep` per Hangul run, words for the rest.
pub fn index_text(text: &str) -> String {
    let mut toks: Vec<String> = Vec::new();
    for seg in segments(text) {
        match seg {
            Seg::Word(w) => toks.push(w),
            Seg::Hangul { chars, .. } => {
                toks.extend(bigrams(&chars));
                toks.push(SEP.to_string());
            }
        }
    }
    toks.join(" ")
}

/// The original run first, then each form with a trailing particle stripped (at most twice).
/// `min_rest` is the shortest remainder allowed: 2 syllables for a plain eojeol, 0 when the run
/// is attached to Latin text.
fn strip_forms(chars: &[char], min_rest: usize) -> Vec<Vec<char>> {
    let mut forms = vec![chars.to_vec()];
    for _ in 0..2 {
        let cur = forms.last().unwrap();
        let hit = PARTICLES.iter().find_map(|p| {
            let p: Vec<char> = p.chars().collect();
            (cur.len() >= p.len() + min_rest && cur.ends_with(&p)).then(|| cur[..cur.len() - p.len()].to_vec())
        });
        match hit {
            Some(rest) => forms.push(rest),
            None => break,
        }
    }
    forms
}

fn phrase(toks: &[String]) -> String {
    format!("\"{}\"", toks.join(" "))
}

/// One parenthesized group per query unit. Empty when nothing can be searched through FTS5.
fn groups(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in query.split_whitespace().take(MAX_QUERY_WORDS) {
        let mut latin: Vec<String> = Vec::new();
        let flush = |latin: &mut Vec<String>, out: &mut Vec<String>| {
            if !latin.is_empty() {
                out.push(format!("({})", phrase(latin)));
                latin.clear();
            }
        };
        for seg in segments(word) {
            match seg {
                Seg::Word(w) => {
                    if w != SEP {
                        latin.push(w); // a `zzsep` in a query is dropped
                    }
                }
                Seg::Hangul { chars, attached } => {
                    flush(&mut latin, &mut out);
                    let mut forms = strip_forms(&chars, if attached { 0 } else { 2 });
                    if attached && forms.last().is_some_and(|f| f.is_empty()) {
                        continue; // nothing remains: only the Latin part is searched
                    }
                    forms.retain(|f| !f.is_empty());
                    let ph: Vec<String> = forms.iter().map(|f| phrase(&bigrams(f))).collect();
                    out.push(format!("({})", ph.join(" OR ")));
                }
            }
        }
        flush(&mut latin, &mut out);
    }
    out
}

/// The query forms to try: FTS5 expression joined by AND, then by OR (only when it differs).
pub struct Query {
    pub and: String,
    pub or: Option<String>,
}

/// `None` means: use `instr(norm_text, :q)` instead (1-character query, or nothing expressible).
pub fn fts_query(query: &str) -> Option<Query> {
    if normalize(query).trim().chars().count() <= 1 {
        return None;
    }
    let g = groups(query);
    match g.len() {
        0 => None,
        1 => Some(Query { and: g[0].clone(), or: None }),
        _ => Some(Query { and: g.join(" AND "), or: Some(g.join(" OR ")) }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_tokens() {
        assert_eq!(index_text("인증에서 a"), "인증 증에 에서 zzsep a");
        assert_eq!(index_text("가"), "가 zzsep");
        assert_eq!(index_text("HTTPServer snake_case v2"), "http server snake case v2");
        assert_eq!(index_text("src/search/mod.rs"), "src search mod rs");
        assert_eq!(index_text("Redis를"), "redis 를 zzsep");
    }

    #[test]
    fn query_grammar_examples() {
        assert_eq!(fts_query("인증을").unwrap().and, "(\"인증 증을\" OR \"인증\")");
        assert_eq!(fts_query("인증서버").unwrap().and, "(\"인증 증서 서버\")");
        let q = fts_query("Redis를 캐시").unwrap();
        assert_eq!(q.and, "(\"redis\") AND (\"캐시\")");
        assert_eq!(q.or.unwrap(), "(\"redis\") OR (\"캐시\")");
        assert_eq!(
            fts_query("인증에서는").unwrap().and,
            "(\"인증 증에 에서 서는\" OR \"인증 증에 에서\" OR \"인증\")"
        );
        assert_eq!(fts_query("Redis에서는 캐시").unwrap().and, "(\"redis\") AND (\"캐시\")");
        assert_eq!(fts_query("v2에서").unwrap().and, "(\"v2\")");
        // a 1-syllable remainder is not stripped
        assert_eq!(fts_query("결과").unwrap().and, "(\"결과\")");
        assert_eq!(fts_query("HTTPServer zzsep").unwrap().and, "(\"http server\")");
    }

    #[test]
    fn instr_cases() {
        assert!(fts_query("캐").is_none());
        assert!(fts_query("  a ").is_none());
        assert!(fts_query("\"*^").is_none());
    }
}
