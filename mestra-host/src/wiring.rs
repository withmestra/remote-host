//! Source-text pins for the wiring in `rustdesk/` that can only run on Windows. Each names a call whose removal leaves a bug that the pure
//! tests cannot see. They read the files at compile time.

const NOTICE_WIN: &str = include_str!("../../rustdesk/src/mestra/notice_win.rs");

fn at(c: &[char], i: usize, k: usize) -> Option<char> {
    c.get(i + k).copied()
}

/// The code of a Rust source, with its comments (`//` and `/* */`) blanked, and its strings and characters kept as they are.
fn code(src: &str) -> String {
    let c: Vec<char> = src.chars().collect();
    let (mut out, mut i) = (String::with_capacity(src.len()), 0);
    while i < c.len() {
        match (c[i], at(&c, i, 1)) {
            ('/', Some('/')) => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                let mut depth = 0;
                while i < c.len() {
                    if (c[i], at(&c, i, 1)) == ('/', Some('*')) {
                        depth += 1;
                        i += 2;
                    } else if (c[i], at(&c, i, 1)) == ('*', Some('/')) {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if c[i] == '\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                }
            }
            ('"', _) => {
                out.push('"');
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' {
                        out.push(c[i]);
                        i += 1;
                    }
                    if i < c.len() {
                        out.push(c[i]);
                    }
                    i += 1;
                }
                out.push('"');
                i += 1;
            }
            ('\'', Some(x)) if (x != '\\' && at(&c, i, 2) == Some('\'')) || (x == '\\' && at(&c, i, 3) == Some('\'')) => {
                let n = if x == '\\' { 4 } else { 3 };
                out.extend(&c[i..(i + n).min(c.len())]);
                i += n;
            }
            (ch, _) => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// Whether the code (not a comment) of `src` has `what`.
fn has(src: &str, what: &str) -> bool {
    code(src).contains(what)
}

#[test]
fn the_notice_is_asked_about_the_secure_desktop_at_both_ends_of_a_look_and_a_passing_one_is_neutral() {
    let see = body(NOTICE_WIN, "fn see(b: &Child) -> Seen");
    assert!(has(&see, "before = Some(is_secure());"), "asked straight after the pixels are read");
    assert!(has(&see, "secure_now(before, is_secure())"), "and at the end of the look");
    assert!(has(NOTICE_WIN, "if !matches!(look, Look::Shown | Look::Passing) {"), "a hidden look just after it is said as hidden, a passing one is not said");
}

#[test]
fn a_look_reads_the_pixels_first_and_is_made_on_one_thread_that_lives_on() {
    let f = body(NOTICE_WIN, "unsafe fn look_at(");
    let first = f.find("read(at)").expect("the pixel read");
    for later in ["GetLayeredWindowAttributes", "GetWindow(", "WindowFromPoint", "SendMessageTimeoutW", "is_cloaked("] {
        assert!(first < f.find(later).unwrap_or_else(|| panic!("{later} is gone")), "{later} comes after the pixels");
    }
    let see = body(NOTICE_WIN, "fn see(b: &Child) -> Seen");
    assert!(see.find("painted(at)").unwrap() < see.find("is_secure()").unwrap(), "and the secure desktop is asked after them");
    assert!(has(NOTICE_WIN, "fn on_desktop<T: Send + 'static, F: FnOnce() -> T + Send + Copy>(f: F) -> T"), "the bounds that make the borrow sound");
    let on = body(NOTICE_WIN, "fn on_desktop<T: Send + 'static, F: FnOnce() -> T + Send + Copy>(");
    assert!(!has(&on, "thread::scope") && !has(&on, "thread::spawn") && has(&on, "look_thread"), "no thread for each look");
    assert!(has(NOTICE_WIN, "fn look_thread()") && has(NOTICE_WIN, ".name(LOOK_THREAD.into())") && has(NOTICE_WIN, "const LOOK_THREAD: &str = \"mestra-look\";"));
}

const INPUT: &str = include_str!("../../rustdesk/src/server/input_service.rs");
const CONNECTION: &str = include_str!("../../rustdesk/src/server/connection.rs");

#[test]
fn a_touch_pinch_is_refused_and_presses_no_ctrl() {
    assert!(!has(INPUT, "fn handle_scale"), "it pressed Ctrl and recorded nothing");
    assert!(!has(INPUT, "handle_scale("));
    assert!(!has(INPUT, "key_down(Key::Control)"), "no other Ctrl is pressed without being let go in the same call");
}

/// The code of one function or method, from its signature to the brace that closes it, counting braces (strings and comments are not
/// counted). Panics if there is no such function.
fn body(src: &str, signature: &str) -> String {
    let code = code(src);
    let at = code.find(signature).unwrap_or_else(|| panic!("{signature} is gone"));
    let rest = &code[at..];
    let open = rest.find('{').expect("a body");
    let chars: Vec<char> = rest[open..].chars().collect();
    let (mut depth, mut in_string, mut i) = (0i32, false, 0usize);
    let mut end_byte = open;
    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            if ch == '\\' {
                end_byte += ch.len_utf8();
                i += 1;
                end_byte += chars.get(i).map_or(0, |c| c.len_utf8());
                i += 1;
                continue;
            }
            in_string = ch != '"';
        } else if ch == '\'' && (chars.get(i + 2) == Some(&'\'') || (chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\''))) {
            // A character such as '"' or '{': three characters, or four with an escape.
            let n = if chars[i + 1] == '\\' { 4 } else { 3 };
            end_byte += chars[i..i + n].iter().map(|c| c.len_utf8()).sum::<usize>();
            i += n;
            continue;
        } else if ch == '"' {
            in_string = true;
        } else if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return rest[..end_byte + 1].to_owned();
            }
        }
        end_byte += ch.len_utf8();
        i += 1;
    }
    panic!("{signature} has no end")
}

#[test]
fn a_session_that_ends_is_let_go_of_on_the_desktop_that_has_the_input_and_only_what_was_let_go_of_is_forgotten() {
    let f = &body(INPUT, "pub fn release_conn_input(conn: i32)");
    let (desk, take) = (f.find("try_change_desktop()").expect("switches desktop"), f.find("end_conn(conn)").expect("takes its keys"));
    assert!(desk < take, "the desktop first");
    assert!(has(f, "KEYS_DOWN.lock().unwrap().done(conn, &record_key)") && has(f, "BUTTONS_DOWN.lock().unwrap().done(conn, &button)"));
    assert!(has(f, "if release_record_key(record_key)") && has(f, "if release_button(button)"), "a release that did not take is kept");
}

#[test]
fn a_connection_lets_go_when_it_closes_and_again_when_its_input_thread_exits() {
    assert!(has(CONNECTION, "self.tx_input.send(MessageInput::End).ok();"), "on_close queues the end, behind the input already sent");
    assert!(has(CONNECTION, "MessageInput::End => release_conn_input(conn_id)"));
    let f = &body(CONNECTION, "fn handle_input(");
    assert!(!f.contains("post_seq_loop"), "the body is the function, not the impl block it is in");
    assert!(has(f, "set_input_conn(conn_id);"), "what the thread presses is the connection's");
    assert!(f.matches("release_conn_input(conn_id)").count() >= 2, "and once more when the thread exits");
}

#[test]
fn mouse_buttons_have_the_stuck_input_backstop_and_a_start_lets_go_of_what_a_crash_left() {
    let f = &body(INPUT, "fn fix_key_down_timeout(force: bool)");
    assert!(has(f, "BUTTONS_DOWN.lock().unwrap().older_than("), "buttons as well as keys");
    let l = &body(INPUT, "pub fn fix_key_down_timeout_loop()");
    assert!(has(l, "release_left_over_input();"), "at the start of --server");
    let r = &body(INPUT, "pub fn release_left_over_input()");
    assert!(has(r, "release_device_modifiers();") && has(r, "button_is_down"));
}

#[test]
fn a_press_past_the_limit_is_not_injected() {
    let f = &body(INPUT, "fn record_pressed_key(");
    assert!(has(f, "key_down.press(conn, record_key, Instant::now())"));
    assert!(!has(INPUT, "EVICTED"));
    assert_eq!(INPUT.matches("if !record_pressed_key(").count(), 2, "both raw-key paths stop");
    assert_eq!(INPUT.matches("if record_pressed_key(").count(), 2, "and both legacy paths");
}

#[test]
fn only_a_desktop_connection_is_marked_as_the_sessions_main_one_and_the_viewers_close_reason_is_passed_on() {
    assert!(has(CONNECTION, "crate::mestra::signal::is_main(self.inner.id());"));
    let f = &body(CONNECTION, "async fn on_message(&mut self, msg: Message)");
    // The first branch of the function is the close reason, and the viewer's close is passed on only inside `if self.authorized {`.
    let guard = f.find("if self.authorized {").expect("the guard");
    let call = f.find("crate::mestra::signal::viewer_closed(self.inner.id());").expect("passed on");
    let close = f.find("self.on_close(\"Peer close\", true)").expect("the close");
    assert!(guard < call && call < close, "the call is inside the guard, and before the close");
    let inside = &f[guard..call];
    assert!(!inside.contains('}'), "the guard still holds when the call is reached");
    assert!(f[call..].find('}').is_some_and(|end| f[call..call + end].matches('{').count() == 0), "and it ends the guard");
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

#[test]
fn the_looks_are_at_random_times_from_the_operating_system() {
    let m = include_str!("../../rustdesk/src/mestra/mod.rs");
    assert!(has(m, "mestra_host::notice::look_interval(random)") && has(m, "hbb_common::rand::rngs::OsRng.next_u32()"));
    assert!(!has(&body(m, "pub fn watch_sessions()"), "from_millis(250)"), "no fixed interval between looks");
}

#[test]
fn the_look_thread_is_on_the_users_desktop_before_every_job_and_is_replaced_if_it_cannot_be() {
    let f = body(NOTICE_WIN, "fn look_thread()");
    let (check, job) = (f.find("to_default_desktop()").expect("the check"), f.find("job();").expect("the job"));
    assert!(check < job, "the desktop is checked first");
    assert!(has(&f, "if !there {") && has(&f, "return;"), "a thread that is not on the desktop ends after the job, and the next look makes a new one");
    let t = body(NOTICE_WIN, "fn to_default_desktop()");
    assert!(has(&t, "on_default_desktop()") && has(&t, "SetThreadDesktop(desk)") && has(&t, "OpenDesktopW("));
}

#[test]
fn the_banners_this_host_starts_are_listed_for_the_standby_and_taken_off_when_they_end() {
    let c = include_str!("../../rustdesk/src/mestra/child_win.rs");
    assert!(has(&body(c, "pub fn start(arg: &str)"), "publish(|b| b.add(pid, made));"), "listed once it is running");
    assert!(has(&body(c, "fn drop(&mut self)"), "publish(|b| b.remove(pid));"), "and off the list when it ends");
    assert!(has(&body(c, "pub fn clear_old(arg: &str)"), "publish(|b| b.clear());"), "an earlier host's list is cleared at the start");
    assert!(has(&body(c, "fn publish("), "mestra_host::pids::write_atomic_retried(&dir, mestra_host::pids::FILE"), "written whole, and again if the standby has it open");
}

#[test]
fn a_look_that_was_dropped_unrun_is_made_again_and_never_panics() {
    let on = body(NOTICE_WIN, "fn on_desktop<T: Send + 'static, F: FnOnce() -> T + Send + Copy>(");
    assert!(!has(&on, "was dropped"), "no panic for a dropped job: that would end the host");
    assert!(has(&on, "Err(_) => continue,"), "it is built again from `f` and sent again");
    assert!(on.find("loop {").unwrap() < on.find("sync_channel(1)").unwrap(), "with a new channel each time");
}

#[test]
fn the_nonce_store_lets_go_of_its_file_before_it_replaces_it() {
    let n = include_str!("../../mestra-ticket/src/nonce.rs");
    let f = body(n, "fn compact(&mut self)");
    assert!(f.find("self.file = None;").expect("the handle is dropped") < f.find("Self::rewrite(").expect("then the file is replaced"));
    assert!(has(&f, "self.compact_due = true;"), "a compaction that fails is owed again, and does not fail the ticket");
    let r = body(n, "fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError> {\n        let pruned = self.mem.admit(nonce, expires, now)?;\n        self.compact_due");
    assert!(r.find("file.sync_all()").unwrap() < r.find("self.compact()").unwrap(), "the record is on disk before the file is compacted");
    assert!(r.find("return Err(NonceError::Io(e));").expect("a failed append returns") < r.find("self.compact()").unwrap(), "and a failed append refuses the ticket before any compaction");
    assert!(has(&r, "self.mem.live.remove(nonce);"), "and forgets it in memory");
}
