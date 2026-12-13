//! X11 backend: ARGB overlay window (x11rb, XShape, SHM, EWMH).

use std::os::unix::io::{AsRawFd, RawFd};

use crate::{Geometry, HostConfig, HostError, HostEvent, Modifiers, OverlayHost, Rect};
use x11rb::connection::Connection;
use x11rb::errors::ReplyOrIdError;
use x11rb::protocol::shape::ConnectionExt as _;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as XProtoExt,
    CreateGCAux, CreateWindowAux, EventMask, PropMode, VisualClass, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

impl From<ReplyOrIdError> for HostError {
    fn from(error: ReplyOrIdError) -> Self { HostError::X11(error.to_string()) }
}
impl From<x11rb::errors::ConnectionError> for HostError {
    fn from(error: x11rb::errors::ConnectionError) -> Self { HostError::X11(error.to_string()) }
}
impl From<x11rb::errors::ReplyError> for HostError {
    fn from(error: x11rb::errors::ReplyError) -> Self { HostError::X11(error.to_string()) }
}

x11rb::atom_manager! {
    /// EWMH atoms the notch sets or reads.
    pub Atoms: AtomCookies {
        WM_NAME,
        UTF8_STRING,
        _NET_WM_NAME,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_STATE_SKIP_PAGER,
        _NET_WORKAREA,
    }
}


/// The atom-valued (`ATOM`-typed) EWMH property writes the notch window
/// performs, as `(property, type, values)` triples in write order. A
/// pure function so tests can pin the exact EWMH contract without an X
/// server:
///
/// - the window type is `_NET_WM_WINDOW_TYPE_DOCK`: dock windows stay
///   above the desktop AND stay visible when the WM shows the desktop
///   (GNOME's Super+D / Windows+D), which hides plain windows and the
///   previously used `_NET_WM_WINDOW_TYPE_NOTIFICATION`;
/// - `_NET_WM_STATE` carries ABOVE + SKIP_TASKBAR + SKIP_PAGER (always
///   on top, out of taskbar and pager);
/// - nothing else is written — notably NO `_NET_WM_STRUT`, so the bar
///   floats over the desktop without reserving space in it.
fn atom_property_writes(atoms: &Atoms) -> Vec<(u32, u32, Vec<u32>)> {
    vec![
        (
            atoms._NET_WM_WINDOW_TYPE,
            u32::from(AtomEnum::ATOM),
            vec![atoms._NET_WM_WINDOW_TYPE_DOCK],
        ),
        (
            atoms._NET_WM_STATE,
            u32::from(AtomEnum::ATOM),
            vec![
                atoms._NET_WM_STATE_ABOVE,
                atoms._NET_WM_STATE_SKIP_TASKBAR,
                atoms._NET_WM_STATE_SKIP_PAGER,
            ],
        ),
    ]
}

struct ShmState {
    /// Mapped memory, `width * height * 4` bytes, main-thread only.
    addr: *mut u32,
    seg: u32,
}

// The mapping is only touched from the main thread and never shared;
// the pointer never leaves this struct.
unsafe impl Send for ShmState {}

impl Drop for ShmState {
    fn drop(&mut self) {
        unsafe {
            libc::shmdt(self.addr.cast_const().cast());
        }
    }
}

/// The notch overlay window.
pub struct NotchWindow {
    conn: RustConnection,
    screen: usize,
    wid: u32,
    gc: u32,
    width: u16,
    height: u16,
    atoms: Atoms,
    shm: Option<ShmState>,
    /// The depth presentation requests must match (32 for ARGB, or the
    /// screen's default depth in the non-alpha fallback).
    depth: u8,
    /// Whether the visual carries per-pixel alpha (depth 32).
    pub has_alpha: bool,
}

impl NotchWindow {
    /// Connects, creates the ARGB overlay window, and maps it.
    pub fn create(config: &HostConfig) -> Result<Self, HostError> {
        let (conn, screen) =
            x11rb::connect(None).map_err(|error| HostError::Connect(error.to_string()))?;
        let setup = conn.setup();
        let root = setup.roots[screen].root;
        let atoms = Atoms::new(&conn)?.reply()?;

        // A depth-32 TrueColor visual gives per-pixel alpha on any
        // composited desktop (GNOME, XWayland). Fall back to the
        // default visual with a warning rather than refusing to run.
        let mut chosen: Option<(u8, u32)> = None;
        for depth in setup.roots[screen].allowed_depths.iter() {
            if depth.depth != 32 {
                continue;
            }
            for visual in depth.visuals.iter() {
                if visual.class == VisualClass::TRUE_COLOR {
                    chosen = Some((32, visual.visual_id));
                }
            }
        }
        let has_alpha = chosen.is_some();
        if !has_alpha {
            chosen = Some((
                setup.roots[screen].root_depth,
                setup.roots[screen].root_visual,
            ));
            eprintln!("lekuvo: no 32-bit TrueColor visual; running without per-pixel alpha");
        }
        let (depth, visual_id) = chosen.expect("default visual always exists");

        let colormap = conn.generate_id()?;
        conn.create_colormap(
            x11rb::protocol::xproto::ColormapAlloc::NONE,
            colormap,
            root,
            visual_id,
        )?
        .check()?;

        let wid = conn.generate_id()?;
        conn.create_window(
            depth,
            wid,
            root,
            config.x,
            config.y,
            config.width,
            config.height,
            0,
            WindowClass::INPUT_OUTPUT,
            visual_id,
            &CreateWindowAux::new()
                .background_pixel(0)
                .border_pixel(0)
                .colormap(colormap)
                .event_mask(
                    EventMask::EXPOSURE
                        | EventMask::STRUCTURE_NOTIFY
                        | EventMask::POINTER_MOTION
                        | EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::ENTER_WINDOW
                        | EventMask::LEAVE_WINDOW
                        | EventMask::VISIBILITY_CHANGE
                        | EventMask::FOCUS_CHANGE
                        | EventMask::KEY_PRESS
                        | EventMask::KEY_RELEASE,
                ),
        )?
        .check()?;

        let gc = conn.generate_id()?;
        conn.create_gc(gc, wid, &CreateGCAux::new().graphics_exposures(0))?
            .check()?;

        let mut window = Self {
            shm: None,
            conn,
            screen,
            wid,
            gc,
            width: config.width,
            height: config.height,
            atoms,
            depth,
            has_alpha,
        };
        window.apply_wm_properties();
        window.attach_shm();
        window.conn.map_window(window.wid)?.check()?;
        // C4 event-driven keep-above: watch the root for stacking
        // changes (other windows configuring/mapping, client-list
        // stacking property) instead of polling on a heartbeat.
        let root = window.root();
        let _ = window.conn.change_window_attributes(
            root,
            &x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
                .event_mask(EventMask::SUBSTRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE),
        );
        window.conn.flush()?;
        Ok(window)
    }

    /// EWMH identity: a dock-type, keep-above window that never appears
    /// in the taskbar or pager and stays visible when the WM shows the
    /// desktop (GNOME's Super+D / Windows+D hides notification-type
    /// windows; dock windows survive it). See `atom_property_writes`.
    fn apply_wm_properties(&mut self) {
        let a = &self.atoms;
        if let Ok(cookie) =
                self.conn
            .change_property8(
                PropMode::REPLACE,
                self.wid,
                a.WM_NAME,
                AtomEnum::STRING,
                b"Lekuvo",
            )
                {
                let _ = cookie.check();
            }
        if let Ok(cookie) =
                self.conn
            .change_property8(
                PropMode::REPLACE,
                self.wid,
                a._NET_WM_NAME,
                a.UTF8_STRING,
                b"Lekuvo",
            )
                {
                let _ = cookie.check();
            }
        for (property, property_type, values) in atom_property_writes(a) {
            if let Ok(cookie) = self.conn.change_property32(
                PropMode::REPLACE,
                self.wid,
                property,
                property_type,
                &values,
            ) {
                let _ = cookie.check();
            }
        }
        let _ = self.conn.flush();
    }

    /// Best-effort SHM segment; presentation falls back to `PutImage`
    /// over the socket when any step fails. The segment is marked for
    /// destruction (`IPC_RMID`) right after the server acknowledges
    /// attachment, so no orphaned segment survives a crash or exit().
    fn attach_shm(&mut self) {
        let len = self.width as usize * self.height as usize * 4;
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, len, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            eprintln!("lekuvo: shmget failed; falling back to PutImage");
            return;
        }
        let addr = unsafe { libc::shmat(shmid, std::ptr::null::<libc::c_void>(), 0) };
        if addr as isize == -1 {
            unsafe { libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut()) };
            eprintln!("lekuvo: shmat failed; falling back to PutImage");
            return;
        }
        let detach_and_remove = |addr: *mut libc::c_void, shmid: i32| unsafe {
            libc::shmdt(addr.cast_const().cast());
            libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
        };
        let seg = match self.conn.generate_id() {
            Ok(seg) => seg,
            Err(error) => {
                detach_and_remove(addr, shmid);
                eprintln!("lekuvo: no X id for the shm segment ({error}); falling back to PutImage");
                return;
            }
        };
        // Both the request AND the server's acknowledgement must succeed:
        // a rejection arrives as Ok(Err(_)) from check().
        // Both the request AND the server's acknowledgement must succeed:
        // a rejection arrives as Ok(Err(_)) from check().
        let request = self.conn.shm_attach(seg, shmid as u32, true);
        let acknowledged: Result<(), String> = match request {
            Ok(cookie) => cookie.check().map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        if let Err(error) = acknowledged {
            detach_and_remove(addr, shmid);
            eprintln!("lekuvo: XShm attach failed ({error}); falling back to PutImage");
            return;
        }
        // The X server has attached: mark the segment destroyed now.
        // Existing mappings (ours and the server's) stay usable until
        // the last detach; nothing leaks if the process dies abruptly.
        unsafe { libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut()) };
        self.shm = Some(ShmState { addr: addr.cast(), seg });
    }

    fn root(&self) -> u32 {
        self.conn.setup().roots[self.screen].root
    }

    /// The window id (for diagnostics and tests).
    pub fn window_id(&self) -> u32 {
        self.wid
    }

    /// Current window size.
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Presents one RGBA8 frame (tightly packed, `width * 4` stride).
    /// The alpha channel reaches the screen through the depth-32
    /// visual; transparent pixels let the desktop show through. RGB is
    /// premultiplied by alpha as X Render's compositing model requires.
    pub fn present(&mut self, frame: &[u8]) -> Result<(), HostError> {
        self.present_with_damage(frame, None)
    }

    /// Presents one RGBA8 frame, repainting only `damage` when given
    /// (`(x, y, w, h)` in window coordinates): everything outside the rect
    /// already matches the screen, so only those rows are converted into
    /// the shm segment and only that sub-rect reaches the X server. A
    /// `None` or degenerate rect presents the whole surface. Callers MUST
    /// pass `None` after an Expose (the screen's copy is stale outside any
    /// window the compositor reports).
    pub fn present_with_damage(
        &mut self,
        frame: &[u8],
        damage: Option<(i16, i16, u16, u16)>,
    ) -> Result<(), HostError> {
        let expected = self.width as usize * self.height as usize * 4;
        if frame.len() != expected {
            return Err(HostError::FrameSize {
                given: frame.len(),
                expected,
            });
        }
        let depth = self.depth;
        // Clamp the damage to the window; degenerate rects go full-surface.
        let (dx, dy, dw, dh) = match damage {
            Some((x, y, w, h)) if w > 0 && h > 0 => {
                let x = x.clamp(0, self.width as i16 - 1);
                let y = y.clamp(0, self.height as i16 - 1);
                let w = w.min(self.width - x as u16);
                let h = h.min(self.height - y as u16);
                (x, y, w.max(1), h.max(1))
            }
            _ => (0, 0, self.width, self.height),
        };
        if let Some(shm) = self.shm.as_mut() {
            // Straight RGBA8 -> premultiplied native-endian ARGB32, damage
            // rows only (the rest of the segment already matches the
            // screen).
            let stride = self.width as usize * 4;
            let segment =
                unsafe { std::slice::from_raw_parts_mut(shm.addr, expected / 4) };
            for row in dy..dy + dh as i16 {
                let row_start = row as usize * stride + dx as usize * 4;
                let row_end = row_start + dw as usize * 4;
                for (dst, px) in segment[row_start / 4..row_end / 4]
                    .iter_mut()
                    .zip(frame[row_start..row_end].as_chunks::<4>().0.iter())
                {
                    *dst = rgba_to_premultiplied_argb(px);
                }
            }
            self.conn.shm_put_image(
                    self.wid,
                    self.gc,
                    self.width,
                    self.height,
                    dx as u16,
                    dy as u16,
                    dw,
                    dh,
                    dx,
                    dy,
                    depth,
                    x11rb::protocol::xproto::ImageFormat::Z_PIXMAP.into(),
                    false,
                    shm.seg,
                    0,
                )?
                .check()?;
        } else {
            // The socket path converts and ships only the damage rows.
            let stride = self.width as usize * 4;
            let mut pixels = Vec::with_capacity(dw as usize * dh as usize * 4);
            for row in dy..dy + dh as i16 {
                let row_start = row as usize * stride + dx as usize * 4;
                let row_end = row_start + dw as usize * 4;
                for px in frame[row_start..row_end].as_chunks::<4>().0.iter() {
                    pixels.extend_from_slice(&rgba_to_premultiplied_argb(px).to_ne_bytes());
                }
            }
            self.conn.put_image(
                x11rb::protocol::xproto::ImageFormat::Z_PIXMAP,
                self.wid,
                self.gc,
                dw,
                dh,
                dx,
                dy,
                0,
                depth,
                &pixels,
            )?;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Sets the click-through mask: only the given rectangles (in
    /// window coordinates) receive pointer input; everything else
    /// falls through to the windows below. An empty list makes the
    /// whole window click-through.
    pub fn set_input_region(&mut self, rects: &[Rect]) -> Result<(), HostError> {
        self.conn
            .shape_rectangles(
                x11rb::protocol::shape::SO::SET,
                x11rb::protocol::shape::SK::INPUT,
                x11rb::protocol::xproto::ClipOrdering::UNSORTED,
                self.wid,
                0,
                0,
                &rects.iter().map(|r| x11rb::protocol::xproto::Rectangle { x: r.x, y: r.y, width: r.width, height: r.height }).collect::<Vec<_>>(),
            )?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }

    /// Moves the window without resizing. Fire-and-forget: the configure
    /// request is flushed but its reply is not awaited — a drag issues one
    /// move per motion event (60-120Hz), and a synchronous round trip per
    /// move serializes the pointer stream behind the server. Configure
    /// errors surface through the connection's event stream instead.
    pub fn move_window(&mut self, x: i16, y: i16) -> Result<(), HostError> {
        self.conn
            .configure_window(self.wid, &ConfigureWindowAux::new().x(x as i32).y(y as i32))?;
        self.conn.flush()?;
        Ok(())
    }

    /// Re-asserts keep-above: an EWMH state-add client message plus a
    /// direct restack. Called periodically (and skipped while dragging)
    /// so windows raised later cannot cover the notch for long.
    pub fn reassert_above(&mut self) -> Result<(), HostError> {
        let root = self.root();
        let words: [u32; 4] = [
            1, // _NET_WM_STATE_ADD
            self.atoms._NET_WM_STATE_ABOVE,
            0,
            1, // source indication: application
        ];
        let mut data = [0u8; 20];
        for (slot, word) in data.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            slot.copy_from_slice(&word.to_ne_bytes());
        }
        let message = ClientMessageEvent::new(32, self.wid, self.atoms._NET_WM_STATE, data);
        self.conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            message,
        )?;
        self.conn
            .configure_window(
                self.wid,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            )?
            .check()?;
        self.conn.flush()?;
        Ok(())
    }

    /// The primary monitor's `_NET_WORKAREA` (usable region below
    /// panels and docks). Falls back to the full screen when the
    /// property is absent.
    pub fn workarea(&self) -> Geometry {
        let screen = &self.conn.setup().roots[self.screen];
        let fallback = Geometry {
            x: 0,
            y: 0,
            width: screen.width_in_pixels,
            height: screen.height_in_pixels,
        };
        let Ok(cookie) = self.conn.get_property(
            false,
            screen.root,
            self.atoms._NET_WORKAREA,
            AtomEnum::CARDINAL,
            0,
            4,
        ) else {
            return fallback;
        };
        let Ok(reply) = cookie.reply() else {
            return fallback;
        };
        let Some(mut words) = reply.value32() else {
            return fallback;
        };
        match (words.next(), words.next(), words.next(), words.next()) {
            (Some(x), Some(y), Some(w), Some(h)) => Geometry {
                x: x as i16,
                y: y as i16,
                width: w as u16,
                height: h as u16,
            },
            _ => fallback,
        }
    }

    /// Waits up to `timeout_ms` for the X socket to become readable,
    /// then drains and translates pending events. A negative timeout
    /// waits indefinitely; zero never waits. Returns events in order.
    pub fn poll_events(&mut self, timeout_ms: i32) -> Result<Vec<HostEvent>, HostError> {
        let debug = std::env::var_os("LEKUVO_DEBUG").is_some();
        let mut drained: Vec<HostEvent> = Vec::new();
        while let Some(event) = self.conn.poll_for_event()? {
            if debug {
                eprintln!("lekuvo-host: raw event {event:?}");
            }
            let destroyed = matches!(&event, Event::DestroyNotify(e) if e.window == self.wid);
            drained.extend(translate(event, self.wid, &|kc, shift| lookup_keysym(&self.conn, kc, shift)));
            if destroyed {
                return Ok(drained);
            }
        }
        if drained.is_empty() && timeout_ms != 0 {
            self.conn.flush()?;
            let fd = self.conn.stream().as_raw_fd();
            let mut pollfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut pollfd, 1, timeout_ms) };
            if std::env::var_os("LEKUVO_DEBUG").is_some() && ready > 0 {
                eprintln!("lekuvo-host: poll ready={ready} revents={:#x} timeout={timeout_ms}", pollfd.revents);
            }
            if ready > 0 {
                while let Some(event) = self.conn.poll_for_event()? {
                    let destroyed = matches!(&event, Event::DestroyNotify(e) if e.window == self.wid);
                    drained.extend(translate(event, self.wid, &|kc, shift| lookup_keysym(&self.conn, kc, shift)));
                    if destroyed {
                        break;
                    }
                }
            }
        }
        Ok(drained)
    }
}

/// X11 state bits -> Modifiers (Shift/Control/Mod1=Alt/Mod4=Super).
/// X11 `PointerRoot` pseudo-window id for SetInputFocus.
const POINTER_ROOT_WINDOW: u32 = 1;

/// Release decision: hand focus to PointerRoot only when the
/// overlay currently holds it. Pure for unit tests (no X server).
fn focus_release_needed(current_focus: u32, overlay_wid: u32) -> bool {
    current_focus == overlay_wid
}

fn modifiers(state: u16) -> Modifiers {
    Modifiers {
        shift: state & 0x0001 != 0,
        ctrl: state & 0x0004 != 0,
        alt: state & 0x0008 != 0,
        super_key: state & 0x0040 != 0,
    }
}

/// Printable keysym -> UTF-8 text. Latin-1 keysyms map 1:1 to
/// Unicode; special keysyms (0xff00+) and function keys are None.
/// No dead-key/IME composition (documented contract limit).
fn keysym_text(keysym: u32) -> Option<String> {
    match keysym {
        0x20..=0x7e | 0xa0..=0xff => char::from_u32(keysym).map(|c| c.to_string()),
        _ => None,
    }
}

/// Keycode -> keysym via server mapping, shift selects index 1.
/// One round trip per key event (human typing rate; cache is a
/// phase-2 optimization if profiling ever shows it).
fn lookup_keysym(conn: &RustConnection, keycode: u8, shift: bool) -> u32 {
    let Ok(cookie) = conn.get_keyboard_mapping(keycode, 1) else { return 0 };
    let Ok(reply) = cookie.reply() else { return 0 };
    let per = reply.keysyms_per_keycode as usize;
    if per == 0 {
        return 0;
    }
    let idx = if shift && per > 1 { 1 } else { 0 };
    reply.keysyms.get(idx).copied().unwrap_or(0)
}

fn translate(event: Event, own_wid: u32, keysym_of: &dyn Fn(u8, bool) -> u32) -> Vec<HostEvent> {
    match event {
        Event::MotionNotify(e) => vec![HostEvent::Motion {
            x: e.event_x as f32,
            y: e.event_y as f32,
            rx: e.root_x as f32,
            ry: e.root_y as f32,
        }],
        Event::ButtonPress(e) => match e.detail {
            1 => vec![HostEvent::LeftPress {
                x: e.event_x as f32,
                y: e.event_y as f32,
                rx: e.root_x as f32,
                ry: e.root_y as f32,
            }],
            // Buttons 4/5 are wheel up/down; X delivers them as presses.
            4 => vec![HostEvent::Wheel {
                x: e.event_x as f32,
                y: e.event_y as f32,
                dy: -40.0,
            }],
            5 => vec![HostEvent::Wheel {
                x: e.event_x as f32,
                y: e.event_y as f32,
                dy: 40.0,
            }],
            _ => Vec::new(),
        },
        Event::ButtonRelease(e) if e.detail == 1 => vec![HostEvent::LeftRelease {
            x: e.event_x as f32,
            y: e.event_y as f32,
        }],
        Event::EnterNotify(e) => vec![HostEvent::Enter {
            x: e.event_x as f32,
            y: e.event_y as f32,
        }],
        Event::LeaveNotify(_) => vec![HostEvent::Leave],
        Event::Expose(_) => vec![HostEvent::Expose],
        Event::ConfigureNotify(e) if e.window == own_wid => vec![HostEvent::Configure(Box::new(Geometry {
            x: e.x,
            y: e.y,
            width: e.width,
            height: e.height,
        }))],
        // Root SUBSTRUCTURE_NOTIFY also reports OTHER windows being
        // destroyed; only our own destruction ends the app. A foreign
        // destroy is just a stacking change (keep-above re-raise).
        Event::DestroyNotify(e) if e.window == own_wid => vec![HostEvent::Destroyed],
        Event::DestroyNotify(_) => vec![HostEvent::StackingChanged],
        // C4: stacking signals. Visibility changes on our own window
        // mean something may cover us; configure/map of OTHER
        // top-level windows (root substructure notify) and root
        // property changes (_NET_CLIENT_LIST_STACKING) likewise.
        Event::VisibilityNotify(_) => vec![HostEvent::StackingChanged],
        Event::ConfigureNotify(e) if e.window != own_wid => {
            vec![HostEvent::StackingChanged]
        }
        Event::MapNotify(e) if e.window != own_wid => vec![HostEvent::StackingChanged],
        Event::PropertyNotify(_) => vec![HostEvent::StackingChanged],
        Event::KeyPress(e) => {
            let mods = modifiers(e.state.bits());
            let keysym = keysym_of(e.detail, mods.shift);
            vec![HostEvent::KeyPress {
                keycode: e.detail,
                keysym,
                text: if mods.ctrl || mods.alt { None } else { keysym_text(keysym) },
                modifiers: mods,
            }]
        }
        Event::KeyRelease(e) => {
            let mods = modifiers(e.state.bits());
            vec![HostEvent::KeyRelease {
                keycode: e.detail,
                keysym: keysym_of(e.detail, mods.shift),
                modifiers: mods,
            }]
        }
        Event::FocusIn(_) => vec![HostEvent::FocusChanged(true)],
        Event::FocusOut(_) => vec![HostEvent::FocusChanged(false)],
        _ => Vec::new(),
    }
}


use x11rb::protocol::xproto::StackMode;


/// Converts one straight-alpha RGBA8 pixel to a native-endian
/// premultiplied ARGB32 word (X Render's compositing convention).
/// A half-transparent red pixel (255,0,0,128) becomes 0x80800000, not
/// 0x80ff0000.
fn rgba_to_premultiplied_argb(px: &[u8]) -> u32 {
    let a = px[3] as u32;
    if a == 0 {
        return 0;
    }
    let r = (px[0] as u32 * a + 127) / 255;
    let g = (px[1] as u32 * a + 127) / 255;
    let b = (px[2] as u32 * a + 127) / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

#[cfg(test)]
mod tests {
    use super::{rgba_to_premultiplied_argb, translate};
    use crate::HostEvent;
    use x11rb::protocol::xproto::DestroyNotifyEvent;
    use x11rb::protocol::Event;

    fn destroy(window: u32) -> Event {
        Event::DestroyNotify(DestroyNotifyEvent {
            response_type: 17,
            sequence: 0,
            event: 1,
            window,
        })
    }

    #[test]
    fn foreign_destroy_is_not_overlay_destroyed() {
        // Closing an unrelated window must not exit Lekuvo (Dot PR#2 P1).
        assert_eq!(translate(destroy(999), 42, &|_, _| 0), vec![HostEvent::StackingChanged]);
    }

    #[test]
    fn own_destroy_is_destroyed() {
        assert_eq!(translate(destroy(42), 42, &|_, _| 0), vec![HostEvent::Destroyed]);
    }

    #[test]
    fn transparent_pixel_is_zero() {
        assert_eq!(rgba_to_premultiplied_argb(&[255, 0, 0, 0]), 0);
        assert_eq!(rgba_to_premultiplied_argb(&[12, 34, 56, 0]), 0);
    }

    #[test]
    fn opaque_pixel_keeps_channels() {
        assert_eq!(rgba_to_premultiplied_argb(&[255, 0, 0, 255]), 0xff_ff_00_00);
        assert_eq!(rgba_to_premultiplied_argb(&[1, 2, 3, 255]), 0xff_01_02_03);
    }

    #[test]
    fn half_transparent_red_premultiplies() {
        // (255,0,0,128): premultiplied red = 255*128/255 = 128.
        let word = rgba_to_premultiplied_argb(&[255, 0, 0, 128]);
        assert_eq!(word >> 24, 128);
        assert_eq!((word >> 16) & 0xff, 128);
        assert_eq!(word & 0xff_00, 0);
    }
}

/// The EWMH property contract, pinned without an X server: the atom
/// ids the interning would resolve to are irrelevant (they only wire
/// atoms into slots), so the tests use deterministic stand-ins.
#[cfg(test)]
mod wm_property_tests {
    use super::atom_property_writes;
    use super::Atoms;

    fn fake_atoms() -> Atoms {
        Atoms {
            WM_NAME: 1,
            UTF8_STRING: 2,
            _NET_WM_NAME: 3,
            _NET_WM_WINDOW_TYPE: 4,
            _NET_WM_WINDOW_TYPE_DOCK: 6,
            _NET_WM_STATE: 7,
            _NET_WM_STATE_ABOVE: 8,
            _NET_WM_STATE_SKIP_TASKBAR: 9,
            _NET_WM_STATE_SKIP_PAGER: 10,
            _NET_WORKAREA: 11,
        }
    }

    #[test]
    fn window_type_is_dock() {
        // GNOME's show desktop (Super+D / Windows+D) hides ordinary and
        // notification-type windows; DOCK windows stay on the desktop.
        let atoms = fake_atoms();
        let writes = atom_property_writes(&atoms);
        let (_, _, values) = writes
            .iter()
            .find(|(property, _, _)| *property == atoms._NET_WM_WINDOW_TYPE)
            .expect("window type is written");
        assert_eq!(values, &[atoms._NET_WM_WINDOW_TYPE_DOCK]);
    }

    #[test]
    fn wm_state_keeps_above_and_skips() {
        let atoms = fake_atoms();
        let writes = atom_property_writes(&atoms);
        let (_, _, values) = writes
            .iter()
            .find(|(property, _, _)| *property == atoms._NET_WM_STATE)
            .expect("wm state is written");
        assert_eq!(
            values,
            &[
                atoms._NET_WM_STATE_ABOVE,
                atoms._NET_WM_STATE_SKIP_TASKBAR,
                atoms._NET_WM_STATE_SKIP_PAGER,
            ]
        );
    }

    #[test]
    fn only_window_type_and_state_are_written() {
        // The exact write list: nothing else may appear — in particular
        // no _NET_WM_STRUT (the bar must not reserve desktop space) and
        // no notification-type fallback.
        let atoms = fake_atoms();
        let writes = atom_property_writes(&atoms);
        let touched: Vec<u32> = writes.iter().map(|(property, _, _)| *property).collect();
        assert_eq!(
            touched,
            vec![atoms._NET_WM_WINDOW_TYPE, atoms._NET_WM_STATE]
        );
        // Both atom-valued writes use the ATOM property type.
        for (_, property_type, _) in &writes {
            assert_eq!(*property_type, x11rb::protocol::xproto::AtomEnum::ATOM.into());
        }
    }
}
impl OverlayHost for NotchWindow {
    fn screen_geometry(&self) -> Geometry {
        self.workarea()
    }
    fn refresh_rate_hz(&self) -> Option<f64> {
        // RandR query not wired yet; frame pacer defaults to 60 Hz.
        None
    }
    fn set_bounds(&mut self, bounds: Rect) -> Result<(), HostError> {
        if bounds.width == self.width && bounds.height == self.height {
            return self.move_window(bounds.x, bounds.y);
        }
        self.conn
            .configure_window(
                self.wid,
                &ConfigureWindowAux::new()
                    .x(bounds.x as i32)
                    .y(bounds.y as i32)
                    .width(bounds.width as u32)
                    .height(bounds.height as u32),
            )?
            .check()?;
        self.width = bounds.width;
        self.height = bounds.height;
        // Segment is sized for the old surface; drop to PutImage.
        self.shm = None;
        self.conn.flush()?;
        Ok(())
    }
    fn set_input_region(&mut self, rects: &[Rect]) -> Result<(), HostError> {
        NotchWindow::set_input_region(self, rects)
    }
    fn set_keep_above(&mut self, above: bool) -> Result<(), HostError> {
        if above {
            self.reassert_above()
        } else {
            Ok(())
        }
    }
    fn present_rgba(
        &mut self,
        frame: &[u8],
        damage: Option<(i16, i16, u16, u16)>,
    ) -> Result<(), HostError> {
        self.present_with_damage(frame, damage)
    }
    fn poll_events(&mut self, timeout_ms: i32) -> Result<Vec<HostEvent>, HostError> {
        NotchWindow::poll_events(self, timeout_ms)
    }
    fn wake_fd(&self) -> Option<RawFd> {
        Some(self.conn.stream().as_raw_fd())
    }
    fn set_keyboard_focus(&mut self, focus: bool) -> Result<(), HostError> {
        use x11rb::protocol::xproto::InputFocus;
        if focus {
            self.conn
                .set_input_focus(InputFocus::PARENT, self.wid, x11rb::CURRENT_TIME)?
                .check()?;
        } else {
            // Real release (Dot PR#3): only hand off if we actually
            // hold focus, so releasing never steals focus from the
            // window the user already switched to. Handoff target
            // is PointerRoot (focus window id 1), the standard
            // "no explicit focus" state; the WM then applies its
            // own policy on next activation.
            let current = self.conn.get_input_focus()?.reply()?.focus;
            if focus_release_needed(current, self.wid) {
                self.conn
                    .set_input_focus(InputFocus::POINTER_ROOT, POINTER_ROOT_WINDOW, x11rb::CURRENT_TIME)?
                    .check()?;
            }
        }
        self.conn.flush()?;
        Ok(())
    }
}


#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn keysym_text_printable_only() {
        assert_eq!(keysym_text(0x61).as_deref(), Some("a"));
        assert_eq!(keysym_text(0x41).as_deref(), Some("A"));
        assert_eq!(keysym_text(0x20).as_deref(), Some(" "));
        assert_eq!(keysym_text(0xff0d), None, "Return is special");
        assert_eq!(keysym_text(0xff08), None, "BackSpace is special");
        assert_eq!(keysym_text(0), None);
    }

    #[test]
    fn focus_release_only_when_overlay_holds_it() {
        assert!(focus_release_needed(0x400001, 0x400001));
        assert!(!focus_release_needed(0x400002, 0x400001), "user window focused: no steal");
        assert!(!focus_release_needed(POINTER_ROOT_WINDOW, 0x400001));
        assert!(!focus_release_needed(0, 0x400001), "None focus: nothing to release");
    }

    #[test]
    fn modifier_bits_decode() {
        let m = modifiers(0x0001 | 0x0004 | 0x0040);
        assert!(m.shift && m.ctrl && m.super_key && !m.alt);
        assert_eq!(modifiers(0), Modifiers::default());
    }
}
