//! Keyboard interception and physical-mouse observation through evdev.
//!
//! This is the Linux counterpart of the macOS event taps:
//!
//! - Keyboards are grabbed (`EVIOCGRAB`) while the grid or free-mouse mode is
//!   active, so keystrokes reach Mousetrap and not the focused app. Grabbing
//!   at the device level never moves keyboard focus, so menus and popups in
//!   other apps stay open (a layer-shell keyboard grab closes them).
//! - Keys Mousetrap does not handle (anything with Ctrl/Alt/Super held, Tab,
//!   function keys, modifiers themselves…) are re-emitted through a uinput
//!   virtual keyboard, exactly like the macOS tap lets them through. That is
//!   what keeps the toggle shortcut and every other shortcut working.
//! - Mice and touchpads are only *read* (never grabbed): real movement
//!   resets Mousetrap to a safe state. Mousetrap moves the pointer through
//!   the compositor (`wlr-virtual-pointer`), so its own movement never shows
//!   up here and needs no filtering.
//!
//! Needs read/write access to keyboards, read access to mice and write
//! access to `/dev/uinput`: `packaging/70-mousetrap.rules` grants those to
//! the user at the seat (systemd `uaccess`), the Linux equivalent of the
//! macOS Accessibility permission.
//!
//! Safety (these bugs locked keyboards in the past):
//! - The reader is a detached thread woken through a pipe; the main loop
//!   never joins it and never blocks on it.
//! - The reader drains at most a bounded number of events per wake-up and
//!   re-checks its stop flag on every event.
//! - If the main loop stops acknowledging (wedged), the reader releases the
//!   grab by exiting the process; the kernel drops grabs on close.

use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use calloop::channel::Sender;

use crate::engine::Key;
use crate::keys::{self, ModifierState};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;
/// The 26 letter keys (evdev codes are in keyboard order, not a range).
const LETTERS: [usize; 26] = [
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, // Q … P
    30, 31, 32, 33, 34, 35, 36, 37, 38, // A … L
    44, 45, 46, 47, 48, 49, 50, // Z … M
];
const KEY_MAX: usize = 0x2ff;
const BTN_LEFT: usize = 0x110;
const BTN_TOUCH: usize = 0x14a;
const REL_X: usize = 0;
const REL_Y: usize = 1;
const ABS_X: usize = 0;

const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;

const fn ioc(dir: u64, ty: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | (ty << 8) | nr
}

const fn eviocgbit(ev: u64, len: u64) -> u64 {
    ioc(IOC_READ, b'E' as u64, 0x20 + ev, len)
}

const fn eviocgname(len: u64) -> u64 {
    ioc(IOC_READ, b'E' as u64, 0x06, len)
}

const fn eviocgkey(len: u64) -> u64 {
    ioc(IOC_READ, b'E' as u64, 0x18, len)
}

const EVIOCGRAB: u64 = ioc(IOC_WRITE, b'E' as u64, 0x90, 4);
const UI_SET_EVBIT: u64 = ioc(IOC_WRITE, b'U' as u64, 100, 4);
const UI_SET_KEYBIT: u64 = ioc(IOC_WRITE, b'U' as u64, 101, 4);
const UI_DEV_SETUP: u64 = ioc(IOC_WRITE, b'U' as u64, 3, std::mem::size_of::<UinputSetup>() as u64);
const UI_DEV_CREATE: u64 = ioc(0, b'U' as u64, 1, 0);
const UI_DEV_DESTROY: u64 = ioc(0, b'U' as u64, 2, 0);

/// Our own uinput device; never grabbed or observed.
pub const PASSTHROUGH_NAME: &str = "Mousetrap passthrough keyboard";

/// Events at most handled per wake-up before re-checking the stop flag and
/// the failsafe (continuous typing must never starve them).
const MAX_EVENTS_PER_WAKE: usize = 64;
/// How long to wait for keys still held from the activation shortcut.
const RELEASE_WAIT: Duration = Duration::from_millis(1500);

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

fn ioctl(fd: RawFd, request: u64, arg: *mut libc::c_void) -> io::Result<()> {
    // SAFETY: every request used here matches the size of `arg`'s target.
    let ret = unsafe { libc::ioctl(fd, request as libc::c_ulong, arg) };
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn ioctl_int(fd: RawFd, request: u64, value: libc::c_int) -> io::Result<()> {
    // SAFETY: these requests take an int by value.
    let ret = unsafe { libc::ioctl(fd, request as libc::c_ulong, value) };
    if ret < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn has_bit(bits: &[u8], bit: usize) -> bool {
    bits.get(bit / 8).is_some_and(|b| b & (1 << (bit % 8)) != 0)
}

fn bits(fd: RawFd, ev: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    let _ = ioctl(fd, eviocgbit(ev, len as u64), buf.as_mut_ptr().cast());
    buf
}

fn device_name(fd: RawFd) -> String {
    let mut name = [0u8; 256];
    let _ = ioctl(fd, eviocgname(name.len() as u64), name.as_mut_ptr().cast());
    String::from_utf8_lossy(&name).trim_end_matches('\0').trim().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Keyboard,
    Pointer,
}

fn classify_device(fd: RawFd) -> Option<Kind> {
    let ev = bits(fd, 0, 4);
    let key = bits(fd, EV_KEY as u64, KEY_MAX / 8 + 1);
    let rel = bits(fd, EV_REL as u64, 2);
    let abs = bits(fd, EV_ABS as u64, 8);
    classify_bits(&ev, &key, &rel, &abs)
}

/// A keyboard has the letters, Space and Return and no mouse buttons (mice
/// that also send keys, like gaming mice, stay pointers: grabbing them
/// would freeze the mouse). A pointer moves relatively, or is a touchpad.
fn classify_bits(ev: &[u8], key: &[u8], rel: &[u8], abs: &[u8]) -> Option<Kind> {
    if has_bit(ev, EV_KEY as usize)
        && LETTERS.iter().filter(|&&k| has_bit(key, k)).count() >= 20
        && has_bit(key, keys::KEY_SPACE as usize)
        && has_bit(key, keys::KEY_ENTER as usize)
        && !has_bit(key, BTN_LEFT)
    {
        return Some(Kind::Keyboard);
    }
    let mouse = has_bit(ev, EV_REL as usize) && has_bit(rel, REL_X) && has_bit(rel, REL_Y);
    let touchpad = has_bit(ev, EV_ABS as usize) && has_bit(abs, ABS_X) && has_bit(key, BTN_TOUCH);
    (mouse || touchpad).then_some(Kind::Pointer)
}

struct Device {
    file: File,
    kind: Kind,
}

/// What the current user can do with input devices.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// Keyboards we can open (and so grab).
    pub keyboards: usize,
    /// Input devices we are not allowed to open.
    pub denied: usize,
    pub pointers: usize,
    /// `/dev/uinput` is writable, so keys we don't use can be passed on.
    pub uinput: bool,
}

impl Access {
    /// Grabbing needs the passthrough keyboard too: without it the toggle
    /// shortcut and every other key would be swallowed while active.
    pub fn can_grab(&self) -> bool {
        self.keyboards > 0 && self.uinput
    }
}

fn open_devices(only: Option<Kind>) -> (Vec<Device>, Access) {
    let mut devices = Vec::new();
    let mut access = Access::default();
    let Ok(entries) = std::fs::read_dir("/dev/input") else { return (devices, access) };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("event")))
        .collect();
    paths.sort();
    for path in paths {
        let file = match File::options().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(&path) {
            Ok(f) => f,
            Err(_) => match File::options().read(true).custom_flags(libc::O_NONBLOCK).open(&path) {
                Ok(f) => f,
                Err(_) => {
                    access.denied += 1;
                    continue;
                }
            },
        };
        let fd = file.as_raw_fd();
        if device_name(fd) == PASSTHROUGH_NAME {
            continue;
        }
        let Some(kind) = classify_device(fd) else { continue };
        if only.is_some_and(|k| k != kind) {
            continue;
        }
        match kind {
            Kind::Keyboard => access.keyboards += 1,
            Kind::Pointer => access.pointers += 1,
        }
        devices.push(Device { file, kind });
    }
    access.uinput = File::options().write(true).open("/dev/uinput").is_ok();
    (devices, access)
}

/// Probe device access without grabbing anything (doctor, settings).
pub fn probe() -> Access {
    open_devices(None).1
}

/// A uinput keyboard that re-emits keys Mousetrap lets through.
static PASSTHROUGH: std::sync::Mutex<Option<Passthrough>> = std::sync::Mutex::new(None);

struct Passthrough {
    file: File,
    down: HashSet<u16>,
}

impl Passthrough {
    fn create() -> io::Result<Self> {
        let file = File::options().write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput")?;
        let fd = file.as_raw_fd();
        ioctl_int(fd, UI_SET_EVBIT, EV_KEY as libc::c_int)?;
        // Keyboard keys only: setting BTN_* bits would make libinput treat
        // the device as a pointer or joystick.
        for code in (1..0x100).chain(0x160..=KEY_MAX) {
            ioctl_int(fd, UI_SET_KEYBIT, code as libc::c_int)?;
        }
        let mut setup = UinputSetup {
            id: InputId { bustype: 0x06 /* BUS_VIRTUAL */, vendor: 0x4d54, product: 0x0001, version: 1 },
            name: [0; 80],
            ff_effects_max: 0,
        };
        setup.name[..PASSTHROUGH_NAME.len()].copy_from_slice(PASSTHROUGH_NAME.as_bytes());
        ioctl(fd, UI_DEV_SETUP, (&mut setup as *mut UinputSetup).cast())?;
        ioctl(fd, UI_DEV_CREATE, std::ptr::null_mut())?;
        Ok(Self { file, down: HashSet::new() })
    }

    fn emit(&mut self, code: u16, value: i32) {
        let zero = libc::timeval { tv_sec: 0, tv_usec: 0 };
        let events = [
            InputEvent { time: zero, type_: EV_KEY, code, value },
            InputEvent { time: zero, type_: EV_SYN, code: SYN_REPORT, value: 0 },
        ];
        // SAFETY: `events` is plain old data of the kernel's layout.
        let bytes = unsafe {
            std::slice::from_raw_parts(events.as_ptr().cast::<u8>(), std::mem::size_of_val(&events))
        };
        let _ = io::Write::write_all(&mut self.file, bytes);
        match value {
            0 => {
                self.down.remove(&code);
            }
            1 => {
                self.down.insert(code);
            }
            _ => {}
        }
    }

    /// Release every key still held through us, so nothing stays stuck.
    fn release_all(&mut self) {
        let held: Vec<u16> = self.down.iter().copied().collect();
        for code in held {
            self.emit(code, 0);
        }
    }
}

impl Drop for Passthrough {
    fn drop(&mut self) {
        self.release_all();
        let _ = ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY, std::ptr::null_mut());
    }
}

/// Events from the reader thread to the main loop.
#[derive(Debug, Clone, PartialEq)]
pub enum CaptureEvent {
    /// Keys are now intercepted.
    Grabbed,
    Key { key: Key, pressed: bool },
    /// A real mouse or touchpad moved.
    PointerMoved,
    /// Nothing could be grabbed; the caller falls back to another method.
    Failed(String),
}

/// A running interception. Dropping it (or `stop`) releases everything.
pub struct Capture {
    stop: Arc<AtomicBool>,
    wake: OwnedFd,
}

impl Capture {
    /// Start intercepting. `heartbeat` must be bumped by the main loop at
    /// least every second while the capture runs (the failsafe).
    pub fn start(tx: Sender<CaptureEvent>, heartbeat: Arc<AtomicU64>) -> Capture {
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors pipe2 writes.
        unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        // SAFETY: pipe2 just created these and nothing else owns them.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        std::thread::Builder::new()
            .name("mousetrap-evdev".into())
            .spawn(move || reader(tx, thread_stop, read, heartbeat))
            .expect("spawn evdev reader");
        Capture { stop, wake: write }
    }

    /// Ask the reader to release the grab. Never blocks.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        // SAFETY: writing one byte to our own non-blocking pipe.
        unsafe { libc::write(self.wake.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn read_event(fd: RawFd) -> Option<InputEvent> {
    let mut ev = std::mem::MaybeUninit::<InputEvent>::uninit();
    let size = std::mem::size_of::<InputEvent>();
    // SAFETY: reading at most `size` bytes into the event buffer.
    let n = unsafe { libc::read(fd, ev.as_mut_ptr().cast(), size) };
    // SAFETY: the kernel filled a whole event when it returned `size`.
    (n == size as isize).then(|| unsafe { ev.assume_init() })
}

fn keys_down(fd: RawFd) -> bool {
    let mut state = [0u8; KEY_MAX / 8 + 1];
    if ioctl(fd, eviocgkey(state.len() as u64), state.as_mut_ptr().cast()).is_err() {
        return false;
    }
    state.iter().any(|&b| b != 0)
}

fn reader(tx: Sender<CaptureEvent>, stop: Arc<AtomicBool>, wake: OwnedFd, heartbeat: Arc<AtomicU64>) {
    let (devices, _) = open_devices(None);
    let keyboards: Vec<&Device> = devices.iter().filter(|d| d.kind == Kind::Keyboard).collect();
    if keyboards.is_empty() {
        let _ = tx.send(CaptureEvent::Failed(
            "no keyboard is accessible (run the installer again to allow input access)".into(),
        ));
        return;
    }

    // Let the activation shortcut's keys go up before grabbing, or the
    // compositor would never see their release and keep Super/Shift stuck.
    let started = Instant::now();
    while keyboards.iter().any(|d| keys_down(d.file.as_raw_fd())) && started.elapsed() < RELEASE_WAIT {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if stop.load(Ordering::SeqCst) {
        return;
    }

    // Without the passthrough keyboard a grab would swallow every shortcut.
    // It lives as long as the daemon: a new device per activation would be
    // a hotplug each time, and keys sent before the compositor adopts it
    // would be lost.
    let mut slot = PASSTHROUGH.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        match Passthrough::create() {
            Ok(p) => {
                *slot = Some(p);
                // Give the compositor a moment to pick up the new keyboard.
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => {
                let _ = tx.send(CaptureEvent::Failed(format!("cannot create the passthrough keyboard: {e}")));
                return;
            }
        }
    }
    let passthrough = &mut *slot;

    let mut grabbed = Vec::new();
    for device in &keyboards {
        let fd = device.file.as_raw_fd();
        if ioctl_int(fd, EVIOCGRAB, 1).is_ok() {
            // Whatever was queued before the grab already reached apps.
            while read_event(fd).is_some() {}
            grabbed.push(fd);
        }
    }
    if grabbed.is_empty() {
        let _ = tx.send(CaptureEvent::Failed("keyboards could not be grabbed".into()));
        return;
    }
    for device in devices.iter().filter(|d| d.kind == Kind::Pointer) {
        while read_event(device.file.as_raw_fd()).is_some() {}
    }
    let _ = tx.send(CaptureEvent::Grabbed);

    let mut pollfds: Vec<libc::pollfd> = std::iter::once(wake.as_raw_fd())
        .chain(devices.iter().map(|d| d.file.as_raw_fd()))
        .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 })
        .collect();
    let mut mods = ModifierState::default();
    // Keys whose press went to the system; their release must too.
    let mut forwarded: HashSet<u16> = HashSet::new();
    // Keys whose press Mousetrap consumed; their release is ours.
    let mut consumed: HashSet<u16> = HashSet::new();
    let mut last_beat = (heartbeat.load(Ordering::SeqCst), Instant::now());

    while !stop.load(Ordering::SeqCst) {
        // Failsafe: the main loop beats at least once a second while we
        // run. A stall means it is wedged; never hold the keyboard hostage.
        let beat = heartbeat.load(Ordering::SeqCst);
        if beat != last_beat.0 {
            last_beat = (beat, Instant::now());
        } else if last_beat.1.elapsed() > Duration::from_secs(4) {
            eprintln!("mousetrap: main loop stalled with the keyboard grabbed; exiting to release it");
            if let Some(p) = passthrough.as_mut() {
                p.release_all();
            }
            // Give the keyboard back first: the delay below must not hold it.
            for &fd in &grabbed {
                let _ = ioctl_int(fd, EVIOCGRAB, 0);
            }
            crate::exit_after_replies(1);
        }

        // SAFETY: pollfds is a valid array of pollfd structs.
        let ready = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 250) };
        if ready <= 0 {
            continue;
        }
        for (index, pfd) in pollfds.iter().enumerate().skip(1) {
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                continue; // unplugged; nothing to do until the next capture
            }
            if pfd.revents & libc::POLLIN == 0 {
                continue;
            }
            let device = &devices[index - 1];
            for _ in 0..MAX_EVENTS_PER_WAKE {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let Some(ev) = read_event(pfd.fd) else { break };
                match device.kind {
                    Kind::Pointer => {
                        let moved = (ev.type_ == EV_REL && ev.value != 0)
                            || (ev.type_ == EV_ABS && (ev.code as usize) <= 1);
                        if moved {
                            let _ = tx.send(CaptureEvent::PointerMoved);
                            // One notification is enough; drain the rest.
                            while read_event(pfd.fd).is_some() {}
                            break;
                        }
                    }
                    Kind::Keyboard if ev.type_ == EV_KEY => {
                        let code = ev.code;
                        match ev.value {
                            1 => {
                                let key = keys::classify(code, mods.shift(), mods.non_shift());
                                mods.update(code, true);
                                match key {
                                    Some(key) => {
                                        consumed.insert(code);
                                        let _ = tx.send(CaptureEvent::Key { key, pressed: true });
                                    }
                                    None => {
                                        forwarded.insert(code);
                                        if let Some(p) = passthrough.as_mut() {
                                            p.emit(code, 1);
                                        }
                                    }
                                }
                            }
                            0 => {
                                mods.update(code, false);
                                if forwarded.remove(&code) {
                                    if let Some(p) = passthrough.as_mut() {
                                        p.emit(code, 0);
                                    }
                                } else if consumed.remove(&code) {
                                    if let Some(key) = keys::classify(code, mods.shift(), false) {
                                        let _ = tx.send(CaptureEvent::Key { key, pressed: false });
                                    }
                                }
                            }
                            _ => {
                                // Repeats of our keys are dropped (macOS
                                // ignores autorepeat); others pass through.
                                if forwarded.contains(&code) {
                                    if let Some(p) = passthrough.as_mut() {
                                        p.emit(code, 2);
                                    }
                                }
                            }
                        }
                    }
                    Kind::Keyboard => {}
                }
            }
        }
        if pollfds[0].revents & libc::POLLIN != 0 {
            let mut buf = [0u8; 16];
            // SAFETY: draining our own pipe into a local buffer.
            while unsafe { libc::read(pollfds[0].fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        }
    }
    // Release order: let go of forwarded keys, then the grabs (on drop).
    if let Some(p) = passthrough.as_mut() {
        p.release_all();
    }
    for fd in grabbed {
        let _ = ioctl_int(fd, EVIOCGRAB, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse a sysfs capability mask (`/sys/class/input/*/device/capabilities/key`):
    /// space-separated 64-bit hex words, most significant first.
    fn mask(sysfs: &str) -> Vec<u8> {
        let mut out = vec![0u8; KEY_MAX / 8 + 1];
        for (word, hex) in sysfs.split_whitespace().rev().enumerate() {
            let value = u64::from_str_radix(hex, 16).unwrap();
            for bit in 0..64 {
                if value & (1 << bit) != 0 && word * 64 + bit < out.len() * 8 {
                    out[(word * 64 + bit) / 8] |= 1 << (bit % 8);
                }
            }
        }
        out
    }

    fn ev(types: &[u16]) -> Vec<u8> {
        let mut out = vec![0u8; 4];
        for &t in types {
            out[t as usize / 8] |= 1 << (t % 8);
        }
        out
    }

    #[test]
    fn real_devices_are_classified() {
        let none = vec![0u8; 8];
        let xy = vec![0b11u8, 0];
        let voyager = mask("1000000000007 ff9f207ac14057ff febeffdfffefffff fffffffffffffffe");
        let at_keyboard = mask("402000007 ff803078f800d001 feffffdfffcfffff fffffffffffffffe");
        let g305_mouse = mask("3f00733fff 0 0 483ffff17aff32d bfd4444600000000 ffff0001 130ff38b17d007 ffff7bfad94 1f0000 0 0 0 0");
        let consumer = mask("e000000000000 0");
        let k = ev(&[EV_KEY]);
        assert_eq!(classify_bits(&k, &voyager, &none, &none), Some(Kind::Keyboard));
        assert_eq!(classify_bits(&k, &at_keyboard, &none, &none), Some(Kind::Keyboard));
        assert_eq!(classify_bits(&k, &consumer, &none, &none), None);
        assert_eq!(
            classify_bits(&ev(&[EV_KEY, EV_REL]), &g305_mouse, &xy, &none),
            Some(Kind::Pointer),
            "a mouse that also has keys is not grabbed"
        );
    }
}
