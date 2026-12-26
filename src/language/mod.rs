//! The memory language rule (0014 spec 7, U87): model-written memory is in English or the user's language, judged by
//! the Unicode Script property of its characters.

use std::collections::HashMap;
use std::sync::OnceLock;

/// The generated table (`scripts/gen_scripts.py`): its first line names the Unicode version.
const DATA: &str = include_str!("scripts.txt");

/// A script outside the allowed ones violates from this many characters in one memory.
pub const MIN_CHARS: usize = 3;

fn table() -> &'static [(u32, u32, &'static str)] {
    static T: OnceLock<Vec<(u32, u32, &'static str)>> = OnceLock::new();
    T.get_or_init(|| {
        DATA.lines()
            .skip(1)
            .filter_map(|l| {
                let (r, s) = l.trim_end().split_once(' ')?;
                let (a, b) = r.split_once("..")?;
                Some((u32::from_str_radix(a, 16).ok()?, u32::from_str_radix(b, 16).ok()?, s))
            })
            .collect()
    })
}

/// The table's Unicode version line.
pub fn unicode_version() -> &'static str {
    DATA.lines().next().unwrap_or("")
}

/// The Script property value of a character; None for Common, Inherited and Unknown, which are not counted.
pub fn script_of(c: char) -> Option<&'static str> {
    let c = c as u32;
    let t = table();
    let i = t.partition_point(|r| r.1 < c);
    t.get(i).filter(|r| r.0 <= c).map(|r| r.2)
}

/// The languages memory may be written in: English and, unless it is English or unknown, the user's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    /// The user's language by its English name; None: English only.
    pub name: Option<String>,
    /// Scripts allowed besides the not-counted ones: Latin and those of the user's language.
    pub allowed: Vec<&'static str>,
}

/// Scripts by language subtag besides Latin (spec 7, Allowed); any other subtag allows Latin only.
const BY_SUBTAG: &[(&[&str], &[&str])] = &[
    (&["ko"], &["Hangul"]),
    (&["ja"], &["Hiragana", "Katakana", "Han"]),
    (&["zh"], &["Han"]),
    (&["ru", "uk", "be", "bg", "mk", "kk", "ky", "mn", "sr"], &["Cyrillic"]),
    (&["el"], &["Greek"]),
    (&["hy"], &["Armenian"]),
    (&["he"], &["Hebrew"]),
    (&["ar", "fa", "ur"], &["Arabic"]),
    (&["hi", "mr", "ne"], &["Devanagari"]),
    (&["th"], &["Thai"]),
];

impl Language {
    pub fn english() -> Language {
        Language { name: None, allowed: vec!["Latin"] }
    }

    /// From a locale name (such as `ko-KR`) and its English language name; None, or English, is English only.
    pub fn of(read: Option<(&str, &str)>) -> Language {
        let Some((locale, name)) = read.filter(|(l, n)| !l.is_empty() && !n.is_empty()) else { return Language::english() };
        let subtag = locale.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
        if subtag == "en" {
            return Language::english();
        }
        let mut allowed = vec!["Latin"];
        if let Some((_, s)) = BY_SUBTAG.iter().find(|(tags, _)| tags.contains(&subtag.as_str()))
            && !(subtag == "sr" && locale.contains("Latn"))
        {
            allowed.extend_from_slice(s);
        }
        Language { name: Some(name.to_string()), allowed }
    }

    /// "English or <language>", or "English".
    pub fn either(&self) -> String {
        self.name.as_ref().map_or("English".into(), |n| format!("English or {n}"))
    }

    /// The scripts outside the allowed ones with at least `MIN_CHARS` characters in `text`, most characters first.
    pub fn violating(&self, text: &str) -> Vec<&'static str> {
        let mut n: HashMap<&'static str, usize> = HashMap::new();
        for s in text.chars().filter_map(script_of).filter(|s| !self.allowed.contains(s)) {
            *n.entry(s).or_default() += 1;
        }
        let mut v: Vec<(&'static str, usize)> = n.into_iter().filter(|e| e.1 >= MIN_CHARS).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        v.into_iter().map(|e| e.0).collect()
    }

    /// The words of `text` in a script of the user's language other than Latin, and all its words (0044 spec 5). A word is a run of letters
    /// that are all of such scripts or all of others; letters joined by `/`, `\`, `.`, `_` or `-` are one, and a letter without a script of
    /// its own goes with the word it stands in.
    pub fn words(&self, text: &str) -> (usize, usize) {
        let own = |c: char| script_of(c).is_some_and(|s| s != "Latin" && self.allowed.contains(&s));
        let (mut theirs, mut all) = (0, 0);
        // the word that goes on: all its letters are the user's, and its last letter is; a joiner waits for the next letter
        let (mut word, mut joined): (Option<(bool, bool)>, bool) = (None, false);
        let mut count = |w: Option<(bool, bool)>| {
            if let Some((every, _)) = w {
                (theirs, all) = (theirs + usize::from(every), all + 1);
            }
        };
        for c in text.chars() {
            if c.is_alphabetic() && script_of(c).is_none() {
                joined = false;
            } else if c.is_alphabetic() {
                let mine = own(c);
                word = match word {
                    Some((every, last)) if joined || last == mine => Some((every && mine, mine)),
                    before => {
                        count(before);
                        Some((mine, mine))
                    }
                };
                joined = false;
            } else if word.is_some() && !joined && matches!(c, '/' | '\\' | '.' | '_' | '-') {
                joined = true;
            } else {
                count(word.take());
                joined = false;
            }
        }
        count(word);
        (theirs, all)
    }

    /// The MCP rejection: no text echoed.
    pub fn rejection(&self, script: &str) -> String {
        format!("write in {}; found {script} letters", self.either())
    }

    /// The note of the summarizer's corrective call.
    pub fn note(&self, script: &str) -> String {
        format!("Your answer used {script} letters; answer again in {}, keeping work and goal as they are, translated where needed.", self.either())
    }

    /// Item 5 of the summarizer instruction.
    pub fn instruction(&self) -> String {
        match &self.name {
            Some(n) => format!("Prose in English or {n}: {n} when the user wrote in it, otherwise English; never another language. Identifiers, paths, commands, error strings and tool names verbatim."),
            None => "Prose in English; identifiers, paths, commands, error strings and tool names verbatim.".into(),
        }
    }
}

/// The locale name that decides: `MEMBATON_TEST_LOCALE` in debug builds (when set), else the system's.
pub fn locale_source(debug: bool, test_locale: Option<String>, system: impl FnOnce() -> Option<String>) -> Option<String> {
    match test_locale.filter(|v| debug && !v.is_empty()) {
        Some(v) => Some(v),
        None => system(),
    }
}

/// The user's language, read at daemon start (a failure is English only).
pub fn user() -> Language {
    let locale = locale_source(cfg!(debug_assertions), std::env::var("MEMBATON_TEST_LOCALE").ok(), system_locale);
    let name = locale.as_deref().and_then(english_name);
    Language::of(locale.as_deref().zip(name.as_deref()))
}

fn wide(buf: &[u16], n: i32) -> Option<String> {
    // the returned length counts the terminating NUL; 0 is a failure
    (n > 1).then(|| String::from_utf16_lossy(&buf[..n as usize - 1]))
}

fn system_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH
    let mut buf = [0u16; 85];
    // SAFETY: a buffer of the length passed.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    wide(&buf, n)
}

fn english_name(locale: &str) -> Option<String> {
    use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SENGLISHLANGUAGENAME};
    let name: Vec<u16> = locale.encode_utf16().chain([0]).collect();
    let mut buf = [0u16; 128];
    // SAFETY: a NUL-terminated name and a buffer of the length passed.
    let n = unsafe { GetLocaleInfoEx(name.as_ptr(), LOCALE_SENGLISHLANGUAGENAME, buf.as_mut_ptr(), buf.len() as i32) };
    wide(&buf, n)
}
