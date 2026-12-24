//! Pure-Rust embedded nested Wayland compositor for `App stage`.
//!
//! Runs on a dedicated background thread with a private Unix socket under `$XDG_RUNTIME_DIR`
//! so native Wayland applications (browsers, terminals, editors, Blender, GTK/Qt/Electron)
//! render directly into GTK4 textures (`wl_shm` -> `gdk::MemoryTexture`, and zero-copy
//! `zwp_linux_dmabuf_v1` -> `gdk::DmabufTextureBuilder`) inside the `App stage` card.
//! Works identically on every Linux desktop/distro without any Hyprland-specific IPC.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::single_pixel_buffer::v1::server::wp_single_pixel_buffer_manager_v1;
use wayland_protocols::wp::viewporter::server::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::decoration::zv1::server::{
    zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::shell::server::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_server::backend::ClientId;
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_data_offer,
    wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_seat, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface, wl_touch,
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, ListeningSocket, New,
    Resource, WEnum,
};

// DRM fourcc codes (little-endian ASCII).
pub const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241; // 'AR24'
pub const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258; // 'XR24'
pub const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241; // 'AB24'
pub const DRM_FORMAT_XBGR8888: u32 = 0x3432_4258; // 'XB24'

// Default viewport dimensions advertised to clients before the card allocates a real size.
const DEFAULT_VIEWPORT_W: i32 = 1280;
const DEFAULT_VIEWPORT_H: i32 = 800;
const XDG_STATE_MAXIMIZED: u32 = 2;
const XDG_STATE_ACTIVATED: u32 = 4;

// Minimal libxkbcommon bindings (always present alongside GTK4 on Linux).
#[repr(C)]
struct XkbContext {
    _private: [u8; 0],
}
#[repr(C)]
struct XkbKeymap {
    _private: [u8; 0],
}
#[repr(C)]
struct XkbRuleNames {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

#[link(name = "xkbcommon")]
unsafe extern "C" {
    fn xkb_context_new(flags: u32) -> *mut XkbContext;
    fn xkb_context_unref(ctx: *mut XkbContext);
    fn xkb_keymap_new_from_names(
        ctx: *mut XkbContext,
        names: *const XkbRuleNames,
        flags: u32,
    ) -> *mut XkbKeymap;
    fn xkb_keymap_get_as_string(keymap: *mut XkbKeymap, format: u32) -> *mut c_char;
    fn xkb_keymap_unref(keymap: *mut XkbKeymap);
}

fn compile_xkb_keymap_bytes() -> Option<Vec<u8>> {
    let layout = std::env::var("XKB_DEFAULT_LAYOUT").unwrap_or_else(|_| "us".to_string());
    let variant = std::env::var("XKB_DEFAULT_VARIANT").unwrap_or_default();
    let model = std::env::var("XKB_DEFAULT_MODEL").unwrap_or_default();
    let options = std::env::var("XKB_DEFAULT_OPTIONS").unwrap_or_default();
    let c_layout = CString::new(layout).ok()?;
    let c_variant = CString::new(variant).ok()?;
    let c_model = CString::new(model).ok()?;
    let c_options = CString::new(options).ok()?;
    let names = XkbRuleNames {
        rules: std::ptr::null(),
        model: if c_model.as_bytes().is_empty() {
            std::ptr::null()
        } else {
            c_model.as_ptr()
        },
        layout: c_layout.as_ptr(),
        variant: if c_variant.as_bytes().is_empty() {
            std::ptr::null()
        } else {
            c_variant.as_ptr()
        },
        options: if c_options.as_bytes().is_empty() {
            std::ptr::null()
        } else {
            c_options.as_ptr()
        },
    };
    // SAFETY: libxkbcommon accepts valid C strings or NULL in XkbRuleNames; returned string
    // is freed with libc::free and handles are unref'd before returning.
    unsafe {
        let ctx = xkb_context_new(0);
        if ctx.is_null() {
            return None;
        }
        let keymap = xkb_keymap_new_from_names(ctx, &names, 0);
        let fallback_km = if keymap.is_null() {
            xkb_keymap_new_from_names(ctx, std::ptr::null(), 0)
        } else {
            keymap
        };
        if fallback_km.is_null() {
            xkb_context_unref(ctx);
            return None;
        }
        let raw = xkb_keymap_get_as_string(fallback_km, 1); // XKB_KEYMAP_FORMAT_TEXT_V1
        let out = if raw.is_null() {
            None
        } else {
            let bytes = CStr::from_ptr(raw).to_bytes_with_nul().to_vec();
            libc::free(raw.cast::<c_void>());
            Some(bytes)
        };
        xkb_keymap_unref(fallback_km);
        xkb_context_unref(ctx);
        out
    }
}

fn create_memfd_with_bytes(name: &str, bytes: &[u8]) -> Option<OwnedFd> {
    let c_name = CString::new(name).ok()?;
    // SAFETY: `memfd_create` returns a fresh file descriptor or -1 on error.
    let raw_fd = unsafe { libc::memfd_create(c_name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
        return None;
    }
    // SAFETY: raw_fd is newly created and owned uniquely by us.
    let mut file = unsafe { File::from_raw_fd(raw_fd) };
    file.write_all(bytes).ok()?;
    // Rewind so clients reading sequentially or mapping see offset 0.
    // SAFETY: valid owned fd.
    unsafe {
        libc::lseek(file.as_raw_fd(), 0, libc::SEEK_SET);
    }
    Some(OwnedFd::from(file))
}

fn render_node_dev_id() -> Option<(PathBuf, u64)> {
    let path = PathBuf::from("/dev/dri/renderD128");
    if !path.exists() {
        return None;
    }
    let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `c_path` is valid NUL-terminated string, `st` is valid out-param.
    let rc = unsafe { libc::stat(c_path.as_ptr(), &mut st) };
    if rc == 0 && st.st_rdev != 0 {
        Some((path, st.st_rdev))
    } else {
        None
    }
}

fn create_pipe_pair() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as c_int; 2];
    // SAFETY: `pipe2` initializes both fds on success.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: newly created unique fds.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn write_wake_byte(fd: RawFd) {
    let byte = [1u8; 1];
    // SAFETY: fd is a non-blocking pipe write end kept alive for the server's lifetime.
    unsafe {
        let _ = libc::write(fd, byte.as_ptr().cast::<c_void>(), 1);
    }
}

fn drain_wake_pipe(fd: RawFd) {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: fd is non-blocking pipe read end.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
        if n <= 0 {
            break;
        }
    }
}

/// Public handle for releasing a DMA-BUF back to its Wayland client once GTK finishes drawing.
#[derive(Clone)]
pub struct DmabufReleaseHandle {
    tx: Sender<EmbedCommand>,
    wake_fd: Arc<Mutex<Option<RawFd>>>,
    release_id: u64,
}

impl DmabufReleaseHandle {
    pub fn release(&self) {
        let _ = self.tx.send(EmbedCommand::ReleaseDmabuf {
            release_id: self.release_id,
        });
        if let Ok(guard) = self.wake_fd.lock()
            && let Some(fd) = *guard
        {
            write_wake_byte(fd);
        }
    }
}

#[derive(Debug)]
pub struct DmabufPlane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShmPixelFormat {
    Argb8888,
    Xrgb8888,
}

pub enum LayerContent {
    Shm {
        width: i32,
        height: i32,
        stride: usize,
        format: ShmPixelFormat,
        bytes: Arc<Vec<u8>>,
    },
    Dmabuf {
        width: i32,
        height: i32,
        fourcc: u32,
        modifier: u64,
        y_invert: bool,
        planes: Arc<Mutex<Option<Vec<DmabufPlane>>>>,
        release_handle: DmabufReleaseHandle,
    },
    Solid {
        rgba: [f32; 4],
    },
}

impl Clone for LayerContent {
    fn clone(&self) -> Self {
        match self {
            Self::Shm {
                width,
                height,
                stride,
                format,
                bytes,
            } => Self::Shm {
                width: *width,
                height: *height,
                stride: *stride,
                format: *format,
                bytes: Arc::clone(bytes),
            },
            Self::Dmabuf {
                width,
                height,
                fourcc,
                modifier,
                y_invert,
                planes,
                release_handle,
            } => Self::Dmabuf {
                width: *width,
                height: *height,
                fourcc: *fourcc,
                modifier: *modifier,
                y_invert: *y_invert,
                planes: Arc::clone(planes),
                release_handle: release_handle.clone(),
            },
            Self::Solid { rgba } => Self::Solid { rgba: *rgba },
        }
    }
}

#[derive(Clone)]
pub struct SurfaceLayer {
    pub surface_id: u64,
    pub x: i32,
    pub y: i32,
    pub dst_w: i32,
    pub dst_h: i32,
    pub opaque: bool,
    pub content: LayerContent,
}

#[derive(Clone)]
pub struct ComposedFrame {
    pub toplevel_id: u64,
    pub root_w: i32,
    pub root_h: i32,
    pub layers: Vec<SurfaceLayer>,
}

pub enum EmbedCommand {
    SetActive {
        toplevel_id: Option<u64>,
    },
    ResizeToplevel {
        toplevel_id: u64,
        width: i32,
        height: i32,
    },
    FrameDone {
        toplevel_id: u64,
        time_ms: u32,
    },
    CloseToplevel {
        toplevel_id: u64,
    },
    ReleaseDmabuf {
        release_id: u64,
    },
    PointerEnter {
        toplevel_id: u64,
        x: f64,
        y: f64,
    },
    PointerMotion {
        toplevel_id: u64,
        x: f64,
        y: f64,
        time_ms: u32,
    },
    PointerLeave,
    PointerButton {
        toplevel_id: u64,
        x: f64,
        y: f64,
        button: u32,
        pressed: bool,
        time_ms: u32,
    },
    PointerAxis {
        dx: f64,
        dy: f64,
        discrete_x: i32,
        discrete_y: i32,
        time_ms: u32,
    },
    KeyboardFocus {
        toplevel_id: Option<u64>,
    },
    KeyboardKey {
        keycode: u32,
        pressed: bool,
        time_ms: u32,
    },
    KeyboardModifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    Shutdown,
}

pub enum EmbedEvent {
    ToplevelAdded {
        id: u64,
        client_pid: Option<u32>,
        title: String,
        app_id: String,
    },
    ToplevelUpdated {
        id: u64,
        title: String,
        app_id: String,
    },
    ToplevelRemoved {
        id: u64,
    },
    ToplevelCommitted {
        id: u64,
        frame: ComposedFrame,
    },
}

/// Public client-facing handle owned by GTK's main thread.
pub struct EmbeddedWaylandServer {
    pub socket_name: String,
    cmd_tx: Sender<EmbedCommand>,
    cmd_wake_fd: Arc<Mutex<Option<RawFd>>>,
    _cmd_wake_owner: OwnedFd,
    evt_rx: Receiver<EmbedEvent>,
    evt_wake_read: OwnedFd,
    wake_pending: Arc<AtomicBool>,
    wake_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    thread: Option<JoinHandle<()>>,
    pub dmabuf_enabled: bool,
}

impl std::fmt::Debug for EmbeddedWaylandServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedWaylandServer")
            .field("socket_name", &self.socket_name)
            .field("dmabuf_enabled", &self.dmabuf_enabled)
            .finish()
    }
}

impl EmbeddedWaylandServer {
    /// Starts the embedded Wayland compositor thread using the host renderer's supported
    /// DMA-BUF `(fourcc, modifier)` pairs (pass empty slice to force pure `wl_shm`).
    pub fn start(dmabuf_formats: Vec<(u32, u64)>) -> Result<Self, String> {
        let listening = ListeningSocket::bind_auto("pf-stage", 1..64)
            .map_err(|e| format!("Failed to bind embedded Wayland socket: {e}"))?;
        let socket_name = listening
            .socket_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "Embedded Wayland socket name is not UTF-8".to_string())?
            .to_string();

        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let (cmd_wake_read, cmd_wake_write) =
            create_pipe_pair().map_err(|e| format!("pipe2 cmd failed: {e}"))?;
        let (evt_wake_read, evt_wake_write) =
            create_pipe_pair().map_err(|e| format!("pipe2 evt failed: {e}"))?;

        let cmd_wake_raw = cmd_wake_write.as_raw_fd();
        let cmd_wake_shared = Arc::new(Mutex::new(Some(cmd_wake_raw)));
        let cmd_tx_for_state = cmd_tx.clone();
        let cmd_wake_for_state = Arc::clone(&cmd_wake_shared);
        let wake_pending = Arc::new(AtomicBool::new(false));
        let wake_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
        let wake_pending_t = Arc::clone(&wake_pending);
        let wake_hook_t = Arc::clone(&wake_hook);

        let disable_dmabuf = std::env::var("PF_STAGE_DISABLE_DMABUF")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let filtered_formats = if disable_dmabuf {
            Vec::new()
        } else {
            filter_supported_dmabuf_formats(&dmabuf_formats)
        };
        let render_dev = if filtered_formats.is_empty() {
            None
        } else {
            render_node_dev_id()
        };
        let dmabuf_enabled = render_dev.is_some() && !filtered_formats.is_empty();

        let thread = thread::Builder::new()
            .name("pf-wayland-embed".to_string())
            .spawn(move || {
                run_compositor_loop(
                    listening,
                    cmd_rx,
                    cmd_wake_read,
                    evt_tx,
                    evt_wake_write,
                    cmd_tx_for_state,
                    cmd_wake_for_state,
                    wake_pending_t,
                    wake_hook_t,
                    filtered_formats,
                    render_dev.map(|(_, dev)| dev),
                );
            })
            .map_err(|e| format!("Failed to spawn Wayland compositor thread: {e}"))?;

        Ok(Self {
            socket_name,
            cmd_tx,
            cmd_wake_fd: cmd_wake_shared,
            _cmd_wake_owner: cmd_wake_write,
            evt_rx,
            evt_wake_read,
            wake_pending,
            wake_hook,
            thread: Some(thread),
            dmabuf_enabled,
        })
    }

    pub fn set_wake_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        if let Ok(mut guard) = self.wake_hook.lock() {
            *guard = Some(hook);
        }
    }

    #[must_use]
    pub fn event_wake_fd(&self) -> RawFd {
        self.evt_wake_read.as_raw_fd()
    }

    pub fn drain_events(&self) -> Vec<EmbedEvent> {
        self.wake_pending.store(false, Ordering::Release);
        drain_wake_pipe(self.evt_wake_read.as_raw_fd());
        let mut out = Vec::new();
        while let Ok(ev) = self.evt_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    pub fn send(&self, cmd: EmbedCommand) {
        let _ = self.cmd_tx.send(cmd);
        if let Ok(guard) = self.cmd_wake_fd.lock()
            && let Some(fd) = *guard
        {
            write_wake_byte(fd);
        }
    }
}

impl Drop for EmbeddedWaylandServer {
    fn drop(&mut self) {
        self.send(EmbedCommand::Shutdown);
        if let Ok(mut guard) = self.cmd_wake_fd.lock() {
            *guard = None;
        }
        if let Some(jh) = self.thread.take() {
            let _ = jh.join();
        }
    }
}

/// Filters GTK-reported `(fourcc, modifier)` pairs down to the RGB/ARGB/XRGB formats
/// most Linux Wayland clients (Mesa, Chromium, Firefox, Blender, GTK4, Qt6) render with.
#[must_use]
pub fn filter_supported_dmabuf_formats(raw: &[(u32, u64)]) -> Vec<(u32, u64)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &(fourcc, modifier) in raw {
        if matches!(
            fourcc,
            DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888
        ) && seen.insert((fourcc, modifier))
        {
            out.push((fourcc, modifier));
        }
    }
    // Always prioritize ARGB8888/XRGB8888 first.
    out.sort_by_key(|&(f, m)| {
        let prio = match f {
            DRM_FORMAT_ARGB8888 => 0,
            DRM_FORMAT_XRGB8888 => 1,
            DRM_FORMAT_ABGR8888 => 2,
            DRM_FORMAT_XBGR8888 => 3,
            _ => 4,
        };
        (prio, m)
    });
    out
}

/// Builds the binary format table expected by `zwp_linux_dmabuf_feedback_v1.format_table`.
/// Each entry is 16 bytes: `u32 fourcc`, `u32 pad(0)`, `u64 modifier` in native endianness.
#[must_use]
pub fn build_dmabuf_format_table(formats: &[(u32, u64)]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(formats.len() * 16);
    for &(fourcc, modifier) in formats {
        buf.extend_from_slice(&fourcc.to_ne_bytes());
        buf.extend_from_slice(&0u32.to_ne_bytes());
        buf.extend_from_slice(&modifier.to_ne_bytes());
    }
    buf
}

/// Validates that an SHM buffer slice lies strictly within its backing pool.
#[must_use]
pub fn shm_buffer_byte_range(
    pool_len: usize,
    offset: i32,
    width: i32,
    height: i32,
    stride: i32,
) -> Option<(usize, usize)> {
    if offset < 0 || width <= 0 || height <= 0 || stride < width.checked_mul(4)? {
        return None;
    }
    let start = usize::try_from(offset).ok()?;
    let h = usize::try_from(height).ok()?;
    let s = usize::try_from(stride).ok()?;
    let bytes = h.checked_mul(s)?;
    let end = start.checked_add(bytes)?;
    if end <= pool_len {
        Some((start, bytes))
    } else {
        None
    }
}

/// Computes a popup's position relative to its parent surface from an `xdg_positioner`.
#[must_use]
pub fn compute_popup_rect(
    pos: &PositionerData,
    parent_w: i32,
    parent_h: i32,
) -> (i32, i32, i32, i32) {
    let w = pos.width.max(1);
    let h = pos.height.max(1);
    let (ax, ay, aw, ah) = pos.anchor_rect;

    let anchor_x = match pos.anchor.unwrap_or(xdg_positioner::Anchor::None) {
        xdg_positioner::Anchor::Left
        | xdg_positioner::Anchor::TopLeft
        | xdg_positioner::Anchor::BottomLeft => ax,
        xdg_positioner::Anchor::Right
        | xdg_positioner::Anchor::TopRight
        | xdg_positioner::Anchor::BottomRight => ax + aw,
        _ => ax + aw / 2,
    };
    let anchor_y = match pos.anchor.unwrap_or(xdg_positioner::Anchor::None) {
        xdg_positioner::Anchor::Top
        | xdg_positioner::Anchor::TopLeft
        | xdg_positioner::Anchor::TopRight => ay,
        xdg_positioner::Anchor::Bottom
        | xdg_positioner::Anchor::BottomLeft
        | xdg_positioner::Anchor::BottomRight => ay + ah,
        _ => ay + ah / 2,
    };
    let mut x = match pos.gravity.unwrap_or(xdg_positioner::Gravity::None) {
        xdg_positioner::Gravity::Left
        | xdg_positioner::Gravity::TopLeft
        | xdg_positioner::Gravity::BottomLeft => anchor_x - w,
        xdg_positioner::Gravity::Right
        | xdg_positioner::Gravity::TopRight
        | xdg_positioner::Gravity::BottomRight => anchor_x,
        _ => anchor_x - w / 2,
    } + pos.offset_x;
    let mut y = match pos.gravity.unwrap_or(xdg_positioner::Gravity::None) {
        xdg_positioner::Gravity::Top
        | xdg_positioner::Gravity::TopLeft
        | xdg_positioner::Gravity::TopRight => anchor_y - h,
        xdg_positioner::Gravity::Bottom
        | xdg_positioner::Gravity::BottomLeft
        | xdg_positioner::Gravity::BottomRight => anchor_y,
        _ => anchor_y - h / 2,
    } + pos.offset_y;

    // Keep popup visible inside the card viewport when possible.
    if parent_w > 0 && w <= parent_w {
        x = x.clamp(0, parent_w - w);
    } else if x < 0 {
        x = 0;
    }
    if parent_h > 0 && h <= parent_h {
        y = y.clamp(0, parent_h - h);
    } else if y < 0 {
        y = 0;
    }
    (x, y, w, h)
}

// ============================================================================
// Compositor internal state & protocol object data
// ============================================================================

#[derive(Clone, Copy, Debug)]
struct IdData(u64);

struct ShmPool {
    fd: OwnedFd,
    len: usize,
    ptr: *mut c_void,
    ref_count: usize,
    destroyed: bool,
}

impl ShmPool {
    fn new(fd: OwnedFd, len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        // SAFETY: mapping client shm fd read-only with valid positive length.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        Some(Self {
            fd,
            len,
            ptr,
            ref_count: 0,
            destroyed: false,
        })
    }

    fn resize(&mut self, new_len: usize) {
        if new_len == 0 || new_len == self.len {
            return;
        }
        if !self.ptr.is_null() && self.ptr != libc::MAP_FAILED {
            // SAFETY: unmapping the exact region we mapped earlier.
            unsafe {
                let _ = libc::munmap(self.ptr, self.len);
            }
        }
        // SAFETY: remapping client shm fd with new length.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                new_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                self.fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            self.ptr = std::ptr::null_mut();
            self.len = 0;
        } else {
            self.ptr = ptr;
            self.len = new_len;
        }
    }

    fn copy_slice(&self, start: usize, byte_len: usize) -> Option<Vec<u8>> {
        if self.ptr.is_null() || start.checked_add(byte_len)? > self.len {
            return None;
        }
        let mut out = vec![0u8; byte_len];
        // SAFETY: bounds checked above against `self.len`; client pool is PROT_READ mapped.
        // Note: on Linux, clients are expected not to shrink shm files below announced pool size;
        // copying immediately ensures we drop references fast.
        unsafe {
            let src = self.ptr.cast::<u8>().add(start);
            std::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), byte_len);
        }
        Some(out)
    }
}

impl Drop for ShmPool {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.ptr != libc::MAP_FAILED {
            // SAFETY: unmapping exact mapped slice.
            unsafe {
                let _ = libc::munmap(self.ptr, self.len);
            }
        }
    }
}

// Note: `ShmPool` is only ever accessed on the compositor thread.
unsafe impl Send for ShmPool {}

enum BufferBacking {
    Shm {
        pool_id: u64,
        offset: i32,
        width: i32,
        height: i32,
        stride: i32,
        format: ShmPixelFormat,
    },
    Dmabuf {
        width: i32,
        height: i32,
        fourcc: u32,
        modifier: u64,
        y_invert: bool,
        planes: Vec<(OwnedFd, u32, u32)>, // (fd, offset, stride)
    },
    Solid {
        rgba: [f32; 4],
    },
}

struct BufferRecord {
    wl_buf: wl_buffer::WlBuffer,
    backing: BufferBacking,
}

struct PendingDmabufPlane {
    fd: OwnedFd,
    offset: u32,
    stride: u32,
}

struct DmabufParamsState {
    width: i32,
    height: i32,
    fourcc: u32,
    flags: u32,
    modifier: u64,
    planes: HashMap<u32, PendingDmabufPlane>,
}

#[derive(Clone, Debug, Default)]
pub struct PositionerData {
    pub width: i32,
    pub height: i32,
    pub anchor_rect: (i32, i32, i32, i32),
    pub anchor: Option<xdg_positioner::Anchor>,
    pub gravity: Option<xdg_positioner::Gravity>,
    pub constraint_adjustment: u32,
    pub offset_x: i32,
    pub offset_y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SurfaceRole {
    None,
    Toplevel(u64),
    Popup(u64),
    Subsurface(u64),
}

struct SurfaceState {
    wl_surface: wl_surface::WlSurface,
    role: SurfaceRole,
    // Pending double-buffered state
    pending_buffer_id: Option<Option<u64>>, // Some(None) clears buffer
    pending_damaged: bool,
    pending_scale: i32,
    pending_viewport_dst: Option<Option<(i32, i32)>>,
    pending_frame_callbacks: Vec<wl_callback::WlCallback>,
    // Committed state
    scale: i32,
    viewport_dst: Option<(i32, i32)>,
    committed_content: Option<(LayerContent, i32, i32)>, // (content, buf_w, buf_h)
    committed_opaque: bool,
    frame_callbacks: Vec<(wl_callback::WlCallback, Instant)>,
    // Subsurface stacking relative to self: entries are surface_id (`0` represents self).
    sub_order: Vec<u64>,
}

impl SurfaceState {
    fn new(wl_surface: wl_surface::WlSurface) -> Self {
        Self {
            wl_surface,
            role: SurfaceRole::None,
            pending_buffer_id: None,
            pending_damaged: false,
            pending_scale: 1,
            pending_viewport_dst: None,
            pending_frame_callbacks: Vec::new(),
            scale: 1,
            viewport_dst: None,
            committed_content: None,
            committed_opaque: false,
            frame_callbacks: Vec::new(),
            sub_order: vec![0],
        }
    }

    fn logical_size(&self) -> (i32, i32) {
        if let Some((dw, dh)) = self.viewport_dst
            && dw > 0
            && dh > 0
        {
            return (dw, dh);
        }
        if let Some((_, bw, bh)) = &self.committed_content {
            let sc = self.scale.max(1);
            return ((bw / sc).max(1), (bh / sc).max(1));
        }
        (0, 0)
    }
}

struct SubsurfaceState {
    surface_id: u64,
    parent_surface_id: u64,
    pending_pos: (i32, i32),
    pos: (i32, i32),
}

struct XdgSurfaceState {
    surface_id: u64,
    xdg_surface: xdg_surface::XdgSurface,
    toplevel_id: Option<u64>,
    popup_id: Option<u64>,
    pending_geometry: Option<Option<(i32, i32, i32, i32)>>,
    geometry: Option<(i32, i32, i32, i32)>,
}

struct ToplevelState {
    client_pid: Option<u32>,
    parent_toplevel_id: Option<u64>,
    surface_id: u64,
    xdg_surface_id: u64,
    xdg_toplevel: xdg_toplevel::XdgToplevel,
    decoration: Option<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    title: String,
    app_id: String,
    desired_w: i32,
    desired_h: i32,
    configured_once: bool,
    announced: bool,
    activated: bool,
    popups: Vec<u64>,
}

struct PopupState {
    parent_surface_id: u64,
    owner_toplevel_id: Option<u64>,
    surface_id: u64,
    xdg_surface_id: u64,
    xdg_popup: xdg_popup::XdgPopup,
    rect: (i32, i32, i32, i32),
    configured_once: bool,
}

struct CompositorState {
    next_id: u64,
    next_serial: u32,
    start_time: Instant,
    display_handle: DisplayHandle,
    evt_tx: Sender<EmbedEvent>,
    evt_wake_fd: RawFd,
    wake_pending: Arc<AtomicBool>,
    wake_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    cmd_tx: Sender<EmbedCommand>,
    cmd_wake_fd: Arc<Mutex<Option<RawFd>>>,
    dmabuf_formats: Vec<(u32, u64)>,
    dmabuf_table_bytes: Vec<u8>,
    render_dev: Option<u64>,
    keymap_bytes: Vec<u8>,

    surfaces: HashMap<u64, SurfaceState>,
    subsurfaces: HashMap<u64, SubsurfaceState>,
    xdg_surfaces: HashMap<u64, XdgSurfaceState>,
    toplevels: HashMap<u64, ToplevelState>,
    popups: HashMap<u64, PopupState>,
    positioners: HashMap<u64, PositionerData>,
    shm_pools: HashMap<u64, ShmPool>,
    buffers: HashMap<u64, BufferRecord>,
    dmabuf_params: HashMap<u64, DmabufParamsState>,
    in_flight_dmabufs: HashMap<u64, wl_buffer::WlBuffer>,

    pointers: Vec<wl_pointer::WlPointer>,
    keyboards: Vec<wl_keyboard::WlKeyboard>,
    outputs: Vec<wl_output::WlOutput>,

    active_toplevel_id: Option<u64>,
    keyboard_toplevel_id: Option<u64>,
    pointer_surface_id: Option<u64>,
    pointer_surface_origin: (i32, i32),
    pointer_toplevel_id: Option<u64>,
    last_pointer_xy: (f64, f64),
    keyboard_mods: (u32, u32, u32, u32), // depressed, latched, locked, group
    output_size: (i32, i32),
}

impl CompositorState {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn next_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        s
    }

    fn now_ms(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    fn emit(&self, ev: EmbedEvent) {
        let _ = self.evt_tx.send(ev);
        write_wake_byte(self.evt_wake_fd);
        if self
            .wake_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && let Ok(guard) = self.wake_hook.lock()
            && let Some(hook) = guard.as_ref()
        {
            hook();
        }
    }

    fn owner_toplevel_of_surface(&self, mut sid: u64) -> Option<u64> {
        for _ in 0..16 {
            let surf = self.surfaces.get(&sid)?;
            match surf.role {
                SurfaceRole::Toplevel(tid) => return Some(tid),
                SurfaceRole::Popup(pid) => {
                    let pop = self.popups.get(&pid)?;
                    if let Some(tid) = pop.owner_toplevel_id {
                        return Some(tid);
                    }
                    sid = pop.parent_surface_id;
                }
                SurfaceRole::Subsurface(sub_id) => {
                    sid = self.subsurfaces.get(&sub_id)?.parent_surface_id;
                }
                SurfaceRole::None => return None,
            }
        }
        None
    }

    fn send_toplevel_configure(&mut self, tid: u64) {
        let serial = self.next_serial();
        let Some(tl) = self.toplevels.get_mut(&tid) else {
            return;
        };
        let is_child_dialog = tl.parent_toplevel_id.is_some();
        let mut states = Vec::with_capacity(8);
        if !is_child_dialog {
            states.extend_from_slice(&XDG_STATE_MAXIMIZED.to_ne_bytes());
        }
        if tl.activated {
            states.extend_from_slice(&XDG_STATE_ACTIVATED.to_ne_bytes());
        }
        let (w, h) = if is_child_dialog {
            (0, 0)
        } else {
            (tl.desired_w.max(160), tl.desired_h.max(100))
        };
        if let Some(dec) = &tl.decoration
            && dec.is_alive()
        {
            dec.configure(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        }
        tl.xdg_toplevel.configure(w, h, states);
        if let Some(xs) = self.xdg_surfaces.get(&tl.xdg_surface_id) {
            xs.xdg_surface.configure(serial);
        }
        tl.configured_once = true;
    }

    fn send_popup_configure(&mut self, pid: u64) {
        let serial = self.next_serial();
        let Some(pop) = self.popups.get_mut(&pid) else {
            return;
        };
        let (x, y, w, h) = pop.rect;
        pop.xdg_popup.configure(x, y, w, h);
        if let Some(xs) = self.xdg_surfaces.get(&pop.xdg_surface_id) {
            xs.xdg_surface.configure(serial);
        }
        pop.configured_once = true;
    }

    fn release_pool_ref(&mut self, pool_id: u64) {
        let remove = if let Some(pool) = self.shm_pools.get_mut(&pool_id) {
            pool.ref_count = pool.ref_count.saturating_sub(1);
            pool.destroyed && pool.ref_count == 0
        } else {
            false
        };
        if remove {
            self.shm_pools.remove(&pool_id);
        }
    }

    fn commit_surface(&mut self, sid: u64) {
        // Apply pending subsurface position updates targeting this parent.
        let child_updates: Vec<(u64, (i32, i32))> = self
            .subsurfaces
            .values()
            .filter(|ss| ss.parent_surface_id == sid && ss.pending_pos != ss.pos)
            .map(|ss| {
                let id = self
                    .surfaces
                    .get(&ss.surface_id)
                    .and_then(|s| match s.role {
                        SurfaceRole::Subsurface(x) => Some(x),
                        _ => None,
                    })
                    .unwrap_or(0);
                (id, ss.pending_pos)
            })
            .filter(|(id, _)| *id != 0)
            .collect();
        for (sub_id, pos) in child_updates {
            if let Some(ss) = self.subsurfaces.get_mut(&sub_id) {
                ss.pos = pos;
            }
        }

        let (pending_buf, pending_damaged, new_scale, new_vp, pending_cbs, role) = {
            let Some(s) = self.surfaces.get_mut(&sid) else {
                return;
            };
            let buf = s.pending_buffer_id.take();
            let dmg = std::mem::take(&mut s.pending_damaged);
            let sc = s.pending_scale.max(1);
            let vp = s.pending_viewport_dst.take();
            let cbs = std::mem::take(&mut s.pending_frame_callbacks);
            s.scale = sc;
            if let Some(v) = vp {
                s.viewport_dst = v;
            }
            let now = Instant::now();
            for cb in &cbs {
                s.frame_callbacks.push((cb.clone(), now));
            }
            (buf, dmg, sc, vp, cbs, s.role)
        };
        let _ = (new_scale, new_vp, pending_cbs);

        // Extract buffer contents safely on commit.
        let mut content_changed = false;
        if let Some(buf_opt) = pending_buf {
            match buf_opt {
                None => {
                    if let Some(s) = self.surfaces.get_mut(&sid) {
                        s.committed_content = None;
                    }
                    content_changed = true;
                }
                Some(buf_id) => {
                    if let Some((content, bw, bh, opaque)) = self.extract_buffer_content(buf_id) {
                        if let Some(s) = self.surfaces.get_mut(&sid) {
                            s.committed_content = Some((content, bw, bh));
                            s.committed_opaque = opaque;
                        }
                        content_changed = true;
                    }
                }
            }
        } else if pending_damaged {
            content_changed = true;
        }

        // Apply double-buffered xdg_surface window geometry atomically with this commit.
        if let Some(xs) = self.xdg_surfaces.values_mut().find(|x| x.surface_id == sid)
            && let Some(next_geom) = xs.pending_geometry.take()
            && xs.geometry != next_geom
        {
            xs.geometry = next_geom;
            content_changed = true;
        }

        // Handle xdg-shell initial commit handshake immediately.
        match role {
            SurfaceRole::Toplevel(tid) => {
                let (
                    configured_once,
                    has_content,
                    announced,
                    parent_tid,
                    client_pid,
                    title,
                    app_id,
                ) = {
                    let Some(tl) = self.toplevels.get(&tid) else {
                        return;
                    };
                    let has = self
                        .surfaces
                        .get(&sid)
                        .is_some_and(|s| s.committed_content.is_some());
                    (
                        tl.configured_once,
                        has,
                        tl.announced,
                        tl.parent_toplevel_id,
                        tl.client_pid,
                        tl.title.clone(),
                        tl.app_id.clone(),
                    )
                };
                if !configured_once && !has_content {
                    self.send_toplevel_configure(tid);
                    return;
                }
                // Child dialog toplevels (`SetParent`) render centered on their parent tab instead
                // of spawning a separate full tab.
                if let Some(ptid) = parent_tid {
                    if let Some(frame) = self.compose_toplevel_frame(ptid) {
                        self.emit(EmbedEvent::ToplevelCommitted { id: ptid, frame });
                    }
                    return;
                }
                if has_content && !announced {
                    if let Some(tl) = self.toplevels.get_mut(&tid) {
                        tl.announced = true;
                    }
                    self.emit(EmbedEvent::ToplevelAdded {
                        id: tid,
                        client_pid,
                        title,
                        app_id,
                    });
                }
                if content_changed && let Some(frame) = self.compose_toplevel_frame(tid) {
                    self.emit(EmbedEvent::ToplevelCommitted { id: tid, frame });
                } else if !has_content && !configured_once {
                    self.send_toplevel_configure(tid);
                }
            }
            SurfaceRole::Popup(pid) => {
                let configured_once = self.popups.get(&pid).is_some_and(|p| p.configured_once);
                if !configured_once {
                    self.send_popup_configure(pid);
                    return;
                }
                if content_changed
                    && let Some(tid) = self.owner_toplevel_of_surface(sid)
                    && self.toplevels.get(&tid).is_some_and(|t| t.announced)
                    && let Some(frame) = self.compose_toplevel_frame(tid)
                {
                    self.emit(EmbedEvent::ToplevelCommitted { id: tid, frame });
                }
            }
            SurfaceRole::Subsurface(_) => {
                if content_changed
                    && let Some(tid) = self.owner_toplevel_of_surface(sid)
                    && self.toplevels.get(&tid).is_some_and(|t| t.announced)
                    && let Some(frame) = self.compose_toplevel_frame(tid)
                {
                    self.emit(EmbedEvent::ToplevelCommitted { id: tid, frame });
                }
            }
            SurfaceRole::None => {
                // Immediately release frame callbacks on cursor/orphan surfaces so they never stall.
                self.fire_surface_frame_callbacks(sid, self.now_ms());
            }
        }
    }

    fn extract_buffer_content(&mut self, buf_id: u64) -> Option<(LayerContent, i32, i32, bool)> {
        enum Extracted {
            Shm {
                wl_buf: wl_buffer::WlBuffer,
                pool_id: u64,
                offset: i32,
                width: i32,
                height: i32,
                stride: i32,
                format: ShmPixelFormat,
            },
            Dmabuf {
                wl_buf: wl_buffer::WlBuffer,
                width: i32,
                height: i32,
                fourcc: u32,
                modifier: u64,
                y_invert: bool,
                planes: Vec<DmabufPlane>,
            },
            Solid {
                wl_buf: wl_buffer::WlBuffer,
                rgba: [f32; 4],
            },
        }
        let rec = self.buffers.get(&buf_id)?;
        let item = match &rec.backing {
            BufferBacking::Shm {
                pool_id,
                offset,
                width,
                height,
                stride,
                format,
            } => Extracted::Shm {
                wl_buf: rec.wl_buf.clone(),
                pool_id: *pool_id,
                offset: *offset,
                width: *width,
                height: *height,
                stride: *stride,
                format: *format,
            },
            BufferBacking::Dmabuf {
                width,
                height,
                fourcc,
                modifier,
                y_invert,
                planes,
            } => {
                let mut duped = Vec::with_capacity(planes.len());
                for (fd, offset, stride) in planes {
                    let cloned = fd.try_clone().ok()?;
                    duped.push(DmabufPlane {
                        fd: cloned,
                        offset: *offset,
                        stride: *stride,
                    });
                }
                Extracted::Dmabuf {
                    wl_buf: rec.wl_buf.clone(),
                    width: *width,
                    height: *height,
                    fourcc: *fourcc,
                    modifier: *modifier,
                    y_invert: *y_invert,
                    planes: duped,
                }
            }
            BufferBacking::Solid { rgba } => Extracted::Solid {
                wl_buf: rec.wl_buf.clone(),
                rgba: *rgba,
            },
        };

        match item {
            Extracted::Shm {
                wl_buf,
                pool_id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let pool = self.shm_pools.get(&pool_id)?;
                let (start, byte_len) =
                    shm_buffer_byte_range(pool.len, offset, width, height, stride)?;
                let bytes = pool.copy_slice(start, byte_len)?;
                if wl_buf.is_alive() {
                    wl_buf.release();
                }
                let opaque = matches!(format, ShmPixelFormat::Xrgb8888);
                Some((
                    LayerContent::Shm {
                        width,
                        height,
                        stride: stride as usize,
                        format,
                        bytes: Arc::new(bytes),
                    },
                    width,
                    height,
                    opaque,
                ))
            }
            Extracted::Dmabuf {
                wl_buf,
                width,
                height,
                fourcc,
                modifier,
                y_invert,
                planes,
            } => {
                let release_id = self.alloc_id();
                self.in_flight_dmabufs.insert(release_id, wl_buf);
                let release_handle = DmabufReleaseHandle {
                    tx: self.cmd_tx.clone(),
                    wake_fd: Arc::clone(&self.cmd_wake_fd),
                    release_id,
                };
                let opaque = matches!(fourcc, DRM_FORMAT_XRGB8888 | DRM_FORMAT_XBGR8888);
                Some((
                    LayerContent::Dmabuf {
                        width,
                        height,
                        fourcc,
                        modifier,
                        y_invert,
                        planes: Arc::new(Mutex::new(Some(planes))),
                        release_handle,
                    },
                    width,
                    height,
                    opaque,
                ))
            }
            Extracted::Solid { wl_buf, rgba } => {
                if wl_buf.is_alive() {
                    wl_buf.release();
                }
                Some((LayerContent::Solid { rgba }, 1, 1, rgba[3] >= 0.999))
            }
        }
    }

    fn collect_surface_layers(
        &self,
        sid: u64,
        origin_x: i32,
        origin_y: i32,
        depth: u8,
        out: &mut Vec<SurfaceLayer>,
    ) {
        if depth > 12 {
            return;
        }
        let Some(surf) = self.surfaces.get(&sid) else {
            return;
        };
        let order = surf.sub_order.clone();
        for entry in order {
            if entry == 0 {
                if let Some((content, _, _)) = &surf.committed_content {
                    let (dst_w, dst_h) = surf.logical_size();
                    if dst_w > 0 && dst_h > 0 {
                        out.push(SurfaceLayer {
                            surface_id: sid,
                            x: origin_x,
                            y: origin_y,
                            dst_w,
                            dst_h,
                            opaque: surf.committed_opaque,
                            content: content.clone(),
                        });
                    }
                }
            } else if let Some(child_surf) = self.surfaces.get(&entry)
                && let SurfaceRole::Subsurface(sub_id) = child_surf.role
                && let Some(sub) = self.subsurfaces.get(&sub_id)
            {
                self.collect_surface_layers(
                    entry,
                    origin_x + sub.pos.0,
                    origin_y + sub.pos.1,
                    depth + 1,
                    out,
                );
            }
        }
    }

    fn toplevel_geometry_rect(&self, tid: u64) -> Option<(i32, i32, i32, i32)> {
        let tl = self.toplevels.get(&tid)?;
        let root_surf = self.surfaces.get(&tl.surface_id)?;
        let surf_size = root_surf.logical_size();
        let xdg_geom = self
            .xdg_surfaces
            .get(&tl.xdg_surface_id)
            .and_then(|xs| xs.geometry);
        Some(resolve_toplevel_geometry(
            surf_size,
            (tl.desired_w, tl.desired_h),
            xdg_geom,
            tl.parent_toplevel_id.is_some(),
            tl.configured_once,
        ))
    }

    fn compose_toplevel_frame(&self, tid: u64) -> Option<ComposedFrame> {
        let tl = self.toplevels.get(&tid)?;
        let (gx, gy, root_w, root_h) = self.toplevel_geometry_rect(tid)?;

        let mut layers = Vec::with_capacity(4);
        self.collect_surface_layers(tl.surface_id, -gx, -gy, 0, &mut layers);

        // Append mapped child popups in creation order above the root surface.
        for &pid in &tl.popups {
            if let Some(pop) = self.popups.get(&pid) {
                let (px, py) = self.popup_origin_in_toplevel(pid);
                self.collect_surface_layers(pop.surface_id, px, py, 0, &mut layers);
            }
        }

        // Composite child dialog toplevels (`SetParent`) centered over the parent frame.
        let child_dialogs: Vec<u64> = self
            .toplevels
            .iter()
            .filter(|(_, c)| c.parent_toplevel_id == Some(tid))
            .map(|(&cid, _)| cid)
            .collect();
        for cid in child_dialogs {
            if let Some(ctl) = self.toplevels.get(&cid)
                && let Some(cs) = self.surfaces.get(&ctl.surface_id)
                && cs.committed_content.is_some()
            {
                let (cw, ch) = cs.logical_size();
                let ox = ((root_w - cw) / 2).max(0);
                let oy = ((root_h - ch) / 2).max(0);
                self.collect_surface_layers(ctl.surface_id, ox, oy, 0, &mut layers);
            }
        }

        Some(ComposedFrame {
            toplevel_id: tid,
            root_w,
            root_h,
            layers,
        })
    }

    fn popup_origin_in_toplevel(&self, mut pid: u64) -> (i32, i32) {
        let mut x = 0;
        let mut y = 0;
        for _ in 0..8 {
            let Some(pop) = self.popups.get(&pid) else {
                break;
            };
            x += pop.rect.0;
            y += pop.rect.1;
            let Some(parent) = self.surfaces.get(&pop.parent_surface_id) else {
                break;
            };
            if let SurfaceRole::Popup(parent_pid) = parent.role {
                pid = parent_pid;
            } else {
                break;
            }
        }
        (x, y)
    }

    fn fire_surface_frame_callbacks(&mut self, sid: u64, time_ms: u32) {
        let (cbs, children): (Vec<wl_callback::WlCallback>, Vec<u64>) = {
            let Some(s) = self.surfaces.get_mut(&sid) else {
                return;
            };
            let list = s.frame_callbacks.drain(..).map(|(c, _)| c).collect();
            let ch = s.sub_order.iter().copied().filter(|&x| x != 0).collect();
            (list, ch)
        };
        for cb in cbs {
            if cb.is_alive() {
                cb.done(time_ms);
            }
        }
        for child_sid in children {
            self.fire_surface_frame_callbacks(child_sid, time_ms);
        }
    }

    fn fire_toplevel_frame_callbacks(&mut self, tid: u64, time_ms: u32) {
        let Some((root_sid, pop_sids)) = self.toplevels.get(&tid).map(|tl| {
            let pops: Vec<u64> = tl
                .popups
                .iter()
                .filter_map(|pid| self.popups.get(pid).map(|p| p.surface_id))
                .collect();
            (tl.surface_id, pops)
        }) else {
            return;
        };
        self.fire_surface_frame_callbacks(root_sid, time_ms);
        for ps in pop_sids {
            self.fire_surface_frame_callbacks(ps, time_ms);
        }
    }

    /// Safety pump so initializing or background clients never block forever waiting for a frame callback.
    fn flush_stale_frame_callbacks(&mut self) {
        let now = Instant::now();
        let now_ms = self.now_ms();
        let mut ready = Vec::new();
        for s in self.surfaces.values_mut() {
            let mut keep = Vec::new();
            for (cb, at) in s.frame_callbacks.drain(..) {
                if now.duration_since(at) >= Duration::from_millis(45) {
                    ready.push(cb);
                } else {
                    keep.push((cb, at));
                }
            }
            s.frame_callbacks = keep;
        }
        for cb in ready {
            if cb.is_alive() {
                cb.done(now_ms);
            }
        }
    }

    fn hit_test_toplevel(&self, tid: u64, x: f64, y: f64) -> Option<(u64, i32, i32)> {
        let tl = self.toplevels.get(&tid)?;
        let (gx, gy, root_w, root_h) = self.toplevel_geometry_rect(tid)?;
        // Check child dialog toplevels topmost-first.
        for ctl in self
            .toplevels
            .values()
            .filter(|c| c.parent_toplevel_id == Some(tid))
        {
            if let Some(cs) = self.surfaces.get(&ctl.surface_id)
                && cs.committed_content.is_some()
            {
                let (cw, ch) = cs.logical_size();
                let ox = ((root_w - cw) / 2).max(0);
                let oy = ((root_h - ch) / 2).max(0);
                if x >= f64::from(ox)
                    && y >= f64::from(oy)
                    && x < f64::from(ox + cw)
                    && y < f64::from(oy + ch)
                {
                    return Some((ctl.surface_id, ox, oy));
                }
            }
        }
        // Check mapped popups topmost-first.
        for &pid in tl.popups.iter().rev() {
            let Some(pop) = self.popups.get(&pid) else {
                continue;
            };
            let (ox, oy) = self.popup_origin_in_toplevel(pid);
            let (pw, ph) = self
                .surfaces
                .get(&pop.surface_id)
                .map_or((pop.rect.2, pop.rect.3), SurfaceState::logical_size);
            if x >= f64::from(ox)
                && y >= f64::from(oy)
                && x < f64::from(ox + pw.max(pop.rect.2))
                && y < f64::from(oy + ph.max(pop.rect.3))
            {
                return Some((pop.surface_id, ox, oy));
            }
        }
        Some((tl.surface_id, -gx, -gy))
    }

    fn dismiss_popups_for_toplevel(&mut self, tid: u64) {
        let pids = self
            .toplevels
            .get_mut(&tid)
            .map(|t| std::mem::take(&mut t.popups))
            .unwrap_or_default();
        for pid in pids.into_iter().rev() {
            if let Some(pop) = self.popups.get(&pid)
                && pop.xdg_popup.is_alive()
            {
                pop.xdg_popup.popup_done();
            }
        }
    }

    fn pointers_for_client(&self, client_id: &ClientId) -> Vec<wl_pointer::WlPointer> {
        self.pointers
            .iter()
            .filter(|p| p.is_alive() && p.client().is_some_and(|c| c.id() == *client_id))
            .cloned()
            .collect()
    }

    fn keyboards_for_client(&self, client_id: &ClientId) -> Vec<wl_keyboard::WlKeyboard> {
        self.keyboards
            .iter()
            .filter(|k| k.is_alive() && k.client().is_some_and(|c| c.id() == *client_id))
            .cloned()
            .collect()
    }

    fn set_pointer_focus(&mut self, target_sid: Option<u64>, origin: (i32, i32), x: f64, y: f64) {
        if self.pointer_surface_id == target_sid {
            self.pointer_surface_origin = origin;
            return;
        }
        let serial = self.next_serial();
        if let Some(old_sid) = self.pointer_surface_id.take()
            && let Some(old_surf) = self.surfaces.get(&old_sid).map(|s| s.wl_surface.clone())
            && let Some(client) = old_surf.client()
        {
            for ptr in self.pointers_for_client(&client.id()) {
                ptr.leave(serial, &old_surf);
                if ptr.version() >= 5 {
                    ptr.frame();
                }
            }
        }
        if let Some(new_sid) = target_sid
            && let Some(new_surf) = self.surfaces.get(&new_sid).map(|s| s.wl_surface.clone())
            && let Some(client) = new_surf.client()
        {
            let lx = x - f64::from(origin.0);
            let ly = y - f64::from(origin.1);
            for ptr in self.pointers_for_client(&client.id()) {
                ptr.enter(serial, &new_surf, lx, ly);
                if ptr.version() >= 5 {
                    ptr.frame();
                }
            }
            self.pointer_surface_id = Some(new_sid);
            self.pointer_surface_origin = origin;
        }
    }

    fn set_keyboard_focus(&mut self, tid: Option<u64>) {
        if self.keyboard_toplevel_id == tid {
            return;
        }
        let serial = self.next_serial();
        if let Some(old_tid) = self.keyboard_toplevel_id.take()
            && let Some(old_sid) = self.toplevels.get(&old_tid).map(|t| t.surface_id)
            && let Some(old_surf) = self.surfaces.get(&old_sid).map(|s| s.wl_surface.clone())
            && let Some(client) = old_surf.client()
        {
            for kb in self.keyboards_for_client(&client.id()) {
                kb.leave(serial, &old_surf);
            }
        }
        if let Some(new_tid) = tid
            && let Some(new_sid) = self.toplevels.get(&new_tid).map(|t| t.surface_id)
            && let Some(new_surf) = self.surfaces.get(&new_sid).map(|s| s.wl_surface.clone())
            && let Some(client) = new_surf.client()
        {
            let (dep, lat, loc, grp) = self.keyboard_mods;
            for kb in self.keyboards_for_client(&client.id()) {
                kb.enter(serial, &new_surf, Vec::new());
                kb.modifiers(serial, dep, lat, loc, grp);
            }
            self.keyboard_toplevel_id = Some(new_tid);
        }
    }

    fn handle_command(&mut self, cmd: EmbedCommand) -> bool {
        match cmd {
            EmbedCommand::Shutdown => return false,
            EmbedCommand::SetActive { toplevel_id } => {
                let prev = self.active_toplevel_id;
                self.active_toplevel_id = toplevel_id;
                if let Some(p) = prev
                    && prev != toplevel_id
                {
                    if let Some(tl) = self.toplevels.get_mut(&p) {
                        tl.activated = false;
                    }
                    self.send_toplevel_configure(p);
                }
                if let Some(tid) = toplevel_id {
                    if let Some(tl) = self.toplevels.get_mut(&tid) {
                        tl.activated = true;
                    }
                    self.send_toplevel_configure(tid);
                }
            }
            EmbedCommand::ResizeToplevel {
                toplevel_id,
                width,
                height,
            } => {
                let w = width.max(160);
                let h = height.max(100);
                self.output_size = (w, h);
                if let Some(tl) = self.toplevels.get_mut(&toplevel_id)
                    && (tl.desired_w != w || tl.desired_h != h)
                {
                    tl.desired_w = w;
                    tl.desired_h = h;
                    self.send_toplevel_configure(toplevel_id);
                }
            }
            EmbedCommand::FrameDone {
                toplevel_id,
                time_ms,
            } => {
                self.fire_toplevel_frame_callbacks(toplevel_id, time_ms);
            }
            EmbedCommand::CloseToplevel { toplevel_id } => {
                if let Some(tl) = self.toplevels.get(&toplevel_id)
                    && tl.xdg_toplevel.is_alive()
                {
                    tl.xdg_toplevel.close();
                }
            }
            EmbedCommand::ReleaseDmabuf { release_id } => {
                if let Some(buf) = self.in_flight_dmabufs.remove(&release_id)
                    && buf.is_alive()
                {
                    buf.release();
                }
            }
            EmbedCommand::PointerEnter { toplevel_id, x, y } => {
                self.pointer_toplevel_id = Some(toplevel_id);
                self.last_pointer_xy = (x, y);
                if let Some((sid, ox, oy)) = self.hit_test_toplevel(toplevel_id, x, y) {
                    self.set_pointer_focus(Some(sid), (ox, oy), x, y);
                }
            }
            EmbedCommand::PointerMotion {
                toplevel_id,
                x,
                y,
                time_ms,
            } => {
                self.pointer_toplevel_id = Some(toplevel_id);
                self.last_pointer_xy = (x, y);
                if let Some((sid, ox, oy)) = self.hit_test_toplevel(toplevel_id, x, y) {
                    self.set_pointer_focus(Some(sid), (ox, oy), x, y);
                    if let Some(surf) = self.surfaces.get(&sid).map(|s| s.wl_surface.clone())
                        && let Some(client) = surf.client()
                    {
                        let lx = x - f64::from(ox);
                        let ly = y - f64::from(oy);
                        for ptr in self.pointers_for_client(&client.id()) {
                            ptr.motion(time_ms, lx, ly);
                            if ptr.version() >= 5 {
                                ptr.frame();
                            }
                        }
                    }
                }
            }
            EmbedCommand::PointerLeave => {
                self.pointer_toplevel_id = None;
                self.set_pointer_focus(None, (0, 0), 0.0, 0.0);
            }
            EmbedCommand::PointerButton {
                toplevel_id,
                x,
                y,
                button,
                pressed,
                time_ms,
            } => {
                self.pointer_toplevel_id = Some(toplevel_id);
                self.last_pointer_xy = (x, y);
                if let Some((sid, ox, oy)) = self.hit_test_toplevel(toplevel_id, x, y) {
                    // Clicking outside an open popup dismisses it cleanly.
                    if pressed
                        && self
                            .toplevels
                            .get(&toplevel_id)
                            .is_some_and(|t| !t.popups.is_empty())
                        && self
                            .surfaces
                            .get(&sid)
                            .is_some_and(|s| !matches!(s.role, SurfaceRole::Popup(_)))
                    {
                        self.dismiss_popups_for_toplevel(toplevel_id);
                    }
                    self.set_pointer_focus(Some(sid), (ox, oy), x, y);
                    let serial = self.next_serial();
                    if let Some(surf) = self.surfaces.get(&sid).map(|s| s.wl_surface.clone())
                        && let Some(client) = surf.client()
                    {
                        let state = if pressed {
                            wl_pointer::ButtonState::Pressed
                        } else {
                            wl_pointer::ButtonState::Released
                        };
                        for ptr in self.pointers_for_client(&client.id()) {
                            ptr.button(serial, time_ms, button, state);
                            if ptr.version() >= 5 {
                                ptr.frame();
                            }
                        }
                    }
                }
            }
            EmbedCommand::PointerAxis {
                dx,
                dy,
                discrete_x,
                discrete_y,
                time_ms,
            } => {
                if let Some(sid) = self.pointer_surface_id
                    && let Some(surf) = self.surfaces.get(&sid).map(|s| s.wl_surface.clone())
                    && let Some(client) = surf.client()
                {
                    for ptr in self.pointers_for_client(&client.id()) {
                        if ptr.version() >= 5 {
                            ptr.axis_source(wl_pointer::AxisSource::Wheel);
                        }
                        if dy.abs() > 0.001 || discrete_y != 0 {
                            if ptr.version() >= 5 && discrete_y != 0 {
                                ptr.axis_discrete(wl_pointer::Axis::VerticalScroll, discrete_y);
                            }
                            ptr.axis(time_ms, wl_pointer::Axis::VerticalScroll, dy);
                        }
                        if dx.abs() > 0.001 || discrete_x != 0 {
                            if ptr.version() >= 5 && discrete_x != 0 {
                                ptr.axis_discrete(wl_pointer::Axis::HorizontalScroll, discrete_x);
                            }
                            ptr.axis(time_ms, wl_pointer::Axis::HorizontalScroll, dx);
                        }
                        if ptr.version() >= 5 {
                            ptr.frame();
                        }
                    }
                }
            }
            EmbedCommand::KeyboardFocus { toplevel_id } => {
                self.set_keyboard_focus(toplevel_id);
            }
            EmbedCommand::KeyboardKey {
                keycode,
                pressed,
                time_ms,
            } => {
                if let Some(tid) = self.keyboard_toplevel_id
                    && let Some(sid) = self.toplevels.get(&tid).map(|t| t.surface_id)
                    && let Some(surf) = self.surfaces.get(&sid).map(|s| s.wl_surface.clone())
                    && let Some(client) = surf.client()
                {
                    let serial = self.next_serial();
                    let state = if pressed {
                        wl_keyboard::KeyState::Pressed
                    } else {
                        wl_keyboard::KeyState::Released
                    };
                    for kb in self.keyboards_for_client(&client.id()) {
                        kb.key(serial, time_ms, keycode, state);
                    }
                }
            }
            EmbedCommand::KeyboardModifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                let next = (depressed, latched, locked, group);
                if self.keyboard_mods == next {
                    return true;
                }
                self.keyboard_mods = next;
                if let Some(tid) = self.keyboard_toplevel_id
                    && let Some(sid) = self.toplevels.get(&tid).map(|t| t.surface_id)
                    && let Some(surf) = self.surfaces.get(&sid).map(|s| s.wl_surface.clone())
                    && let Some(client) = surf.client()
                {
                    let serial = self.next_serial();
                    for kb in self.keyboards_for_client(&client.id()) {
                        kb.modifiers(serial, depressed, latched, locked, group);
                    }
                }
            }
        }
        true
    }

    fn send_dmabuf_feedback(&self, fb: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1) {
        let Some(dev) = self.render_dev else {
            fb.done();
            return;
        };
        let Some(table_fd) = create_memfd_with_bytes("pf-dmabuf-table", &self.dmabuf_table_bytes)
        else {
            fb.done();
            return;
        };
        let dev_bytes = dev.to_ne_bytes().to_vec();
        let mut indices = Vec::with_capacity(self.dmabuf_formats.len() * 2);
        for i in 0..self.dmabuf_formats.len() {
            indices.extend_from_slice(&(i as u16).to_ne_bytes());
        }
        fb.format_table(table_fd.as_fd(), self.dmabuf_table_bytes.len() as u32);
        fb.main_device(dev_bytes.clone());
        fb.tranche_target_device(dev_bytes);
        fb.tranche_flags(zwp_linux_dmabuf_feedback_v1::TrancheFlags::empty());
        fb.tranche_formats(indices);
        fb.tranche_done();
        fb.done();
    }

    fn cleanup_dead_clients(&mut self) {
        let dead_tids: Vec<u64> = self
            .toplevels
            .iter()
            .filter(|(_, tl)| !tl.xdg_toplevel.is_alive())
            .map(|(&id, _)| id)
            .collect();
        for tid in dead_tids {
            if let Some(tl) = self.toplevels.remove(&tid) {
                for pid in tl.popups {
                    self.popups.remove(&pid);
                }
                if self.active_toplevel_id == Some(tid) {
                    self.active_toplevel_id = None;
                }
                if self.keyboard_toplevel_id == Some(tid) {
                    self.keyboard_toplevel_id = None;
                }
                if self.pointer_toplevel_id == Some(tid) {
                    self.pointer_toplevel_id = None;
                    self.pointer_surface_id = None;
                }
                if tl.announced {
                    self.emit(EmbedEvent::ToplevelRemoved { id: tid });
                }
            }
        }
        self.pointers.retain(|p| p.is_alive());
        self.keyboards.retain(|k| k.is_alive());
        self.outputs.retain(|o| o.is_alive());
        self.buffers.retain(|_, b| b.wl_buf.is_alive());
        self.in_flight_dmabufs.retain(|_, b| b.is_alive());
    }
}

struct EmptyClientData;
impl wayland_server::backend::ClientData for EmptyClientData {}

#[allow(clippy::too_many_arguments)]
fn run_compositor_loop(
    listening: ListeningSocket,
    cmd_rx: Receiver<EmbedCommand>,
    cmd_wake_read: OwnedFd,
    evt_tx: Sender<EmbedEvent>,
    evt_wake_write: OwnedFd,
    cmd_tx_for_state: Sender<EmbedCommand>,
    cmd_wake_for_state: Arc<Mutex<Option<RawFd>>>,
    wake_pending: Arc<AtomicBool>,
    wake_hook: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    dmabuf_formats: Vec<(u32, u64)>,
    render_dev: Option<u64>,
) {
    let Ok(mut display) = Display::<CompositorState>::new() else {
        return;
    };
    let mut dh = display.handle();

    dh.create_global::<CompositorState, wl_compositor::WlCompositor, _>(5, ());
    dh.create_global::<CompositorState, wl_subcompositor::WlSubcompositor, _>(1, ());
    dh.create_global::<CompositorState, wl_shm::WlShm, _>(1, ());
    dh.create_global::<CompositorState, wl_output::WlOutput, _>(4, ());
    dh.create_global::<CompositorState, wl_seat::WlSeat, _>(7, ());
    dh.create_global::<CompositorState, wl_data_device_manager::WlDataDeviceManager, _>(3, ());
    dh.create_global::<CompositorState, xdg_wm_base::XdgWmBase, _>(5, ());
    dh.create_global::<CompositorState, zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _>(
        1,
        (),
    );
    dh.create_global::<CompositorState, wp_viewporter::WpViewporter, _>(1, ());
    dh.create_global::<
        CompositorState,
        wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
        _,
    >(1, ());
    if render_dev.is_some() && !dmabuf_formats.is_empty() {
        dh.create_global::<CompositorState, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, _>(4, ());
    }

    let dmabuf_table_bytes = build_dmabuf_format_table(&dmabuf_formats);
    let keymap_bytes = compile_xkb_keymap_bytes().unwrap_or_default();

    let mut state = CompositorState {
        next_id: 1,
        next_serial: 1,
        start_time: Instant::now(),
        display_handle: dh.clone(),
        evt_tx,
        evt_wake_fd: evt_wake_write.as_raw_fd(),
        wake_pending,
        wake_hook,
        cmd_tx: cmd_tx_for_state,
        cmd_wake_fd: cmd_wake_for_state,
        dmabuf_formats,
        dmabuf_table_bytes,
        render_dev,
        keymap_bytes,
        surfaces: HashMap::new(),
        subsurfaces: HashMap::new(),
        xdg_surfaces: HashMap::new(),
        toplevels: HashMap::new(),
        popups: HashMap::new(),
        positioners: HashMap::new(),
        shm_pools: HashMap::new(),
        buffers: HashMap::new(),
        dmabuf_params: HashMap::new(),
        in_flight_dmabufs: HashMap::new(),
        pointers: Vec::new(),
        keyboards: Vec::new(),
        outputs: Vec::new(),
        active_toplevel_id: None,
        keyboard_toplevel_id: None,
        pointer_surface_id: None,
        pointer_surface_origin: (0, 0),
        pointer_toplevel_id: None,
        last_pointer_xy: (0.0, 0.0),
        keyboard_mods: (0, 0, 0, 0),
        output_size: (DEFAULT_VIEWPORT_W, DEFAULT_VIEWPORT_H),
    };

    let mut running = true;
    while running {
        let listen_fd = listening.as_fd().as_raw_fd();
        let disp_fd = display.backend().poll_fd().as_raw_fd();
        let wake_fd = cmd_wake_read.as_raw_fd();
        let timeout_ms = if state
            .surfaces
            .values()
            .any(|s| !s.frame_callbacks.is_empty())
        {
            25
        } else {
            250
        };
        let mut fds = [
            libc::pollfd {
                fd: listen_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: disp_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: valid slice of pollfds with valid open fds.
        let _ = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };

        // Accept any pending Wayland client connections.
        while let Ok(Some(stream)) = listening.accept() {
            let _ = dh.insert_client(stream, Arc::new(EmptyClientData));
        }

        // Drain commands from GTK.
        if fds[2].revents != 0 {
            drain_wake_pipe(wake_fd);
            while let Ok(cmd) = cmd_rx.try_recv() {
                if !state.handle_command(cmd) {
                    running = false;
                    break;
                }
            }
        }
        if !running {
            break;
        }

        // Dispatch Wayland protocol requests.
        let _ = display.dispatch_clients(&mut state);
        state.flush_stale_frame_callbacks();
        state.cleanup_dead_clients();
        let _ = display.flush_clients();
    }
    let _ = evt_wake_write;
}

// ============================================================================
// GlobalDispatch & Dispatch implementations
// ============================================================================

impl GlobalDispatch<wl_compositor::WlCompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_compositor::WlCompositor>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let sid = state.alloc_id();
                let surf = data_init.init(id, IdData(sid));
                state.surfaces.insert(sid, SurfaceState::new(surf));
            }
            wl_compositor::Request::CreateRegion { id } => {
                let rid = state.alloc_id();
                data_init.init(id, IdData(rid));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_region::WlRegion, IdData> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_region::WlRegion,
        _request: wl_region::Request,
        _data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_callback::WlCallback,
        _request: wl_callback::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_surface::WlSurface,
        request: wl_surface::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let sid = data.0;
        match request {
            wl_surface::Request::Attach { buffer, .. } => {
                let bid = buffer.and_then(|b| b.data::<IdData>().map(|d| d.0));
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending_buffer_id = Some(bid);
                }
            }
            wl_surface::Request::Damage { .. } | wl_surface::Request::DamageBuffer { .. } => {
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending_damaged = true;
                }
            }
            wl_surface::Request::Frame { callback } => {
                let cb = data_init.init(callback, ());
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending_frame_callbacks.push(cb);
                }
            }
            wl_surface::Request::SetBufferScale { scale } => {
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending_scale = scale.max(1);
                }
            }
            wl_surface::Request::Commit => {
                state.commit_surface(sid);
            }
            wl_surface::Request::Destroy => {
                state.surfaces.remove(&sid);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &wl_surface::WlSurface,
        data: &IdData,
    ) {
        state.surfaces.remove(&data.0);
    }
}

impl GlobalDispatch<wl_subcompositor::WlSubcompositor, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_subcompositor::WlSubcompositor>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_subcompositor::WlSubcompositor,
        request: wl_subcompositor::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface {
            id,
            surface,
            parent,
        } = request
        {
            let sub_id = state.alloc_id();
            data_init.init(id, IdData(sub_id));
            let Some(child_sid) = surface.data::<IdData>().map(|d| d.0) else {
                return;
            };
            let Some(parent_sid) = parent.data::<IdData>().map(|d| d.0) else {
                return;
            };
            if let Some(cs) = state.surfaces.get_mut(&child_sid) {
                cs.role = SurfaceRole::Subsurface(sub_id);
            }
            if let Some(ps) = state.surfaces.get_mut(&parent_sid)
                && !ps.sub_order.contains(&child_sid)
            {
                ps.sub_order.push(child_sid);
            }
            state.subsurfaces.insert(
                sub_id,
                SubsurfaceState {
                    surface_id: child_sid,
                    parent_surface_id: parent_sid,
                    pending_pos: (0, 0),
                    pos: (0, 0),
                },
            );
        }
    }
}

impl Dispatch<wl_subsurface::WlSubsurface, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_subsurface::WlSubsurface,
        request: wl_subsurface::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let sub_id = data.0;
        match request {
            wl_subsurface::Request::SetPosition { x, y } => {
                if let Some(ss) = state.subsurfaces.get_mut(&sub_id) {
                    ss.pending_pos = (x, y);
                }
            }
            wl_subsurface::Request::PlaceAbove { sibling } => {
                let Some(sib_sid) = sibling.data::<IdData>().map(|d| d.0) else {
                    return;
                };
                let Some((csid, psid)) = state
                    .subsurfaces
                    .get(&sub_id)
                    .map(|s| (s.surface_id, s.parent_surface_id))
                else {
                    return;
                };
                if let Some(ps) = state.surfaces.get_mut(&psid) {
                    let target = if sib_sid == psid { 0 } else { sib_sid };
                    ps.sub_order.retain(|&x| x != csid);
                    if let Some(idx) = ps.sub_order.iter().position(|&x| x == target) {
                        ps.sub_order.insert(idx + 1, csid);
                    } else {
                        ps.sub_order.push(csid);
                    }
                }
            }
            wl_subsurface::Request::PlaceBelow { sibling } => {
                let Some(sib_sid) = sibling.data::<IdData>().map(|d| d.0) else {
                    return;
                };
                let Some((csid, psid)) = state
                    .subsurfaces
                    .get(&sub_id)
                    .map(|s| (s.surface_id, s.parent_surface_id))
                else {
                    return;
                };
                if let Some(ps) = state.surfaces.get_mut(&psid) {
                    let target = if sib_sid == psid { 0 } else { sib_sid };
                    ps.sub_order.retain(|&x| x != csid);
                    if let Some(idx) = ps.sub_order.iter().position(|&x| x == target) {
                        ps.sub_order.insert(idx, csid);
                    } else {
                        ps.sub_order.insert(0, csid);
                    }
                }
            }
            wl_subsurface::Request::Destroy => {
                if let Some(ss) = state.subsurfaces.remove(&sub_id)
                    && let Some(ps) = state.surfaces.get_mut(&ss.parent_surface_id)
                {
                    ps.sub_order.retain(|&x| x != ss.surface_id);
                }
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<wl_shm::WlShm, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_shm::WlShm>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shm = data_init.init(resource, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl Dispatch<wl_shm::WlShm, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_shm::WlShm,
        request: wl_shm::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            let pid = state.alloc_id();
            data_init.init(id, IdData(pid));
            if let Ok(len) = usize::try_from(size)
                && let Some(pool) = ShmPool::new(fd, len)
            {
                state.shm_pools.insert(pid, pool);
            }
        }
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let pool_id = data.0;
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let bid = state.alloc_id();
                let wl_buf = data_init.init(id, IdData(bid));
                let fmt = match format {
                    WEnum::Value(wl_shm::Format::Xrgb8888) => ShmPixelFormat::Xrgb8888,
                    _ => ShmPixelFormat::Argb8888,
                };
                if let Some(pool) = state.shm_pools.get_mut(&pool_id) {
                    pool.ref_count += 1;
                    state.buffers.insert(
                        bid,
                        BufferRecord {
                            wl_buf,
                            backing: BufferBacking::Shm {
                                pool_id,
                                offset,
                                width,
                                height,
                                stride,
                                format: fmt,
                            },
                        },
                    );
                }
            }
            wl_shm_pool::Request::Resize { size } => {
                if let Ok(len) = usize::try_from(size)
                    && let Some(pool) = state.shm_pools.get_mut(&pool_id)
                {
                    pool.resize(len);
                }
            }
            wl_shm_pool::Request::Destroy => {
                let remove = if let Some(pool) = state.shm_pools.get_mut(&pool_id) {
                    pool.destroyed = true;
                    pool.ref_count == 0
                } else {
                    false
                };
                if remove {
                    state.shm_pools.remove(&pool_id);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_buffer::WlBuffer,
        request: wl_buffer::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_buffer::Request::Destroy = request
            && let Some(rec) = state.buffers.remove(&data.0)
            && let BufferBacking::Shm { pool_id, .. } = rec.backing
        {
            state.release_pool_ref(pool_id);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &wl_buffer::WlBuffer,
        data: &IdData,
    ) {
        if let Some(rec) = state.buffers.remove(&data.0)
            && let BufferBacking::Shm { pool_id, .. } = rec.backing
        {
            state.release_pool_ref(pool_id);
        }
    }
}

impl GlobalDispatch<wl_output::WlOutput, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_output::WlOutput>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let out = data_init.init(resource, ());
        let (w, h) = state.output_size;
        out.geometry(
            0,
            0,
            (w * 26 / 96).max(100),
            (h * 26 / 96).max(60),
            wl_output::Subpixel::Unknown,
            "ProductivityWorkspace".to_string(),
            "AppStage".to_string(),
            wl_output::Transform::Normal,
        );
        out.mode(
            wl_output::Mode::Current | wl_output::Mode::Preferred,
            w,
            h,
            60_000,
        );
        if out.version() >= 2 {
            out.scale(1);
        }
        if out.version() >= 4 {
            out.name("PF-Stage".to_string());
            out.description("Embedded App Stage".to_string());
        }
        if out.version() >= 2 {
            out.done();
        }
        state.outputs.push(out);
    }
}

impl Dispatch<wl_output::WlOutput, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_output::WlOutput,
        _request: wl_output::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<wl_seat::WlSeat, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_seat::WlSeat>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let seat = data_init.init(resource, ());
        seat.capabilities(wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard);
        if seat.version() >= 2 {
            seat.name("pf-stage-seat".to_string());
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wl_seat::WlSeat,
        request: wl_seat::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetPointer { id } => {
                let ptr = data_init.init(id, ());
                state.pointers.push(ptr);
            }
            wl_seat::Request::GetKeyboard { id } => {
                let kb = data_init.init(id, ());
                if !state.keymap_bytes.is_empty()
                    && let Some(fd) = create_memfd_with_bytes("pf-keymap", &state.keymap_bytes)
                {
                    kb.keymap(
                        wl_keyboard::KeymapFormat::XkbV1,
                        fd.as_fd(),
                        state.keymap_bytes.len() as u32,
                    );
                }
                if kb.version() >= 4 {
                    kb.repeat_info(35, 300);
                }
                state.keyboards.push(kb);
            }
            wl_seat::Request::GetTouch { id } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_pointer::WlPointer,
        _request: wl_pointer::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_keyboard::WlKeyboard,
        _request: wl_keyboard::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_touch::WlTouch,
        _request: wl_touch::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<wl_data_device_manager::WlDataDeviceManager, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wl_data_device_manager::WlDataDeviceManager>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wl_data_device_manager::WlDataDeviceManager, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_data_device_manager::WlDataDeviceManager,
        request: wl_data_device_manager::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_data_device_manager::Request::CreateDataSource { id } => {
                data_init.init(id, ());
            }
            wl_data_device_manager::Request::GetDataDevice { id, .. } => {
                data_init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_data_source::WlDataSource, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_data_source::WlDataSource,
        _request: wl_data_source::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_data_device::WlDataDevice, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_data_device::WlDataDevice,
        _request: wl_data_device::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<wl_data_offer::WlDataOffer, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wl_data_offer::WlDataOffer,
        _request: wl_data_offer::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<xdg_wm_base::XdgWmBase, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<xdg_wm_base::XdgWmBase>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &xdg_wm_base::XdgWmBase,
        request: xdg_wm_base::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_wm_base::Request::CreatePositioner { id } => {
                let pid = state.alloc_id();
                data_init.init(id, IdData(pid));
                state.positioners.insert(pid, PositionerData::default());
            }
            xdg_wm_base::Request::GetXdgSurface { id, surface } => {
                let xsid = state.alloc_id();
                let xdg_surface = data_init.init(id, IdData(xsid));
                let Some(sid) = surface.data::<IdData>().map(|d| d.0) else {
                    return;
                };
                state.xdg_surfaces.insert(
                    xsid,
                    XdgSurfaceState {
                        surface_id: sid,
                        xdg_surface,
                        toplevel_id: None,
                        popup_id: None,
                        pending_geometry: None,
                        geometry: None,
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_positioner::XdgPositioner, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &xdg_positioner::XdgPositioner,
        request: xdg_positioner::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(pos) = state.positioners.get_mut(&data.0) else {
            return;
        };
        match request {
            xdg_positioner::Request::SetSize { width, height } => {
                pos.width = width;
                pos.height = height;
            }
            xdg_positioner::Request::SetAnchorRect {
                x,
                y,
                width,
                height,
            } => {
                pos.anchor_rect = (x, y, width, height);
            }
            xdg_positioner::Request::SetAnchor { anchor } => {
                if let WEnum::Value(a) = anchor {
                    pos.anchor = Some(a);
                }
            }
            xdg_positioner::Request::SetGravity { gravity } => {
                if let WEnum::Value(g) = gravity {
                    pos.gravity = Some(g);
                }
            }
            xdg_positioner::Request::SetConstraintAdjustment {
                constraint_adjustment,
            } => {
                pos.constraint_adjustment = constraint_adjustment.into();
            }
            xdg_positioner::Request::SetOffset { x, y } => {
                pos.offset_x = x;
                pos.offset_y = y;
            }
            xdg_positioner::Request::Destroy => {
                state.positioners.remove(&data.0);
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &xdg_surface::XdgSurface,
        request: xdg_surface::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let xsid = data.0;
        match request {
            xdg_surface::Request::GetToplevel { id } => {
                let tid = state.alloc_id();
                let xdg_toplevel = data_init.init(id, IdData(tid));
                let Some(sid) = state.xdg_surfaces.get(&xsid).map(|x| x.surface_id) else {
                    return;
                };
                if let Some(xs) = state.xdg_surfaces.get_mut(&xsid) {
                    xs.toplevel_id = Some(tid);
                }
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.role = SurfaceRole::Toplevel(tid);
                }
                let client_pid = client
                    .get_credentials(&state.display_handle)
                    .ok()
                    .and_then(|c| u32::try_from(c.pid).ok());
                let (dw, dh) = state.output_size;
                state.toplevels.insert(
                    tid,
                    ToplevelState {
                        client_pid,
                        parent_toplevel_id: None,
                        surface_id: sid,
                        xdg_surface_id: xsid,
                        xdg_toplevel,
                        decoration: None,
                        title: String::new(),
                        app_id: String::new(),
                        desired_w: dw.max(200),
                        desired_h: dh.max(150),
                        configured_once: false,
                        announced: false,
                        activated: true,
                        popups: Vec::new(),
                    },
                );
            }
            xdg_surface::Request::GetPopup {
                id,
                parent,
                positioner,
            } => {
                let pid = state.alloc_id();
                let xdg_popup = data_init.init(id, IdData(pid));
                let Some(sid) = state.xdg_surfaces.get(&xsid).map(|x| x.surface_id) else {
                    return;
                };
                let parent_sid = parent
                    .and_then(|p| p.data::<IdData>().map(|d| d.0))
                    .and_then(|pxsid| state.xdg_surfaces.get(&pxsid).map(|x| x.surface_id))
                    .unwrap_or(0);
                let pos_data = positioner
                    .data::<IdData>()
                    .and_then(|d| state.positioners.get(&d.0).cloned())
                    .unwrap_or_default();
                let (pw, ph) = state
                    .surfaces
                    .get(&parent_sid)
                    .map_or(state.output_size, SurfaceState::logical_size);
                let rect = compute_popup_rect(&pos_data, pw, ph);
                let owner_tid = state.owner_toplevel_of_surface(parent_sid);
                if let Some(xs) = state.xdg_surfaces.get_mut(&xsid) {
                    xs.popup_id = Some(pid);
                }
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.role = SurfaceRole::Popup(pid);
                }
                if let Some(tid) = owner_tid
                    && let Some(tl) = state.toplevels.get_mut(&tid)
                {
                    tl.popups.push(pid);
                }
                state.popups.insert(
                    pid,
                    PopupState {
                        parent_surface_id: parent_sid,
                        owner_toplevel_id: owner_tid,
                        surface_id: sid,
                        xdg_surface_id: xsid,
                        xdg_popup,
                        rect,
                        configured_once: false,
                    },
                );
            }
            xdg_surface::Request::SetWindowGeometry {
                x,
                y,
                width,
                height,
            } => {
                if let Some(xs) = state.xdg_surfaces.get_mut(&xsid) {
                    xs.pending_geometry = if width > 0 && height > 0 {
                        Some(Some((x, y, width, height)))
                    } else {
                        Some(None)
                    };
                }
            }
            xdg_surface::Request::Destroy => {
                state.xdg_surfaces.remove(&xsid);
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &xdg_toplevel::XdgToplevel,
        request: xdg_toplevel::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let tid = data.0;
        match request {
            xdg_toplevel::Request::SetTitle { title } => {
                let notify = if let Some(tl) = state.toplevels.get_mut(&tid) {
                    if tl.title != title {
                        tl.title = title;
                        tl.announced.then(|| (tl.title.clone(), tl.app_id.clone()))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((t, a)) = notify {
                    state.emit(EmbedEvent::ToplevelUpdated {
                        id: tid,
                        title: t,
                        app_id: a,
                    });
                }
            }
            xdg_toplevel::Request::SetAppId { app_id } => {
                let notify = if let Some(tl) = state.toplevels.get_mut(&tid) {
                    if tl.app_id != app_id {
                        tl.app_id = app_id;
                        tl.announced.then(|| (tl.title.clone(), tl.app_id.clone()))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((t, a)) = notify {
                    state.emit(EmbedEvent::ToplevelUpdated {
                        id: tid,
                        title: t,
                        app_id: a,
                    });
                }
            }
            xdg_toplevel::Request::SetParent { parent } => {
                let parent_tid = parent.and_then(|p| p.data::<IdData>().map(|d| d.0));
                if let Some(tl) = state.toplevels.get_mut(&tid) {
                    tl.parent_toplevel_id = parent_tid;
                }
                if parent_tid.is_some() {
                    state.send_toplevel_configure(tid);
                }
            }
            xdg_toplevel::Request::SetMaximized
            | xdg_toplevel::Request::UnsetMaximized
            | xdg_toplevel::Request::SetFullscreen { .. }
            | xdg_toplevel::Request::UnsetFullscreen => {
                // Keep embedded windows pinned cleanly to the card viewport.
                state.send_toplevel_configure(tid);
            }
            xdg_toplevel::Request::Destroy => {
                if let Some(tl) = state.toplevels.remove(&tid) {
                    for pid in tl.popups {
                        state.popups.remove(&pid);
                    }
                    if state.active_toplevel_id == Some(tid) {
                        state.active_toplevel_id = None;
                    }
                    if state.keyboard_toplevel_id == Some(tid) {
                        state.keyboard_toplevel_id = None;
                    }
                    if let Some(ptid) = tl.parent_toplevel_id
                        && let Some(frame) = state.compose_toplevel_frame(ptid)
                    {
                        state.emit(EmbedEvent::ToplevelCommitted { id: ptid, frame });
                    } else if tl.announced {
                        state.emit(EmbedEvent::ToplevelRemoved { id: tid });
                    }
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &xdg_toplevel::XdgToplevel,
        data: &IdData,
    ) {
        let tid = data.0;
        if let Some(tl) = state.toplevels.remove(&tid) {
            for pid in tl.popups {
                state.popups.remove(&pid);
            }
            if state.active_toplevel_id == Some(tid) {
                state.active_toplevel_id = None;
            }
            if state.keyboard_toplevel_id == Some(tid) {
                state.keyboard_toplevel_id = None;
            }
            if tl.announced {
                state.emit(EmbedEvent::ToplevelRemoved { id: tid });
            }
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &xdg_popup::XdgPopup,
        request: xdg_popup::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let pid = data.0;
        match request {
            xdg_popup::Request::Reposition { positioner, token } => {
                let pos_data = positioner
                    .data::<IdData>()
                    .and_then(|d| state.positioners.get(&d.0).cloned())
                    .unwrap_or_default();
                if let Some(pop) = state.popups.get_mut(&pid) {
                    let (pw, ph) = state
                        .surfaces
                        .get(&pop.parent_surface_id)
                        .map_or(state.output_size, SurfaceState::logical_size);
                    pop.rect = compute_popup_rect(&pos_data, pw, ph);
                    pop.xdg_popup.repositioned(token);
                }
                state.send_popup_configure(pid);
            }
            xdg_popup::Request::Destroy => {
                let owner_tid = state.popups.remove(&pid).and_then(|p| p.owner_toplevel_id);
                if let Some(tid) = owner_tid {
                    if let Some(tl) = state.toplevels.get_mut(&tid) {
                        tl.popups.retain(|&x| x != pid);
                    }
                    if let Some(frame) = state.compose_toplevel_frame(tid) {
                        state.emit(EmbedEvent::ToplevelCommitted { id: tid, frame });
                    }
                }
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        request: zxdg_decoration_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_decoration_manager_v1::Request::GetToplevelDecoration { id, toplevel } = request
        {
            let tid = toplevel.data::<IdData>().map_or(0, |d| d.0);
            let dec = data_init.init(id, IdData(tid));
            dec.configure(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            if let Some(tl) = state.toplevels.get_mut(&tid) {
                tl.decoration = Some(dec);
            }
        }
    }
}

impl Dispatch<zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, IdData> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        request: zxdg_toplevel_decoration_v1::Request,
        _data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zxdg_toplevel_decoration_v1::Request::SetMode { .. }
            | zxdg_toplevel_decoration_v1::Request::UnsetMode => {
                resource.configure(zxdg_toplevel_decoration_v1::Mode::ServerSide);
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<wp_viewporter::WpViewporter, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wp_viewporter::WpViewporter>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wp_viewporter::WpViewporter, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &wp_viewporter::WpViewporter,
        request: wp_viewporter::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, surface } = request {
            let sid = surface.data::<IdData>().map_or(0, |d| d.0);
            data_init.init(id, IdData(sid));
        }
    }
}

impl Dispatch<wp_viewport::WpViewport, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wp_viewport::WpViewport,
        request: wp_viewport::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let sid = data.0;
        match request {
            wp_viewport::Request::SetDestination { width, height } => {
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    if width <= 0 || height <= 0 {
                        s.pending_viewport_dst = Some(None);
                    } else {
                        s.pending_viewport_dst = Some(Some((width, height)));
                    }
                }
            }
            wp_viewport::Request::Destroy => {
                if let Some(s) = state.surfaces.get_mut(&sid) {
                    s.pending_viewport_dst = Some(None);
                }
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
        request: wp_single_pixel_buffer_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_single_pixel_buffer_manager_v1::Request::CreateU32RgbaBuffer { id, r, g, b, a } =
            request
        {
            let bid = state.alloc_id();
            let wl_buf = data_init.init(id, IdData(bid));
            let norm = |v: u32| (f64::from(v) / f64::from(u32::MAX)) as f32;
            state.buffers.insert(
                bid,
                BufferRecord {
                    wl_buf,
                    backing: BufferBacking::Solid {
                        rgba: [norm(r), norm(g), norm(b), norm(a)],
                    },
                },
            );
        }
    }
}

impl GlobalDispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let dmabuf = data_init.init(resource, ());
        if dmabuf.version() < 4 {
            let mut sent_formats = HashSet::new();
            for &(fourcc, modifier) in &state.dmabuf_formats {
                if sent_formats.insert(fourcc) {
                    dmabuf.format(fourcc);
                }
                if dmabuf.version() >= 3 {
                    let mod_hi = (modifier >> 32) as u32;
                    let mod_lo = (modifier & 0xFFFF_FFFF) as u32;
                    dmabuf.modifier(fourcc, mod_hi, mod_lo);
                }
            }
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        request: zwp_linux_dmabuf_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_linux_dmabuf_v1::Request::CreateParams { params_id } => {
                let pid = state.alloc_id();
                data_init.init(params_id, IdData(pid));
                state.dmabuf_params.insert(
                    pid,
                    DmabufParamsState {
                        width: 0,
                        height: 0,
                        fourcc: 0,
                        flags: 0,
                        modifier: 0,
                        planes: HashMap::new(),
                    },
                );
            }
            zwp_linux_dmabuf_v1::Request::GetDefaultFeedback { id } => {
                let fb = data_init.init(id, ());
                state.send_dmabuf_feedback(&fb);
            }
            zwp_linux_dmabuf_v1::Request::GetSurfaceFeedback { id, .. } => {
                let fb = data_init.init(id, ());
                state.send_dmabuf_feedback(&fb);
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        _request: zwp_linux_dmabuf_feedback_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, IdData> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        request: zwp_linux_buffer_params_v1::Request,
        data: &IdData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let pid = data.0;
        match request {
            zwp_linux_buffer_params_v1::Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => {
                if let Some(ps) = state.dmabuf_params.get_mut(&pid) {
                    ps.modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
                    ps.planes
                        .insert(plane_idx, PendingDmabufPlane { fd, offset, stride });
                }
            }
            zwp_linux_buffer_params_v1::Request::Create {
                width,
                height,
                format,
                flags,
            } => {
                let Some(mut ps) = state.dmabuf_params.remove(&pid) else {
                    resource.failed();
                    return;
                };
                ps.width = width;
                ps.height = height;
                ps.fourcc = format;
                ps.flags = u32::from(flags);
                let mut plane_list: Vec<_> = ps.planes.into_iter().collect();
                plane_list.sort_by_key(|(idx, _)| *idx);
                let planes: Vec<(OwnedFd, u32, u32)> = plane_list
                    .into_iter()
                    .map(|(_, p)| (p.fd, p.offset, p.stride))
                    .collect();
                if width <= 0 || height <= 0 || planes.is_empty() {
                    resource.failed();
                    return;
                }
                let bid = state.alloc_id();
                let y_invert =
                    (ps.flags & u32::from(zwp_linux_buffer_params_v1::Flags::YInvert)) != 0;
                if let Ok(client) = state.display_handle.get_client(resource.id())
                    && let Ok(wl_buf) = client.create_resource::<wl_buffer::WlBuffer, _, Self>(
                        &state.display_handle,
                        1,
                        IdData(bid),
                    )
                {
                    let clone_for_event = wl_buf.clone();
                    state.buffers.insert(
                        bid,
                        BufferRecord {
                            wl_buf,
                            backing: BufferBacking::Dmabuf {
                                width,
                                height,
                                fourcc: format,
                                modifier: ps.modifier,
                                y_invert,
                                planes,
                            },
                        },
                    );
                    resource.created(&clone_for_event);
                } else {
                    resource.failed();
                }
            }
            zwp_linux_buffer_params_v1::Request::CreateImmed {
                buffer_id,
                width,
                height,
                format,
                flags,
            } => {
                let bid = state.alloc_id();
                let wl_buf = data_init.init(buffer_id, IdData(bid));
                let Some(ps) = state.dmabuf_params.remove(&pid) else {
                    return;
                };
                let mut plane_list: Vec<_> = ps.planes.into_iter().collect();
                plane_list.sort_by_key(|(idx, _)| *idx);
                let planes: Vec<(OwnedFd, u32, u32)> = plane_list
                    .into_iter()
                    .map(|(_, p)| (p.fd, p.offset, p.stride))
                    .collect();
                let flag_bits = u32::from(flags);
                let y_invert =
                    (flag_bits & u32::from(zwp_linux_buffer_params_v1::Flags::YInvert)) != 0;
                state.buffers.insert(
                    bid,
                    BufferRecord {
                        wl_buf,
                        backing: BufferBacking::Dmabuf {
                            width,
                            height,
                            fourcc: format,
                            modifier: ps.modifier,
                            y_invert,
                            planes,
                        },
                    },
                );
            }
            zwp_linux_buffer_params_v1::Request::Destroy => {
                state.dmabuf_params.remove(&pid);
            }
            _ => {}
        }
    }
}

/// Computes the visible logical window rect `(offset_x, offset_y, width, height)` for a
/// committed toplevel surface. Honours `xdg_surface.set_window_geometry` first (handling
/// Chromium Ozone over-allocated DMA-BUF buffers and GTK/Electron drop-shadow margins), and
/// falls back to clamping maximized root surfaces to the configured viewport size.
fn resolve_toplevel_geometry(
    surf_size: (i32, i32),
    desired_size: (i32, i32),
    xdg_geometry: Option<(i32, i32, i32, i32)>,
    is_child_dialog: bool,
    configured_once: bool,
) -> (i32, i32, i32, i32) {
    let (sw, sh) = surf_size;
    if sw <= 0 || sh <= 0 {
        return (0, 0, desired_size.0.max(1), desired_size.1.max(1));
    }
    if let Some((gx, gy, gw, gh)) = xdg_geometry
        && gw > 0
        && gh > 0
    {
        let ox = gx.clamp(0, sw - 1);
        let oy = gy.clamp(0, sh - 1);
        return (ox, oy, gw.min(sw - ox).max(1), gh.min(sh - oy).max(1));
    }
    if !is_child_dialog && configured_once && desired_size.0 > 0 && desired_size.1 > 0 {
        return (
            0,
            0,
            sw.min(desired_size.0).max(1),
            sh.min(desired_size.1).max(1),
        );
    }
    (0, 0, sw, sh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_shm_buffer_bounds_safely() {
        assert_eq!(shm_buffer_byte_range(1024, 0, 10, 10, 40), Some((0, 400)));
        assert_eq!(
            shm_buffer_byte_range(1024, 600, 10, 10, 40),
            Some((600, 400))
        );
        assert_eq!(shm_buffer_byte_range(999, 600, 10, 10, 40), None);
        assert_eq!(shm_buffer_byte_range(1024, -4, 10, 10, 40), None);
        assert_eq!(shm_buffer_byte_range(1024, 0, 10, 10, 36), None);
    }

    #[test]
    fn filters_dmabuf_formats_and_builds_16_byte_table() {
        let raw = vec![
            (0x3231_564e, 0), // NV12 ignored
            (DRM_FORMAT_XRGB8888, 1),
            (DRM_FORMAT_ARGB8888, 0),
            (DRM_FORMAT_ARGB8888, 0), // dedup
        ];
        let filtered = filter_supported_dmabuf_formats(&raw);
        assert_eq!(
            filtered,
            vec![(DRM_FORMAT_ARGB8888, 0), (DRM_FORMAT_XRGB8888, 1)]
        );
        let table = build_dmabuf_format_table(&filtered);
        assert_eq!(table.len(), 32);
        assert_eq!(&table[0..4], &DRM_FORMAT_ARGB8888.to_ne_bytes());
        assert_eq!(&table[4..8], &0u32.to_ne_bytes());
        assert_eq!(&table[8..16], &0u64.to_ne_bytes());
    }

    #[test]
    fn clamps_popup_inside_parent_viewport() {
        let pos = PositionerData {
            width: 180,
            height: 120,
            anchor_rect: (450, 260, 10, 10),
            anchor: Some(xdg_positioner::Anchor::BottomRight),
            gravity: Some(xdg_positioner::Gravity::BottomRight),
            constraint_adjustment: 0,
            offset_x: 0,
            offset_y: 0,
        };
        let (x, y, w, h) = compute_popup_rect(&pos, 500, 300);
        assert_eq!((x, y, w, h), (320, 180, 180, 120));
    }

    #[test]
    fn crops_overallocated_chromium_buffers_to_window_geometry() {
        // Chromium Ozone allocates 256px-aligned/hysteresis buffers (1792x691) for a 1402x648 view.
        assert_eq!(
            resolve_toplevel_geometry(
                (1792, 691),
                (1402, 648),
                Some((0, 0, 1402, 648)),
                false,
                true
            ),
            (0, 0, 1402, 648)
        );
        // Even if set_window_geometry was omitted, clamp maximized root surfaces to desired size.
        assert_eq!(
            resolve_toplevel_geometry((1792, 691), (1402, 648), None, false, true),
            (0, 0, 1402, 648)
        );
        // Client-side drop-shadow margins shift the origin and crop shadows out.
        assert_eq!(
            resolve_toplevel_geometry(
                (852, 646),
                (800, 600),
                Some((26, 20, 800, 600)),
                false,
                true
            ),
            (26, 20, 800, 600)
        );
        // Child dialogs keep their natural surface size when geometry is unset.
        assert_eq!(
            resolve_toplevel_geometry((420, 300), (0, 0), None, true, true),
            (0, 0, 420, 300)
        );
        // Older smaller buffers during a resize never pad fake empty space.
        assert_eq!(
            resolve_toplevel_geometry(
                (960, 691),
                (1402, 648),
                Some((0, 0, 1402, 648)),
                false,
                true
            ),
            (0, 0, 960, 648)
        );
    }
}
