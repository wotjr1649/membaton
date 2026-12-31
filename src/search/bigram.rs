//! Index tokens and query grammar (spec section 11).

use unicode_normalization::UnicodeNormalization;

const SEP: &str = "zzsep";
/// Trailing particles, longest first so `에서` is tried before `에` and `으로` before `로`.
const PARTICLES: &[&str] = &[
    "에서", "으로", "까지", "부터", "에게", "한테", "처럼", "은", "는", "이", "가", "을", "를", "에", "로",
    "와", "과", "의", "도", "만",
];
const MAX_QUERY_WORDS: usize = 32; // shortcut: later words are ignored, raise if long queries matter

/// Punctuation that a word loses at its ends (0041 spec 5.2).
const PUNCTUATION: &str = ".,;:!?'\"`()[]{}<>*_~…·-–—“”‘’「」『』《》〈〉。、，．！？：；（）";

/// The closing quotes and brackets that a particle may directly follow (0041 spec 5.2).
const CLOSING: &str = "`'\")]}」』》〉”’";

/// The words of a claim (0041 spec 5.2): runs without white space, NFC and lowercase, without punctuation at their ends (a minus sign before a
/// digit stays), and in Hangul without the particle that search strips from a query word.
pub fn words(text: &str) -> Vec<String> {
    normalize(text).split_whitespace().filter_map(word).collect()
}

fn word(run: &str) -> Option<String> {
    let punct = |c: char| PUNCTUATION.contains(c);
    let mut start = run.find(|c| !punct(c))?;
    if run[..start].ends_with('-') && run[start..].starts_with(|c: char| c.is_ascii_digit()) {
        start -= 1;
    }
    let chars: Vec<char> = run[start..].trim_end_matches(punct).chars().collect();
    let hangul = chars.len() - chars.iter().rev().take_while(|c| is_hangul(**c)).count();
    // a particle also follows a closing quote or bracket (`8080`으로, 「설정」을), which then ends the word; after other punctuation (e2e-결과)
    // the run is a stem
    let attached = hangul > 0 && (chars[hangul - 1].is_alphanumeric() || CLOSING.contains(chars[hangul - 1]));
    let mut rest = strip_forms(&chars[hangul..], if attached { 0 } else { 2 }).pop().unwrap_or_default();
    // items only (0041 spec 5.2): 은, 는, 이, 가, 을 and 를 also go from two syllables, so `값이` and `값을` are one word; two words that
    // differ in it alone count as one, which is accepted
    if rest.len() == 2 && "은는이가을를".contains(rest[1]) {
        rest.pop();
    }
    let word: String = chars[..hangul].iter().chain(&rest).collect();
    Some(word.trim_end_matches(punct).to_string())
}

/// Whether two words are one up to its ending: equal, or from four bytes on one the beginning of the other.
pub fn alike(a: &str, b: &str) -> bool {
    a == b || (a.len().min(b.len()) >= 4 && (a.starts_with(b) || b.starts_with(a)))
}

/// Where the numbers of a text stand (0041 spec 5.5): each runs from a digit to the last digit with only digits and `.`, `,`, `:`, `/` or `-`
/// between.
pub fn number_spans(text: &str) -> impl Iterator<Item = (usize, usize)> {
    let part = |c: char| c.is_numeric() || ".,:/-".contains(c);
    let mut from = 0;
    text.split_inclusive(move |c| !part(c)).filter_map(move |piece| {
        let start = from;
        from += piece.len();
        let run = piece.trim_end_matches(|c| !part(c));
        let first = run.find(char::is_numeric)?;
        Some((start + first, start + run.trim_end_matches(|c: char| !c.is_numeric()).len()))
    })
}

pub fn numbers(text: &str) -> impl Iterator<Item = &str> {
    number_spans(text).map(move |(a, b)| &text[a..b])
}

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

/// The groups of one query word: one parenthesized group per Latin run and per Hangul run, empty when nothing can be searched.
fn word_groups(word: &str) -> Vec<String> {
    let mut out = Vec::new();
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
    out
}

/// One parenthesized group per query unit. Empty when nothing can be searched through FTS5. A word that is one unit may also be searched
/// by its `variants`, as alternatives of the same group.
fn groups(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let words: Vec<&str> = query.split_whitespace().take(MAX_QUERY_WORDS).collect();
    for word in &words {
        let mut g = word_groups(word);
        // a short derived ending is trusted only beside another query term (U173)
        let alt = if g.len() == 1 { variants(word, &g, words.iter().any(|w| w != word && is_term(w))) } else { Vec::new() };
        if alt.is_empty() {
            out.append(&mut g);
        } else {
            g.extend(alt);
            out.push(format!("({})", g.join(" OR ")));
        }
    }
    out
}

/// Technology names as Korean and as English, and the Korean endings a verb word may carry. Both only widen a query word (never the index).
const PAIRS: &[(&str, &str)] = &[("안드로이드", "Android"), ("앤트로픽", "Anthropic"), ("애플", "Apple"), ("아파치", "Apache"), ("애저", "Azure"), ("바벨", "Babel"), ("배시", "Bash"), ("브라우저", "Browser"), ("크롬", "Chrome"), ("클로드", "Claude"), ("클라우드", "Cloud"), ("코덱스", "Codex"), ("데비안", "Debian"), ("장고", "Django"), ("도커", "Docker"), ("이클립스", "Eclipse"), ("엘라스틱서치", "Elasticsearch"), ("파이어폭스", "Firefox"), ("깃", "Git"), ("깃허브", "GitHub"), ("깃랩", "GitLab"), ("구글", "Google"), ("그래들", "Gradle"), ("자바", "Java"), ("자바스크립트", "JavaScript"), ("젠킨스", "Jenkins"), ("코틀린", "Kotlin"), ("쿠버네티스", "Kubernetes"), ("리눅스", "Linux"), ("마이크로소프트", "Microsoft"), ("오픈에이아이", "OpenAI"), ("오라클", "Oracle"), ("파워셸", "PowerShell"), ("파이썬", "Python"), ("리액트", "React"), ("레디스", "Redis"), ("루비", "Ruby"), ("러스트", "Rust"), ("슬랙", "Slack"), ("스프링", "Spring"), ("스위프트", "Swift"), ("타입스크립트", "TypeScript"), ("우분투", "Ubuntu"), ("유닉스", "Unix"), ("윈도우", "Windows")];
const ENDINGS: &[&str] = &["하였던", "하였을", "하였음", "하였다", "되었던", "되었을", "되었음", "되었다", "했었던", "하던", "했을", "했던", "했다", "했음", "하는", "하여", "해서", "하고", "한다", "하기", "하면", "하다", "되던", "되는", "되어", "돼서", "되고", "된다", "되기", "되면", "되다", "됐을", "됐던", "됐다", "됐음", "한", "할", "된", "될"];
/// U173: more general Korean grammatical endings, kept apart from the 39 measured ones. No domain word, no one-syllable stem.
const MORE_ENDINGS: &[&str] = &["하였습니다", "되었습니다", "했습니다", "합니다", "됩니다", "입니다", "했는지", "하는지", "되는지", "하려고", "하도록", "하면서", "되어야", "하게", "하지", "해야", "하며", "되며"];
/// Another word a derived ending may lean on: two or more letters or digits, and not a bare particle (a symbol or a particle alone is no term).
fn is_term(w: &str) -> bool {
    let t = w.trim_matches(|c: char| !c.is_alphanumeric());
    t.chars().filter(|c| c.is_alphanumeric()).count() >= 2 && !PARTICLES.contains(&t)
}
/// U173: derived noun endings (one syllable, so ambiguous): used only when the query has another term.
const DERIVED: &[&str] = &["자", "일", "성", "화", "적", "별", "용", "량", "률", "중"];
const MAX_VARIANTS: usize = 2;

/// `form` without its longest ending that leaves two or more syllables (once, never repeated on the stem).
fn stem_of(form: &[char], derived: bool) -> Option<String> {
    let s: String = form.iter().collect();
    let n = form.len();
    ENDINGS
        .iter()
        .chain(MORE_ENDINGS)
        .chain(DERIVED.iter().filter(|_| derived))
        .filter(|e| s.ends_with(**e) && n >= e.chars().count() + 2)
        .max_by_key(|e| e.chars().count())
        .map(|e| s[..s.len() - e.len()].to_string())
}

/// The other spellings of one whole query word (`own` is its groups): the other-language name of a listed technology (and its split and
/// lowercase English forms), another English word in its other grammatical number, or a Hangul word without its longest known ending when two
/// or more syllables remain. Never part of a code
/// identifier, path or number, never a one-syllable alias or stem, and at most `MAX_VARIANTS` groups different from the word's own.
/// The ending is looked for on the word, then on its particle-stripped forms; `multi` lets the derived noun endings count.
fn variants(word: &str, own: &[String], multi: bool) -> Vec<String> {
    let raw: String = word.nfc().collect();
    let cs: Vec<char> = raw.chars().collect();
    let mut alt: Vec<String> = Vec::new();
    let mut add = |x: &str| {
        if alt.len() >= MAX_VARIANTS || x.chars().count() < 2 {
            return;
        }
        let a = word_groups(x);
        if a.len() == 1 && a.as_slice() != own && !alt.contains(&a[0]) {
            alt.push(a[0].clone());
        }
    };
    if cs.iter().copied().all(is_hangul) {
        for f in strip_forms(&cs, 2) {
            let form: String = f.into_iter().collect();
            if form.chars().count() < 2 {
                continue;
            }
            if let Some((_, eng)) = PAIRS.iter().find(|p| p.0 == form) {
                add(eng);
                add(&eng.to_ascii_lowercase());
                break;
            }
        }
        if let Some(stem) = strip_forms(&cs, 2).iter().find_map(|f| stem_of(f, multi)) {
            add(&stem);
        }
    } else if let Some((latin, (ko, eng))) = latin_head(&raw).and_then(|l| Some((l, pair(l)?))) {
        add(ko);
        add(&if latin == *eng { eng.to_ascii_lowercase() } else { eng.to_string() });
    } else if let Some(word) = latin_head(raw.trim_matches(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '/' | '\\'))))
        && word.len() >= 4
        && !NO_NUMBER.iter().any(|w| word.eq_ignore_ascii_case(w))
        && !word[1..].contains(|c: char| c.is_ascii_uppercase())
        && pair(word).is_none()
    {
        other_number(word).iter().for_each(|f| add(f));
    }
    alt
}

/// The Latin letters a word starts with, when nothing but Korean particles follows them (`Redis를`): a digit, a path mark or an
/// underscore after them is no name.
fn latin_head(word: &str) -> Option<&str> {
    let cut = word.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(word.len());
    let (latin, tail) = word.split_at(cut);
    let particle: Vec<char> = tail.chars().collect();
    (!latin.is_empty() && (tail.is_empty() || (particle.iter().copied().all(is_hangul) && strip_forms(&particle, 0).last().is_some_and(|s| s.is_empty())))).then_some(latin)
}

fn pair(latin: &str) -> Option<&'static (&'static str, &'static str)> {
    PAIRS.iter().find(|p| p.1.eq_ignore_ascii_case(latin))
}

/// Words that look like plurals and are none: they gain no other number.
const NO_NUMBER: [&str; 4] = ["news", "lens", "http", "https"];

/// The other grammatical number of an English word, judged by its ending alone: what may be a plural gives its singulars (two where the
/// spelling does not tell them apart), anything else one plural. A form that is no word finds nothing.
fn other_number(word: &str) -> Vec<String> {
    let w = word.to_ascii_lowercase();
    let sibilant = |s: &str| ["s", "x", "z", "ch", "sh"].iter().any(|e| s.ends_with(e));
    let less = |n: usize| w[..w.len() - n].to_string();
    if w.ends_with("ies") {
        vec![less(1), less(3) + "y"]
    } else if w.strip_suffix("es").is_some_and(sibilant) {
        vec![less(1), less(2)]
    } else if ["us", "is", "as"].iter().any(|e| w.ends_with(e)) {
        // a plural (`menus`, `apis`, `schemas`) or a singular (`status`, `alias`): both
        vec![less(1), w + "es"]
    } else if w.ends_with('s') && !w.ends_with("ss") {
        vec![less(1)]
    } else if w.strip_suffix('y').and_then(|s| s.chars().next_back()).is_some_and(|c| !"aeiou".contains(c)) {
        vec![less(1) + "ies"]
    } else if sibilant(&w) {
        vec![w + "es"]
    } else {
        vec![w + "s"]
    }
}

/// The code identifiers of a query, lowercased: a word (its non-Hangul part, so a Korean particle is left off) that splits into several
/// parts (CamelCase, snake_case, a path or dotted name) or mixes letters with digits. A plain word is not one.
pub fn identifiers(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in query.split_whitespace().take(MAX_QUERY_WORDS) {
        for piece in word.split(is_hangul) {
            let piece = piece.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_'));
            let compound = segments(piece).len() > 1 || (piece.chars().any(|c| c.is_ascii_digit()) && piece.chars().any(char::is_alphabetic));
            let id = normalize(piece);
            if compound && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// U185: the lowercased identifier when the whole trimmed query is one clear code name or path: ASCII alphanumeric components (CamelCase, or joined by
/// `_ - . / \\` with a letter somewhere), then at most a known particle sequence. A U143 technology name (it has query variants), a bare letter-digit
/// label, a plain word, a number, a Hangul word, a sentence or several identifiers is not one.
pub fn single_identifier(query: &str) -> Option<String> {
    let q = query.trim();
    let (id, tail) = q.split_at(q.find(is_hangul).unwrap_or(q.len()));
    let tail: Vec<char> = tail.chars().collect();
    let joined = id.contains(['_', '-', '.', '/', '\\']);
    let parts_ok = id.split(['_', '-', '.', '/', '\\']).all(|c| !c.is_empty() && c.chars().all(|c| c.is_ascii_alphanumeric()));
    let clear = parts_ok && id.chars().any(|c| c.is_ascii_alphabetic()) && (joined || segments(id).len() > 1);
    (clear && tail.iter().copied().all(is_hangul) && strip_forms(&tail, 0).last().is_some_and(|s| s.is_empty()) && variants(q, &word_groups(q), false).is_empty())
        .then(|| normalize(id))
}

fn is_id(c: Option<char>) -> bool {
    c.is_some_and(|c| (c.is_alphanumeric() && !is_hangul(c)) || c == '_')
}

/// Whether an edge character continues the identifier: an identifier character, or a joiner (`.` `/` `\` `-`) with one behind it.
fn continues(edge: Option<char>, beyond: Option<char>) -> bool {
    is_id(edge) || (edge.is_some_and(|c| matches!(c, '.' | '/' | '\\' | '-')) && is_id(beyond))
}

/// The byte span of the first whole-token match of `id` (lowercase) in `text` (a row's `norm_text`): never inside a longer identifier, while a
/// Hangul character beside it (a particle) does not make it longer.
fn first_exact(text: &str, id: &str) -> Option<(usize, usize)> {
    text.match_indices(id)
        .find(|&(i, m)| {
            let (before, after) = (&text[..i], &text[i + m.len()..]);
            !continues(before.chars().next_back(), before.chars().rev().nth(1)) && !continues(after.chars().next(), after.chars().nth(1))
        })
        .map(|(i, m)| (i, i + m.len()))
}

/// How many of `ids` (joined by U+001F, each lowercased) `text` holds as a whole token (`first_exact`). `text` is a row's `norm_text`.
pub fn exact_hits(text: &str, ids: &str) -> i64 {
    ids.split('\u{1f}').filter(|id| !id.is_empty()).filter(|id| first_exact(text, id).is_some()).count() as i64
}

/// The char span `[start, end)` of the first whole-token match of `id` (a normalized single identifier) in the original `text`, for a preview
/// (U186): the match `exact_hits` sees in `normalize(text)`, carried back to the original chars. `None` when there is none, or when the carry is
/// not proven: the normalized original up to the start and to the end must equal the same prefixes of `normalize(text)` (a combining sequence or
/// `İ` before the match breaks that), so the caller keeps its plain preview.
pub fn first_whole(text: &str, id: &str) -> Option<(usize, usize)> {
    let norm = normalize(text);
    let (ns, ne) = first_exact(&norm, id).filter(|_| !id.is_empty())?;
    let (s, e) = (norm[..ns].chars().count(), norm[..ne].chars().count());
    let upto = |k: usize| text.char_indices().nth(k).map_or(text.len(), |(i, _)| i);
    (normalize(&text[..upto(s)]) == norm[..ns] && normalize(&text[..upto(e)]) == norm[..ne]).then_some((s, e))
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
        assert_eq!(q.and, "((\"redis\") OR (\"레디 디스\")) AND (\"캐시\")");
        assert_eq!(q.or.unwrap(), "((\"redis\") OR (\"레디 디스\")) OR (\"캐시\")");
        assert_eq!(
            fts_query("인증에서는").unwrap().and,
            "(\"인증 증에 에서 서는\" OR \"인증 증에 에서\" OR \"인증\")"
        );
        assert_eq!(fts_query("Redis에서는 캐시").unwrap().and, "((\"redis\") OR (\"레디 디스\")) AND (\"캐시\")");
        assert_eq!(fts_query("v2에서").unwrap().and, "(\"v2\")");
        // a 1-syllable remainder is not stripped
        assert_eq!(fts_query("결과").unwrap().and, "(\"결과\")");
        assert_eq!(fts_query("HTTPServer zzsep").unwrap().and, "(\"http server\")");
    }

    #[test]
    fn identifiers_and_their_exact_whole_token_hits() {
        assert_eq!(identifiers("getUser를 redis v2 src/search/mod.rs snake_case plain."), ["getuser", "v2", "src/search/mod.rs", "snake_case"]);
        assert!(identifiers("인증을 redis end.").is_empty());
        let ids = "getuser";
        for (text, n) in [("see getuser here", 1), ("getuser를 호출", 1), ("a.getuser()", 0), ("(getuser)", 1), ("getusername", 0), ("my_getuser", 0), ("getuser.name", 0), ("x/getuser", 0), ("getuser,", 1)] {
            assert_eq!(exact_hits(text, ids), n, "{text}");
        }
        assert_eq!(exact_hits("src/search/mod.rs today, mod.rs and mod.rs.bak", "src/search/mod.rs\u{1f}mod.rs"), 2);
        assert_eq!(exact_hits("src/search/mod.rs.bak", "src/search/mod.rs"), 0);
    }

    #[test]
    fn first_whole_is_the_first_exact_hit_in_chars_and_never_guesses() {
        // the same boundaries as `exact_hits`: a longer name, a prefix, a member access and a cut token are not hits; a particle and case are
        for (text, id, want) in [
            ("see getUser here", "getuser", Some((4, 11))),
            ("getUserName getUser", "getuser", Some((12, 19))),
            ("my_getUser x.getUser getUser를 호출", "getuser", Some((21, 28))),
            ("한글 getUser,", "getuser", Some((3, 10))),
            ("src/a/mod.rs.bak src/a/mod.rs", "src/a/mod.rs", Some((17, 29))),
            ("getUserX", "getuser", None),
            ("", "getuser", None),
            ("get", "getuser", None),
            ("x", "", None),
            // the carry back is not proven: a mark after the name composes with its last letter (no hit at all), a composed or expanded char before it
            ("see getUsere\u{301} x", "getuser", None),
            ("cafe\u{301} getUser", "getuser", None),
            ("İ getUser", "getuser", None),
            ("é getUser", "getuser", Some((2, 9))),
        ] {
            assert_eq!(first_whole(text, id), want, "{text}");
        }
        // positions count chars, not bytes
        assert_eq!(first_whole("가나다 getUser", "getuser"), Some((4, 11)));
        // every hit `exact_hits` counts is found
        for text in ["a getuser b", "getuser", "(getuser)", "getuser를", "x/getuser", "getuser.name"] {
            assert_eq!(first_whole(text, "getuser").is_some(), exact_hits(text, "getuser") > 0, "{text}");
        }
    }

    #[test]
    fn a_single_identifier_is_one_clear_code_name_or_path() {
        for (q, id) in [("getUser", "getuser"), (" getUser를 ", "getuser"), ("getUser에서는", "getuser"), ("HTTPServer", "httpserver"), ("snake_case", "snake_case"), ("get-user", "get-user"), ("src/search/mod.rs", "src/search/mod.rs"), ("src\\a\\b.rs", "src\\a\\b.rs"), ("mod.rs", "mod.rs"), ("v1.2", "v1.2"), ("getUser2", "getuser2")] {
            assert_eq!(single_identifier(q).as_deref(), Some(id), "{q}");
        }
        for q in ["", "v2", "redis", "Redis", "HTTP", "2024", "1.2.3", "2024-12-17", "인증", "인증서버", "getUser.", "getUser,", ".getUser", "a..b", "a_", "get user", "getUser setUser", "getUser 인증", "getUser를 인증", "인증 getUser", "getUser를가나다", "getUser한글x", "한글getUser", "getUser한글x를", "GitHub", "GitHub를", "JavaScript", "TypeScript에서", "PowerShell", "OpenAI", "getÜser"] {
            assert_eq!(single_identifier(q), None, "{q}");
        }
    }

    #[test]
    fn variant_lists_are_the_measured_ones_and_widen_only_whole_words() {
        assert_eq!((PAIRS.len(), ENDINGS.len()), (45, 39));
        let and = |q: &str| fts_query(q).unwrap().and;
        assert_eq!(and("깃허브"), "((\"깃허 허브\") OR (\"git hub\") OR (\"github\"))");
        assert_eq!(and("github"), "((\"github\") OR (\"깃허 허브\") OR (\"git hub\"))");
        assert_eq!(and("배포했다"), "((\"배포 포했 했다\") OR (\"배포\"))");
        // a particle is removed first and the stripped form is looked up; the word's own forms stay first
        assert_eq!(and("쿠버네티스를"), "((\"쿠버 버네 네티 티스 스를\" OR \"쿠버 버네 네티 티스\") OR (\"kubernetes\"))");
        // no one-syllable alias or stem, no part of an identifier, a path or a number
        assert_eq!(and("redis를"), "((\"redis\") OR (\"레디 디스\"))", "a Latin word with only a particle after it is a whole word");
        for plain in ["Git", "함했다", "getGitHub", "src/github/mod.rs", "v2", "깃허브v2", "redis2"] {
            assert!(!and(plain).contains(" OR "), "{plain}: {}", and(plain));
        }
        // the word cap counts words, not variants, and a one-character query is still the instr fallback
        let many = vec!["깃허브"; 40].join(" ");
        assert_eq!(fts_query(&many).unwrap().and.matches(" AND ").count(), MAX_QUERY_WORDS - 1);
        assert!(fts_query("깃").is_none());
    }

    #[test]
    fn derived_and_grammar_endings_widen_whole_hangul_words_once_and_a_derived_one_needs_another_term() {
        assert_eq!((PAIRS.len(), ENDINGS.len(), MORE_ENDINGS.len(), DERIVED.len()), (45, 39, 18, 10));
        let and = |q: &str| fts_query(q).unwrap().and;
        assert_eq!(and("낙찰자 공고"), "((\"낙찰 찰자\") OR (\"낙찰\")) AND (\"공고\")");
        assert_eq!(and("근무일 정책"), "((\"근무 무일\") OR (\"근무\")) AND (\"정책\")");
        // a derived ending alone is ambiguous: only the literal word. The longer grammar endings need no second term
        assert_eq!(and("낙찰자"), "(\"낙찰 찰자\")");
        assert_eq!(and("배포했습니다"), "((\"배포 포했 했습 습니 니다\") OR (\"배포\"))");
        // the particle-stripped form carries the ending too, and the literal forms stay first
        assert_eq!(and("낙찰자가 공고"), "((\"낙찰 찰자 자가\" OR \"낙찰 찰자\") OR (\"낙찰\")) AND (\"공고\")");
        // the ending is removed once: no second round on the stem, no one-syllable stem, nothing inside an identifier, a path or a number
        for plain in ["학자 공고", "자일 공고", "함했습니다 공고", "getUser자 공고", "src/자일/mod.rs 공고", "v2일 공고", "낙찰자 낙찰자", "수신자 를", "수신자 ?", "수신자 에서", "수신자 를,"] {
            assert!(!and(plain).contains(" OR "), "{plain}: {}", and(plain));
        }
        assert_eq!(and("사용자별 공고").matches(" OR ").count(), 1, "one variant, the stem once");
        assert!(!and("공고 정책").contains(" OR "), "an unrelated word stays literal");
    }

    #[test]
    fn instr_cases() {
        assert!(fts_query("캐").is_none());
        assert!(fts_query("  a ").is_none());
        assert!(fts_query("\"*^").is_none());
    }
}
