//! The parts of a summarizer input, the estimate of its tokens and what leaves when it is over the limit (0065 spec 2.2 and 3).

/// The estimate of a text's tokens, in hundredths for one character: Hangul, Han and kana, and any other. Fitted on inputs with reported counts
/// so that neither vendor's is estimated more than 5 % under.
const WIDE: usize = 149;
const OTHER: usize = 36;
/// The most of an input, and of the instruction with the schema, in estimated tokens.
pub const INPUT_MAX: usize = 8_000;
pub const FIXED_MAX: usize = 4_000;

/// A text's estimate in hundredths of a token: the weights of two texts add up to that of both together.
pub(super) fn weight(s: &str) -> usize {
    let wide = |c: char| matches!(c, '\u{1100}'..='\u{11FF}' | '\u{3040}'..='\u{30FF}' | '\u{3130}'..='\u{318F}' | '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7A3}');
    s.chars().map(|c| if wide(c) { WIDE } else { OTHER }).sum()
}

pub fn tokens(s: &str) -> usize {
    weight(s).div_ceil(100)
}

/// A part of an input between its tags, each on a line of its own; nothing for an empty one.
pub(super) fn part(name: &str, body: &str) -> String {
    if body.is_empty() { String::new() } else { format!("<{name}>\n{body}\n</{name}>\n") }
}

/// The parts as one text. No line of data begins with a tag: each begins with a label, a marker or white space of MemBaton.
pub(super) fn whole(parts: &[(&str, &str)]) -> String {
    parts.iter().map(|(name, body)| part(name, body)).collect::<String>().trim_end().to_string()
}

/// How much an input shows of each thing that can leave: of the lists the first so many lines, of the turns the pieces that stay.
#[derive(Clone)]
pub(super) struct Kept {
    pub(super) prompts: Vec<bool>,
    pub(super) answers: Vec<bool>,
    pub(super) paths: usize,
    pub(super) commits: usize,
    pub(super) uncommitted: usize,
    pub(super) known: usize,
    pub(super) standing: usize,
}

/// Takes things out, one by one and in the order of 0065 spec 3.2, until `size` is within the limit: the oldest answers but the newest, commit
/// paths, commits, uncommitted paths, known items and standing decisions, each from its end, the newest answer, the oldest prompts but the newest.
pub(super) fn fit(mut k: Kept, size: impl Fn(&Kept) -> usize) -> Kept {
    let newest = |v: &[bool]| v.iter().rposition(|x| *x);
    let over = |k: &Kept| size(k) > INPUT_MAX * 100;
    for i in 0..newest(&k.answers).unwrap_or(0) {
        if !over(&k) {
            return k;
        }
        k.answers[i] = false;
    }
    let lists: [fn(&mut Kept) -> &mut usize; 5] = [|k| &mut k.paths, |k| &mut k.commits, |k| &mut k.uncommitted, |k| &mut k.known, |k| &mut k.standing];
    for list in lists {
        while *list(&mut k) > 0 {
            if !over(&k) {
                return k;
            }
            *list(&mut k) -= 1;
        }
    }
    if let Some(i) = newest(&k.answers).filter(|_| over(&k)) {
        k.answers[i] = false;
    }
    for i in 0..newest(&k.prompts).unwrap_or(0) {
        if !over(&k) {
            return k;
        }
        k.prompts[i] = false;
    }
    k
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hangul_han_and_kana_count_more_than_any_other_character_and_a_part_of_a_token_is_one() {
        for (text, want) in [("", 0), ("a", 1), ("가", 2), ("가나다 abc", 6), ("漢字かな", 6), ("ㄱㅏ각", 5), ("0123456789", 4), ("é—🙂\n", 2)] {
            assert_eq!(tokens(text), want, "{text}");
        }
        assert_eq!((tokens(&"a".repeat(1000)), tokens(&"한".repeat(1000))), (360, 1490));
    }

    #[test]
    fn things_leave_one_by_one_in_the_order_of_the_contract_and_only_as_far_as_needed() {
        // every thing weighs one, so the count to lose says how far the order is gone
        let all = Kept { prompts: vec![true; 3], answers: vec![true, true, false, true], paths: 2, commits: 1, uncommitted: 1, known: 2, standing: 1 };
        let count = |k: &Kept| [&k.prompts, &k.answers].into_iter().flatten().filter(|x| **x).count() + k.paths + k.commits + k.uncommitted + k.known + k.standing;
        let after = |lose: usize| {
            let k = fit(all.clone(), |k| INPUT_MAX * 100 + count(k) - (count(&all) - lose));
            let said = |v: &[bool]| v.iter().map(|x| if *x { 'x' } else { '-' }).collect::<String>();
            format!("{} {} {} {} {} {} {}", said(&k.answers), k.paths, k.commits, k.uncommitted, k.known, k.standing, said(&k.prompts))
        };
        let want = [
            "xx-x 2 1 1 2 1 xxx",
            "-x-x 2 1 1 2 1 xxx",
            "---x 2 1 1 2 1 xxx",
            "---x 1 1 1 2 1 xxx",
            "---x 0 1 1 2 1 xxx",
            "---x 0 0 1 2 1 xxx",
            "---x 0 0 0 2 1 xxx",
            "---x 0 0 0 1 1 xxx",
            "---x 0 0 0 0 1 xxx",
            "---x 0 0 0 0 0 xxx",
            "---- 0 0 0 0 0 xxx",
            "---- 0 0 0 0 0 -xx",
            "---- 0 0 0 0 0 --x",
        ];
        for (lose, want) in want.into_iter().enumerate() {
            assert_eq!(after(lose), want, "{lose}");
        }
        // the newest prompt never leaves
        assert_eq!(after(count(&all)), want[12]);
    }
}
