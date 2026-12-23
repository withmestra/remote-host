// SPDX-License-Identifier: AGPL-3.0-only
//! A headless cage and a stand-in for the Player, for the tests that need a compositor. Mirrors `player/presentc/testwl.h`: cage runs
//! with wlroots' headless backend and the pixman renderer, its socket is named by the file its child writes, and it dies with the
//! test (its child waits on a pipe whose only write end is ours).
#![cfg(target_os = "linux")]
#![allow(dead_code)]

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

pub fn have_cage() -> bool {
    Command::new("cage").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

pub struct Cage {
    child: Child,
    pub dir: PathBuf,
    _life: std::os::unix::net::UnixStream,
}

impl Drop for Cage {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Starts cage headless and points this process's `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY` at it.
pub fn start_cage() -> Cage {
    start_cage_with(&[])
}

/// The same, with more environment for cage. `CAGE_OVERLAY_UID` (the user the patched cage lets use the overlay layer) is this process's own
/// unless given.
pub fn start_cage_with(extra: &[(&str, String)]) -> Cage {
    let dir = std::env::temp_dir().join(format!("mestra-cage-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let name_file = dir.join("display");
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut cmd = Command::new("cage");
    cmd.args(["--", "sh", "-c", "echo \"$WAYLAND_DISPLAY\" > \"$0.tmp\" && mv \"$0.tmp\" \"$0\" && exec cat >/dev/null"])
        .arg(&name_file)
        .env("XDG_RUNTIME_DIR", &dir)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_RENDERER", "pixman")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env_remove("WAYLAND_DISPLAY")
        .env("CAGE_OVERLAY_UID", unsafe { libc::getuid() }.to_string())
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::null());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    if std::env::var_os("TEST_VERBOSE").is_none() {
        cmd.stderr(Stdio::null());
    }
    // SAFETY: only async-signal-safe calls between fork and exec: the child dies with its parent.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    let child = cmd.spawn().expect("cage starts");
    let until = Instant::now() + Duration::from_secs(20);
    let display = loop {
        if let Ok(s) = std::fs::read_to_string(&name_file) {
            break s.trim().to_owned();
        }
        assert!(Instant::now() < until, "cage did not name its socket");
        std::thread::sleep(Duration::from_millis(50));
    };
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
    std::env::set_var("WAYLAND_DISPLAY", display);
    Cage { child, dir, _life: ours }
}

/// What a client of the compositor saw.
#[derive(Default, Debug)]
pub struct Seen {
    pub configured: Option<(i32, i32)>,
    pub maximized: bool,
    pub keyboard_focus: bool,
    pub left_focus: u32,
    pub keys: Vec<(u32, bool)>,
    pub pointer: Vec<(f64, f64)>,
    pub buttons: Vec<(u32, bool)>,
}

/// A window of one solid colour, like the Player's: it records what the compositor tells it.
pub struct Window {
    pub seen: Arc<Mutex<Seen>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Window {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct W {
    seen: Arc<Mutex<Seen>>,
    colour: u32,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    mapped: bool,
    keep: Vec<(wl_buffer::WlBuffer, wl_shm_pool::WlShmPool)>,
    mems: Vec<std::fs::File>,
    /// When set, two buffers the window paints in turn (see [`Window::open_animated`]).
    animate: bool,
    anim: Option<Anim>,
    last_paint: Instant,
}

struct Anim {
    bufs: [wl_buffer::WlBuffer; 2],
    files: [std::fs::File; 2],
    size: (usize, usize),
    n: usize,
    seed: u64,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for W {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
delegate_noop!(W: ignore wl_compositor::WlCompositor);
delegate_noop!(W: ignore wl_shm::WlShm);
delegate_noop!(W: ignore wl_shm_pool::WlShmPool);
delegate_noop!(W: ignore wl_buffer::WlBuffer);
delegate_noop!(W: ignore wl_surface::WlSurface);
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for W {
    fn event(_: &mut Self, b: &xdg_wm_base::XdgWmBase, e: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            b.pong(serial);
        }
    }
}
impl Dispatch<xdg_toplevel::XdgToplevel, ()> for W {
    fn event(s: &mut Self, _: &xdg_toplevel::XdgToplevel, e: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let xdg_toplevel::Event::Configure { width, height, states } = e {
            let maximized = states.chunks_exact(4).any(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) == xdg_toplevel::State::Maximized as u32);
            let mut seen = s.seen.lock().unwrap();
            seen.configured = Some((width, height));
            seen.maximized = maximized;
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for W {
    fn event(s: &mut Self, x: &xdg_surface::XdgSurface, e: xdg_surface::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = e {
            x.ack_configure(serial);
            if !s.mapped {
                s.mapped = true;
                let (w, h) = s.seen.lock().unwrap().configured.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((320, 240));
                let len = (w * h * 4) as usize;
                let file = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(std::env::temp_dir().join(format!("mestra-win-{}-{:x}", std::process::id(), s.colour))).unwrap();
                file.set_len(len as u64).unwrap();
                let px: Vec<u8> = (0..w * h).flat_map(|_| s.colour.to_le_bytes()).collect();
                std::os::unix::fs::FileExt::write_all_at(&file, &px, 0).unwrap();
                let pool = s.shm.create_pool(std::os::fd::AsFd::as_fd(&file), len as i32, qh, ());
                let buf = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
                s.surface.attach(Some(&buf), 0, 0);
                s.surface.commit();
                if s.animate {
                    let file2 = std::fs::File::options().read(true).write(true).create(true).truncate(true).open(std::env::temp_dir().join(format!("mestra-win2-{}-{:x}", std::process::id(), s.colour))).unwrap();
                    file2.set_len(len as u64).unwrap();
                    let pool2 = s.shm.create_pool(std::os::fd::AsFd::as_fd(&file2), len as i32, qh, ());
                    let buf2 = pool2.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
                    s.anim = Some(Anim { bufs: [buf.clone(), buf2.clone()], files: [file.try_clone().unwrap(), file2.try_clone().unwrap()], size: (w as usize, h as usize), n: 0, seed: 0x2545_f491_4f6c_dd1d });
                    s.keep.push((buf2, pool2));
                    s.mems.push(file2);
                }
                s.keep.push((buf, pool));
                s.mems.push(file);
            }
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for W {
    fn event(_: &mut Self, seat: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(c) } = e {
            if c.contains(wl_seat::Capability::Keyboard) {
                seat.get_keyboard(qh, ());
            }
            if c.contains(wl_seat::Capability::Pointer) {
                seat.get_pointer(qh, ());
            }
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for W {
    fn event(s: &mut Self, _: &wl_keyboard::WlKeyboard, e: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let mut seen = s.seen.lock().unwrap();
        match e {
            wl_keyboard::Event::Enter { .. } => seen.keyboard_focus = true,
            wl_keyboard::Event::Leave { .. } => {
                seen.keyboard_focus = false;
                seen.left_focus += 1;
            }
            wl_keyboard::Event::Key { key, state, .. } => seen.keys.push((key, matches!(state, WEnum::Value(wl_keyboard::KeyState::Pressed)))),
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for W {
    fn event(s: &mut Self, _: &wl_pointer::WlPointer, e: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let mut seen = s.seen.lock().unwrap();
        match e {
            wl_pointer::Event::Enter { surface_x, surface_y, .. } | wl_pointer::Event::Motion { surface_x, surface_y, .. } => seen.pointer.push((surface_x, surface_y)),
            wl_pointer::Event::Button { button, state, .. } => seen.buttons.push((button, matches!(state, WEnum::Value(wl_pointer::ButtonState::Pressed)))),
            _ => {}
        }
    }
}

impl W {
    /// Paints the next picture of an animated window, if it is time (every 33 ms).
    fn repaint(&mut self) {
        let Some(a) = self.anim.as_mut() else { return };
        if self.last_paint.elapsed() < Duration::from_millis(33) {
            return;
        }
        self.last_paint = Instant::now();
        a.n += 1;
        let (w, h) = a.size;
        let file = &a.files[a.n % 2];
        let mut next = || {
            a.seed ^= a.seed << 13;
            a.seed ^= a.seed >> 7;
            a.seed ^= a.seed << 17;
            a.seed
        };
        let mut row = vec![0u8; 16 * 4];
        for by in 0..h / 16 {
            for bx in 0..w / 16 {
                let r = next();
                if r % 3 != 0 {
                    continue;
                }
                let c = [(r >> 8) as u8, (r >> 16) as u8, (r >> 24) as u8, 255];
                for px in row.chunks_exact_mut(4) {
                    px.copy_from_slice(&c);
                }
                for y in by * 16..by * 16 + 16 {
                    let _ = std::os::unix::fs::FileExt::write_all_at(file, &row, ((y * w + bx * 16) * 4) as u64);
                }
            }
        }
        self.surface.attach(Some(&a.bufs[a.n % 2]), 0, 0);
        self.surface.damage_buffer(0, 0, w as i32, h as i32);
        self.surface.commit();
    }
}

impl Window {
    /// Maps a window of `colour` (BGRA as a number, `0xAARRGGBB`), optionally the child of another toplevel of its own program.
    pub fn open(colour: u32) -> Window {
        Self::open_with(colour, false)
    }

    /// A window that repaints a third of its 16 by 16 blocks in a new colour about 30 times a second, as playing video would.
    pub fn open_animated(colour: u32) -> Window {
        Self::open_with(colour, true)
    }

    fn open_with(colour: u32, animate: bool) -> Window {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s2, stop2) = (seen.clone(), stop.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let conn = Connection::connect_to_env().expect("the test compositor");
            let (globals, mut queue) = registry_queue_init::<W>(&conn).unwrap();
            let qh = queue.handle();
            let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 1..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=2, ()).unwrap();
            let _seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).unwrap();
            let surface = compositor.create_surface(&qh, ());
            let xs = base.get_xdg_surface(&surface, &qh, ());
            let top = xs.get_toplevel(&qh, ());
            top.set_title("stand-in".into());
            surface.commit();
            let mut w = W { seen: s2, colour, shm, surface, mapped: false, keep: vec![], mems: vec![], animate, anim: None, last_paint: Instant::now() };
            let _ = tx.send(());
            while !stop2.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = conn.flush();
                if let Some(g) = queue.prepare_read() {
                    let fd = g.connection_fd();
                    let mut fds = [rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN)];
                    if matches!(rustix::event::poll(&mut fds, 50), Ok(n) if n > 0) {
                        let _ = g.read();
                    }
                }
                let _ = queue.dispatch_pending(&mut w);
                w.repaint();
            }
        });
        rx.recv_timeout(Duration::from_secs(10)).expect("the window starts");
        Window { seen, stop, thread: Some(thread) }
    }

    pub fn wait(&self, what: &str, f: impl Fn(&Seen) -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !f(&self.seen.lock().unwrap()) {
            assert!(Instant::now() < until, "gave up waiting for {what}: {:?}", self.seen.lock().unwrap());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Sets the first output's size through wlr-output-management, which cage serves (a headless output comes up at 1280 by 720).
pub mod outputs {
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::wl_registry;
    use wayland_client::{event_created_child, Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1;
    use wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1};
    use wayland_protocols_wlr::output_management::v1::client::zwlr_output_head_v1::{self, ZwlrOutputHeadV1};
    use wayland_protocols_wlr::output_management::v1::client::zwlr_output_manager_v1::{self, ZwlrOutputManagerV1};
    use wayland_protocols_wlr::output_management::v1::client::zwlr_output_mode_v1::ZwlrOutputModeV1;

    #[derive(Default)]
    struct S {
        heads: Vec<ZwlrOutputHeadV1>,
        serial: Option<u32>,
        applied: Option<bool>,
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for S {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ZwlrOutputManagerV1, ()> for S {
        fn event(s: &mut Self, _: &ZwlrOutputManagerV1, e: zwlr_output_manager_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match e {
                zwlr_output_manager_v1::Event::Head { head } => s.heads.push(head),
                zwlr_output_manager_v1::Event::Done { serial } => s.serial = Some(serial),
                _ => {}
            }
        }
        event_created_child!(S, ZwlrOutputManagerV1, [zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ())]);
    }
    impl Dispatch<ZwlrOutputHeadV1, ()> for S {
        fn event(_: &mut Self, _: &ZwlrOutputHeadV1, _: zwlr_output_head_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
        event_created_child!(S, ZwlrOutputHeadV1, [zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ())]);
    }
    impl Dispatch<ZwlrOutputModeV1, ()> for S {
        fn event(_: &mut Self, _: &ZwlrOutputModeV1, _: <ZwlrOutputModeV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for S {
        fn event(_: &mut Self, _: &ZwlrOutputConfigurationHeadV1, _: <ZwlrOutputConfigurationHeadV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    }
    impl Dispatch<ZwlrOutputConfigurationV1, ()> for S {
        fn event(s: &mut Self, _: &ZwlrOutputConfigurationV1, e: zwlr_output_configuration_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            match e {
                zwlr_output_configuration_v1::Event::Succeeded => s.applied = Some(true),
                zwlr_output_configuration_v1::Event::Failed | zwlr_output_configuration_v1::Event::Cancelled => s.applied = Some(false),
                _ => {}
            }
        }
    }

    pub fn set_size(width: i32, height: i32) {
        let conn = Connection::connect_to_env().expect("the test compositor");
        let (globals, mut queue) = registry_queue_init::<S>(&conn).unwrap();
        let qh = queue.handle();
        let mgr: ZwlrOutputManagerV1 = globals.bind(&qh, 1..=4, ()).expect("cage serves wlr-output-management");
        let mut s = S::default();
        while s.serial.is_none() {
            queue.blocking_dispatch(&mut s).unwrap();
        }
        let config = mgr.create_configuration(s.serial.unwrap(), &qh, ());
        let head = config.enable_head(&s.heads[0], &qh, ());
        head.set_custom_mode(width, height, 0);
        config.apply();
        while s.applied.is_none() {
            queue.blocking_dispatch(&mut s).unwrap();
        }
        assert_eq!(s.applied, Some(true), "the output took {width}x{height}");
    }
}
