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

/// The text of one function: from its signature to the next line that starts at column 0 with `}`.
fn body<'a>(src: &'a str, signature: &str) -> &'a str {
    let at = src.find(signature).unwrap_or_else(|| panic!("{signature} is gone"));
    let rest = &src[at..];
    &rest[..rest.find("\n}\n").unwrap_or(rest.len())]
}

#[test]
fn a_session_that_ends_is_let_go_of_on_the_desktop_that_has_the_input_and_only_what_was_let_go_of_is_forgotten() {
    let f = body(INPUT, "pub fn release_conn_input(conn: i32)");
    let (desk, take) = (f.find("try_change_desktop()").expect("switches desktop"), f.find("end_conn(conn)").expect("takes its keys"));
    assert!(desk < take, "the desktop first");
    assert!(has(f, "KEYS_DOWN.lock().unwrap().done(conn, &record_key)") && has(f, "BUTTONS_DOWN.lock().unwrap().done(conn, &button)"));
    assert!(has(f, "if release_record_key(record_key)") && has(f, "if release_button(button)"), "a release that did not take is kept");
}

#[test]
fn a_connection_lets_go_when_it_closes_and_again_when_its_input_thread_exits() {
    assert!(has(CONNECTION, "self.tx_input.send(MessageInput::End).ok();"), "on_close queues the end, behind the input already sent");
    assert!(has(CONNECTION, "MessageInput::End => release_conn_input(conn_id)"));
    let f = body(CONNECTION, "fn handle_input(");
    assert!(has(f, "set_input_conn(conn_id);"), "what the thread presses is the connection's");
    assert!(f.matches("release_conn_input(conn_id)").count() >= 2, "and once more when the thread exits");
}

#[test]
fn mouse_buttons_have_the_stuck_input_backstop_and_a_start_lets_go_of_what_a_crash_left() {
    let f = body(INPUT, "fn fix_key_down_timeout(force: bool)");
    assert!(has(f, "BUTTONS_DOWN.lock().unwrap().older_than("), "buttons as well as keys");
    let l = body(INPUT, "pub fn fix_key_down_timeout_loop()");
    assert!(has(l, "release_left_over_input();"), "at the start of --server");
    let r = body(INPUT, "pub fn release_left_over_input()");
    assert!(has(r, "release_device_modifiers();") && has(r, "button_is_down"));
}

#[test]
fn a_connection_that_holds_too_many_keys_has_the_oldest_let_go_of() {
    let f = body(INPUT, "fn record_pressed_key(");
    assert!(has(f, "key_down.press(conn, record_key, Instant::now())") && has(f, "evicted.push(over)"));
    assert!(has(INPUT, "fn release_evicted()"));
}

#[test]
fn only_a_desktop_connection_is_marked_as_the_sessions_main_one_and_the_viewers_close_reason_is_passed_on() {
    assert!(has(CONNECTION, "crate::mestra::signal::is_main(self.inner.id());"));
    let f = body(CONNECTION, "async fn on_message(&mut self, msg: Message)");
    assert!(has(f, "if self.authorized {") && has(f, "crate::mestra::signal::viewer_closed(self.inner.id());"));
    assert!(has(CONNECTION, "if matches!(kind, SessionKind::Desktop) {"));
}

#[test]
fn the_viewers_close_reason_is_logged_cut_short() {
    assert!(has(CONNECTION, r#"log::info!("receive close reason: {}", s.chars().take(80).collect::<String>());"#));
    assert!(!has(CONNECTION, r#"log::info!("receive close reason: {}", s);"#));
}

#[test]
fn the_installer_stops_our_processes_by_the_checked_object_and_not_by_a_bare_id() {
    let installer = include_str!("../../deploy/install-mestra-remote.ps1");
    assert!(has(installer, "Stop-OurProcess $p.ProcessId $Exe"));
    assert!(!has(installer, "Stop-Process"), "a reused id could be another program's");
}

#[test]
fn the_licence_file_names_the_version_that_is_built() {
    let version = include_str!("../../rustdesk/Cargo.toml").lines().find_map(|l| l.strip_prefix("version = \"")).unwrap().trim_end_matches('"');
    assert!(include_str!("../../rustdesk/THIRD-PARTY-LICENCES.txt").contains(&format!("mestra-remote {version}  --")), "{version}");
}
