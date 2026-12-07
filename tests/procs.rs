//! The ancestor walk and the Codex parent check over an injected lookup (spec section 3, section 2).
use membaton::hookcli::parent_is_codex;
use membaton::proc::{Info, host_process_header, parent_image, walk};
use membaton::scope::parse_host_process;
use std::collections::HashMap;

/// pid -> (parent, ctime, image)
fn table(rows: &[(i64, i64, i64, &str)]) -> impl Fn(i64) -> Option<Info> + use<> {
    let m: HashMap<i64, Info> = rows.iter().map(|&(pid, parent, ctime, image)| (pid, Info { parent, ctime, image: image.into() })).collect();
    move |pid| m.get(&pid).cloned()
}

#[test]
fn the_walk_goes_parent_first_and_stops_after_the_limit() {
    // 1 <- 2 <- ... <- 12, each parent created earlier than its child
    let rows: Vec<_> = (1..=12).map(|p| (p, p + 1, 1000 - p * 10, "x.exe")).collect();
    let l = table(&rows);
    let w = walk(1, 8, &l);
    assert_eq!(w.iter().map(|a| a.pid).collect::<Vec<_>>(), (2..=9).collect::<Vec<_>>());
    assert_eq!(w[0].ctime, 980);
    assert_eq!(walk(1, 1, &l).len(), 1);
    assert_eq!(walk(11, 8, &l).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![12], "12 has no row: it cannot be opened");
}

#[test]
fn a_parent_not_created_earlier_is_not_listed_and_ends_the_walk() {
    for parent_ctime in [500, 501] {
        // 1 (ctime 500) <- 2 (the same or later) <- 3
        let l = table(&[(1, 2, 500, "a.exe"), (2, 3, parent_ctime, "b.exe"), (3, 0, 100, "c.exe")]);
        assert!(walk(1, 8, &l).is_empty(), "ctime {parent_ctime}");
    }
    // the chain continues only while each child is later than its parent: 3 is later than 4 is false
    let l = table(&[(1, 2, 500, "a"), (2, 3, 400, "b"), (3, 4, 400, "c"), (4, 0, 100, "d")]);
    assert_eq!(walk(1, 8, &l).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![2]);
}

#[test]
fn the_walk_stops_at_a_process_that_cannot_be_opened() {
    let l = table(&[(1, 2, 500, "a"), (2, 3, 400, "b"), (4, 0, 100, "d")]); // 3 is missing
    assert_eq!(walk(1, 8, &l).iter().map(|a| a.pid).collect::<Vec<_>>(), vec![2]);
    assert!(walk(9, 8, &l).is_empty(), "an unknown start");
}

#[test]
fn the_parent_image_and_the_codex_check() {
    let l = table(&[(1, 2, 500, "helper.exe"), (2, 0, 400, "Codex.exe"), (5, 6, 500, "helper.exe"), (6, 0, 600, "codex.exe"), (7, 8, 500, "h.exe")]);
    assert_eq!(parent_image(1, &l).as_deref(), Some("Codex.exe"));
    assert!(parent_is_codex(parent_image(1, &l).as_deref()));
    // a parent created later than its child: a reused pid, cannot be determined
    assert_eq!(parent_image(5, &l), None);
    assert!(!parent_is_codex(parent_image(5, &l).as_deref()));
    // a parent that cannot be opened
    assert!(!parent_is_codex(parent_image(7, &l).as_deref()));
    assert!(!parent_is_codex(None));
    for (name, yes) in [("codex.exe", true), ("CODEX.EXE", true), ("codex-launcher.exe", true), ("codex", true), ("cod.exe", false), ("cmd.exe", false), ("xcodex.exe", false), ("", false)] {
        assert_eq!(parent_is_codex(Some(name)), yes, "{name}");
    }
}

#[test]
fn the_header_value_is_what_the_daemon_parses() {
    let l = table(&[(1, 2, 500, "a"), (2, 3, 400, "b"), (3, 0, 300, "c")]);
    let h = host_process_header(&walk(1, 8, &l));
    assert_eq!(h, "2.400;3.300");
    assert_eq!(parse_host_process(&h), Some(vec![(2, 400), (3, 300)]));
}

#[test]
fn the_real_walk_starts_at_this_process_parent() {
    let a = membaton::proc::ancestors(8);
    assert!(!a.is_empty() && a.len() <= 8);
    assert!(a.windows(2).all(|w| w[0].ctime > w[1].ctime), "older and older: {a:?}");
    assert!(a.iter().all(|x| !x.image.is_empty()));
}
