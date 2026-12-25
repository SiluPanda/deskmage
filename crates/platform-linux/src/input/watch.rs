//! Watching the user's own keyboard and pointer: what the Esc×2 kill
//! switch and the yield to a moving mouse hear.
//!
//! * X11: XInput2 raw events on the root window, from every device. An
//!   event from an XTEST device is deskmage's own (or another program's
//!   synthetic input) and is marked synthetic.
//! * Anywhere else (Wayland): the kernel's event devices,
//!   `/dev/input/event*`, which need membership of the `input` group.
//!   Synthetic input from the portal or XTEST never passes through them;
//!   virtual devices (`uinput`) are skipped. Pointer motion is the sum of
//!   relative moves (and of absolute moves for touchpads, in device
//!   units): the yield needs how far, not where.
//!
//! Without either, nothing can stop deskmage, so it does not run.

use std::collections::HashSet;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deskmage_core::geometry::Point;
use deskmage_core::platform::{PlatformError, PlatformResult, RawEventHandler, StreamHandle};
use deskmage_core::sovereignty::{RawInputEvent, RawInputKind};

use crate::keys::{evdev, evdev_key, x11_key};
use crate::poll_stop::PollStop;

/// One `struct input_event` (64-bit Linux: 24 bytes).
pub const EVENT_SIZE: usize = 24;
pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_REL: u16 = 2;
pub const EV_ABS: u16 = 3;
pub const REL_X: u16 = 0;
pub const REL_Y: u16 = 1;
pub const REL_HWHEEL: u16 = 6;
pub const REL_WHEEL: u16 = 8;
pub const REL_WHEEL_HI_RES: u16 = 11;
pub const REL_HWHEEL_HI_RES: u16 = 12;
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
/// Codes below this are keyboard keys; from it, buttons.
pub const BTN_MISC: u16 = 0x100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// The events in a read from an event device (whole records only).
pub fn parse_events(buf: &[u8]) -> Vec<InputEvent> {
    buf.as_chunks::<EVENT_SIZE>()
        .0
        .iter()
        .map(|r| InputEvent {
            kind: u16::from_le_bytes([r[16], r[17]]),
            code: u16::from_le_bytes([r[18], r[19]]),
            value: i32::from_le_bytes([r[20], r[21], r[22], r[23]]),
        })
        .collect()
}

/// One device's events as deskmage's raw input.
#[derive(Debug, Default)]
pub struct Tracker {
    pos: Point,
    abs: (Option<i32>, Option<i32>),
    moved: bool,
}

impl Tracker {
    pub fn feed(&mut self, e: InputEvent, at_ns: u64) -> Option<RawInputEvent> {
        let raw = |kind| {
            Some(RawInputEvent {
                kind,
                at_ns,
                synthetic: false,
            })
        };
        match (e.kind, e.code) {
            (EV_KEY, code) if code < BTN_MISC => {
                let key = evdev_key(code);
                match e.value {
                    0 => raw(RawInputKind::KeyUp { key }),
                    1 => raw(RawInputKind::KeyDown {
                        key,
                        autorepeat: false,
                    }),
                    2 => raw(RawInputKind::KeyDown {
                        key,
                        autorepeat: true,
                    }),
                    _ => None,
                }
            }
            (EV_KEY, code) => {
                if code == evdev::BTN_TOUCH {
                    // A finger put down again starts a new stroke.
                    self.abs = (None, None);
                }
                match e.value {
                    1 => raw(RawInputKind::MouseDown { at: self.pos }),
                    0 => raw(RawInputKind::MouseUp { at: self.pos }),
                    _ => None,
                }
            }
            (EV_REL, REL_X) => {
                self.pos.x += f64::from(e.value);
                self.moved = true;
                None
            }
            (EV_REL, REL_Y) => {
                self.pos.y += f64::from(e.value);
                self.moved = true;
                None
            }
            (EV_REL, REL_WHEEL | REL_HWHEEL | REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES) => {
                raw(RawInputKind::Scroll)
            }
            (EV_ABS, axis @ (ABS_X | ABS_Y)) => {
                let last = if axis == ABS_X {
                    &mut self.abs.0
                } else {
                    &mut self.abs.1
                };
                if let Some(prev) = last.replace(e.value) {
                    // In f64: a device's axis may span all of i32.
                    let d = f64::from(e.value) - f64::from(prev);
                    if axis == ABS_X {
                        self.pos.x += d;
                    } else {
                        self.pos.y += d;
                    }
                    self.moved = true;
                }
                None
            }
            (EV_SYN, _) if self.moved => {
                self.moved = false;
                raw(RawInputKind::MouseMoved { at: self.pos })
            }
            _ => None,
        }
    }
}

/// An event device worth watching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventDevice {
    pub node: PathBuf,
    pub name: String,
    pub keyboard: bool,
    /// It has a left button or a touch surface: it can click.
    pub clicks: bool,
}

/// A sysfs capability bitmask (hex words, most significant first).
pub fn has_bit(mask: &str, bit: usize) -> bool {
    let words: Vec<u64> = mask
        .split_whitespace()
        .filter_map(|w| u64::from_str_radix(w, 16).ok())
        .collect();
    let (word, within) = (bit / 64, bit % 64);
    words
        .len()
        .checked_sub(1 + word)
        .and_then(|i| words.get(i))
        .is_some_and(|w| w & (1 << within) != 0)
}

/// The physical event devices under `sys_input` (`/sys/class/input`),
/// with their nodes under `dev` (`/dev/input`).
pub fn event_devices(sys_input: &Path, dev: &Path) -> Vec<EventDevice> {
    let Ok(entries) = std::fs::read_dir(sys_input) else {
        return Vec::new();
    };
    let mut out: Vec<EventDevice> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with("event") {
                return None;
            }
            let real = std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path());
            if real.to_string_lossy().contains("/devices/virtual/") {
                return None;
            }
            let cap = |c: &str| {
                std::fs::read_to_string(e.path().join("device/capabilities").join(c))
                    .unwrap_or_default()
            };
            let (ev, key) = (cap("ev"), cap("key"));
            let keyboard = has_bit(&key, usize::from(evdev::KEY_ESC));
            let clicks = has_bit(&key, usize::from(evdev::BTN_LEFT))
                || has_bit(&key, usize::from(evdev::BTN_TOUCH));
            let pointer = has_bit(&ev, usize::from(EV_REL)) || has_bit(&ev, usize::from(EV_ABS));
            if !keyboard && !pointer {
                return None;
            }
            Some(EventDevice {
                node: dev.join(&name),
                name: std::fs::read_to_string(e.path().join("device/name"))
                    .map(|n| n.trim().to_string())
                    .unwrap_or_default(),
                keyboard,
                clicks,
            })
        })
        .collect();
    out.sort_by(|a, b| a.node.cmp(&b.node));
    out
}

/// How often to look for devices plugged in since (a keyboard plugged in
/// later must be able to stop deskmage too).
pub const RESCAN: Duration = Duration::from_secs(2);

/// Something to read input events from: an event device (a socket in
/// tests).
pub trait Device: Read + AsRawFd + Send {}
impl<T: Read + AsRawFd + Send> Device for T {}

/// Opens the devices that appeared since: given the nodes already open.
pub type Rescan = Box<dyn FnMut(&HashSet<PathBuf>) -> Vec<(PathBuf, Box<dyn Device>)> + Send>;

const SYS: &str = "/sys/class/input";
const DEV: &str = "/dev/input";

/// Whether [`watch_evdev`] can hear Esc Esc, before anything else is asked
/// of the user.
pub fn hears_keyboard() -> PlatformResult<()> {
    open_devices().map(drop)
}

/// The kernel's event devices that can be read, a keyboard among them.
fn open_devices() -> PlatformResult<Vec<(PathBuf, Box<dyn Device>)>> {
    let mut opened: Vec<(PathBuf, Box<dyn Device>)> = Vec::new();
    let (mut denied, mut keyboard) = (0, false);
    for d in event_devices(Path::new(SYS), Path::new(DEV)) {
        match open_nonblocking(&d.node) {
            Ok(f) => {
                keyboard |= d.keyboard;
                opened.push((d.node, Box::new(f)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => denied += 1,
            Err(_) => {}
        }
    }
    if !keyboard {
        return Err(PlatformError::PermissionDenied(if denied > 0 {
            "deskmage cannot read your keyboard, so Esc Esc could not stop it: add yourself \
             to the input group (sudo usermod -aG input $USER, then log in again), or use an \
             X11 session"
                .into()
        } else {
            "no keyboard found to hear Esc Esc on".into()
        }));
    }
    Ok(opened)
}

/// Watch the kernel's event devices. Refused when no keyboard can be read
/// (Esc Esc would go unheard).
pub fn watch_evdev(handler: RawEventHandler) -> PlatformResult<StreamHandle> {
    let opened = open_devices()?;
    let rescan: Rescan = Box::new(|open| {
        event_devices(Path::new(SYS), Path::new(DEV))
            .into_iter()
            .filter(|d| !open.contains(&d.node))
            .filter_map(|d| {
                let f = open_nonblocking(&d.node).ok()?;
                Some((d.node, Box::new(f) as Box<dyn Device>))
            })
            .collect()
    });
    spawn_reader(opened, rescan, RESCAN, handler)
}

/// A press of a physical button or touch surface (a mouse's or
/// touchpad's left button, a tap or touch): what shows a click is the
/// user's where the display server cannot tell (XWayland, where the
/// portal's synthetic clicks come from the same device as the user's).
pub fn is_physical_press(e: &InputEvent) -> bool {
    e.kind == EV_KEY && e.value == 1 && matches!(e.code, evdev::BTN_LEFT | evdev::BTN_TOUCH)
}

/// Call `on_press` at each physical press of the kernel's pointing
/// devices (see [`is_physical_press`]). Refused when none can be read.
pub fn watch_evdev_presses(on_press: Box<dyn FnMut() + Send>) -> PlatformResult<StreamHandle> {
    let open = |known: &HashSet<PathBuf>| {
        event_devices(Path::new(SYS), Path::new(DEV))
            .into_iter()
            .filter(|d| d.clicks && !known.contains(&d.node))
            .filter_map(|d| {
                let f = open_nonblocking(&d.node).ok()?;
                Some((d.node, Box::new(f) as Box<dyn Device>))
            })
            .collect::<Vec<_>>()
    };
    let opened = open(&HashSet::new());
    if opened.is_empty() {
        return Err(PlatformError::PermissionDenied(
            "deskmage cannot read your mouse or touchpad, so it could not tell your click on \
             a review card from a program's: add yourself to the input group (sudo usermod \
             -aG input $USER, then log in again), or use an X11 session"
                .into(),
        ));
    }
    spawn_presses(opened, Box::new(open), RESCAN, on_press)
}

/// As [`spawn_reader`], calling `on_press` at each physical press.
pub fn spawn_presses(
    devices: Vec<(PathBuf, Box<dyn Device>)>,
    rescan: Rescan,
    every: Duration,
    mut on_press: Box<dyn FnMut() + Send>,
) -> PlatformResult<StreamHandle> {
    spawn_events(devices, rescan, every, move |_, e, _| {
        if is_physical_press(&e) {
            on_press();
        }
    })
}

#[cfg(target_os = "linux")]
fn open_nonblocking(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    // O_NONBLOCK on Linux.
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(0o4000)
        .open(path)
}

#[cfg(not(target_os = "linux"))]
fn open_nonblocking(_path: &Path) -> std::io::Result<std::fs::File> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "event devices are Linux's",
    ))
}

const WAKE: mio::Token = mio::Token(usize::MAX);

struct Open {
    node: PathBuf,
    device: Box<dyn Device>,
    tracker: Tracker,
    /// A record split across reads.
    pending: Vec<u8>,
}

fn register(
    poll: &mio::Poll,
    devices: &mut Vec<Option<Open>>,
    node: PathBuf,
    device: Box<dyn Device>,
) {
    let token = mio::Token(devices.len());
    let fd = device.as_raw_fd();
    if poll
        .registry()
        .register(
            &mut mio::unix::SourceFd(&fd),
            token,
            mio::Interest::READABLE,
        )
        .is_ok()
    {
        devices.push(Some(Open {
            node,
            device,
            tracker: Tracker::default(),
            pending: Vec::new(),
        }));
    }
}

/// Read every device (nonblocking) on a thread of its own until the
/// handle is dropped, looking for new ones every `every`. A device that
/// goes away is dropped; the others go on.
pub fn spawn_reader(
    devices: Vec<(PathBuf, Box<dyn Device>)>,
    rescan: Rescan,
    every: Duration,
    mut handler: RawEventHandler,
) -> PlatformResult<StreamHandle> {
    spawn_events(devices, rescan, every, move |tracker, e, at| {
        if let Some(raw) = tracker.feed(e, at) {
            handler(&raw);
        }
    })
}

/// Read every device as [`spawn_reader`] does, giving each event (with
/// its device's tracker, and when it was read) to `on_event`.
fn spawn_events(
    devices: Vec<(PathBuf, Box<dyn Device>)>,
    mut rescan: Rescan,
    every: Duration,
    mut on_event: impl FnMut(&mut Tracker, InputEvent, u64) + Send + 'static,
) -> PlatformResult<StreamHandle> {
    let err = |e: std::io::Error| PlatformError::Backend(format!("input watch: {e}"));
    let mut poll = mio::Poll::new().map_err(err)?;
    let stop = PollStop::new(&poll, WAKE).map_err(err)?;
    let mut open: Vec<Option<Open>> = Vec::new();
    for (node, device) in devices {
        register(&poll, &mut open, node, device);
    }
    let stopping = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("deskmage-evdev".into())
        .spawn(move || {
            let mut events = mio::Events::with_capacity(32);
            let mut buf = [0u8; EVENT_SIZE * 64];
            let mut next_rescan = Instant::now() + every;
            while !stopping.stopped() {
                let wait = next_rescan.saturating_duration_since(Instant::now());
                if let Err(e) = poll.poll(&mut events, Some(wait)) {
                    if e.kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if stopping.stopped() {
                    break;
                }
                for ev in events.iter() {
                    let i = ev.token().0;
                    let Some(Some(d)) = open.get_mut(i) else {
                        continue;
                    };
                    let gone = loop {
                        match d.device.read(&mut buf) {
                            Ok(0) => break true,
                            Ok(n) => {
                                let at = crate::clock::now_ns();
                                d.pending.extend_from_slice(&buf[..n]);
                                let whole = d.pending.len() / EVENT_SIZE * EVENT_SIZE;
                                for e in parse_events(&d.pending[..whole]) {
                                    on_event(&mut d.tracker, e, at);
                                }
                                d.pending.drain(..whole);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break false,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => break true,
                        }
                    };
                    if gone && let Some(d) = open[i].take() {
                        let fd = d.device.as_raw_fd();
                        let _ = poll.registry().deregister(&mut mio::unix::SourceFd(&fd));
                    }
                }
                if Instant::now() >= next_rescan {
                    let nodes: HashSet<PathBuf> =
                        open.iter().flatten().map(|d| d.node.clone()).collect();
                    for (node, device) in rescan(&nodes) {
                        register(&poll, &mut open, node, device);
                    }
                    next_rescan = Instant::now() + every;
                }
            }
        })
        .map_err(|e| PlatformError::Backend(format!("input watch thread: {e}")))?;
    Ok(stop.into_handle())
}

/// Watch XInput2 raw events on the X11 display.
pub fn watch_x11(handler: RawEventHandler) -> PlatformResult<StreamHandle> {
    let (conn, screen) = x11rb::connect(None)
        .map_err(|e| PlatformError::Unsupported(format!("no X11 display: {e}")))?;
    watch_x11_on(conn, screen, handler)
}

/// The XTEST devices: input from them is synthetic (deskmage's own, or
/// another program's), never the user's.
pub(crate) fn xtest_devices(
    conn: &x11rb::rust_connection::RustConnection,
) -> PlatformResult<Vec<u16>> {
    use x11rb::protocol::xinput::{self, ConnectionExt as _};
    let devices = conn
        .xinput_xi_query_device(xinput::Device::ALL)
        .map_err(|e| PlatformError::Backend(format!("XInput: {e}")))?
        .reply()
        .map_err(|e| PlatformError::Backend(format!("XInput: {e}")))?;
    Ok(devices
        .infos
        .iter()
        .filter(|d| String::from_utf8_lossy(&d.name).contains("XTEST"))
        .map(|d| d.deviceid)
        .collect())
}

/// Watch XInput2 raw events over `conn`, on a thread of its own until the
/// handle is dropped. Events from an XTEST device are synthetic.
pub fn watch_x11_on(
    conn: x11rb::rust_connection::RustConnection,
    screen: usize,
    mut handler: RawEventHandler,
) -> PlatformResult<StreamHandle> {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xinput::{self, ConnectionExt as _};
    use x11rb::protocol::xproto::ConnectionExt as _;

    let err = |e: &dyn std::fmt::Display| PlatformError::Backend(format!("X11 input watch: {e}"));
    let root = conn.setup().roots[screen].root;
    let version = conn
        .xinput_xi_query_version(2, 2)
        .map_err(|e| err(&e))?
        .reply()
        .map_err(|_| PlatformError::Unsupported("the X server has no XInput2".into()))?;
    if (version.major_version, version.minor_version) < (2, 1) {
        return Err(PlatformError::Unsupported(
            "the X server's XInput is older than 2.1 (no raw events for everyone)".into(),
        ));
    }
    let xtest = xtest_devices(&conn)?;
    let mask = xinput::XIEventMask::RAW_KEY_PRESS
        | xinput::XIEventMask::RAW_KEY_RELEASE
        | xinput::XIEventMask::RAW_BUTTON_PRESS
        | xinput::XIEventMask::RAW_BUTTON_RELEASE
        | xinput::XIEventMask::RAW_MOTION;
    conn.xinput_xi_select_events(
        root,
        &[xinput::EventMask {
            deviceid: xinput::Device::ALL_MASTER.into(),
            mask: vec![mask],
        }],
    )
    .map_err(|e| err(&e))?
    .check()
    .map_err(|e| err(&e))?;
    let io = |e: std::io::Error| PlatformError::Backend(format!("X11 input watch: {e}"));
    let mut poll = mio::Poll::new().map_err(io)?;
    let stop = PollStop::new(&poll, WAKE).map_err(io)?;
    let fd = conn.stream().as_raw_fd();
    poll.registry()
        .register(
            &mut mio::unix::SourceFd(&fd),
            mio::Token(0),
            mio::Interest::READABLE,
        )
        .map_err(io)?;
    let stopping = Arc::clone(&stop);
    std::thread::Builder::new()
        .name("deskmage-xinput".into())
        .spawn(move || {
            let pointer = |conn: &x11rb::rust_connection::RustConnection| {
                conn.query_pointer(root)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| Point::new(f64::from(r.root_x), f64::from(r.root_y)))
                    .unwrap_or_default()
            };
            let mut events = mio::Events::with_capacity(4);
            while !stopping.stopped() {
                // Everything queued, motion read once at the end.
                let mut batch = Vec::new();
                loop {
                    match conn.poll_for_event() {
                        Ok(Some(e)) => batch.push(e),
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
                let mut moved = None;
                for e in batch {
                    let now = crate::clock::now_ns();
                    let ev = |kind, synthetic| RawInputEvent {
                        kind,
                        at_ns: now,
                        synthetic,
                    };
                    match e {
                        Event::XinputRawKeyPress(k) => handler(&ev(
                            RawInputKind::KeyDown {
                                key: x11_key(k.detail as u8),
                                autorepeat: k.flags.contains(xinput::KeyEventFlags::KEY_REPEAT),
                            },
                            xtest.contains(&k.sourceid),
                        )),
                        Event::XinputRawKeyRelease(k) => handler(&ev(
                            RawInputKind::KeyUp {
                                key: x11_key(k.detail as u8),
                            },
                            xtest.contains(&k.sourceid),
                        )),
                        Event::XinputRawButtonPress(b) => {
                            let kind = match b.detail {
                                4..=7 => RawInputKind::Scroll,
                                _ => RawInputKind::MouseDown { at: pointer(&conn) },
                            };
                            handler(&ev(kind, xtest.contains(&b.sourceid)));
                        }
                        Event::XinputRawButtonRelease(b) if !(4..=7).contains(&b.detail) => {
                            let at = pointer(&conn);
                            handler(&ev(
                                RawInputKind::MouseUp { at },
                                xtest.contains(&b.sourceid),
                            ));
                        }
                        Event::XinputRawMotion(m) => {
                            // Synthetic only if every motion in the batch was.
                            let synthetic = xtest.contains(&m.sourceid);
                            moved = Some(moved.unwrap_or(true) && synthetic);
                        }
                        _ => {}
                    }
                }
                if let Some(synthetic) = moved {
                    handler(&RawInputEvent {
                        kind: RawInputKind::MouseMoved { at: pointer(&conn) },
                        at_ns: crate::clock::now_ns(),
                        synthetic,
                    });
                }
                if stopping.stopped() {
                    break;
                }
                if let Err(e) = poll.poll(&mut events, None)
                    && e.kind() != std::io::ErrorKind::Interrupted
                {
                    break;
                }
            }
        })
        .map_err(|e| PlatformError::Backend(format!("input watch thread: {e}")))?;
    Ok(stop.into_handle())
}

#[cfg(test)]
mod tests {
    use deskmage_core::keys::{Key, NamedKey};

    use super::*;

    fn record(kind: u16, code: u16, value: i32) -> [u8; EVENT_SIZE] {
        let mut r = [0u8; EVENT_SIZE];
        r[0..8].copy_from_slice(&1_700_000_000i64.to_le_bytes());
        r[8..16].copy_from_slice(&123_456i64.to_le_bytes());
        r[16..18].copy_from_slice(&kind.to_le_bytes());
        r[18..20].copy_from_slice(&code.to_le_bytes());
        r[20..24].copy_from_slice(&value.to_le_bytes());
        r
    }

    fn feed(t: &mut Tracker, events: &[(u16, u16, i32)]) -> Vec<RawInputKind> {
        let bytes: Vec<u8> = events
            .iter()
            .flat_map(|(k, c, v)| record(*k, *c, *v))
            .collect();
        parse_events(&bytes)
            .into_iter()
            .filter_map(|e| t.feed(e, 7))
            .map(|r| r.kind)
            .collect()
    }

    /// An absolute axis may report anything in i32: a jump across all of
    /// it moves the pointer by that much, without overflowing.
    #[test]
    fn an_absolute_jump_across_the_whole_axis_moves_without_overflow() {
        let mut t = Tracker::default();
        let got = feed(
            &mut t,
            &[
                (EV_ABS, ABS_X, i32::MIN),
                (EV_ABS, ABS_X, i32::MAX),
                (EV_ABS, ABS_Y, i32::MAX),
                (EV_ABS, ABS_Y, i32::MIN),
                (EV_SYN, 0, 0),
            ],
        );
        let span = f64::from(i32::MAX) - f64::from(i32::MIN);
        assert_eq!(
            got,
            [RawInputKind::MouseMoved {
                at: Point::new(span, -span)
            }]
        );
    }

    #[test]
    fn records_are_24_bytes_and_partial_ones_are_ignored() {
        let mut bytes = record(EV_KEY, 1, 1).to_vec();
        bytes.extend_from_slice(&record(EV_SYN, 0, 0)[..10]);
        assert_eq!(
            parse_events(&bytes),
            [InputEvent {
                kind: EV_KEY,
                code: 1,
                value: 1
            }]
        );
    }

    #[test]
    fn escape_presses_repeats_and_releases_reach_the_kill_switch() {
        let mut t = Tracker::default();
        let esc = Key::Named(NamedKey::Escape);
        let got = feed(
            &mut t,
            &[
                (EV_KEY, 1, 1),
                (EV_SYN, 0, 0),
                (EV_KEY, 1, 2),
                (EV_KEY, 1, 0),
            ],
        );
        assert_eq!(
            got,
            [
                RawInputKind::KeyDown {
                    key: esc,
                    autorepeat: false
                },
                RawInputKind::KeyDown {
                    key: esc,
                    autorepeat: true
                },
                RawInputKind::KeyUp { key: esc },
            ]
        );
        // And the kill switch itself fires on two physical presses.
        let mut det = deskmage_core::sovereignty::EscDetector::new(500);
        let press = |at_ns| RawInputEvent {
            kind: RawInputKind::KeyDown {
                key: esc,
                autorepeat: false,
            },
            at_ns,
            synthetic: false,
        };
        assert!(!det.on_event(&press(0)));
        assert!(det.on_event(&press(200_000_000)));
    }

    #[test]
    fn relative_motion_adds_up_and_is_reported_once_a_frame() {
        let mut t = Tracker::default();
        let got = feed(
            &mut t,
            &[
                (EV_REL, REL_X, 5),
                (EV_REL, REL_Y, -3),
                (EV_SYN, 0, 0),
                (EV_REL, REL_X, 10),
                (EV_SYN, 0, 0),
                (EV_SYN, 0, 0),
                (EV_REL, REL_WHEEL, -1),
                (EV_KEY, evdev::BTN_LEFT, 1),
            ],
        );
        assert_eq!(
            got,
            [
                RawInputKind::MouseMoved {
                    at: Point::new(5.0, -3.0)
                },
                RawInputKind::MouseMoved {
                    at: Point::new(15.0, -3.0)
                },
                RawInputKind::Scroll,
                RawInputKind::MouseDown {
                    at: Point::new(15.0, -3.0)
                },
            ]
        );
    }

    #[test]
    fn a_touchpad_moves_by_the_change_and_a_new_touch_does_not_jump() {
        let mut t = Tracker::default();
        let got = feed(
            &mut t,
            &[
                (EV_KEY, evdev::BTN_TOUCH, 1),
                (EV_ABS, ABS_X, 1000),
                (EV_ABS, ABS_Y, 500),
                (EV_SYN, 0, 0),
                (EV_ABS, ABS_X, 1040),
                (EV_SYN, 0, 0),
                (EV_KEY, evdev::BTN_TOUCH, 0),
                (EV_KEY, evdev::BTN_TOUCH, 1),
                (EV_ABS, ABS_X, 3000),
                (EV_SYN, 0, 0),
                (EV_ABS, ABS_X, 3010),
                (EV_SYN, 0, 0),
            ],
        );
        let moves: Vec<Point> = got
            .iter()
            .filter_map(|k| match k {
                RawInputKind::MouseMoved { at } => Some(*at),
                _ => None,
            })
            .collect();
        assert_eq!(moves, [Point::new(40.0, 0.0), Point::new(50.0, 0.0)]);
    }

    #[test]
    fn capability_masks_are_read_most_significant_word_first() {
        // KEY_ESC is bit 1 of the last word.
        assert!(has_bit(
            "1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe",
            1
        ));
        assert!(!has_bit("0", 1));
        assert!(has_bit("1 0", 64));
        assert!(!has_bit("1 0", 0));
        assert!(!has_bit("", 3));
    }

    #[test]
    fn the_reader_hears_every_device_including_one_plugged_in_later() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc::RecvTimeoutError;

        let esc = Key::Named(NamedKey::Escape);
        let device = || {
            let (w, r) = UnixStream::pair().unwrap();
            r.set_nonblocking(true).unwrap();
            (w, r)
        };
        let (first_w, first_r) = device();
        let (later_w, later_r) = device();
        let mut later = Some(later_r);
        let rescan: Rescan = Box::new(move |open| {
            assert!(open.contains(Path::new("/dev/input/event0")));
            later
                .take()
                .map(|r| {
                    vec![(
                        PathBuf::from("/dev/input/event1"),
                        Box::new(r) as Box<dyn Device>,
                    )]
                })
                .unwrap_or_default()
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = spawn_reader(
            vec![(PathBuf::from("/dev/input/event0"), Box::new(first_r))],
            rescan,
            Duration::from_millis(10),
            Box::new(move |e| {
                let _ = tx.send(e.kind);
            }),
        )
        .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(10));

        // A record split across reads arrives whole.
        let press = record(EV_KEY, 1, 1);
        (&first_w).write_all(&press[..10]).unwrap();
        (&first_w).write_all(&press[10..]).unwrap();
        assert_eq!(
            next(),
            Ok(RawInputKind::KeyDown {
                key: esc,
                autorepeat: false
            })
        );
        // A device plugged in later is found by the rescan.
        (&later_w).write_all(&record(EV_KEY, 1, 0)).unwrap();
        assert_eq!(next(), Ok(RawInputKind::KeyUp { key: esc }));
        // One device unplugged: the others go on.
        drop(first_w);
        (&later_w).write_all(&record(EV_KEY, 1, 1)).unwrap();
        assert!(matches!(next(), Ok(RawInputKind::KeyDown { .. })));
        // Stopping ends the thread (and drops the handler).
        drop(handle);
        assert_eq!(next(), Err(RecvTimeoutError::Disconnected));
    }

    /// Only a physical left button or a touch is a press: not the other
    /// buttons, a finger merely resting on a touchpad, or a release.
    #[test]
    fn physical_presses_are_left_buttons_and_touches() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc::RecvTimeoutError;

        let (w, r) = UnixStream::pair().unwrap();
        r.set_nonblocking(true).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = spawn_presses(
            vec![(PathBuf::from("/dev/input/event4"), Box::new(r))],
            Box::new(|_| Vec::new()),
            Duration::from_secs(60),
            Box::new(move || {
                let _ = tx.send(());
            }),
        )
        .unwrap();
        let send = |events: &[(u16, u16, i32)]| {
            let bytes: Vec<u8> = events
                .iter()
                .flat_map(|(k, c, v)| record(*k, *c, *v))
                .collect();
            (&w).write_all(&bytes).unwrap();
        };
        // Neither the right button, nor a finger's touch tool, nor
        // releases; then a left press, and a touch: two presses.
        send(&[
            (EV_KEY, 0x111, 1),
            (EV_KEY, 0x145, 1),
            (EV_KEY, evdev::BTN_LEFT, 0),
            (EV_KEY, evdev::BTN_LEFT, 1),
            (EV_SYN, 0, 0),
            (EV_KEY, evdev::BTN_TOUCH, 1),
            (EV_KEY, 1, 1),
        ]);
        let next = || rx.recv_timeout(Duration::from_secs(10));
        assert_eq!(next(), Ok(()));
        assert_eq!(next(), Ok(()));
        drop(handle);
        assert_eq!(next(), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn x11_raw_events_are_heard_and_xtest_ones_are_synthetic() {
        use std::sync::mpsc::RecvTimeoutError;

        use crate::x11fake::{FakeX, ROOT, State};

        let mut st = State::default();
        st.devices = vec![
            (4, "Virtual core XTEST keyboard".into()),
            (9, "AT keyboard".into()),
        ];
        st.pointer = (5, 6);
        let (fake, conn) = FakeX::start(st);
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = watch_x11_on(
            conn,
            0,
            Box::new(move |e| {
                let _ = tx.send((e.kind, e.synthetic));
            }),
        )
        .unwrap();
        assert_eq!(fake.take_log(), [format!("XISelectEvents {ROOT}")]);
        let next = || rx.recv_timeout(Duration::from_secs(10));
        let esc = Key::Named(NamedKey::Escape);
        // Keycode 9 is Escape (evdev 1).
        fake.raw_key(13, 9, 9);
        assert_eq!(
            next(),
            Ok((
                RawInputKind::KeyDown {
                    key: esc,
                    autorepeat: false
                },
                false
            ))
        );
        fake.raw_key(14, 9, 4);
        assert_eq!(next(), Ok((RawInputKind::KeyUp { key: esc }, true)));
        fake.raw_pointer(17, 0, 9);
        assert_eq!(
            next(),
            Ok((
                RawInputKind::MouseMoved {
                    at: Point::new(5.0, 6.0)
                },
                false
            ))
        );
        fake.raw_pointer(15, 5, 9);
        assert_eq!(next(), Ok((RawInputKind::Scroll, false)));
        fake.raw_pointer(15, 1, 4);
        assert_eq!(
            next(),
            Ok((
                RawInputKind::MouseDown {
                    at: Point::new(5.0, 6.0)
                },
                true
            ))
        );
        drop(handle);
        assert_eq!(next(), Err(RecvTimeoutError::Disconnected));
    }

    #[test]
    fn virtual_devices_are_skipped_and_keyboards_found() {
        let root = std::env::temp_dir().join(format!("deskmage-sys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let devices = root.join("devices");
        let class = root.join("class");
        std::fs::create_dir_all(&class).unwrap();
        let make = |name: &str, under: &str, ev: &str, key: &str, label: &str| {
            let real = devices.join(under).join(name);
            std::fs::create_dir_all(real.join("device/capabilities")).unwrap();
            std::fs::write(real.join("device/capabilities/ev"), ev).unwrap();
            std::fs::write(real.join("device/capabilities/key"), key).unwrap();
            std::fs::write(real.join("device/name"), label).unwrap();
            std::os::unix::fs::symlink(&real, class.join(name)).unwrap();
        };
        make(
            "event0",
            "platform/i8042",
            "120013",
            "402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe",
            "AT keyboard\n",
        );
        make("event1", "pci/usb", "17", "1f0000 0 0 0 0", "USB mouse\n");
        make(
            "event2",
            "virtual/input",
            "3",
            "2",
            "ydotoold virtual device\n",
        );
        make(
            "event3",
            "platform/power",
            "3",
            "10000000000000 0",
            "Power Button\n",
        );
        let found = event_devices(&class, Path::new("/dev/input"));
        let names: Vec<(&str, bool, bool)> = found
            .iter()
            .map(|d| (d.name.as_str(), d.keyboard, d.clicks))
            .collect();
        assert_eq!(
            names,
            [("AT keyboard", true, false), ("USB mouse", false, true)]
        );
        assert_eq!(found[0].node, PathBuf::from("/dev/input/event0"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
