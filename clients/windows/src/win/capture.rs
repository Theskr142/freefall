//! Windows.Graphics.Capture. Full screen (the default): one capture item for
//! the chosen monitor. Private mode (opt-in): one item per top-level window of
//! the bound app instance, composited on black; no window means no frame,
//! and a failed window capture means no frame (never a fallback to the
//! monitor). An open menu or dialog has no capture item on some Windows
//! versions and draws itself instead (paint.rs). D3D11 staging readback,
//! then JPEG through WIC.
//!
//! Capture sessions stay open between frames, so Windows keeps its yellow
//! capture border around what is being shared for the whole run: the
//! system's own live indicator, next to the client's disclosure line.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_ACCESSDENIED, HMODULE, LPARAM, RECT, S_OK};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICE_ACTIVE, DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, MONITORINFOF_PRIMARY};
use windows::core::{BOOL, IInspectable, Interface, PCWSTR, Ref};

use super::awake::Awake;
use super::jpeg::Jpeg;
use super::paint;
use super::probe;
use crate::frame::{self, Bgra, Layer};
use crate::winlist;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const FIRST_FRAME_WAIT: Duration = Duration::from_secs(2);

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("capture: {what}: {e}")
}

struct D3d {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
}

impl D3d {
    fn new() -> Result<D3d, String> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: out pointers are valid for the call.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(err("D3D11 device"))?;
        let device = device.ok_or("capture: no D3D11 device")?;
        let context = context.ok_or("capture: no D3D11 context")?;
        // The frame pools are free-threaded: Windows uses this device from its
        // capture thread while ours copies and maps on the immediate context.
        // The immediate context is not thread-safe on its own.
        let guard: ID3D11Multithread = context.cast().map_err(err("D3D11 multithread"))?;
        // SAFETY: a valid context; the call only sets a flag.
        let _ = unsafe { guard.SetMultithreadProtected(true) };
        let dxgi: IDXGIDevice = device.cast().map_err(err("DXGI device"))?;
        // SAFETY: a valid DXGI device.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|i| i.cast())
            .map_err(err("WinRT device"))?;
        Ok(D3d { device, context, winrt })
    }

    fn read(&self, texture: &ID3D11Texture2D, size: SizeInt32) -> Result<Bgra, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid out pointer; the staging texture is created, copied,
        // mapped and unmapped on this thread, and read only while mapped.
        unsafe {
            texture.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(err("staging texture"))?;
            let staging = staging.ok_or("capture: no staging texture")?;
            self.context.CopyResource(&staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("map"))?;
            let w = (size.Width.max(1) as u32).min(desc.Width);
            let h = (size.Height.max(1) as u32).min(desc.Height);
            let pitch = mapped.RowPitch as usize;
            let row = w as usize * 4;
            // D3D11 guarantees `pitch` bytes per row except the last, which
            // may end right after its pixels: never claim more than that.
            let img = if mapped.pData.is_null() || h == 0 || row == 0 || pitch < row {
                Err("capture: short texture readback".into())
            } else {
                let len = pitch * (h as usize - 1) + row;
                let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, len);
                Bgra::from_rows(w, h, pitch, bytes)
            };
            self.context.Unmap(&staging, 0);
            img
        }
    }
}

fn drain_frames<T>(
    mut next: impl FnMut() -> windows::core::Result<T>,
    mut close: impl FnMut(T),
) -> windows::core::Result<Option<T>> {
    let mut newest = None;
    loop {
        match next() {
            Ok(frame) => {
                if let Some(old) = newest.replace(frame) {
                    close(old);
                }
            }
            // A successful TryGetNextFrame with a null interface means the pool
            // is empty. windows-rs represents that as Error::empty() (S_OK).
            Err(e) if e.code() == S_OK => return Ok(newest),
            Err(e) => {
                if let Some(frame) = newest {
                    close(frame);
                }
                return Err(e);
            }
        }
    }
}

/// The newest frame Windows sent that `Stream::latest` has not read yet.
#[derive(Clone, Default)]
struct Newest(Arc<Mutex<Option<Direct3D11CaptureFrame>>>);

impl Newest {
    /// Move what the pool holds in here, so its buffers are free again. Two
    /// threads do this; the lock keeps an older frame from landing last.
    fn collect(&self, pool: &Direct3D11CaptureFramePool) -> windows::core::Result<()> {
        Self::fill(self.0.lock().unwrap_or_else(PoisonError::into_inner), pool)
    }

    /// The same on the thread Windows announces frames on, which never waits:
    /// Windows may hold a lock there that `collect` needs. A frame passed over
    /// here is still in the pool for the next call.
    fn arrived(&self, pool: &Direct3D11CaptureFramePool) -> windows::core::Result<()> {
        match self.0.try_lock() {
            Ok(held) => Self::fill(held, pool),
            Err(TryLockError::Poisoned(e)) => Self::fill(e.into_inner(), pool),
            Err(TryLockError::WouldBlock) => Ok(()),
        }
    }

    fn fill(
        mut held: MutexGuard<Option<Direct3D11CaptureFrame>>,
        pool: &Direct3D11CaptureFramePool,
    ) -> windows::core::Result<()> {
        let close = |f: Direct3D11CaptureFrame| {
            let _ = f.Close();
        };
        if let Some(f) = drain_frames(|| pool.TryGetNextFrame(), close)?
            && let Some(old) = held.replace(f)
        {
            close(old);
        }
        Ok(())
    }

    fn take(&self) -> Option<Direct3D11CaptureFrame> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// One open capture: an item (monitor or window), its frame pool and session,
/// and the last frame (Windows only sends a frame when something changed).
struct Stream {
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    newest: Newest,
    last: Option<Bgra>,
}

impl Stream {
    fn open(d3d: &D3d, item: GraphicsCaptureItem) -> Result<Stream, String> {
        let size = item.Size().map_err(err("item size"))?;
        Stream::open_sized(d3d, item, size)
    }

    fn open_sized(d3d: &D3d, item: GraphicsCaptureItem, size: SizeInt32) -> Result<Stream, String> {
        // One buffer waits in `newest`, one is being read, one is for Windows.
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt, FORMAT, 3, size).map_err(err("frame pool"))?;
        // Take every frame as it comes. While the buffers are full Windows
        // drops new frames and never sends them again, so frames left in the
        // pool until the next read would be the oldest since the last one.
        let newest = Newest::default();
        let arrived = newest.clone();
        pool.FrameArrived(&TypedEventHandler::new(
            move |pool: Ref<Direct3D11CaptureFramePool>, _: Ref<IInspectable>| {
                // An error stays with the pool: `latest` meets it and says so.
                let _ = pool.as_ref().map(|p| arrived.arrived(p));
                Ok(())
            },
        ))
        .map_err(err("frame event"))?;
        let session = pool.CreateCaptureSession(&item).map_err(err("session"))?;
        session.StartCapture().map_err(err("start"))?;
        Ok(Stream {
            item,
            pool,
            session,
            size,
            newest,
            last: None,
        })
    }

    /// The newest frame, read back. Waits for the first frame; later, an
    /// unchanged screen reuses the previous one.
    fn latest(&mut self, d3d: &D3d) -> Result<&Bgra, String> {
        let deadline = Instant::now() + FIRST_FRAME_WAIT;
        let mut waiting = self.last.is_none();
        loop {
            self.newest
                .collect(&self.pool)
                .inspect_err(|_| self.last = None)
                .map_err(err("next frame"))?;
            if let Some(f) = self.newest.take() {
                // A failed read consumes the update. An empty poll afterwards
                // must not present the previous pixels as current.
                let previous = self.last.take();
                let content = f.ContentSize().map_err(err("content size"))?;
                if !frame::has_pixels(content.Width, content.Height) {
                    // A minimized or mid-resize window sends an empty frame:
                    // skip it (Recreate would fail with E_INVALIDARG) and keep
                    // the last frame, as for an unchanged screen.
                    let _ = f.Close();
                    self.last = previous;
                } else {
                    let surface = f.Surface().map_err(err("surface"))?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(err("surface access"))?;
                    // SAFETY: the surface wraps a D3D11 texture on our device.
                    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(err("texture"))?;
                    let img = d3d.read(&texture, content);
                    let _ = f.Close();
                    self.last = Some(img?);
                    waiting = false;
                    let grew = content.Width > self.size.Width || content.Height > self.size.Height;
                    if grew && Instant::now() < deadline {
                        // The new part is missing, and a window that stays
                        // still sends no other frame. A new capture always
                        // sends one. If it does not come, this one stands.
                        let last = self.last.take();
                        *self = Stream::open_sized(d3d, self.item.clone(), content)?;
                        self.last = last;
                        waiting = true;
                    } else if content.Width != self.size.Width || content.Height != self.size.Height {
                        // The window or monitor changed size: new buffers for the next frames.
                        self.pool
                            .Recreate(&d3d.winrt, FORMAT, 3, content)
                            .map_err(err("recreate"))?;
                        self.size = content;
                    }
                }
            }
            if !waiting || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.last
            .as_ref()
            .ok_or_else(|| "capture: Windows.Graphics.Capture sent no frame".into())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
        if let Some(f) = self.newest.take() {
            let _ = f.Close();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Monitor {
    /// The display number on the wire (`winlist::display_ids`).
    id: u32,
    handle: HMONITOR,
    /// `[left, top, right, bottom]`, physical pixels.
    rect: [i32; 4],
}

/// Handle, whether it is the primary one, the picture's rect and its output (`\\.\DISPLAY1`).
type Found = (HMONITOR, bool, RECT, [u16; 32]);

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<Found> passed below.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<Found>) };
    let mut ex = MONITORINFOEXW::default();
    ex.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: valid monitor handle from the enumeration and a sized struct.
    if !unsafe { GetMonitorInfoW(m, &mut ex as *mut _ as *mut MONITORINFO) }.as_bool() {
        out.clear();
        return BOOL(0); // A partial list could assign this display id to another monitor.
    }
    let info = ex.monitorInfo;
    out.push((m, info.dwFlags & MONITORINFOF_PRIMARY != 0, info.rcMonitor, ex.szDevice));
    BOOL(1)
}

/// The monitors that show this output, each by a name that stays the same when
/// it is unplugged and comes back. The output's own name when Windows gives none.
fn monitor_names(output: &[u16; 32]) -> Vec<String> {
    let text = |s: &[u16]| String::from_utf16_lossy(s.split(|c| *c == 0).next().unwrap_or(s));
    let mut found = Vec::new();
    for i in 0.. {
        let mut d = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        // SAFETY: Windows ended the output's name with a zero; the struct is sized.
        let more =
            unsafe { EnumDisplayDevicesW(PCWSTR(output.as_ptr()), i, &mut d, EDD_GET_DEVICE_INTERFACE_NAME) }.as_bool();
        if !more {
            break;
        }
        found.push((d.StateFlags.contains(DISPLAY_DEVICE_ACTIVE), text(&d.DeviceID)));
    }
    // One that is connected but shows no picture says nothing about this output.
    let any = found.iter().any(|(active, _)| *active);
    let mut names: Vec<String> = found
        .into_iter()
        .filter(|(active, name)| (*active || !any) && !name.is_empty())
        .map(|(_, name)| name)
        .collect();
    if names.is_empty() {
        names.push(text(output));
    }
    names
}

/// Monitors, the primary first: display 1 is the one that was primary at the start.
fn monitors(known: &mut Vec<Vec<String>>) -> Vec<Monitor> {
    let mut found: Vec<Found> = Vec::new();
    // SAFETY: the callback only pushes into `found`, which outlives the call.
    let complete =
        unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut found as *mut _ as isize)) };
    if !complete.as_bool() {
        return Vec::new();
    }
    found.sort_by_key(|(_, primary, r, _)| (!primary, r.left, r.top));
    let names: Vec<Vec<String>> = found.iter().map(|(.., output)| monitor_names(output)).collect();
    let ids = winlist::display_ids(known, &names);
    found
        .into_iter()
        .zip(ids)
        .map(|((handle, _, r, _), id)| Monitor {
            id,
            handle,
            rect: [r.left, r.top, r.right, r.bottom],
        })
        .collect()
}

// The first WGC frame can take two seconds. Only send it with the coordinates
// used for planning if the same display still occupies that rectangle (#748).
fn check_display(display: u32, planned: &[Monitor], current: &[Monitor]) -> Result<(), String> {
    let find = |m: &[Monitor]| m.iter().find(|m| m.id == display).copied();
    match (find(planned), find(current)) {
        (Some(before), Some(after)) if before == after => Ok(()),
        _ => Err("capture: display layout changed or could not be read. Check the displays and retry".into()),
    }
}

pub struct WinCapture {
    d3d: D3d,
    jpeg: Jpeg,
    monitors: Vec<Monitor>,
    /// Every monitor seen so far (`winlist::display_ids`).
    known: Vec<Vec<String>>,
    /// Open streams: monitors keyed by -(display id), windows by HWND.
    streams: HashMap<isize, Stream>,
    /// Private mode: the bound app instance. None: full screen only.
    target: Option<TargetBinding>,
    /// From the first picture on, which comes after the consent.
    awake: Option<Awake>,
}

/// The same local probe for a real run and --check-capture. No capture item,
/// graphics device or stream is created here.
pub(crate) fn check_support() -> Result<(), String> {
    let mut session = 0u32;
    // SAFETY: a plain out-parameter call on this process's own id.
    let session = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }
        .ok()
        .map(|_| session);
    let supported = GraphicsCaptureSession::IsSupported().map_err(support_error);
    match frame::capture_unavailable(session, supported) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

fn support_error(e: windows::core::Error) -> String {
    let mut message = format!("{} ({:#010x})", e.message(), e.code().0);
    if e.code() == E_ACCESSDENIED {
        message.push_str(
            ". Windows denied the support check. A successful --fake run does not test capture access. \
             Use --check-capture to retry without sharing a frame",
        );
    }
    message
}

impl WinCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<WinCapture, String> {
        check_support()?;
        let mut known = Vec::new();
        let monitors = monitors(&mut known);
        if monitors.is_empty() {
            return Err("capture: no monitor".into());
        }
        Ok(WinCapture {
            d3d: D3d::new()?,
            jpeg: Jpeg::new()?,
            monitors,
            known,
            streams: HashMap::new(),
            target,
            awake: None,
        })
    }

    fn interop() -> Result<IGraphicsCaptureItemInterop, String> {
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(err("interop"))
    }

    /// Re-enumerate monitors and drop streams whose layout moved (#748).
    /// The session calls this at the top of every capture cycle, so
    /// a failed enumeration must invalidate the previous bounds too.
    fn refresh_layout(&mut self) {
        let fresh = monitors(&mut self.known);
        if fresh == self.monitors {
            return;
        }
        let at = |m: &[Monitor]| -> Vec<winlist::DisplayAt> {
            m.iter().map(|m| (m.id, m.handle.0 as isize, m.rect)).collect()
        };
        for key in winlist::stale_monitor_keys(&at(&self.monitors), &at(&fresh)) {
            self.streams.remove(&key);
        }
        self.monitors = fresh;
    }

    fn monitor_stream(&mut self, display: u32) -> Result<(&Bgra, [i32; 4]), String> {
        let m = *self
            .monitors
            .iter()
            .find(|m| m.id == display)
            .ok_or("capture: unknown display")?;
        let key = -(display as isize);
        if !self.streams.contains_key(&key) {
            // SAFETY: a monitor handle from EnumDisplayMonitors.
            let item: GraphicsCaptureItem =
                unsafe { Self::interop()?.CreateForMonitor(m.handle) }.map_err(err("monitor item"))?;
            self.streams.insert(key, Stream::open(&self.d3d, item)?);
        }
        let d3d = &self.d3d;
        let img = self.streams.get_mut(&key).unwrap().latest(d3d)?;
        Ok((img, m.rect))
    }

    /// None: the window closed since it was listed, or it shows nothing.
    fn window_image(&mut self, hwnd: isize, rect: [f64; 4]) -> Result<Option<Bgra>, String> {
        if !self.streams.contains_key(&hwnd) {
            // SAFETY: a top-level window handle of the bound target, checked by the caller.
            let item: windows::core::Result<GraphicsCaptureItem> =
                unsafe { Self::interop()?.CreateForWindow(probe::hwnd(hwnd)) };
            let item = match item {
                // Some Windows versions refuse a menu, a drop-down list and a
                // dialog this way, not an app's main window.
                Err(e) if e.code() == windows::Win32::Foundation::E_INVALIDARG => {
                    return paint::window(probe::hwnd(hwnd), rect)
                        .map_err(|why| format!("{}; {why}", err("window item")(e)));
                }
                item => item.map_err(err("window item"))?,
            };
            self.streams.insert(hwnd, Stream::open(&self.d3d, item)?);
        }
        let d3d = &self.d3d;
        self.streams.get_mut(&hwnd).unwrap().latest(d3d).cloned().map(Some)
    }

    fn encode(&self, img: Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        let img = frame::fit(img, frame::MAX_EDGE);
        Ok(Frame {
            jpeg: self.jpeg.encode(&img)?,
            width: img.width,
            height: img.height,
            owner,
        })
    }
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

impl Capture for WinCapture {
    fn refresh(&mut self) {
        self.refresh_layout();
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        // Per-monitor DPI aware: points are physical pixels on Windows.
        self.monitors
            .iter()
            .map(|m| DisplayInfo {
                id: m.id,
                width_pt: (m.rect[2] - m.rect[0]) as f64,
                height_pt: (m.rect[3] - m.rect[1]) as f64,
                scale: 1.0,
                origin: [m.rect[0] as f64, m.rect[1] as f64],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        // Layout is refreshed by the session (refresh()) before this read
        // each capture cycle; never the startup layout (#748).
        let m = self.monitors.iter().find(|m| m.id == display)?;
        Some([
            m.rect[0] as f64,
            m.rect[1] as f64,
            (m.rect[2] - m.rect[0]) as f64,
            (m.rect[3] - m.rect[1]) as f64,
        ])
    }

    fn windows(&self) -> Vec<WindowInfo> {
        probe::windows().into_iter().map(|(_, w)| w).collect()
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.awake = self.awake.take().or_else(Awake::pc);
        // A locked PC still gives pictures (seen on builds 20348 and 26100).
        // When one fails there, the lock is the first thing to tell.
        let frame = self.grab_planned(display, plan).map_err(|e| match probe::locked() {
            true => format!("the PC is locked and Freefall can no longer see the screen ({e})"),
            false => e,
        })?;
        check_display(display, &self.monitors, &monitors(&mut self.known))?;
        Ok(frame)
    }
}

impl WinCapture {
    fn grab_planned(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let Some(keep) = &plan.keep else {
            // Full screen: the monitor, cropped to the plan's region.
            let (img, rect) = self.monitor_stream(display)?;
            let img = frame::crop(img, [rect[0] as f64, rect[1] as f64], plan.region)?;
            return self.encode(img, None);
        };
        // Private mode: only the bound instance's own windows, each from its
        // own capture item. Anything missing fails closed.
        let target = self.target.ok_or("capture: Private mode without a bound target")?;
        let windows = probe::windows();
        let order = winlist::paint_order(&windows, target);
        let mut wanted: Vec<(isize, [f64; 4], [f64; 4])> = Vec::new();
        for (hwnd, rect) in order {
            // The app the window belongs to (a Store app frame: the app, not the frame host).
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid || probe::start_time(pid) != Some(target.start_time) {
                return Err("capture: a window changed owner".into());
            }
            for k in keep {
                if let Some(part) = intersect(rect, *k) {
                    wanted.push((hwnd, rect, part));
                }
            }
        }
        if wanted.is_empty() {
            return Err("capture: no window of the target app on screen".into());
        }
        // Close streams of windows that are gone; the monitor streams stay.
        let live: Vec<isize> = wanted.iter().map(|(h, _, _)| *h).collect();
        self.streams.retain(|k, _| *k < 0 || live.contains(k));
        let mut images: Vec<(Bgra, [f64; 4], [f64; 4])> = Vec::new();
        for (hwnd, rect, part) in wanted {
            let Some(img) = self.window_image(hwnd, rect)? else {
                continue;
            };
            // Checked again after the read: a Store frame can be handed to
            // another app between the check above and the capture. Its pixels
            // are dropped, never composited.
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid || probe::start_time(pid) != Some(target.start_time) {
                self.streams.remove(&hwnd);
                continue;
            }
            images.push((img, rect, part));
        }
        if images.is_empty() {
            return Err("capture: no window of the target app on screen".into());
        }
        let layers: Vec<Layer> = images
            .iter()
            .map(|(image, rect, part)| Layer {
                image,
                origin: [rect[0], rect[1]],
                keep: *part,
            })
            .collect();
        let img = frame::composite(plan.region, &layers);
        self.encode(img, Some(target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_FAIL, RO_E_CLOSED};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::core::Error;

    #[test]
    fn a_frame_needs_the_same_monitor_and_bounds_after_capture() {
        let monitor = Monitor {
            id: 1,
            handle: HMONITOR::default(),
            rect: [0, 156, 1280, 876],
        };
        let moved = Monitor {
            rect: [0, 0, 1280, 720],
            ..monitor
        };
        let replacement = Monitor {
            handle: HMONITOR(std::ptr::dangling_mut()),
            ..monitor
        };
        assert!(check_display(1, &[monitor], &[monitor]).is_ok());
        assert!(check_display(1, &[monitor], &[moved]).is_err());
        assert!(check_display(1, &[monitor], &[replacement]).is_err());
        assert!(check_display(1, &[monitor], &[]).is_err());
        let second = Monitor { id: 2, ..moved };
        assert!(check_display(2, &[monitor, second], &[monitor]).is_err());
        assert!(check_display(1, &[monitor, second], &[monitor]).is_ok());
        // The other screen is the main one now, at the same place.
        assert!(check_display(1, &[monitor, second], &[Monitor { id: 2, ..monitor }]).is_err());
    }

    #[test]
    fn the_monitors_of_this_pc_have_names_and_keep_their_numbers() {
        let mut known = Vec::new();
        let first = monitors(&mut known);
        assert!(first.iter().enumerate().all(|(i, m)| m.id == i as u32 + 1));
        assert!(known.iter().flatten().all(|name| !name.is_empty()));
        assert!(monitors(&mut known) == first);
    }

    #[test]
    fn only_access_denied_explains_why_fake_can_still_work() {
        let denied = windows::core::Error::from_hresult(E_ACCESSDENIED);
        let original = denied.message();
        let why = frame::capture_unavailable(Some(1), Err(support_error(denied))).unwrap();
        assert!(why.contains(&original) && why.contains("0x80070005"), "{why}");
        assert!(
            why.contains("--fake") && why.contains("--check-capture") && why.contains("signed-in desktop"),
            "{why}"
        );

        let other = support_error(windows::core::Error::from_hresult(E_FAIL));
        assert!(other.contains("0x80004005") && !other.contains("--fake"), "{other}");
    }

    #[test]
    fn empty_pool_keeps_only_the_newest_queued_frame() {
        let mut frames = [1, 2].into_iter();
        let mut closed = Vec::new();
        let mut next = || frames.next().ok_or_else(Error::empty);
        assert_eq!(drain_frames(&mut next, |f| closed.push(f)).unwrap(), Some(2));
        assert_eq!(drain_frames(next, |f| closed.push(f)).unwrap(), None);
        assert_eq!(closed, [1]);
    }

    #[test]
    fn closed_pool_is_an_error_even_without_a_queued_frame() {
        let result = drain_frames::<u8>(|| Err(Error::from_hresult(RO_E_CLOSED)), |_| unreachable!());
        assert_eq!(result.unwrap_err().code(), RO_E_CLOSED);
    }

    #[test]
    fn device_loss_discards_queued_frames() {
        let mut frames = [Ok(1), Ok(2), Err(Error::from_hresult(DXGI_ERROR_DEVICE_REMOVED))].into_iter();
        let mut closed = Vec::new();
        let result = drain_frames(|| frames.next().unwrap(), |f| closed.push(f));
        assert_eq!(result.unwrap_err().code(), DXGI_ERROR_DEVICE_REMOVED);
        assert_eq!(closed, [1, 2]);
    }
}
