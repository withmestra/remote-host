// SPDX-License-Identifier: AGPL-3.0-only
//! Pointer and keyboard through wlroots' `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1`, which cage hands to its seat. uinput is
//! not used: it needs root. The devices are made when the first event comes and destroyed when the session ends, which takes the cursor off
//! the screen. wlroots frees the keys of a keyboard that goes and not the buttons of a pointer, so the session releases both first.

use super::shm::Shm;
use crate::input::{Event, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_RIGHTALT, KEY_RIGHTCTRL, KEY_RIGHTSHIFT};
use crate::screen::InputSink;
use std::sync::Mutex;
use std::time::Instant;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_pointer, wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

/// A US keymap, by name: the compositor's own xkb files make it, so it is always the layout the key codes in `input` mean (evdev codes).
pub const KEYMAP: &str = "xkb_keymap {\n\
  xkb_keycodes { include \"evdev+aliases(qwerty)\" };\n\
  xkb_types { include \"complete\" };\n\
  xkb_compat { include \"complete\" };\n\
  xkb_symbols { include \"pc+us+inet(evdev)\" };\n\
};\n";

struct State;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}
impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(_: &mut Self, _: &wl_seat::WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}
delegate_noop!(State: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ignore ZwlrVirtualPointerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ignore ZwpVirtualKeyboardV1);
delegate_noop!(State: ignore wl_pointer::WlPointer);

struct Devices {
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    /// Kept: the compositor reads the keymap from this descriptor when it is made, and it is closed with the devices.
    _keymap: Shm,
    depressed: u32,
}

pub struct WlInput {
    conn: Connection,
    qh: QueueHandle<State>,
    _queue: Mutex<wayland_client::EventQueue<State>>,
    seat: wl_seat::WlSeat,
    pointers: ZwlrVirtualPointerManagerV1,
    keyboards: ZwpVirtualKeyboardManagerV1,
    devices: Mutex<Option<Devices>>,
    t0: Instant,
}

impl WlInput {
    pub fn connect() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
        let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|e| format!("registry: {e}"))?;
        let qh = queue.handle();
        let seat = globals.bind(&qh, 1..=7, ()).map_err(|_| "no seat".to_owned())?;
        let pointers = globals.bind(&qh, 1..=2, ()).map_err(|_| "the compositor has no virtual pointer".to_owned())?;
        let keyboards = globals.bind(&qh, 1..=1, ()).map_err(|_| "the compositor has no virtual keyboard".to_owned())?;
        Ok(Self { conn, qh, _queue: Mutex::new(queue), seat, pointers, keyboards, devices: Mutex::new(None), t0: Instant::now() })
    }

    fn make(&self) -> Result<Devices, String> {
        let pointer = self.pointers.create_virtual_pointer(Some(&self.seat), &self.qh, ());
        let keyboard = self.keyboards.create_virtual_keyboard(&self.seat, &self.qh, ());
        let mut km = Shm::new(KEYMAP.len() + 1)?;
        km.bytes_mut()[..KEYMAP.len()].copy_from_slice(KEYMAP.as_bytes());
        keyboard.keymap(1, km.fd(), km.len() as u32); // 1: xkb_v1
        let _ = self.conn.flush();
        Ok(Devices { pointer, keyboard, _keymap: km, depressed: 0 })
    }

    fn time(&self) -> u32 {
        self.t0.elapsed().as_millis() as u32
    }
}

fn mod_bit(code: u32) -> u32 {
    match code {
        KEYMOD_SHIFT_L | KEYMOD_SHIFT_R => 1,
        KEYMOD_CTRL_L | KEYMOD_CTRL_R => 4,
        KEYMOD_ALT_L | KEYMOD_ALT_R => 8,
        125 | 126 => 64, // Super
        _ => 0,
    }
}
const KEYMOD_SHIFT_L: u32 = KEY_LEFTSHIFT;
const KEYMOD_SHIFT_R: u32 = KEY_RIGHTSHIFT;
const KEYMOD_CTRL_L: u32 = KEY_LEFTCTRL;
const KEYMOD_CTRL_R: u32 = KEY_RIGHTCTRL;
const KEYMOD_ALT_L: u32 = KEY_LEFTALT;
const KEYMOD_ALT_R: u32 = KEY_RIGHTALT;

impl InputSink for WlInput {
    fn play(&self, e: Event, width: u32, height: u32) {
        let mut g = self.devices.lock().unwrap();
        if g.is_none() {
            match self.make() {
                Ok(d) => *g = Some(d),
                Err(why) => {
                    eprintln!("mestra remote: no virtual input: {why}");
                    return;
                }
            }
        }
        // Seat and delete-id events nobody reads would pile up until the compositor drops the client.
        if let Ok(mut q) = self._queue.try_lock() {
            if let Some(guard) = q.prepare_read() {
                let _ = guard.read(); // nothing to read is an Err too, and not one that matters here
            }
            let _ = q.dispatch_pending(&mut State);
        }
        let d = g.as_mut().expect("made above");
        let t = self.time();
        match e {
            Event::Move { x, y } => {
                d.pointer.motion_absolute(t, x.clamp(0, width as i32 - 1) as u32, y.clamp(0, height as i32 - 1) as u32, width, height);
                d.pointer.frame();
            }
            Event::Button { code, down } => {
                d.pointer.button(t, code, if down { wl_pointer::ButtonState::Pressed } else { wl_pointer::ButtonState::Released });
                d.pointer.frame();
            }
            Event::Scroll { h, v } => {
                // The viewer's sign is positive for up; Wayland's axis is positive for down. One notch is 15 units.
                if v != 0 {
                    d.pointer.axis_discrete(t, wl_pointer::Axis::VerticalScroll, -f64::from(v) * 15.0, -v);
                }
                if h != 0 {
                    d.pointer.axis_discrete(t, wl_pointer::Axis::HorizontalScroll, f64::from(h) * 15.0, h);
                }
                d.pointer.frame();
            }
            Event::Key { code, down } => {
                d.keyboard.key(t, code, u32::from(down));
                let bit = mod_bit(code);
                if bit != 0 {
                    d.depressed = if down { d.depressed | bit } else { d.depressed & !bit };
                    d.keyboard.modifiers(d.depressed, 0, 0, 0);
                }
            }
        }
        let _ = self.conn.flush();
    }

    fn reset(&self) {
        if let Some(d) = self.devices.lock().unwrap().take() {
            d.keyboard.destroy();
            d.pointer.destroy();
            let _ = self.conn.flush();
        }
    }
}
