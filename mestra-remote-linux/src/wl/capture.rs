// SPDX-License-Identifier: AGPL-3.0-only
//! Screen capture: `zwlr_screencopy_manager_v1` into a `wl_shm` buffer, as the Player's own `presentc/shot.c` does for still pictures,
//! here in a loop. The picture is the composed output, the same pixels the screen shows, which is what the notice check relies on.
//! `copy_with_damage` waits for something to change, so a still screen costs nothing; after [`QUIET`] with no change a plain `copy`
//! takes a picture anyway, so the notice check always has a recent one. One picture is taken at the start, for the screen's size, and then
//! the loop **parks** until a session (or a notice being put up) holds a claim on the hub: a screen nobody watches is not read back.

use super::shm::Shm;
use crate::frame::Hub;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1;

/// With no change on the screen this long, a picture is taken anyway.
const QUIET: Duration = Duration::from_secs(2);
/// No picture is asked for more often than this: nothing sends more than 30 a second.
const MIN_GAP: Duration = Duration::from_millis(33);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Want {
    format: wl_shm::Format,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Default)]
struct Cap {
    want: Option<Want>,
    buffer_done: bool,
    y_invert: bool,
    outcome: Option<bool>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Cap {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for Cap {
    fn event(s: &mut Self, _: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::Event as E;
        match event {
            E::Buffer { format, width, height, stride } => {
                if let WEnum::Value(format) = format {
                    s.want = Some(Want { format, width, height, stride });
                }
            }
            E::BufferDone => s.buffer_done = true,
            E::Flags { flags } => s.y_invert = matches!(flags, WEnum::Value(f) if f.contains(zwlr_screencopy_frame_v1::Flags::YInvert)),
            E::Ready { .. } => s.outcome = Some(true),
            E::Failed => s.outcome = Some(false),
            _ => {}
        }
    }
}

delegate_noop!(Cap: ignore wl_shm::WlShm);
delegate_noop!(Cap: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Cap: ignore wl_buffer::WlBuffer);
delegate_noop!(Cap: ignore wl_output::WlOutput);
delegate_noop!(Cap: ignore ZwlrScreencopyManagerV1);

/// Starts the capture thread and returns when the first picture is in: its size is the screen's.
pub fn start(hub: Arc<Hub>) -> Result<(Box<dyn Fn() + Send>, (u32, u32)), String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let flag = stop.clone();
    std::thread::spawn(move || {
        let r = run(&hub, &flag, &tx);
        if let Err(e) = r {
            let _ = tx.send(Err(e.clone()));
            eprintln!("mestra remote: screen capture ended: {e}");
        }
        hub.close();
    });
    let size = rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "no picture of the screen in 10 seconds".to_owned())??;
    Ok((Box::new(move || stop.store(true, Ordering::SeqCst)), size))
}

fn run(hub: &Arc<Hub>, stop: &AtomicBool, first: &mpsc::Sender<Result<(u32, u32), String>>) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Cap>(&conn).map_err(|e| format!("registry: {e}"))?;
    let qh = queue.handle();
    let mgr: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, ()).map_err(|_| "the compositor has no wlr-screencopy".to_owned())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(|_| "no wl_shm".to_owned())?;
    let output: wl_output::WlOutput = globals.bind(&qh, 1..=4, ()).map_err(|_| "no output".to_owned())?;
    let mut cap = Cap::default();
    let mut slot: Option<(Want, Shm, wl_buffer::WlBuffer, wl_shm_pool::WlShmPool)> = None;
    let mut sent_first = false;
    let mut last_ask = Instant::now() - MIN_GAP;
    let mut with_damage = true;
    while !stop.load(Ordering::SeqCst) {
        if sent_first && hub.wanted() == 0 {
            // Nobody is watching. The connection is still read, so a compositor that goes away is noticed now and not by the first ticket
            // it costs. When someone is watching, the first picture is a plain copy of what is there, not a wait for a change.
            if !super::pump(&conn, &mut queue, &mut cap, Duration::from_millis(100)) {
                return Err("the compositor closed the connection".into());
            }
            if hub.wanted() > 0 {
                with_damage = false;
            }
            continue;
        }
        let wait = MIN_GAP.saturating_sub(last_ask.elapsed());
        std::thread::sleep(wait);
        last_ask = Instant::now();
        cap.want = None;
        cap.buffer_done = false;
        cap.outcome = None;
        let frame = mgr.capture_output(1, &output, &qh, ());
        let damage = with_damage && frame.version() >= 2;
        // Wait for what buffer the compositor wants (and `buffer_done` from version 3).
        let until = Instant::now() + Duration::from_secs(5);
        while cap.want.is_none() || (frame.version() >= 3 && !cap.buffer_done) {
            if !super::pump(&conn, &mut queue, &mut cap, Duration::from_millis(100)) {
                return Err("the compositor closed the connection".into());
            }
            if cap.outcome == Some(false) || Instant::now() > until || stop.load(Ordering::SeqCst) {
                break;
            }
        }
        let Some(want) = cap.want else {
            frame.destroy();
            if stop.load(Ordering::SeqCst) {
                break;
            }
            return Err("the compositor did not say what buffer it wants".into());
        };
        if !matches!(want.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 | wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888) {
            return Err(format!("the screen is in a format this host does not read: {:?}", want.format));
        }
        if slot.as_ref().is_none_or(|(w, ..)| *w != want) {
            if let Some((_, _, b, p)) = slot.take() {
                b.destroy();
                p.destroy();
            }
            let len = want.stride as usize * want.height as usize;
            let mem = Shm::new(len)?;
            let pool = shm.create_pool(mem.fd(), len as i32, &qh, ());
            let buf = pool.create_buffer(0, want.width as i32, want.height as i32, want.stride as i32, want.format, &qh, ());
            slot = Some((want, mem, buf, pool));
        }
        let (_, mem, buf, _) = slot.as_ref().expect("made above");
        if damage {
            frame.copy_with_damage(buf);
        } else {
            frame.copy(buf);
        }
        // A change on the screen ends the wait; so does QUIET, after which a plain copy is asked for.
        let quiet_until = Instant::now() + QUIET;
        while cap.outcome.is_none() && !stop.load(Ordering::SeqCst) {
            if !super::pump(&conn, &mut queue, &mut cap, Duration::from_millis(100)) {
                return Err("the compositor closed the connection".into());
            }
            // Asked for a picture now (the notice's band is not in the last one), or nothing changed for QUIET: take one anyway.
            if damage && cap.outcome.is_none() && (hub.take_fresh() || Instant::now() > quiet_until) {
                break;
            }
        }
        match cap.outcome {
            Some(true) => {
                let mut data = mem.bytes()[..want.stride as usize * want.height as usize].to_vec();
                if matches!(want.format, wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888) {
                    for px in data.chunks_exact_mut(4) {
                        px.swap(0, 2);
                    }
                }
                if cap.y_invert {
                    let stride = want.stride as usize;
                    let rows = want.height as usize;
                    for y in 0..rows / 2 {
                        let (a, b) = data.split_at_mut((rows - 1 - y) * stride);
                        a[y * stride..(y + 1) * stride].swap_with_slice(&mut b[..stride]);
                    }
                }
                hub.publish(want.width, want.height, want.stride as usize, data);
                if !sent_first {
                    sent_first = true;
                    let _ = first.send(Ok((want.width, want.height)));
                }
                with_damage = true;
            }
            Some(false) => {
                // The screen changed size or the output went: ask again with the new size.
                with_damage = true;
                if let Some((_, _, b, p)) = slot.take() {
                    b.destroy();
                    p.destroy();
                }
            }
            None => {
                // Nothing changed for QUIET: this frame is abandoned and the next is a plain copy of what is there.
                frame.destroy();
                with_damage = false;
                continue;
            }
        }
        frame.destroy();
        if !damage {
            with_damage = true;
        }
    }
    Ok(())
}
