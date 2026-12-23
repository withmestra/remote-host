// SPDX-License-Identifier: AGPL-3.0-only
//! The notice band as a `zwlr_layer_shell_v1` surface on the overlay layer, with no keyboard interactivity: it is above every window
//! and never takes the keyboard from the Player. Stock cage has no layer shell (its xdg toplevels are all maximised and the newest one
//! takes the keyboard, so a band mapped as a window would end the remote keys: `docs/linux-notice.md`); the image's cage carries a small
//! patch that adds it. On a compositor without it [`show`](Overlay::show) says no, and a session that needs the notice is refused.
//! The band takes no input (its input region is empty), so a click or a touch goes to the Player under it and the band has no "End now"
//! button: cage does not route pointer input to layer surfaces, and the patch keeps it that way (`docs/linux-notice.md`).

use super::shm::Shm;
use crate::band::Band;
use crate::screen::Overlay;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_compositor, wl_region, wl_registry, wl_shm, wl_shm_pool, wl_surface};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1};

enum Cmd {
    Show(u64, Arc<Band>, Arc<Flags>),
    Update(u64, Arc<Band>),
    Hide(u64),
}

#[derive(Default)]
struct Flags {
    alive: AtomicBool,
}

pub struct WlOverlay {
    tx: Mutex<Sender<Cmd>>,
    flags: Arc<Mutex<HashMap<u64, Arc<Flags>>>>,
    next: AtomicU64,
    has_shell: Arc<AtomicBool>,
}

struct Surf {
    surface: wl_surface::WlSurface,
    layer: ZwlrLayerSurfaceV1,
    band: Arc<Band>,
    configured: bool,
    buffer: Option<(Shm, wl_buffer::WlBuffer, wl_shm_pool::WlShmPool)>,
    flags: Arc<Flags>,
}

struct O {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    shell: Option<ZwlrLayerShellV1>,
    surfaces: HashMap<u64, Surf>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for O {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
delegate_noop!(O: ignore wl_compositor::WlCompositor);
delegate_noop!(O: ignore wl_shm::WlShm);
delegate_noop!(O: ignore wl_shm_pool::WlShmPool);
delegate_noop!(O: ignore wl_buffer::WlBuffer);
delegate_noop!(O: ignore wl_surface::WlSurface);
delegate_noop!(O: ignore wl_region::WlRegion);
delegate_noop!(O: ignore ZwlrLayerShellV1);

impl Dispatch<ZwlrLayerSurfaceV1, u64> for O {
    fn event(s: &mut Self, layer: &ZwlrLayerSurfaceV1, event: zwlr_layer_surface_v1::Event, id: &u64, _: &Connection, qh: &QueueHandle<Self>) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                let Some(surf) = s.surfaces.get_mut(id) else { return };
                if !surf.configured {
                    surf.configured = true;
                    s.draw(*id, qh);
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(surf) = s.surfaces.get(id) {
                    surf.flags.alive.store(false, Ordering::SeqCst);
                }
            }
            _ => {}
        }
    }
}

impl O {
    /// Puts the band's pixels on the surface.
    fn draw(&mut self, id: u64, qh: &QueueHandle<Self>) {
        let Some(s) = self.surfaces.get_mut(&id) else { return };
        if !s.configured {
            return;
        }
        let (w, h) = (s.band.width, s.band.height);
        let len = (w * h * 4) as usize;
        let Ok(mut mem) = Shm::new(len) else {
            s.flags.alive.store(false, Ordering::SeqCst);
            return;
        };
        mem.bytes_mut().copy_from_slice(&s.band.px);
        let pool = self.shm.create_pool(mem.fd(), len as i32, qh, ());
        let buf = pool.create_buffer(0, w as i32, h as i32, (w * 4) as i32, wl_shm::Format::Argb8888, qh, ());
        s.surface.attach(Some(&buf), 0, 0);
        s.surface.damage_buffer(0, 0, w as i32, h as i32);
        s.surface.commit();
        if let Some((_, old, oldpool)) = s.buffer.replace((mem, buf, pool)) {
            old.destroy();
            oldpool.destroy();
        }
    }

    fn show(&mut self, id: u64, band: Arc<Band>, flags: Arc<Flags>, qh: &QueueHandle<Self>) {
        let Some(shell) = &self.shell else {
            flags.alive.store(false, Ordering::SeqCst);
            return;
        };
        let surface = self.compositor.create_surface(qh, ());
        let layer = shell.get_layer_surface(&surface, None, Layer::Overlay, "mestra-notice".to_owned(), qh, id);
        layer.set_size(0, band.height);
        layer.set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
        layer.set_exclusive_zone(-1); // above everything, pushing nothing aside
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        // No input: a click or touch on the band goes to the Player under it.
        let none = self.compositor.create_region(qh, ());
        surface.set_input_region(Some(&none));
        none.destroy();
        surface.commit(); // the compositor answers with the size; the pixels go on then
        self.surfaces.insert(id, Surf { surface, layer, band, configured: false, buffer: None, flags });
    }

    fn hide(&mut self, id: u64) {
        if let Some(s) = self.surfaces.remove(&id) {
            s.layer.destroy();
            s.surface.destroy();
            if let Some((_, b, p)) = s.buffer {
                b.destroy();
                p.destroy();
            }
            s.flags.alive.store(false, Ordering::SeqCst);
        }
    }
}

impl WlOverlay {
    /// Starts the overlay thread. It runs for the life of the process, and ends when the compositor goes.
    /// Starts the overlay thread and says whether the compositor has a layer shell (a host on a cage without the patch can run no
    /// session that needs the notice, and says so before a ticket is spent). When the compositor goes, the hub is closed: a host with no
    /// screen has nothing to serve.
    pub fn connect(hub: Arc<crate::frame::Hub>) -> (Self, bool) {
        let (tx, rx) = channel();
        let flags: Arc<Mutex<HashMap<u64, Arc<Flags>>>> = Arc::default();
        let has_shell = Arc::new(AtomicBool::new(false));
        let hs = has_shell.clone();
        let f = flags.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Err(e) = run(rx, hs, ready_tx) {
                eprintln!("mestra remote: notice overlay ended: {e}");
            }
            hub.close();
            for fl in f.lock().unwrap().values() {
                fl.alive.store(false, Ordering::SeqCst);
            }
        });
        let has = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false);
        (Self { tx: Mutex::new(tx), flags, next: AtomicU64::new(1), has_shell }, has)
    }
}

fn run(rx: Receiver<Cmd>, has_shell: Arc<AtomicBool>, ready: Sender<bool>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<O>(&conn).map_err(|e| format!("registry: {e}"))?;
    let qh = queue.handle();
    let compositor = globals.bind(&qh, 1..=4, ()).map_err(|_| "no wl_compositor".to_owned())?;
    let shm = globals.bind(&qh, 1..=1, ()).map_err(|_| "no wl_shm".to_owned())?;
    let shell: Option<ZwlrLayerShellV1> = globals.bind(&qh, 1..=4, ()).ok();
    has_shell.store(shell.is_some(), Ordering::SeqCst);
    let _ = ready.send(shell.is_some());
    let mut o = O { compositor, shm, shell, surfaces: HashMap::new() };
    loop {
        loop {
            match rx.try_recv() {
                Ok(Cmd::Show(id, band, fl)) => o.show(id, band, fl, &qh),
                Ok(Cmd::Update(id, band)) => {
                    if let Some(s) = o.surfaces.get_mut(&id) {
                        s.band = band;
                    }
                    o.draw(id, &qh);
                }
                Ok(Cmd::Hide(id)) => o.hide(id),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if !super::pump(&conn, &mut queue, &mut o, Duration::from_millis(40)) {
            return Err("the compositor closed the connection".into());
        }
    }
}

impl WlOverlay {
    fn flags(&self, id: u64) -> Option<Arc<Flags>> {
        self.flags.lock().unwrap().get(&id).cloned()
    }
}

impl Overlay for WlOverlay {
    fn show(&self, band: Arc<Band>) -> Option<u64> {
        if !self.has_shell.load(Ordering::SeqCst) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let fl = Arc::new(Flags::default());
        fl.alive.store(true, Ordering::SeqCst);
        self.flags.lock().unwrap().insert(id, fl.clone());
        self.tx.lock().unwrap().send(Cmd::Show(id, band, fl)).ok()?;
        Some(id)
    }
    fn update(&self, id: u64, band: Arc<Band>) {
        let _ = self.tx.lock().unwrap().send(Cmd::Update(id, band));
    }
    // The overlay layer is above every window, so there is nothing to put it above.
    fn raise(&self, _: u64) {}
    fn hide(&self, id: u64) {
        let _ = self.tx.lock().unwrap().send(Cmd::Hide(id));
        self.flags.lock().unwrap().remove(&id);
    }
    fn alive(&self, id: u64) -> bool {
        self.flags(id).is_some_and(|f| f.alive.load(Ordering::SeqCst))
    }
    fn pressed(&self, _: u64) -> bool {
        false
    }
}
