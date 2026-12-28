//! A fake X server for tests: enough of the protocol to drive deskmage's
//! X11 code over a socket pair, recording what it is asked to do. It
//! answers the requests deskmage makes (keyboard map, XTEST, XInput2,
//! EWMH properties, images) from a shared [`State`]; anything else gets
//! a `BadRequest` error, so a test fails instead of hanging.
//!
//! One app has the focus. As real ones do, it looks up what a pressed key
//! types only when it comes to it ([`State::read`]).

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use x11rb::rust_connection::{DefaultStream, RustConnection};
use x11rb_protocol::protocol::{Request, randr, render, xinput, xkb, xproto, xtest};
use x11rb_protocol::x11_utils::{
    ExtInfoProvider, ExtensionInformation, RequestHeader, Serialize, TryParse,
};

use crate::keys::keysym;
use crate::layout::keysyms;

pub const ROOT: u32 = 0x100;
pub const ROOT_VISUAL: u32 = 0x21;
/// A 32-bit visual, for translucent windows.
pub const ARGB_VISUAL: u32 = 0x22;
pub const WIDTH: u16 = 1920;
pub const HEIGHT: u16 = 1080;
pub const MIN_KEYCODE: u8 = 8;
pub const MAX_KEYCODE: u8 = 255;
pub const PER: u8 = 2;
/// Modifiers, as X11 counts them.
pub const SHIFT: u16 = 1;
pub const CAPS_LOCK: u16 = 2;
const MOD5: u16 = 0x80;
/// First atom id handed out (the predefined ones are below 69).
const FIRST_ATOM: u32 = 1000;

const EXTENSIONS: [(&str, u8, u8, u8); 7] = [
    ("XTEST", 132, 0, 0),
    (xinput::X11_EXTENSION_NAME, 131, 66, 129),
    ("RANDR", 140, 89, 147),
    ("RENDER", 139, 0, 142),
    ("XKEYBOARD", 135, 85, 137),
    ("SHAPE", 128, 64, 0),
    ("DAMAGE", 143, 91, 151),
];

struct Ext;

impl ExtInfoProvider for Ext {
    fn get_from_major_opcode(&self, major: u8) -> Option<(&str, ExtensionInformation)> {
        EXTENSIONS.iter().find(|e| e.1 == major).map(info)
    }
    fn get_from_event_code(&self, code: u8) -> Option<(&str, ExtensionInformation)> {
        EXTENSIONS
            .iter()
            .find(|e| e.2 != 0 && e.2 == code)
            .map(info)
    }
    fn get_from_error_code(&self, code: u8) -> Option<(&str, ExtensionInformation)> {
        EXTENSIONS.iter().find(|e| e.3 == code).map(info)
    }
}

fn info(e: &(&'static str, u8, u8, u8)) -> (&'static str, ExtensionInformation) {
    (
        e.0,
        ExtensionInformation {
            major_opcode: e.1,
            first_event: e.2,
            first_error: e.3,
        },
    )
}

/// The XInput major opcode, for events the test sends.
pub fn xinput_opcode() -> u8 {
    EXTENSIONS[1].1
}

/// What the fake display holds.
#[derive(Debug)]
pub struct State {
    /// What deskmage asked for, in order (input and the like).
    pub log: Vec<String>,
    /// What is on each key from `MIN_KEYCODE` on, by layout and level.
    pub keys: Vec<Vec<Vec<u32>>>,
    /// Without it, the server has only the old kind of keyboard map.
    pub xkb: bool,
    /// Has the client turned it on, and which changes of the keyboard has it
    /// asked to hear of since: one of a key, another layout?
    xkb_used: bool,
    pub hears_keys: bool,
    hears_layouts: bool,
    /// The modifiers that are locked.
    pub locked: u16,
    /// The keys that are down.
    down: Vec<u8>,
    /// Presses that the app has not come to: the key, the modifiers and the
    /// layout.
    presses: Vec<(u8, u16, u8)>,
    /// What the app has read, by what was on the keys when it did (`∅`:
    /// nothing).
    pub read: String,
    /// The windows that do not answer when they are asked whether they are
    /// alive. Any other has read everything before the question then.
    pub hangs: Vec<u32>,
    /// What they will say once they come to it ([`FakeX::comes_round`]).
    unanswered: Vec<Vec<u8>>,
    /// Answers go out as Qt sends them: to who hears of the root window
    /// itself, and not of its children.
    pub answers_as_qt: bool,
    /// 32-bit properties: (window, atom) → (type, values).
    pub props: HashMap<(u32, u32), (u32, Vec<u32>)>,
    atoms: Vec<String>,
    pub pointer: (i16, i16),
    /// XInput devices: id and name.
    pub devices: Vec<(u16, String)>,
    /// Monitors: x, y, width, height.
    pub monitors: Vec<(i16, i16, u16, u16)>,
    /// Pixel at (x, y) of the screen, as B, G, R, X.
    pub pixel: fn(u32, u32) -> [u8; 4],
    /// The active layout (XKB group).
    pub group: u8,
    /// Top-level windows: id, x, y, width, height, mapped.
    pub windows: Vec<(u32, i16, i16, u16, u16, bool)>,
    /// Those of them that the window manager leaves alone.
    pub override_redirect: Vec<u32>,
    /// Windows in others, which they fill: the outer one, then the inner.
    pub inner: Vec<(u32, u32)>,
    /// Top-level windows that let clicks through but for as many pixels at
    /// their left.
    pub lets_through: Vec<(u32, u16)>,
    /// An app (one with an open menu) keeps the keyboard to itself.
    pub keyboard_held: bool,
    /// The compositing manager's selection owner (0: none runs).
    pub cm_owner: u32,
    /// Who holds the desktop's settings (0: nobody).
    pub settings_owner: u32,
    /// Images put: x, y, width, height, pixels (B, G, R, A).
    pub images: Vec<(i16, i16, u16, u16, Vec<u8>)>,
    /// The last shape set, by kind (0 bounding, 2 input): x, y, w, h.
    pub shapes: HashMap<u8, Vec<(i16, i16, u16, u16)>>,
    /// The client that asked for DAMAGE events, and its request count.
    damage_to: Option<Client>,
    /// The one that asked for the root window's property changes.
    properties_to: Option<Client>,
    /// The one that hears what is sent to the root window, and what it hears.
    answers_to: Option<(Client, xproto::EventMask)>,
    /// The time, by the server's clock.
    pub time: u32,
    /// What launchers have said of apps that start, message by message.
    pub announced: Vec<String>,
    /// Messages of theirs of which more parts are to come, by the window.
    announcing: HashMap<u32, Vec<u8>>,
}

/// A client's end of the socket, for events, and its last request number.
type Client = (Arc<Mutex<UnixStream>>, Arc<AtomicU16>);

/// Send `event` to a client (its sequence number is filled in).
fn send_to((writer, seq): &Client, mut event: Vec<u8>) {
    event[2..4].copy_from_slice(&seq.load(Ordering::SeqCst).to_ne_bytes());
    fix_length(&mut event);
    let _ = writer.lock().unwrap().write_all(&event);
}

impl Default for State {
    fn default() -> Self {
        State {
            log: Vec::new(),
            keys: vec![Vec::new(); usize::from(MAX_KEYCODE - MIN_KEYCODE) + 1],
            xkb: true,
            xkb_used: false,
            hears_keys: false,
            hears_layouts: false,
            locked: 0,
            down: Vec::new(),
            presses: Vec::new(),
            read: String::new(),
            hangs: Vec::new(),
            unanswered: Vec::new(),
            answers_as_qt: false,
            props: HashMap::new(),
            atoms: Vec::new(),
            pointer: (0, 0),
            devices: Vec::new(),
            monitors: vec![(0, 0, WIDTH, HEIGHT)],
            pixel: |_, _| [0, 0, 0, 0],
            group: 0,
            windows: Vec::new(),
            override_redirect: Vec::new(),
            inner: Vec::new(),
            lets_through: Vec::new(),
            keyboard_held: false,
            cm_owner: 0,
            settings_owner: 0,
            images: Vec::new(),
            shapes: HashMap::new(),
            damage_to: None,
            properties_to: None,
            answers_to: None,
            time: 0,
            announced: Vec::new(),
            announcing: HashMap::new(),
        }
    }
}

/// The kinds of key: which modifiers count, and the levels they give. As XKB
/// has them for one, two and four levels, and for letters, on which Caps Lock
/// is as Shift.
const KINDS: [(u16, &[(u16, u8)]); 5] = [
    (0, &[]),
    (SHIFT, &[(SHIFT, 1)]),
    (SHIFT | CAPS_LOCK, &[(SHIFT, 1), (CAPS_LOCK, 1)]),
    (SHIFT | MOD5, &[(SHIFT, 1), (MOD5, 2), (SHIFT | MOD5, 3)]),
    (
        SHIFT | CAPS_LOCK | MOD5,
        &[
            (SHIFT, 1),
            (CAPS_LOCK, 1),
            (MOD5, 2),
            (SHIFT | MOD5, 3),
            (CAPS_LOCK | MOD5, 2),
            (SHIFT | CAPS_LOCK | MOD5, 3),
        ],
    ),
];

fn kind(levels: &[u32]) -> usize {
    let small = levels
        .first()
        .map(|s| letter(*s).to_uppercase().to_string());
    let both = small == levels.get(1).map(|s| letter(*s).to_string());
    let both = both && levels.first() != levels.get(1);
    match (levels.len(), both) {
        (0 | 1, _) => 0,
        (2, false) => 1,
        (2, true) => 2,
        (_, false) => 3,
        (_, true) => 4,
    }
}

/// What the keysym `sym` types.
fn letter(sym: u32) -> char {
    match sym {
        0 => '∅',
        keysym::RETURN => '\n',
        0x20..=0xff => char::from(sym as u8),
        0x0100_0000.. => char::from_u32(sym - 0x0100_0000).unwrap(),
        0x100..=0x20ff => ('\u{100}'..='\u{2fff}')
            .find(|c| keysyms(*c).any(|s| s == sym))
            .unwrap_or('?'),
        _ => '?',
    }
}

/// The modifier that a key with `sym` is.
fn modifier(sym: u32) -> u16 {
    match sym {
        keysym::SHIFT_L => SHIFT,
        keysym::CONTROL_L => 4,
        keysym::ALT_L => 8,
        keysym::SUPER_L => 0x40,
        keysym::LEVEL3_SHIFT => MOD5,
        _ => 0,
    }
}

impl State {
    /// An app has sent this to the root window.
    fn answer(&self, event: Vec<u8>) {
        let hears = match self.answers_as_qt {
            true => xproto::EventMask::STRUCTURE_NOTIFY,
            false => xproto::EventMask::SUBSTRUCTURE_NOTIFY,
        };
        if let Some((to, _)) = self.answers_to.as_ref().filter(|a| a.1.contains(hears)) {
            send_to(to, event);
        }
    }

    /// A part of a message about an app that starts.
    fn announce(&mut self, e: &xproto::ClientMessageEvent, begins: bool) {
        let said = self.announcing.entry(e.window).or_default();
        if begins {
            said.clear();
        }
        said.extend(e.data.as_data8());
        if let Some(end) = said.iter().position(|b| *b == 0) {
            let text = String::from_utf8_lossy(&said[..end]).into_owned();
            self.announcing.remove(&e.window);
            self.announced.push(text);
        }
    }

    /// The pixel last put at (x, y), if any.
    pub fn drawn(&self, x: i16, y: i16) -> Option<[u8; 4]> {
        self.images.iter().rev().find_map(|(ix, iy, w, h, data)| {
            let (dx, dy) = (i32::from(x) - i32::from(*ix), i32::from(y) - i32::from(*iy));
            (dx >= 0 && dy >= 0 && dx < i32::from(*w) && dy < i32::from(*h)).then(|| {
                let i = (dy as usize * usize::from(*w) + dx as usize) * 4;
                [data[i], data[i + 1], data[i + 2], data[i + 3]]
            })
        })
    }

    /// Is (x, y) inside the last shape of `kind`?
    pub fn shaped(&self, kind: u8, x: i16, y: i16) -> bool {
        self.shapes.get(&kind).is_some_and(|rs| {
            rs.iter().any(|(rx, ry, w, h)| {
                x >= *rx
                    && y >= *ry
                    && i32::from(x) < i32::from(*rx) + i32::from(*w)
                    && i32::from(y) < i32::from(*ry) + i32::from(*h)
            })
        })
    }

    /// The top-level window shown at a place (0: none). The last of
    /// `windows` is the topmost.
    fn window_at(&self, (x, y): (i16, i16)) -> u32 {
        let within = |v: i16, from: i16, size: u16| {
            (0..i32::from(size)).contains(&(i32::from(v) - i32::from(from)))
        };
        let takes = |w: u32, all: u16| {
            let some = self.lets_through.iter().find(|l| l.0 == w);
            some.map_or(all, |l| l.1)
        };
        let mut from_the_top = self.windows.iter().rev();
        from_the_top
            .find(|w| w.5 && within(x, w.1, takes(w.0, w.3)) && within(y, w.2, w.4))
            .map_or(0, |w| w.0)
    }

    /// Keycode `kc` produces `syms` (unshifted, shifted).
    pub fn map_key(&mut self, kc: u8, syms: [u32; 2]) {
        self.keys[usize::from(kc - MIN_KEYCODE)] = match syms {
            [0, 0] => Vec::new(),
            [plain, 0] => vec![vec![plain]],
            both => vec![both.to_vec()],
        };
    }

    /// Keycode `kc` has in each of `layouts` these letters, from level to
    /// level, by the names that layouts use. `⇧`, `⌃` and `⇮` are Shift,
    /// Control and AltGr, and `·` is nothing.
    pub fn map_letters(&mut self, kc: u8, layouts: &[&str]) {
        let sym = |c| match c {
            '⇧' => keysym::SHIFT_L,
            '⌃' => keysym::CONTROL_L,
            '⌘' => keysym::SUPER_L,
            '⇮' => keysym::LEVEL3_SHIFT,
            '·' => 0,
            c => keysyms(c).last().unwrap(),
        };
        let of = |l: &&str| l.chars().map(sym).collect();
        self.keys[usize::from(kc - MIN_KEYCODE)] = layouts.iter().map(of).collect();
    }

    /// What a key has in the layout `group`.
    fn on(&self, kc: u8, group: u8) -> &[u32] {
        let layouts = &self.keys[usize::from(kc - MIN_KEYCODE)];
        let at = usize::from(group).checked_rem(layouts.len());
        at.map_or(&[], |at| &layouts[at])
    }

    fn held(&self) -> u16 {
        let which = |kc: &u8| self.on(*kc, self.group).first().map_or(0, |s| modifier(*s));
        self.down.iter().map(which).fold(self.locked, |a, m| a | m)
    }

    /// The app comes to the keys that were pressed, and looks up what is on
    /// them.
    pub fn reads(&mut self) {
        for (kc, held, group) in std::mem::take(&mut self.presses) {
            let syms = self.on(kc, group);
            let (counts, levels) = KINDS[kind(syms)];
            let level = levels.iter().find(|(m, _)| *m == held & counts);
            let sym = syms.get(level.map_or(0, |(_, l)| usize::from(*l)));
            self.read.push(letter(sym.copied().unwrap_or(0)));
        }
    }

    pub fn atom(&mut self, name: &str) -> u32 {
        // The predefined atoms deskmage uses keep their numbers.
        const PREDEFINED: [(&str, u32); 6] = [
            ("CARDINAL", 6),
            ("RESOURCE_MANAGER", 23),
            ("STRING", 31),
            ("WINDOW", 33),
            ("WM_NAME", 39),
            ("WM_CLASS", 67),
        ];
        if let Some((_, a)) = PREDEFINED.iter().find(|(n, _)| *n == name) {
            return *a;
        }
        let i = match self.atoms.iter().position(|a| a == name) {
            Some(i) => i,
            None => {
                self.atoms.push(name.to_string());
                self.atoms.len() - 1
            }
        };
        FIRST_ATOM + i as u32
    }

    pub fn set_prop(&mut self, window: u32, name: &str, ty: u32, values: Vec<u32>) {
        let a = self.atom(name);
        self.props.insert((window, a), (ty, values));
    }

    /// A property that is text (padded to whole words with NULs).
    pub fn set_text(&mut self, window: u32, name: &str, text: &str) {
        let word = |c: &[u8]| {
            let mut w = [0u8; 4];
            w[..c.len()].copy_from_slice(c);
            u32::from_ne_bytes(w)
        };
        let words = text.as_bytes().chunks(4).map(word).collect();
        self.set_prop(window, name, 31, words);
    }
}

pub struct FakeX {
    pub state: Arc<Mutex<State>>,
    /// Signalled after each request the display answers.
    changed: Arc<Condvar>,
    writer: Arc<Mutex<UnixStream>>,
    /// The first client's last request number: each connection numbers
    /// its own requests, and events carry their client's.
    seq: Arc<AtomicU16>,
}

impl FakeX {
    /// A display holding `state`, and a client connected to it.
    pub fn start(state: State) -> (FakeX, RustConnection) {
        let (client, server) = UnixStream::pair().unwrap();
        let state = Arc::new(Mutex::new(state));
        let writer = Arc::new(Mutex::new(server.try_clone().unwrap()));
        let seq = Arc::new(AtomicU16::new(0));
        let changed = Arc::new(Condvar::new());
        let (s, w, q, c) = (state.clone(), writer.clone(), seq.clone(), changed.clone());
        std::thread::spawn(move || serve(server, s, w, q, c));
        let (stream, _) = DefaultStream::from_unix_stream(client).unwrap();
        let conn = RustConnection::connect_to_stream(stream, 0).unwrap();
        (
            FakeX {
                state,
                changed,
                writer,
                seq,
            },
            conn,
        )
    }

    /// Another client of the same display (of the events, it gets only
    /// the DAMAGE ones it asks for).
    pub fn connect(&self) -> RustConnection {
        let (client, server) = UnixStream::pair().unwrap();
        let writer = Arc::new(Mutex::new(server.try_clone().unwrap()));
        let (s, c) = (self.state.clone(), self.changed.clone());
        std::thread::spawn(move || serve(server, s, writer, Arc::new(AtomicU16::new(0)), c));
        let (stream, _) = DefaultStream::from_unix_stream(client).unwrap();
        RustConnection::connect_to_stream(stream, 0).unwrap()
    }

    /// Wait until `ok` holds of the display (each request it answers is
    /// a chance), at most 10 s.
    pub fn wait_for(&self, what: &str, ok: impl Fn(&State) -> bool) {
        let st = self.state.lock().unwrap();
        let (st, timeout) = self
            .changed
            .wait_timeout_while(st, std::time::Duration::from_secs(10), |s| !ok(s))
            .unwrap();
        let there = !timeout.timed_out() || ok(&st);
        // The server goes on when the test fails here.
        drop(st);
        assert!(there, "timed out waiting for {what}");
    }

    pub fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.state.lock().unwrap().log)
    }

    /// Send an event to the first client.
    pub fn send(&self, event: Vec<u8>) {
        send_to(&(self.writer.clone(), self.seq.clone()), event);
    }

    /// The windows that hung come to their events, and answer all that they
    /// were asked.
    pub fn comes_round(&self) {
        let mut st = self.state.lock().unwrap();
        st.hangs.clear();
        st.reads();
        for answer in std::mem::take(&mut st.unanswered) {
            st.answer(answer);
        }
    }

    /// Someone has set another layout (`setxkbmap`). A client that has turned
    /// on XKB hears of it only if it has asked for that, and in no other way.
    pub fn mapping_changed(&self) {
        let (xkb, hears) = {
            let st = self.state.lock().unwrap();
            (st.xkb_used, st.hears_layouts)
        };
        match (xkb, hears) {
            (false, _) => self.send(mapping_notify()),
            (true, true) => self.send(new_keyboard_notify()),
            (true, false) => {}
        }
    }

    /// An XInput2 raw key event (13 press, 14 release) from `source`.
    pub fn raw_key(&self, event_type: u16, keycode: u32, source: u16) {
        self.send(
            xinput::RawKeyPressEvent {
                response_type: 35,
                extension: xinput_opcode(),
                sequence: 0,
                length: 0,
                event_type,
                deviceid: 3,
                time: 0,
                detail: keycode,
                sourceid: source,
                flags: xinput::KeyEventFlags::from(0u32),
                valuator_mask: Vec::new(),
                axisvalues: Vec::new(),
                axisvalues_raw: Vec::new(),
            }
            .serialize(),
        );
    }

    /// The screen changed: DAMAGE says so for `drawable`, to the client
    /// that asked.
    pub fn damage(&self, drawable: u32) {
        let to = self.state.lock().unwrap().damage_to.clone();
        let to = to.expect("no client asked for DAMAGE events");
        let area = xproto::Rectangle {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let e = x11rb_protocol::protocol::damage::NotifyEvent {
            response_type: 91,
            level: x11rb_protocol::protocol::damage::ReportLevel::NON_EMPTY,
            sequence: 0,
            drawable,
            damage: 0,
            timestamp: 0,
            area,
            geometry: area,
        };
        send_to(&to, <[u8; 32]>::from(e).to_vec());
    }

    /// Whether a client asked for the root window's property changes.
    pub fn properties_watched(&self) -> bool {
        self.state.lock().unwrap().properties_to.is_some()
    }

    /// The root window's property `name` changed, to the client that
    /// asked.
    pub fn root_property_changed(&self, name: &str) {
        let (to, atom) = {
            let mut st = self.state.lock().unwrap();
            (st.properties_to.clone(), st.atom(name))
        };
        let to = to.expect("no client asked for property changes");
        send_to(&to, property_notify(ROOT, atom, 0));
    }

    /// Part of `window` needs painting again.
    pub fn expose(&self, window: u32, x: u16, y: u16, width: u16, height: u16) {
        let e = xproto::ExposeEvent {
            response_type: xproto::EXPOSE_EVENT,
            sequence: 0,
            window,
            x,
            y,
            width,
            height,
            count: 0,
        };
        self.send(<[u8; 32]>::from(e).to_vec());
    }

    /// An XInput2 button press on `window` at (x, y), from `source`.
    pub fn xi_button(&self, window: u32, x: i16, y: i16, source: u16) {
        let fp = |v: i16| i32::from(v) << 16;
        self.send(
            xinput::ButtonPressEvent {
                response_type: 35,
                extension: xinput_opcode(),
                sequence: 0,
                length: 0,
                event_type: 4,
                deviceid: 2,
                time: 0,
                detail: 1,
                root: ROOT,
                event: window,
                child: 0,
                root_x: fp(x),
                root_y: fp(y),
                event_x: fp(x),
                event_y: fp(y),
                sourceid: source,
                flags: xinput::PointerEventFlags::from(0u32),
                mods: xinput::ModifierInfo {
                    base: 0,
                    latched: 0,
                    locked: 0,
                    effective: 0,
                },
                group: xinput::GroupInfo {
                    base: 0,
                    latched: 0,
                    locked: 0,
                    effective: 0,
                },
                button_mask: Vec::new(),
                valuator_mask: Vec::new(),
                axisvalues: Vec::new(),
            }
            .serialize(),
        );
    }

    /// An XInput2 raw pointer event (15 press, 16 release, 17 motion).
    pub fn raw_pointer(&self, event_type: u16, button: u32, source: u16) {
        self.send(
            xinput::RawButtonPressEvent {
                response_type: 35,
                extension: xinput_opcode(),
                sequence: 0,
                length: 0,
                event_type,
                deviceid: 2,
                time: 0,
                detail: button,
                sourceid: source,
                flags: xinput::PointerEventFlags::from(0u32),
                valuator_mask: Vec::new(),
                axisvalues: Vec::new(),
                axisvalues_raw: Vec::new(),
            }
            .serialize(),
        );
    }
}

/// Pad to whole words and set the length field of a reply or a generic
/// event (words past the first 32 bytes).
fn fix_length(bytes: &mut Vec<u8>) {
    while bytes.len() < 32 || !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let words = ((bytes.len() - 32) / 4) as u32;
    if bytes[0] == 1 || bytes[0] == 35 {
        bytes[4..8].copy_from_slice(&words.to_ne_bytes());
    }
}

fn setup() -> Vec<u8> {
    let s = xproto::Setup {
        status: 1,
        protocol_major_version: 11,
        protocol_minor_version: 0,
        length: 0,
        release_number: 1,
        resource_id_base: 0x0400_0000,
        resource_id_mask: 0x001f_ffff,
        motion_buffer_size: 0,
        maximum_request_length: 65535,
        image_byte_order: xproto::ImageOrder::LSB_FIRST,
        bitmap_format_bit_order: xproto::ImageOrder::LSB_FIRST,
        bitmap_format_scanline_unit: 32,
        bitmap_format_scanline_pad: 32,
        min_keycode: MIN_KEYCODE,
        max_keycode: MAX_KEYCODE,
        vendor: b"deskmage fake".to_vec(),
        pixmap_formats: vec![
            xproto::Format {
                depth: 24,
                bits_per_pixel: 32,
                scanline_pad: 32,
            },
            xproto::Format {
                depth: 32,
                bits_per_pixel: 32,
                scanline_pad: 32,
            },
        ],
        roots: vec![xproto::Screen {
            root: ROOT,
            default_colormap: 0x20,
            white_pixel: 0xff_ffff,
            black_pixel: 0,
            current_input_masks: xproto::EventMask::NO_EVENT,
            width_in_pixels: WIDTH,
            height_in_pixels: HEIGHT,
            width_in_millimeters: 500,
            height_in_millimeters: 280,
            min_installed_maps: 1,
            max_installed_maps: 1,
            root_visual: ROOT_VISUAL,
            backing_stores: xproto::BackingStore::NOT_USEFUL,
            save_unders: false,
            root_depth: 24,
            allowed_depths: [(24, ROOT_VISUAL), (32, ARGB_VISUAL)]
                .into_iter()
                .map(|(depth, visual_id)| xproto::Depth {
                    depth,
                    visuals: vec![xproto::Visualtype {
                        visual_id,
                        class: xproto::VisualClass::TRUE_COLOR,
                        bits_per_rgb_value: 8,
                        colormap_entries: 256,
                        red_mask: 0xff_0000,
                        green_mask: 0xff00,
                        blue_mask: 0xff,
                    }],
                })
                .collect(),
        }],
    };
    let mut bytes = s.serialize();
    let words = ((bytes.len() - 8) / 4) as u16;
    bytes[6..8].copy_from_slice(&words.to_ne_bytes());
    bytes
}

/// Serve one client: `seq` is its own request counter.
fn serve(
    mut stream: UnixStream,
    state: Arc<Mutex<State>>,
    writer: Arc<Mutex<UnixStream>>,
    seq: Arc<AtomicU16>,
    changed: Arc<Condvar>,
) {
    // The window of its own whose properties it wants to hear of.
    let mut hears_of = None;
    let mut head = [0u8; 12];
    if stream.read_exact(&mut head).is_err() {
        return;
    }
    let pad = |n: u16| usize::from(n).div_ceil(4) * 4;
    let auth =
        pad(u16::from_ne_bytes([head[6], head[7]])) + pad(u16::from_ne_bytes([head[8], head[9]]));
    let mut skip = vec![0u8; auth];
    if stream.read_exact(&mut skip).is_err() {
        return;
    }
    if writer.lock().unwrap().write_all(&setup()).is_err() {
        return;
    }
    loop {
        let mut h = [0u8; 4];
        if stream.read_exact(&mut h).is_err() {
            return;
        }
        let words = usize::from(u16::from_ne_bytes([h[2], h[3]]));
        let mut body = vec![0u8; words.saturating_sub(1) * 4];
        if stream.read_exact(&mut body).is_err() {
            return;
        }
        let header = RequestHeader {
            major_opcode: h[0],
            minor_opcode: h[1],
            remaining_length: words.saturating_sub(1) as u32,
        };
        let n = seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let mut st = state.lock().unwrap();
        // As a real server does, a changed key is announced, to the client
        // that changed it too: to one that has turned on XKB only if it has
        // asked for that.
        let mut remapped = false;
        let mut changed_property = None;
        let reply = match Request::parse(header, &body, &mut Vec::new(), &Ext) {
            Ok(r) => {
                if matches!(r, Request::DamageCreate(_)) {
                    st.damage_to = Some((writer.clone(), seq.clone()));
                }
                if let Request::ChangeWindowAttributes(c) = &r
                    && c.window == ROOT
                    && c.value_list.event_mask == Some(xproto::EventMask::PROPERTY_CHANGE)
                {
                    st.properties_to = Some((writer.clone(), seq.clone()));
                }
                if let Request::ChangeWindowAttributes(c) = &r
                    && c.window == ROOT
                    && let Some(mask) = c.value_list.event_mask
                {
                    st.answers_to = Some(((writer.clone(), seq.clone()), mask));
                }
                if let Request::CreateWindow(c) = &r
                    && c.value_list.event_mask == Some(xproto::EventMask::PROPERTY_CHANGE)
                {
                    hears_of = Some(c.wid);
                }
                if let Request::ChangeProperty(p) = &r
                    && hears_of == Some(p.window)
                {
                    changed_property = Some(property_notify(p.window, p.property, st.time));
                }
                let hears = !st.xkb_used || st.hears_keys;
                remapped = matches!(r, Request::ChangeKeyboardMapping(_)) && hears;
                answer(&mut st, r, n)
            }
            Err(e) => {
                st.log.push(format!("unparsed request {}: {e:?}", h[0]));
                Some(error(n, h[0], h[1]))
            }
        };
        drop(st);
        changed.notify_all();
        if let Some(mut bytes) = reply {
            fix_length(&mut bytes);
            if writer.lock().unwrap().write_all(&bytes).is_err() {
                return;
            }
        }
        let news = remapped.then(mapping_notify).into_iter();
        for event in news.chain(changed_property) {
            send_to(&(writer.clone(), seq.clone()), event);
        }
    }
}

/// What a server says of another layout in the words of XKB.
fn new_keyboard_notify() -> Vec<u8> {
    let e = xkb::NewKeyboardNotifyEvent {
        response_type: info(&EXTENSIONS[4]).1.first_event,
        xkb_type: xkb::NEW_KEYBOARD_NOTIFY_EVENT,
        sequence: 0,
        time: 0,
        device_id: 3,
        old_device_id: 3,
        min_key_code: MIN_KEYCODE,
        max_key_code: MAX_KEYCODE,
        old_min_key_code: MIN_KEYCODE,
        old_max_key_code: MAX_KEYCODE,
        request_major: 0,
        request_minor: 0,
        changed: xkb::NKNDetail::KEYCODES,
    };
    <[u8; 32]>::from(e).to_vec()
}

/// The event a server sends when what is on the keys changes.
fn mapping_notify() -> Vec<u8> {
    let e = xproto::MappingNotifyEvent {
        response_type: xproto::MAPPING_NOTIFY_EVENT,
        sequence: 0,
        request: xproto::Mapping::KEYBOARD,
        first_keycode: MIN_KEYCODE,
        count: MAX_KEYCODE - MIN_KEYCODE,
    };
    <[u8; 32]>::from(e).to_vec()
}

/// The event a server sends when a property of `window` changes.
fn property_notify(window: u32, atom: u32, time: u32) -> Vec<u8> {
    let e = xproto::PropertyNotifyEvent {
        response_type: xproto::PROPERTY_NOTIFY_EVENT,
        sequence: 0,
        window,
        atom,
        time,
        state: xproto::Property::NEW_VALUE,
    };
    <[u8; 32]>::from(e).to_vec()
}

fn error(seq: u16, major: u8, minor: u8) -> Vec<u8> {
    error_code(1, seq, major, minor) // BadRequest
}

fn error_code(code: u8, seq: u16, major: u8, minor: u8) -> Vec<u8> {
    let mut e = vec![0u8; 32];
    e[1] = code;
    e[2..4].copy_from_slice(&seq.to_ne_bytes());
    e[8..10].copy_from_slice(&u16::from(minor).to_ne_bytes());
    e[10] = major;
    e
}

fn answer(st: &mut State, r: Request<'_>, sequence: u16) -> Option<Vec<u8>> {
    Some(match r {
        Request::QueryExtension(q) => {
            let found = EXTENSIONS.iter().find(|e| e.0.as_bytes() == &q.name[..]);
            xproto::QueryExtensionReply {
                sequence,
                length: 0,
                present: found.is_some(),
                major_opcode: found.map_or(0, |e| e.1),
                first_event: found.map_or(0, |e| e.2),
                first_error: found.map_or(0, |e| e.3),
            }
            .serialize()
            .to_vec()
        }
        Request::InternAtom(a) => xproto::InternAtomReply {
            sequence,
            length: 0,
            atom: st.atom(&String::from_utf8_lossy(&a.name)),
        }
        .serialize()
        .to_vec(),
        Request::ChangeProperty(p) => {
            let (words, _) = p.data.as_chunks::<4>();
            let values = words.iter().map(|b| u32::from_ne_bytes(*b)).collect();
            st.props.insert((p.window, p.property), (p.type_, values));
            return None;
        }
        Request::GetProperty(p) => {
            let found = st.props.get(&(p.window, p.property)).cloned();
            let (ty, values) = found.unwrap_or((0, Vec::new()));
            let values: Vec<u32> = values.into_iter().take(p.long_length as usize).collect();
            xproto::GetPropertyReply {
                format: if ty == 0 { 0 } else { 32 },
                sequence,
                length: 0,
                type_: ty,
                bytes_after: 0,
                value_len: values.len() as u32,
                value: values.iter().flat_map(|v| v.to_ne_bytes()).collect(),
            }
            .serialize()
        }
        Request::GetInputFocus(_) => xproto::GetInputFocusReply {
            revert_to: xproto::InputFocus::POINTER_ROOT,
            sequence,
            length: 0,
            focus: ROOT,
        }
        .serialize()
        .to_vec(),
        Request::GetKeyboardMapping(k) => {
            let from = usize::from(k.first_keycode - MIN_KEYCODE);
            let keys = st.keys.iter().skip(from).take(usize::from(k.count));
            let first = |k: &Vec<Vec<u32>>| {
                let on = |level: usize| k.first()?.get(level).copied();
                [on(0).unwrap_or(0), on(1).unwrap_or(0)]
            };
            xproto::GetKeyboardMappingReply {
                keysyms_per_keycode: PER,
                sequence,
                keysyms: keys.flat_map(first).collect(),
            }
            .serialize()
        }
        Request::ChangeKeyboardMapping(c) => {
            let syms: Cow<'_, [u32]> = c.keysyms;
            // One that is the same with Shift is on the key once.
            let one = syms[1] == syms[0];
            st.map_key(c.first_keycode, [syms[0], if one { 0 } else { syms[1] }]);
            st.log.push(format!(
                "ChangeKeyboardMapping {} {:#x}",
                c.first_keycode, syms[0]
            ));
            return None;
        }
        Request::QueryPointer(_) => xproto::QueryPointerReply {
            same_screen: true,
            sequence,
            length: 0,
            root: ROOT,
            child: st.window_at(st.pointer),
            root_x: st.pointer.0,
            root_y: st.pointer.1,
            win_x: st.pointer.0,
            win_y: st.pointer.1,
            mask: xproto::KeyButMask::from(0u16),
        }
        .serialize()
        .to_vec(),
        Request::CreateWindow(c) => {
            if c.value_list.override_redirect.is_some_and(|v| v != 0) {
                st.log.push(format!(
                    "CreateWindow override depth {} visual {:#x}",
                    c.depth, c.visual
                ));
            }
            return None;
        }
        Request::SendEvent(s) => {
            let (mut e, _) = xproto::ClientMessageEvent::try_parse(&s.event[..]).unwrap();
            let to = s.destination;
            if e.data.as_data32()[0] == st.atom("_NET_WM_PING") {
                st.log.push(format!("Ping {to:#x}"));
                // It sends the question back, by way of the root window.
                (e.response_type, e.window) = (0x80 | e.response_type, ROOT);
                let answer = <[u8; 32]>::from(e).to_vec();
                if st.hangs.contains(&to) {
                    st.unanswered.push(answer);
                    return None;
                }
                st.reads();
                st.answer(answer);
                return None;
            }
            let name = st.atoms[(e.type_ - FIRST_ATOM) as usize].clone();
            if name.starts_with("_NET_STARTUP_INFO") {
                assert_eq!((e.format, to), (8, ROOT));
                assert_eq!(s.event_mask, xproto::EventMask::PROPERTY_CHANGE);
                st.announce(&e, name.ends_with("_BEGIN"));
                return None;
            }
            let line = format!(
                "{name} {:#x} {} to {to:#x}",
                e.window,
                e.data.as_data32()[0]
            );
            st.log.push(line);
            return None;
        }
        Request::ChangeWindowAttributes(_)
        | Request::CreateColormap(_)
        | Request::CreateGC(_)
        | Request::FreeGC(_)
        | Request::FreeColormap(_) => return None,
        Request::MapWindow(m) => {
            st.log.push(format!("MapWindow {:#x}", m.window));
            return None;
        }
        Request::UnmapWindow(u) => {
            st.log.push(format!("UnmapWindow {:#x}", u.window));
            return None;
        }
        Request::DestroyWindow(d) => {
            st.log.push(format!("DestroyWindow {:#x}", d.window));
            return None;
        }
        Request::ConfigureWindow(c) => {
            if c.value_list.stack_mode == Some(xproto::StackMode::ABOVE) {
                st.log.push("Raise".to_string());
            }
            return None;
        }
        Request::PutImage(p) => {
            st.log.push(format!(
                "PutImage {} {} {}x{}",
                p.dst_x, p.dst_y, p.width, p.height
            ));
            st.images
                .push((p.dst_x, p.dst_y, p.width, p.height, p.data.to_vec()));
            return None;
        }
        Request::GetSelectionOwner(g) => {
            let name = g
                .selection
                .checked_sub(FIRST_ATOM)
                .and_then(|i| st.atoms.get(i as usize))
                .cloned()
                .unwrap_or_default();
            xproto::GetSelectionOwnerReply {
                sequence,
                length: 0,
                owner: if name.starts_with("_NET_WM_CM_S") {
                    st.cm_owner
                } else if name.starts_with("_XSETTINGS_S") {
                    st.settings_owner
                } else {
                    0
                },
            }
            .serialize()
            .to_vec()
        }
        Request::DamageQueryVersion(_) => x11rb_protocol::protocol::damage::QueryVersionReply {
            sequence,
            length: 0,
            major_version: 1,
            minor_version: 1,
        }
        .serialize()
        .to_vec(),
        Request::DamageCreate(d) => {
            st.log.push(format!("DamageCreate {:#x}", d.drawable));
            return None;
        }
        Request::DamageSubtract(_) => {
            st.log.push("DamageSubtract".into());
            return None;
        }
        Request::ShapeQueryVersion(_) => x11rb_protocol::protocol::shape::QueryVersionReply {
            sequence,
            length: 0,
            major_version: 1,
            minor_version: 1,
        }
        .serialize()
        .to_vec(),
        Request::ShapeRectangles(r) => {
            let kind = u8::from(r.destination_kind);
            let name = if kind == 2 { "Input" } else { "Bounding" };
            st.log.push(format!("Shape {name} {}", r.rectangles.len()));
            st.shapes.insert(
                kind,
                r.rectangles
                    .iter()
                    .map(|r| (r.x, r.y, r.width, r.height))
                    .collect(),
            );
            return None;
        }
        Request::GetImage(g) => {
            let mut data = Vec::with_capacity(usize::from(g.width) * usize::from(g.height) * 4);
            for y in 0..u32::from(g.height) {
                for x in 0..u32::from(g.width) {
                    data.extend_from_slice(&(st.pixel)(
                        (i32::from(g.x) + x as i32) as u32,
                        (i32::from(g.y) + y as i32) as u32,
                    ));
                }
            }
            st.log
                .push(format!("GetImage {} {} {}x{}", g.x, g.y, g.width, g.height));
            xproto::GetImageReply {
                depth: 24,
                sequence,
                visual: ROOT_VISUAL,
                data,
            }
            .serialize()
        }
        Request::RandrQueryVersion(_) => randr::QueryVersionReply {
            sequence,
            length: 0,
            major_version: 1,
            minor_version: 6,
        }
        .serialize()
        .to_vec(),
        Request::RandrGetMonitors(_) => {
            let monitors = st
                .monitors
                .iter()
                .enumerate()
                .map(|(i, m)| randr::MonitorInfo {
                    name: 0,
                    primary: i == 0,
                    automatic: true,
                    x: m.0,
                    y: m.1,
                    width: m.2,
                    height: m.3,
                    width_in_millimeters: 500,
                    height_in_millimeters: 280,
                    outputs: vec![],
                })
                .collect();
            randr::GetMonitorsReply {
                sequence,
                length: 0,
                timestamp: 0,
                n_outputs: 0,
                monitors,
            }
            .serialize()
        }
        Request::GetWindowAttributes(g) => {
            let Some(w) = st.windows.iter().find(|w| w.0 == g.window) else {
                return Some(error_code(
                    3,
                    sequence,
                    xproto::GET_WINDOW_ATTRIBUTES_REQUEST,
                    0,
                ));
            };
            xproto::GetWindowAttributesReply {
                backing_store: xproto::BackingStore::NOT_USEFUL,
                sequence,
                length: 0,
                visual: ROOT_VISUAL,
                class: xproto::WindowClass::INPUT_OUTPUT,
                bit_gravity: xproto::Gravity::BIT_FORGET,
                win_gravity: xproto::Gravity::NORTH_WEST,
                backing_planes: 0,
                backing_pixel: 0,
                save_under: false,
                map_is_installed: true,
                map_state: if w.5 {
                    xproto::MapState::VIEWABLE
                } else {
                    xproto::MapState::UNMAPPED
                },
                override_redirect: st.override_redirect.contains(&g.window),
                colormap: 0x20,
                all_event_masks: xproto::EventMask::NO_EVENT,
                your_event_mask: xproto::EventMask::NO_EVENT,
                do_not_propagate_mask: xproto::EventMask::NO_EVENT,
            }
            .serialize()
            .to_vec()
        }
        Request::GetGeometry(g) => {
            let w = st.windows.iter().find(|w| w.0 == g.drawable).copied();
            let (x, y, width, height) = w.map_or((0, 0, WIDTH, HEIGHT), |w| (w.1, w.2, w.3, w.4));
            xproto::GetGeometryReply {
                depth: 24,
                sequence,
                length: 0,
                root: ROOT,
                x,
                y,
                width,
                height,
                border_width: 0,
            }
            .serialize()
            .to_vec()
        }
        Request::TranslateCoordinates(t) => {
            let w = st.windows.iter().find(|w| w.0 == t.src_window).copied();
            let (x, y) = w.map_or((0, 0), |w| (w.1, w.2));
            let at = (x + t.src_x, y + t.src_y);
            let child = match t.dst_window {
                ROOT => st.window_at(at),
                outer => {
                    let inner = st.inner.iter().find(|w| w.0 == outer);
                    inner.map_or(0, |w| w.1)
                }
            };
            xproto::TranslateCoordinatesReply {
                same_screen: true,
                sequence,
                length: 0,
                child,
                dst_x: at.0,
                dst_y: at.1,
            }
            .serialize()
            .to_vec()
        }
        Request::QueryTree(_) => xproto::QueryTreeReply {
            sequence,
            length: 0,
            root: ROOT,
            parent: 0,
            children: st.windows.iter().map(|w| w.0).collect(),
        }
        .serialize(),
        Request::GrabKeyboard(_) => {
            let status = if st.keyboard_held {
                xproto::GrabStatus::ALREADY_GRABBED
            } else {
                st.log.push("GrabKeyboard".into());
                xproto::GrabStatus::SUCCESS
            };
            xproto::GrabKeyboardReply {
                status,
                sequence,
                length: 0,
            }
            .serialize()
            .to_vec()
        }
        Request::UngrabKeyboard(_) => {
            st.log.push("UngrabKeyboard".into());
            return None;
        }
        Request::CreatePixmap(c) => {
            st.log
                .push(format!("CreatePixmap {}x{}", c.width, c.height));
            return None;
        }
        Request::RenderQueryVersion(_) => render::QueryVersionReply {
            sequence,
            length: 0,
            major_version: 0,
            minor_version: 11,
        }
        .serialize()
        .to_vec(),
        Request::RenderQueryPictFormats(_) => render::QueryPictFormatsReply {
            sequence,
            length: 0,
            num_depths: 1,
            num_visuals: 1,
            formats: vec![render::Pictforminfo {
                id: 0x30,
                type_: render::PictType::DIRECT,
                depth: 24,
                direct: render::Directformat {
                    red_shift: 16,
                    red_mask: 0xff,
                    green_shift: 8,
                    green_mask: 0xff,
                    blue_shift: 0,
                    blue_mask: 0xff,
                    alpha_shift: 0,
                    alpha_mask: 0,
                },
                colormap: 0,
            }],
            screens: vec![render::Pictscreen {
                fallback: 0x30,
                depths: vec![render::Pictdepth {
                    depth: 24,
                    visuals: vec![render::Pictvisual {
                        visual: ROOT_VISUAL,
                        format: 0x30,
                    }],
                }],
            }],
            subpixels: vec![render::SubPixel::UNKNOWN],
        }
        .serialize(),
        Request::RenderCreatePicture(_) => return None,
        Request::RenderSetPictureFilter(f) => {
            st.log
                .push(format!("Filter {}", String::from_utf8_lossy(&f.filter)));
            return None;
        }
        Request::RenderSetPictureTransform(t) => {
            let m = t.transform;
            st.log.push(format!(
                "Transform {} {} {} {}",
                f64::from(m.matrix11) / 65536.0,
                f64::from(m.matrix22) / 65536.0,
                f64::from(m.matrix13) / 65536.0,
                f64::from(m.matrix23) / 65536.0
            ));
            return None;
        }
        Request::RenderComposite(c) => {
            st.log.push(format!("Composite {}x{}", c.width, c.height));
            return None;
        }
        Request::XtestGetVersion(_) => xtest::GetVersionReply {
            major_version: 2,
            sequence,
            length: 0,
            minor_version: 2,
        }
        .serialize()
        .to_vec(),
        Request::XtestFakeInput(f) => {
            let what = match f.type_ {
                xproto::KEY_PRESS_EVENT => "KeyPress",
                xproto::KEY_RELEASE_EVENT => "KeyRelease",
                xproto::BUTTON_PRESS_EVENT => "ButtonPress",
                xproto::BUTTON_RELEASE_EVENT => "ButtonRelease",
                xproto::MOTION_NOTIFY_EVENT => "Motion",
                _ => "?",
            };
            if f.type_ == xproto::KEY_PRESS_EVENT {
                let is = st
                    .on(f.detail, st.group)
                    .first()
                    .map_or(0, |s| modifier(*s));
                if is == 0 {
                    let press = (f.detail, st.held(), st.group);
                    st.presses.push(press);
                }
                st.down.push(f.detail);
            } else if f.type_ == xproto::KEY_RELEASE_EVENT {
                let at = st.down.iter().position(|kc| *kc == f.detail);
                at.map(|at| st.down.remove(at));
            }
            if f.type_ == xproto::MOTION_NOTIFY_EVENT {
                st.pointer = (f.root_x, f.root_y);
                st.log.push(format!("Motion {} {}", f.root_x, f.root_y));
            } else {
                st.log.push(format!("{what} {}", f.detail));
            }
            return None;
        }
        Request::XkbUseExtension(_) => {
            st.xkb_used = st.xkb;
            xkb::UseExtensionReply {
                supported: st.xkb,
                sequence,
                length: 0,
                server_major: 1,
                server_minor: 0,
            }
            .serialize()
            .to_vec()
        }
        Request::XkbSelectEvents(s) => {
            let all = s.select_all;
            let keys = s.affect_map & s.map;
            st.hears_keys =
                all.contains(xkb::EventType::MAP_NOTIFY) && keys.contains(xkb::MapPart::KEY_SYMS);
            st.hears_layouts = all.contains(xkb::EventType::NEW_KEYBOARD_NOTIFY);
            return None;
        }
        Request::XkbGetState(_) => {
            let none = xproto::ModMask::from(0u16);
            xkb::GetStateReply {
                device_id: 3,
                sequence,
                length: 0,
                mods: st.held().into(),
                base_mods: none,
                latched_mods: none,
                locked_mods: st.locked.into(),
                group: xkb::Group::from(st.group),
                locked_group: xkb::Group::from(st.group),
                base_group: 0,
                latched_group: 0,
                compat_state: none,
                grab_mods: none,
                compat_grab_mods: none,
                lookup_mods: none,
                compat_lookup_mods: none,
                ptr_btn_state: xproto::KeyButMask::from(0u16),
            }
            .serialize()
            .to_vec()
        }
        Request::XkbGetMap(_) => {
            let types = KINDS.iter().map(|(counts, levels)| xkb::KeyType {
                mods_mask: (*counts).into(),
                num_levels: levels.iter().map(|l| l.1 + 1).max().unwrap_or(1),
                map: levels
                    .iter()
                    .map(|(mods, level)| xkb::KTMapEntry {
                        active: true,
                        mods_mask: (*mods).into(),
                        level: *level,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            });
            let syms: Vec<xkb::KeySymMap> = st.keys.iter().map(on_key).collect();
            let is =
                |k: &Vec<Vec<u32>>| modifier(k.first().and_then(|l| l.first()).map_or(0, |s| *s));
            let mods = (MIN_KEYCODE..=MAX_KEYCODE).zip(&st.keys);
            let mods = mods
                .map(|(keycode, k)| (keycode, is(k)))
                .filter(|m| m.1 != 0);
            let mods: Vec<xkb::KeyModMap> = mods
                .map(|(keycode, which)| xkb::KeyModMap {
                    keycode,
                    mods: which.into(),
                })
                .collect();
            let all = MAX_KEYCODE - MIN_KEYCODE + 1;
            xkb::GetMapReply {
                device_id: 3,
                sequence,
                length: 0,
                min_key_code: MIN_KEYCODE,
                max_key_code: MAX_KEYCODE,
                first_type: 0,
                n_types: KINDS.len() as u8,
                total_types: KINDS.len() as u8,
                first_key_sym: MIN_KEYCODE,
                total_syms: syms.iter().map(|s| s.syms.len() as u16).sum(),
                n_key_syms: all,
                first_key_action: 0,
                total_actions: 0,
                n_key_actions: 0,
                first_key_behavior: 0,
                n_key_behaviors: 0,
                total_key_behaviors: 0,
                first_key_explicit: 0,
                n_key_explicit: 0,
                total_key_explicit: 0,
                first_mod_map_key: MIN_KEYCODE,
                n_mod_map_keys: all,
                total_mod_map_keys: mods.len() as u8,
                first_v_mod_map_key: 0,
                n_v_mod_map_keys: 0,
                total_v_mod_map_keys: 0,
                virtual_mods: xkb::VMod::default(),
                map: xkb::GetMapMap {
                    types_rtrn: Some(types.collect()),
                    syms_rtrn: Some(syms),
                    modmap_rtrn: Some(mods),
                    ..Default::default()
                },
            }
            .serialize()
        }
        Request::XinputXIQueryVersion(_) => xinput::XIQueryVersionReply {
            sequence,
            length: 0,
            major_version: 2,
            minor_version: 3,
        }
        .serialize()
        .to_vec(),
        Request::XinputXIQueryDevice(_) => xinput::XIQueryDeviceReply {
            sequence,
            length: 0,
            infos: st
                .devices
                .iter()
                .map(|(id, name)| xinput::XIDeviceInfo {
                    deviceid: *id,
                    type_: xinput::DeviceType::SLAVE_KEYBOARD,
                    attachment: 3,
                    enabled: true,
                    name: name.as_bytes().to_vec(),
                    classes: vec![],
                })
                .collect(),
        }
        .serialize(),
        Request::XinputXISelectEvents(s) => {
            st.log.push(format!("XISelectEvents {}", s.window));
            return None;
        }
        other => {
            st.log.push(format!("unanswered {other:?}"));
            return Some(error(sequence, 0, 0));
        }
    })
}

/// A key as the XKB extension tells of it.
fn on_key(layouts: &Vec<Vec<u32>>) -> xkb::KeySymMap {
    let width = layouts.iter().map(Vec::len).max().unwrap_or(0);
    let full = |l: &Vec<u32>| {
        let syms = l.iter().copied().chain(std::iter::repeat(0));
        syms.take(width).collect::<Vec<_>>()
    };
    let mut kt_index = [0; 4];
    for (at, l) in kt_index.iter_mut().zip(layouts) {
        *at = kind(l) as u8;
    }
    xkb::KeySymMap {
        kt_index,
        group_info: layouts.len() as u8,
        width: width as u8,
        syms: layouts.iter().flat_map(full).collect(),
    }
}
