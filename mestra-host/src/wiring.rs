//! Source-text pins for the wiring in `rustdesk/` that can only run on Windows. Each names a call whose removal leaves a bug that the pure
//! tests cannot see. They read the files at compile time.

const NOTICE_WIN: &str = include_str!("../../rustdesk/src/mestra/notice_win.rs");

fn has(src: &str, what: &str) -> bool {
    src.lines().filter(|l| !l.trim_start().starts_with("//")).any(|l| l.contains(what))
}

#[test]
fn the_notice_is_asked_about_the_secure_desktop_at_both_ends_of_a_look_and_a_passing_one_is_neutral() {
    assert_eq!(NOTICE_WIN.matches("let before = is_secure();").count(), 1, "asked at the start");
    assert!(has(NOTICE_WIN, "secure_now(before, is_secure())"), "and at the end of the look");
    assert!(has(NOTICE_WIN, "Look::PassingHidden => Some(Look::Hidden)"), "a hidden look just after it is said as hidden, for the visit's rule");
    assert!(has(NOTICE_WIN, "Look::Shown | Look::Passing => None"), "and a passing one is not said");
}

const INPUT: &str = include_str!("../../rustdesk/src/server/input_service.rs");
const CONNECTION: &str = include_str!("../../rustdesk/src/server/connection.rs");

#[test]
fn a_touch_pinch_is_refused_and_presses_no_ctrl() {
    assert!(!has(INPUT, "fn handle_scale"), "it pressed Ctrl and recorded nothing");
    assert!(!has(INPUT, "handle_scale("));
    assert!(!has(INPUT, "key_down(Key::Control)"), "no other Ctrl is pressed without being let go in the same call");
}
