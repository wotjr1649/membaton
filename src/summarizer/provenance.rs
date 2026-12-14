//! Where the text of a sent User line came from (0017 spec 7): the runs of the writer's own typed text that the line really carries.
//!
//! Every character of the line is traced back to its place in the record's text blocks through each step that built it (the removal
//! of injected blocks and of characters, normalization, redaction, the trim and the cut of an overlong item) by source offsets, never
//! by searching text: a copy of a phrase elsewhere (in a host record, in an omitted part, in a sibling block) is another place. The
//! trace is checked against the real pipeline: the cleaned text and the line itself must be reproduced exactly, and anything the trace
//! cannot show exact supplies no evidence. Only the offsets of the retained characters are ever resolved, so the cost follows the text
//! once, with no table over its characters.

use super::{clean, transcript};
use crate::core::Core;
use crate::redact::{self, Opts};
use crate::{evidence, sanitize};
use std::ops::Range;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

/// The most pieces one normalization step may be traced in, and the most characters one normalization unit may span.
const MAX_SEGMENTS: usize = 200_000;
const MAX_UNIT: usize = 64;

/// One part of a step's output and the source range it came from. An exact part copies its source (equal lengths, byte for byte); any
/// other part is a unit that normalization rewrote: all or nothing.
struct Seg {
    out: Range<usize>,
    src: Range<usize>,
    exact: bool,
}

/// The output of one step and the parts it was made of, in order; what lies between two parts is not from the source (a marker).
struct Layer {
    out: String,
    segs: Vec<Seg>,
}

impl Layer {
    fn seg_at(&self, o: usize) -> Option<&Seg> {
        let i = self.segs.partition_point(|s| s.out.end <= o);
        self.segs.get(i).filter(|s| s.out.start <= o)
    }

    /// The source range of an output range: from where its first character began to where its last one ended.
    fn back(&self, r: Range<usize>) -> Option<Range<usize>> {
        let (a, b) = (self.seg_at(r.start)?, self.seg_at(r.end.checked_sub(1).filter(|e| *e >= r.start)?)?);
        let start = if a.exact { a.src.start + (r.start - a.out.start) } else { a.src.start };
        let end = if b.exact { b.src.start + (r.end - b.out.start) } else { b.src.end };
        Some(start..end)
    }
}

/// The characters of `text[ranges]` that section 8 does not remove, with where each stretch of them lies in `text`.
fn kept(text: &str, ranges: &[(usize, usize)]) -> Option<Layer> {
    let (mut out, mut segs) = (String::new(), Vec::new());
    for &(a, b) in ranges {
        let mut open: Option<(usize, usize)> = None;
        for (i, c) in text[a..b].char_indices().map(|(i, c)| (a + i, c)).chain([(b, '\0')]) {
            let end = i == b;
            if end || sanitize::removed(c) {
                if let Some((o, s)) = open.take() {
                    segs.push(Seg { out: o..out.len(), src: s..s + (out.len() - o), exact: true });
                }
            } else {
                open.get_or_insert((out.len(), i));
                out.push(c);
            }
        }
    }
    (segs.len() <= MAX_SEGMENTS).then_some(Layer { out, segs })
}

/// `s` NFC-normalized, traced unit by unit: a unit is as short a run of characters as a boundary check allows (the next character
/// starts a unit when normalizing it alone and appended gives the normal form of the two), and the units' normal forms must add up to the
/// normal form of the whole. Text that is already normal is one exact part.
fn nfc(s: &str) -> Option<Layer> {
    let whole: String = s.nfc().collect();
    if whole == s {
        return Some(Layer { segs: if s.is_empty() { Vec::new() } else { vec![Seg { out: 0..s.len(), src: 0..s.len(), exact: true }] }, out: whole });
    }
    let (mut out, mut segs) = (String::with_capacity(whole.len()), Vec::<Seg>::new());
    let (mut from, mut chars) = (0, 0);
    // appends the unit `s[from..to]` and its normal form
    fn flush(s: &str, from: usize, to: usize, out: &mut String, segs: &mut Vec<Seg>) {
        let unit = &s[from..to];
        let n: String = unit.nfc().collect();
        let exact = n == unit;
        let o = out.len();
        out.push_str(&n);
        match segs.last_mut() {
            Some(l) if exact && l.exact && l.out.end == o && l.src.end == from => {
                l.out.end = out.len();
                l.src.end = to;
            }
            _ => segs.push(Seg { out: o..out.len(), src: from..to, exact }),
        }
    }
    for (i, c) in s.char_indices() {
        // an ASCII character never composes with what precedes it; any other starter is tested
        let boundary = i > from
            && canonical_combining_class(c) == 0
            && (c.is_ascii() || {
                let (a, both, one): (String, String, String) =
                    (s[from..i].nfc().collect(), s[from..i + c.len_utf8()].nfc().collect(), c.to_string().nfc().collect());
                both == format!("{a}{one}")
            });
        if boundary {
            flush(s, from, i, &mut out, &mut segs);
            from = i;
            chars = 0;
        }
        chars += 1;
        if chars > MAX_UNIT || segs.len() > MAX_SEGMENTS {
            return None;
        }
    }
    flush(s, from, s.len(), &mut out, &mut segs);
    (out == whole).then_some(Layer { out, segs })
}

/// The source range in the record's joined text of a range of the cleaned text, through the three steps.
fn origin(steps: &[&Layer; 3], r: Range<usize>) -> Option<Range<usize>> {
    steps.iter().rev().try_fold(r, |r, l| l.back(r))
}

/// The runs of one sent User line (see the module's text): contiguous retained text of one eligible typed piece, normalized for
/// comparison. The head and the tail of an overlong item are runs of their own.
pub(super) fn runs(core: &Core, input: &evidence::Input, blocks: &[usize], line: &str) -> Vec<String> {
    let none = Vec::new;
    let Some(body) = line.strip_prefix("User: ") else { return none() };
    let Some(texts) = blocks.iter().map(|b| input.blocks.get(*b).map(String::as_str)).collect::<Option<Vec<_>>>() else { return none() };
    let joined = texts.join("\n");
    let starts: Vec<usize> = texts.iter().scan(0, |at, t| { let s = *at; *at += t.len() + 1; Some(s) }).collect();
    let Some(l_kept) = kept(&joined, &transcript::block_free(&joined)) else { return none() };
    let Some(l_nfc) = nfc(&l_kept.out) else { return none() };
    let opts = Opts { entropy: true, daemon_token: Some(&core.token) };
    let Some((cleaned, parts)) = redact::trace(&l_nfc.out, &opts) else { return none() };
    let l_red = Layer { segs: parts.into_iter().map(|(o, s, n)| Seg { out: o..o + n, src: s..s + n, exact: true }).collect(), out: cleaned };
    // the trace must reproduce the real cleaning and then the line itself
    let t = l_red.out.trim();
    let lo = l_red.out.len() - l_red.out.trim_start().len();
    if l_red.out != clean(core, &transcript::without_blocks(&joined)) || t.is_empty() || transcript::limit_item(t, transcript::TEXT_MAX) != body {
        return none();
    }
    // the eligible pieces of the typed spans, as byte ranges of the joined text (ascending, never overlapping)
    let mut pieces: Vec<Range<usize>> = Vec::new();
    // the spans are in block order: each listed block visits only its own, so a record of many blocks costs its size once
    for (k, block) in blocks.iter().enumerate() {
        let from = input.spans.partition_point(|s| s.block < *block);
        for sp in input.spans[from..].iter().take_while(|s| s.block == *block) {
            let (s, ranges) = evidence::piece_ranges(&sp.text, Some(&core.token));
            let (Some(kept), base) = (kept(&sp.text, &[(0, sp.text.len())]), starts[k] + sp.start) else { continue };
            let Some(norm) = nfc(&kept.out) else { continue };
            if s != norm.out {
                continue;
            }
            for (a, z) in ranges {
                if let Some(r) = norm.back(a..z).and_then(|r| kept.back(r)) {
                    pieces.push(base + r.start..base + r.end);
                }
            }
        }
    }
    pieces.sort_unstable_by_key(|p| p.start);
    let piece_at = |r: &Range<usize>| pieces.partition_point(|p| p.start <= r.start).checked_sub(1).filter(|i| r.end <= pieces[*i].end);
    let steps = [&l_kept, &l_nfc, &l_red];
    let n = t.chars().count();
    let mut runs = Vec::new();
    for part in transcript::limit_parts(n, transcript::TEXT_MAX) {
        let mut at = t.char_indices().map(|(i, _)| i).chain([t.len()]).skip(part.start);
        let (from, to) = (at.next().unwrap_or(t.len()), at.nth(part.len() - 1).unwrap_or(t.len()));
        let (mut cur, mut prev) = (String::new(), None::<(Range<usize>, usize)>);
        for (i, c) in t[from..to].char_indices() {
            let o = lo + from + i;
            let here = origin(&steps, o..o + c.len_utf8()).and_then(|r| piece_at(&r).map(|id| (r, id)));
            let joined_on = match (&prev, &here) {
                (Some((pr, pid)), Some((r, id))) => id == pid && (r == pr || (r.start >= pr.end && joined[pr.end..r.start].chars().all(sanitize::removed))),
                _ => false,
            };
            if !joined_on {
                runs.push(std::mem::take(&mut cur));
            }
            if here.is_some() {
                cur.push(c);
            }
            prev = here;
        }
        runs.push(cur);
    }
    runs.iter().map(|r| evidence::normalize(r)).filter(|r| !r.is_empty()).collect()
}
