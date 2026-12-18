//! The overlay: a window on the engine thread that shows the frozen frame.
//!
//! The window, its swap chain and every draw call belong to the thread that owns the D3D11
//! device, so showing a frame never waits on another thread. The window procedure only records
//! input; the engine hands that input to the message loop.

use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::marker::PhantomData;
use std::collections::VecDeque;
use std::sync::Once;

use screenz_core::Rect;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, ID3D11Buffer,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_WAS_STILL_DRAWING, DXGI_FRAME_STATISTICS, DXGI_PRESENT, DXGI_PRESENT_DO_NOT_WAIT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIFactory2, IDXGISwapChain1, IDXGISwapChain2,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Input::KeyboardAndMouse::SetCapture;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HCURSOR,
    IDC_CROSS, IsWindowVisible, LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SetCursor,
    SetWindowLongPtrW, ShowWindow, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_SETCURSOR, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, Interface, PCSTR, PCWSTR, w};

use crate::core::CaptureId;
use crate::d3d11::{
    D3d11Device, GpuEventQuery, GpuFence, classify_d3d_error, exclude_window_from_capture,
};
use crate::monitor::{AdapterLuid, DisplayRotation};
use crate::static_assert::assert_not_impl;
use crate::system_events::current_hinstance;
use crate::{QpcClock, WinError};

static REGISTER_CLASS: Once = Once::new();
const CLASS_NAME: PCWSTR = w!("ScreenzOverlayWindow");

/// Names one overlay of an engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OverlayId(pub(crate) u32);

impl OverlayId {
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// What the overlay draws into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlaySurface {
    /// A flip-model swap chain bound to the window.
    WindowSwapChain,
    /// A composition swap chain that DirectComposition shows in a window without a redirection
    /// surface.
    CompositionSwapChain,
    /// A texture and no window. For measurements and tests that must not show anything.
    Offscreen,
}

/// How a prepared overlay window becomes visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayReveal {
    /// The window is hidden and `ShowWindow` shows it.
    ShowWindow,
    /// The window is shown but cloaked, and removing the cloak shows it. The compositor already
    /// knows the window, so this is the faster way.
    Uncloak,
}

#[derive(Debug, Clone, Copy)]
pub struct OverlayConfig {
    pub surface: OverlaySurface,
    pub reveal: OverlayReveal,
    /// Keeps the overlay out of screen captures, so a trigger during a visible overlay does not
    /// freeze the overlay itself.
    pub exclude_from_capture: bool,
    /// Window rectangle in desktop coordinates. `None` covers the display.
    pub bounds_override: Option<Rect>,
    /// Marks the end of each draw in the GPU command stream, so a measurement can ask when the
    /// GPU finished it.
    pub measure_draw_completion: bool,
}

impl Default for OverlayConfig {
    /// The product overlay: an opaque topmost window with a flip-model swap chain that stays
    /// shown under a cloak and loses the cloak at the trigger.
    fn default() -> Self {
        Self {
            surface: OverlaySurface::WindowSwapChain,
            reveal: OverlayReveal::Uncloak,
            exclude_from_capture: true,
            bounds_override: None,
            measure_draw_completion: false,
        }
    }
}

/// What one overlay frame shows on top of the frozen desktop image. Rectangles are in pixels of
/// the overlay window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayScene {
    /// Brightness of the desktop outside the selection; `1.0` leaves it unchanged.
    pub dim_factor: f32,
    pub selection: Option<Rect>,
    pub selection_border_width: f32,
    /// A solid block in the given red, green, blue color, used by measurements to recognize a
    /// frame on screen.
    pub marker: Option<(Rect, [u8; 3])>,
}

impl Default for OverlayScene {
    fn default() -> Self {
        Self {
            dim_factor: 0.55,
            selection: None,
            selection_border_width: 2.0,
            marker: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayInputKind {
    PointerMove,
    PrimaryDown,
    PrimaryUp,
    Cancel,
}

/// Pointer input that an overlay window received. `position` is in pixels of the window, and
/// `qpc` is the performance-counter time at which the window procedure saw the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayInput {
    pub overlay: OverlayId,
    pub kind: OverlayInputKind,
    pub position: (i32, i32),
    pub qpc: i64,
}

/// When the frame that an overlay presented reached, or will reach, the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayDisplayTiming {
    SwapChain {
        present_count: u32,
        sync_qpc: i64,
    },
    Composition {
        current_qpc: i64,
        next_frame_qpc: i64,
    },
}

const OVERLAY_HLSL: &str = r#"
cbuffer OverlayParams : register(b0)
{
    float4 marker_rect;   // x0, y0, x1, y1 in pixels; empty when x1 <= x0
    float4 marker_color;
    float4 sel_rect;      // x0, y0, x1, y1 in pixels; empty when x1 <= x0
    float4 dim_params;    // x = dim factor, y = selection border width, z = rotation (0/1/2/3)
};

Texture2D frozen_tex : register(t0);
SamplerState point_samp : register(s0);

struct VsOut
{
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

// One triangle that covers the viewport; no vertex buffer is needed.
VsOut vs_main(uint vid : SV_VertexID)
{
    VsOut o;
    float2 pos = float2((vid == 1) ? 3.0 : -1.0, (vid == 2) ? -3.0 : 1.0);
    float2 uv = float2((vid == 1) ? 2.0 : 0.0, (vid == 2) ? 2.0 : 0.0);
    o.pos = float4(pos, 0.0, 1.0);
    o.uv = uv;
    return o;
}

float2 sample_uv(float2 uv, float rot)
{
    if (rot > 2.5)
    {
        return float2(1.0 - uv.y, uv.x);
    }
    if (rot > 1.5)
    {
        return float2(1.0 - uv.x, 1.0 - uv.y);
    }
    if (rot > 0.5)
    {
        return float2(uv.y, 1.0 - uv.x);
    }
    return uv;
}

float4 ps_main(VsOut input) : SV_Target
{
    float2 p = input.pos.xy;
    if (marker_rect.z > marker_rect.x &&
        p.x >= marker_rect.x && p.x < marker_rect.z &&
        p.y >= marker_rect.y && p.y < marker_rect.w)
    {
        return float4(marker_color.rgb, 1.0);
    }

    float3 desktop = frozen_tex.Sample(point_samp, sample_uv(input.uv, dim_params.z)).rgb;
    float3 color = desktop * dim_params.x;

    if (sel_rect.z > sel_rect.x && sel_rect.w > sel_rect.y &&
        p.x >= sel_rect.x && p.x < sel_rect.z &&
        p.y >= sel_rect.y && p.y < sel_rect.w)
    {
        float bw = dim_params.y;
        bool on_border =
            (p.x < sel_rect.x + bw) || (p.x >= sel_rect.z - bw) ||
            (p.y < sel_rect.y + bw) || (p.y >= sel_rect.w - bw);
        color = on_border ? float3(0.18, 0.72, 1.0) : desktop;
    }

    return float4(color, 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct SceneConstants {
    marker_rect: [f32; 4],
    marker_color: [f32; 4],
    sel_rect: [f32; 4],
    dim_params: [f32; 4],
}

fn rect_edges(rect: Option<Rect>) -> [f32; 4] {
    match rect {
        Some(r) if !r.is_empty() => [r.x as f32, r.y as f32, r.right() as f32, r.bottom() as f32],
        _ => [0.0; 4],
    }
}

/// The shaders and pipeline state that draw a scene. One exists per device.
pub(crate) struct OverlayRenderer {
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    rasterizer: ID3D11RasterizerState,
    constants: ID3D11Buffer,
    /// The interfaces above are thread-safe to hold, but every draw goes through the immediate
    /// context of the engine thread.
    _single_thread: PhantomData<*const ()>,
}

impl OverlayRenderer {
    pub(crate) fn new(device: &D3d11Device) -> Result<Self, WinError> {
        let d3d = device.raw_device();
        let vs_bytes = compile_hlsl(OVERLAY_HLSL, c"vs_main", c"vs_5_0")?;
        let ps_bytes = compile_hlsl(OVERLAY_HLSL, c"ps_main", c"ps_5_0")?;

        let mut vertex_shader = None;
        // SAFETY: `vs_bytes` is bytecode that `D3DCompile` produced.
        unsafe { d3d.CreateVertexShader(&vs_bytes, None, Some(&mut vertex_shader)) }
            .map_err(|e| classify_d3d_error("CreateVertexShader", e))?;
        let mut pixel_shader = None;
        // SAFETY: `ps_bytes` is bytecode that `D3DCompile` produced.
        unsafe { d3d.CreatePixelShader(&ps_bytes, None, Some(&mut pixel_shader)) }
            .map_err(|e| classify_d3d_error("CreatePixelShader", e))?;

        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        // SAFETY: The descriptor is fully initialized and `sampler` is a valid out-pointer.
        unsafe { d3d.CreateSamplerState(&sampler_desc, Some(&mut sampler)) }
            .map_err(|e| classify_d3d_error("CreateSamplerState", e))?;

        let rasterizer_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        };
        let mut rasterizer = None;
        // SAFETY: The descriptor is fully initialized and `rasterizer` is a valid out-pointer.
        unsafe { d3d.CreateRasterizerState(&rasterizer_desc, Some(&mut rasterizer)) }
            .map_err(|e| classify_d3d_error("CreateRasterizerState", e))?;

        let constants_desc = D3D11_BUFFER_DESC {
            ByteWidth: core::mem::size_of::<SceneConstants>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            ..Default::default()
        };
        let mut constants = None;
        // SAFETY: The byte width is 64, a multiple of 16 as constant buffers require.
        unsafe { d3d.CreateBuffer(&constants_desc, None, Some(&mut constants)) }
            .map_err(|e| classify_d3d_error("CreateBuffer(overlay constants)", e))?;

        let missing = WinError::Unsupported("D3D11 returned no overlay pipeline object");
        Ok(Self {
            vertex_shader: vertex_shader.ok_or(missing.clone())?,
            pixel_shader: pixel_shader.ok_or(missing.clone())?,
            sampler: sampler.ok_or(missing.clone())?,
            rasterizer: rasterizer.ok_or(missing.clone())?,
            constants: constants.ok_or(missing)?,
            _single_thread: PhantomData,
        })
    }

    /// Draws the scene over the whole of `target`, whose size is `viewport`.
    fn draw(
        &self,
        device: &D3d11Device,
        target: &ID3D11RenderTargetView,
        frozen: &ID3D11ShaderResourceView,
        viewport: (u32, u32),
        rotation: DisplayRotation,
        scene: &OverlayScene,
    ) -> Result<(), WinError> {
        let context = device.raw_context();
        let (marker_rect, marker_rgb) = match scene.marker {
            Some((rect, rgb)) => (Some(rect), rgb),
            None => (None, [0; 3]),
        };
        let constants = SceneConstants {
            marker_rect: rect_edges(marker_rect),
            marker_color: [
                f32::from(marker_rgb[0]) / 255.0,
                f32::from(marker_rgb[1]) / 255.0,
                f32::from(marker_rgb[2]) / 255.0,
                1.0,
            ],
            sel_rect: rect_edges(scene.selection),
            dim_params: [
                scene.dim_factor,
                scene.selection_border_width,
                rotation.shader_code(),
                0.0,
            ],
        };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: The buffer is dynamic with CPU write access, and a discard map of it does
        // not wait for the GPU.
        unsafe {
            context.Map(
                &self.constants,
                0,
                D3D11_MAP_WRITE_DISCARD,
                0,
                Some(&mut mapped),
            )
        }
        .map_err(|e| classify_d3d_error("Map(overlay constants)", e))?;
        // SAFETY: The mapping covers the 64 bytes of the buffer, and the source is a plain
        // `repr(C)` value of that size.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (&raw const constants).cast::<u8>(),
                mapped.pData.cast::<u8>(),
                core::mem::size_of::<SceneConstants>(),
            );
            context.Unmap(&self.constants, 0);
        }

        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: viewport.0 as f32,
            Height: viewport.1 as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // SAFETY: Every bound object belongs to the device of `context` and lives through the
        // draw. The frozen texture and the target are unbound again, so a later copy from the
        // texture or a present of the target finds them free.
        unsafe {
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(&self.rasterizer);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex_shader, None);
            context.PSSetShader(&self.pixel_shader, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(frozen.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(&[None]), None);
        }
        Ok(())
    }
}

fn compile_hlsl(
    source: &str,
    entry: &core::ffi::CStr,
    target: &core::ffi::CStr,
) -> Result<Vec<u8>, WinError> {
    let mut code = None;
    // SAFETY: The source slice and the NUL-terminated names are valid for the call, and `code`
    // is a valid out-pointer.
    unsafe {
        D3DCompile(
            source.as_ptr().cast::<c_void>(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr().cast()),
            PCSTR(target.as_ptr().cast()),
            0,
            0,
            &mut code,
            None,
        )
    }
    .map_err(|e| WinError::windows("D3DCompile(overlay shader)", e))?;
    let blob = code.ok_or(WinError::Unsupported("D3DCompile returned no bytecode"))?;
    // SAFETY: The blob owns `GetBufferSize` bytes at `GetBufferPointer` until it is released.
    let bytes = unsafe {
        core::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

struct Composition {
    device: IDCompositionDevice,
    // The target and the visual keep the swap chain attached to the window.
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
}

struct SwapChainTarget {
    swap_chain: IDXGISwapChain2,
    /// Signaled while the swap chain can take a frame without blocking in `Present`.
    frame_latency: HANDLE,
    /// True when a signal of `frame_latency` was consumed and no frame was presented for it.
    latency_token: bool,
    back_buffer: ID3D11RenderTargetView,
    composition: Option<Composition>,
}

impl Drop for SwapChainTarget {
    fn drop(&mut self) {
        if !self.frame_latency.is_invalid() {
            // SAFETY: The swap chain returned this handle and its owner closes it once.
            let _ = unsafe { CloseHandle(self.frame_latency) };
        }
    }
}

enum Target {
    SwapChain(SwapChainTarget),
    /// A texture that only its view refers to.
    Offscreen {
        view: ID3D11RenderTargetView,
    },
}

#[derive(Clone, Copy)]
enum Marker {
    Idle,
    Query,
    Fence(u64),
    Done,
}

struct Completion {
    fence: Option<GpuFence>,
    query: GpuEventQuery,
    marker: Cell<Marker>,
}

impl Completion {
    fn new(device: &D3d11Device) -> Result<Self, WinError> {
        Ok(Self {
            fence: device.try_create_fence(),
            query: device.create_event_query()?,
            marker: Cell::new(Marker::Idle),
        })
    }

    fn arm(&mut self, device: &D3d11Device, wake: bool) -> Result<(), WinError> {
        if wake && let Some(fence) = &self.fence {
            match fence.signal_and_arm() {
                Ok(value) => {
                    self.marker.set(Marker::Fence(value));
                    return Ok(());
                }
                Err(e) if e.is_device_loss() => return Err(e),
                Err(_) => self.fence = None,
            }
        }
        device.end_event_query(&self.query);
        self.marker.set(Marker::Query);
        Ok(())
    }

    fn handle(&self) -> Option<HANDLE> {
        if matches!(self.marker.get(), Marker::Fence(_)) {
            return self.fence.as_ref().map(GpuFence::event_handle);
        }
        None
    }

    fn done(&self, device: &D3d11Device) -> Result<bool, WinError> {
        let ready = match self.marker.get() {
            Marker::Idle => false,
            Marker::Done => true,
            Marker::Query => device.is_event_query_signaled(&self.query)?,
            Marker::Fence(value) => {
                // A late wake from a cancelled frame must not complete a later frame.
                let completed = self.fence.as_ref().expect("armed fence").completed_value();
                if completed == u64::MAX {
                    return Err(WinError::DeviceRemoved(windows::core::Error::from_hresult(
                        windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED,
                    )));
                }
                completed >= value
            }
        };
        if ready {
            self.marker.set(Marker::Done);
        }
        Ok(ready)
    }
}

/// The device-bound half of an overlay. It is rebuilt when the device is replaced.
struct OverlayGpu {
    adapter: AdapterLuid,
    device_generation: u64,
    target: Target,
    /// Keep the view while the engine reuses the same live texture.
    frozen_view: Option<(ID3D11Texture2D, ID3D11ShaderResourceView)>,
    retry_stage: bool,
    copy_query: Completion,
    copy: CopyProgress,
    draw_query: Option<Completion>,
}

fn submit_frame(
    retry: &mut bool,
    stage: bool,
    draw_and_arm: impl FnOnce() -> Result<(), WinError>,
    present: impl FnOnce() -> windows::core::HRESULT,
) -> Result<bool, WinError> {
    // A rejected Present leaves this buffer and its original completion marker intact.
    if !std::mem::take(retry) || !stage {
        draw_and_arm()?;
    }
    let accepted = present_accepted(stage, present())?;
    *retry = !accepted;
    Ok(accepted)
}

fn present_accepted(stage: bool, status: windows::core::HRESULT) -> Result<bool, WinError> {
    if stage && status == DXGI_ERROR_WAS_STILL_DRAWING {
        return Ok(false);
    }
    status
        .ok()
        .map_err(|e| classify_d3d_error("IDXGISwapChain::Present", e))?;
    Ok(true)
}

fn uncopied_rows(rect: Rect, submitted: u32) -> Option<Rect> {
    let skipped = submitted.saturating_sub(rect.y as u32);
    (skipped < rect.height).then(|| {
        Rect::new(
            rect.x,
            rect.y + skipped as i32,
            rect.width,
            rect.height - skipped,
        )
    })
}

#[derive(Default)]
struct CopyProgress {
    capture: Option<CaptureId>,
    submitted: u32,
    pending: bool,
    region: Option<Rect>,
}

struct InputState {
    overlay: OverlayId,
    clock: QpcClock,
    cursor: HCURSOR,
    capture_press: Cell<bool>,
    queue: RefCell<VecDeque<OverlayInput>>,
}

pub(crate) struct OverlayWindow {
    id: OverlayId,
    config: OverlayConfig,
    size: (u32, u32),
    hwnd: Option<HWND>,
    input: Box<InputState>,
    gpu: Option<OverlayGpu>,
    visible: bool,
    /// Performance-counter time at which the last present call returned.
    last_present_qpc: Option<i64>,
}

assert_not_impl!(OverlayWindow: Send);
assert_not_impl!(OverlayWindow: Sync);
assert_not_impl!(OverlayRenderer: Send);
assert_not_impl!(OverlayRenderer: Sync);

impl OverlayWindow {
    pub(crate) fn create(
        id: OverlayId,
        config: OverlayConfig,
        bounds: Rect,
        device: &D3d11Device,
        device_generation: u64,
    ) -> Result<Self, WinError> {
        if bounds.is_empty() {
            return Err(WinError::InvalidTexture("overlay bounds are empty"));
        }
        // SAFETY: `IDC_CROSS` names a system cursor, which needs no module handle.
        let cursor = unsafe { LoadCursorW(None, IDC_CROSS) }
            .map_err(|e| WinError::windows("LoadCursorW(IDC_CROSS)", e))?;
        let input = Box::new(InputState {
            overlay: id,
            clock: QpcClock::new()?,
            cursor,
            capture_press: Cell::new(false),
            queue: RefCell::new(VecDeque::with_capacity(8)),
        });

        let hwnd = match config.surface {
            OverlaySurface::Offscreen => None,
            OverlaySurface::WindowSwapChain | OverlaySurface::CompositionSwapChain => {
                Some(create_window(&config, bounds, &input)?)
            }
        };
        let mut window = Self {
            id,
            config,
            size: (bounds.width, bounds.height),
            hwnd,
            input,
            gpu: None,
            visible: false,
            last_present_qpc: None,
        };
        window.rebuild_gpu(device, device_generation)?;

        if let Some(hwnd) = window.hwnd {
            if config.exclude_from_capture {
                // On Windows 10 builds before 2004, WDA_EXCLUDEFROMCAPTURE returns
                // ERROR_INVALID_PARAMETER; the overlay stays cloaked until after freeze.
                let _ = exclude_window_from_capture(hwnd)?;
            }
            if config.reveal == OverlayReveal::Uncloak {
                set_cloaked(hwnd, true)?;
                // SAFETY: The cloak is set, so showing the window does not make it visible.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    if !IsWindowVisible(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                }
            }
        }
        Ok(window)
    }

    pub(crate) const fn id(&self) -> OverlayId {
        self.id
    }

    pub(crate) const fn size(&self) -> (u32, u32) {
        self.size
    }

    pub(crate) const fn hwnd(&self) -> Option<HWND> {
        self.hwnd
    }

    /// True when the GPU half exists and belongs to the given device instance.
    pub(crate) fn matches_device(&self, adapter: AdapterLuid, device_generation: u64) -> bool {
        self.gpu
            .as_ref()
            .is_some_and(|gpu| gpu.adapter == adapter && gpu.device_generation == device_generation)
    }

    pub(crate) const fn has_gpu(&self) -> bool {
        self.gpu.is_some()
    }

    /// Drops the swap chain or the offscreen target.
    pub(crate) fn release_gpu(&mut self) {
        self.gpu = None;
    }

    /// Creates the swap chain or the offscreen target on `device`, replacing what existed. After
    /// a failure the overlay has none, and the caller tries again later.
    pub(crate) fn rebuild_gpu(
        &mut self,
        device: &D3d11Device,
        device_generation: u64,
    ) -> Result<(), WinError> {
        // A window can have one flip-model swap chain, so the old one goes first.
        self.gpu = None;
        let target = match (self.config.surface, self.hwnd) {
            (OverlaySurface::Offscreen, _) | (_, None) => {
                let texture = device.create_render_target_texture(self.size.0, self.size.1)?;
                let view = create_render_target_view(device, &texture)?;
                Target::Offscreen { view }
            }
            (surface, Some(hwnd)) => Target::SwapChain(create_swap_chain_target(
                device,
                hwnd,
                self.size,
                surface == OverlaySurface::CompositionSwapChain,
            )?),
        };
        let draw_query = if self.config.measure_draw_completion {
            Some(Completion::new(device)?)
        } else {
            None
        };
        self.gpu = Some(OverlayGpu {
            adapter: device.adapter_luid(),
            device_generation,
            target,
            frozen_view: None,
            retry_stage: false,
            copy_query: Completion::new(device)?,
            copy: CopyProgress::default(),
            draw_query,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn force_query_fallback(&mut self) {
        let gpu = self.gpu.as_mut().unwrap();
        gpu.copy_query.fence = None;
        gpu.draw_query.as_mut().unwrap().fence = None;
    }

    pub(crate) fn completion_handles(&self) -> [Option<HANDLE>; 2] {
        let Some(gpu) = &self.gpu else {
            return [None, None];
        };
        [
            gpu.draw_query.as_ref().and_then(Completion::handle),
            gpu.copy_query.handle(),
        ]
    }

    /// Handle that signals when the swap chain can take the next frame.
    pub(crate) fn frame_latency_handle(&self) -> Option<HANDLE> {
        match &self.gpu.as_ref()?.target {
            Target::SwapChain(target) => Some(target.frame_latency),
            Target::Offscreen { .. } => None,
        }
    }

    /// True when the swap chain holds a frame and the message loop has not yet seen it leave.
    /// The loop then waits on the frame-latency handle, so it wakes when the swap chain is free.
    pub(crate) fn awaits_latency_signal(&self) -> bool {
        matches!(
            self.gpu.as_ref().map(|gpu| &gpu.target),
            Some(Target::SwapChain(target)) if !target.latency_token
        )
    }

    /// Records that the message loop consumed a signal of the frame-latency handle.
    pub(crate) fn grant_latency_token(&mut self) {
        if let Some(OverlayGpu {
            target: Target::SwapChain(target),
            ..
        }) = &mut self.gpu
        {
            target.latency_token = true;
        }
    }

    /// True when a present now does not block. A swap chain that still holds its last frame
    /// would make `Present` wait for the display, so the caller defers the frame instead.
    pub(crate) fn can_present_now(&mut self) -> bool {
        match self.gpu.as_mut().map(|gpu| &mut gpu.target) {
            Some(Target::SwapChain(target)) => {
                if !target.latency_token {
                    // SAFETY: The handle is valid while the swap chain exists, and a zero
                    // timeout only tests it.
                    let wait = unsafe { WaitForSingleObject(target.frame_latency, 0) };
                    target.latency_token = wait == WAIT_OBJECT_0;
                }
                target.latency_token
            }
            Some(Target::Offscreen { .. }) => true,
            None => false,
        }
    }

    /// Draws `scene` over the frozen texture and presents the frame.
    pub(crate) fn draw_and_present(
        &mut self,
        device: &D3d11Device,
        renderer: &OverlayRenderer,
        stage: bool,
        frozen: &ID3D11Texture2D,
        rotation: DisplayRotation,
        scene: &OverlayScene,
    ) -> Result<bool, WinError> {
        let size = self.size;
        let gpu = self
            .gpu
            .as_mut()
            .ok_or(WinError::Unsupported("overlay has no GPU target"))?;
        if gpu
            .frozen_view
            .as_ref()
            .is_none_or(|(texture, _)| texture.as_raw() != frozen.as_raw())
        {
            let mut view = None;
            // SAFETY: The frozen texture was created with shader-resource binding on the
            // device that draws it.
            unsafe {
                device
                    .raw_device()
                    .CreateShaderResourceView(frozen, None, Some(&mut view))
            }
            .map_err(|e| classify_d3d_error("CreateShaderResourceView(frozen)", e))?;
            let view = view.ok_or(WinError::Unsupported(
                "CreateShaderResourceView returned none",
            ))?;
            gpu.retry_stage = false;
            gpu.frozen_view = Some((frozen.clone(), view));
        }
        let (_, frozen_view) = gpu.frozen_view.as_ref().expect("set above");

        match &mut gpu.target {
            Target::SwapChain(target) => {
                if !submit_frame(
                    &mut gpu.retry_stage,
                    stage,
                    || {
                        renderer.draw(
                            device,
                            &target.back_buffer,
                            frozen_view,
                            size,
                            rotation,
                            scene,
                        )?;
                        if let Some(query) = &mut gpu.draw_query {
                            query.arm(device, stage)?;
                        }
                        Ok(())
                    },
                    || unsafe {
                        if stage {
                            target.swap_chain.Present(0, DXGI_PRESENT_DO_NOT_WAIT)
                        } else {
                            target.swap_chain.Present(1, DXGI_PRESENT(0))
                        }
                    },
                )? {
                    return Ok(false);
                }
                target.latency_token = false;
                self.last_present_qpc = Some(self.input.clock.now());
                if let Some(composition) = &target.composition {
                    // SAFETY: The composition device belongs to this thread.
                    unsafe { composition.device.Commit() }
                        .map_err(|e| classify_d3d_error("IDCompositionDevice::Commit", e))?;
                }
            }
            Target::Offscreen { view } => {
                renderer.draw(device, view, frozen_view, size, rotation, scene)?;
                if let Some(query) = &mut gpu.draw_query {
                    query.arm(device, stage)?;
                }
                device.flush();
            }
        }
        Ok(true)
    }

    pub(crate) fn release_capture(&mut self) {
        self.input.queue.borrow_mut().clear();
        if let Some(gpu) = &mut self.gpu {
            gpu.retry_stage = false;
            gpu.copy = CopyProgress::default();
            gpu.copy_query.marker.set(Marker::Idle);
            if let Some(draw) = &gpu.draw_query {
                draw.marker.set(Marker::Idle);
            }
        }
    }

    /// At most one strip can precede the next redraw on this display. A release
    /// replaces all unsent strips with one copy of the requested rectangle.
    pub(crate) fn advance_copy(
        &mut self,
        id: CaptureId,
        device: &D3d11Device,
        source: &ID3D11Texture2D,
        staging: &ID3D11Texture2D,
        rotation: DisplayRotation,
        region: Option<Rect>,
    ) -> Result<bool, WinError> {
        let gpu = self
            .gpu
            .as_mut()
            .ok_or(WinError::OverlayNotReady(self.id.raw()))?;
        let copy = &mut gpu.copy;
        if copy.capture != Some(id) {
            *copy = CopyProgress {
                capture: Some(id),
                ..Default::default()
            };
        }
        if copy.pending && gpu.copy_query.done(device)? {
            copy.pending = false;
        }
        let (sw, sh) = rotation.unrotated_dimensions(self.size.0, self.size.1);
        let scanout_region = match region {
            Some(rect) => Some(
                rotation
                    .to_scanout_rect(rect, self.size)
                    .ok_or(WinError::InvalidTexture("selection outside display"))?,
            ),
            None => None,
        };
        if let Some(selected) = copy.region {
            if scanout_region != Some(selected) {
                return Err(WinError::InvalidTexture("selection changed after release"));
            }
            return Ok(!copy.pending);
        }
        if !copy.pending && copy.submitted == sh {
            return Ok(true);
        }
        let area = if let Some(rect) = scanout_region {
            let Some(area) = uncopied_rows(rect, copy.submitted) else {
                copy.region = scanout_region;
                return Ok(!copy.pending);
            };
            area
        } else {
            if copy.pending {
                return Ok(false);
            }
            const STRIP_BYTES: u32 = 1 << 20;
            let rows = (STRIP_BYTES / (sw * 4)).max(1).min(sh - copy.submitted);
            Rect::new(0, copy.submitted as i32, sw, rows)
        };
        device.queue_region(source, staging, area)?;
        if scanout_region.is_some() {
            copy.region = scanout_region;
        } else {
            copy.submitted += area.height;
        }
        gpu.copy_query.arm(device, true)?;
        device.flush();
        copy.pending = true;
        Ok(false)
    }

    /// True once the GPU has finished the last draw. Needs `measure_draw_completion`.
    pub(crate) fn draw_completed(&self, device: &D3d11Device) -> Result<bool, WinError> {
        let query = self
            .gpu
            .as_ref()
            .and_then(|gpu| gpu.draw_query.as_ref())
            .ok_or(WinError::Unsupported(
                "overlay was created without measure_draw_completion",
            ))?;
        query.done(device)
    }

    pub(crate) fn display_timing(&self) -> Option<OverlayDisplayTiming> {
        let Target::SwapChain(target) = &self.gpu.as_ref()?.target else {
            return None;
        };
        match &target.composition {
            Some(composition) => {
                // SAFETY: The composition device belongs to this thread.
                let stats = unsafe { composition.device.GetFrameStatistics() }.ok()?;
                Some(OverlayDisplayTiming::Composition {
                    current_qpc: stats.currentTime,
                    next_frame_qpc: stats.nextEstimatedFrameTime,
                })
            }
            None => {
                let mut stats = DXGI_FRAME_STATISTICS::default();
                // SAFETY: `stats` is a valid out-pointer.
                unsafe { target.swap_chain.GetFrameStatistics(&mut stats) }.ok()?;
                Some(OverlayDisplayTiming::SwapChain {
                    present_count: stats.PresentCount,
                    sync_qpc: stats.SyncQPCTime,
                })
            }
        }
    }

    pub(crate) const fn last_present_qpc(&self) -> Option<i64> {
        self.last_present_qpc
    }

    /// Number of presents the swap chain has taken, or zero for an overlay without one.
    pub(crate) fn present_count(&self) -> u32 {
        match self.gpu.as_ref().map(|gpu| &gpu.target) {
            // SAFETY: The swap chain belongs to this thread.
            Some(Target::SwapChain(target)) => {
                unsafe { target.swap_chain.GetLastPresentCount() }.unwrap_or(0)
            }
            _ => 0,
        }
    }

    pub(crate) fn reveal(&mut self) -> Result<(), WinError> {
        let Some(hwnd) = self.hwnd else {
            return Ok(());
        };
        if self.visible {
            return Ok(());
        }
        match self.config.reveal {
            OverlayReveal::Uncloak => {
                set_cloaked(hwnd, false)?;
            }
            OverlayReveal::ShowWindow => {
                // SAFETY: Shows a window of this thread without activating it, so the
                // foreground application keeps the keyboard focus.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    if !IsWindowVisible(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    }
                }
            }
        }
        self.visible = true;
        Ok(())
    }

    pub(crate) fn emergency_hide(&mut self) {
        if let Some(hwnd) = self.hwnd {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        self.visible = false;
        self.input.capture_press.set(false);
        self.input.queue.borrow_mut().clear();
    }

    pub(crate) fn conceal(&mut self) -> Result<(), WinError> {
        self.input.capture_press.set(false);
        self.input.queue.borrow_mut().clear();
        let Some(hwnd) = self.hwnd else {
            return Ok(());
        };
        match self.config.reveal {
            OverlayReveal::Uncloak => {
                if let Err(err) = set_cloaked(hwnd, true) {
                    // A failing compositor must not leave the user behind the overlay.
                    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
                    self.visible = false;
                    return Err(err);
                }
            }
            OverlayReveal::ShowWindow => {
                // SAFETY: Hides a window of this thread.
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
        }
        self.visible = false;
        Ok(())
    }

    pub(crate) fn enable_selection(&self) {
        self.input.capture_press.set(true);
    }

    pub(crate) fn input_time(&self) -> Option<i64> {
        self.input.queue.borrow().front().map(|event| event.qpc)
    }

    pub(crate) fn pop_input(&self) -> Option<OverlayInput> {
        self.input.queue.borrow_mut().pop_front()
    }

    #[cfg(test)]
    pub(crate) fn read_offscreen(
        &self,
        device: &D3d11Device,
    ) -> Result<screenz_core::Bgra8Image, WinError> {
        match self.gpu.as_ref().map(|gpu| &gpu.target) {
            Some(Target::Offscreen { view }) => {
                // SAFETY: The view is live, and its resource is the texture it was made for.
                let texture: ID3D11Texture2D = unsafe { view.GetResource() }
                    .and_then(|resource| resource.cast())
                    .map_err(|e| classify_d3d_error("GetResource(offscreen overlay)", e))?;
                device.read_full_texture(&texture)
            }
            _ => Err(WinError::Unsupported("overlay has no offscreen target")),
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        // The swap chain refers to the window, so it goes first.
        self.gpu = None;
        if let Some(hwnd) = self.hwnd.take() {
            // SAFETY: The window belongs to this thread. Its procedure loses the pointer to
            // the input state before that state is freed.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn create_window(
    config: &OverlayConfig,
    bounds: Rect,
    input: &InputState,
) -> Result<HWND, WinError> {
    let hinstance = current_hinstance()?;
    REGISTER_CLASS.call_once(|| {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: hinstance,
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        // SAFETY: `class` is fully initialized with a static class name and a valid procedure.
        let _ = unsafe { RegisterClassW(&class) };
    });

    // Topmost so the frozen image covers everything, a tool window so it stays out of the
    // taskbar, and never activated so the application under it keeps the focus.
    let mut ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    if config.surface == OverlaySurface::CompositionSwapChain {
        ex_style |= WS_EX_NOREDIRECTIONBITMAP;
    }
    // SAFETY: The class is registered and the window has no parent.
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            CLASS_NAME,
            w!("Screenz"),
            WS_POPUP,
            bounds.x,
            bounds.y,
            bounds.width as i32,
            bounds.height as i32,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| WinError::windows("CreateWindowExW(overlay)", e))?;
    // SAFETY: `input` is heap-allocated and owned by the `OverlayWindow`, which clears this
    // pointer before it frees the state. The procedure reads it through a shared reference.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, core::ptr::from_ref(input) as isize);
    }
    Ok(hwnd)
}

fn create_render_target_view(
    device: &D3d11Device,
    texture: &ID3D11Texture2D,
) -> Result<ID3D11RenderTargetView, WinError> {
    let mut view = None;
    // SAFETY: `texture` is a back buffer or a texture with render-target binding.
    unsafe {
        device
            .raw_device()
            .CreateRenderTargetView(texture, None, Some(&mut view))
    }
    .map_err(|e| classify_d3d_error("CreateRenderTargetView", e))?;
    view.ok_or(WinError::Unsupported(
        "CreateRenderTargetView returned none",
    ))
}

fn create_swap_chain_target(
    device: &D3d11Device,
    hwnd: HWND,
    size: (u32, u32),
    composition: bool,
) -> Result<SwapChainTarget, WinError> {
    let dxgi_device = device.dxgi_device()?;
    // SAFETY: The DXGI device is valid, and its adapter and factory are queried through it.
    let factory: IDXGIFactory2 = unsafe {
        dxgi_device
            .GetAdapter()
            .map_err(|e| classify_d3d_error("IDXGIDevice::GetAdapter", e))?
            .GetParent()
            .map_err(|e| classify_d3d_error("IDXGIAdapter::GetParent", e))?
    };
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: size.0,
        Height: size.1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: if composition {
            DXGI_ALPHA_MODE_PREMULTIPLIED
        } else {
            DXGI_ALPHA_MODE_IGNORE
        },
        // The waitable object tells when a present will not block.
        Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
    };
    // SAFETY: The device, the window and the descriptor are valid for the call.
    let swap_chain: IDXGISwapChain1 = unsafe {
        if composition {
            factory.CreateSwapChainForComposition(device.raw_device(), &desc, None)
        } else {
            factory.CreateSwapChainForHwnd(device.raw_device(), hwnd, &desc, None, None)
        }
    }
    .map_err(|e| classify_d3d_error("CreateSwapChain(overlay)", e))?;
    let swap_chain: IDXGISwapChain2 = swap_chain
        .cast()
        .map_err(|e| WinError::windows("cast<IDXGISwapChain2>", e))?;
    // SAFETY: One queued frame is the lowest latency a flip-model swap chain offers.
    unsafe { swap_chain.SetMaximumFrameLatency(1) }
        .map_err(|e| classify_d3d_error("SetMaximumFrameLatency", e))?;
    // SAFETY: The returned handle is owned by the `SwapChainTarget` built below.
    let frame_latency = unsafe { swap_chain.GetFrameLatencyWaitableObject() };

    // With a flip-model swap chain in D3D11, buffer 0 always is the buffer to draw next, so one
    // view serves every frame.
    // SAFETY: Buffer 0 exists on every swap chain.
    let back_buffer: Result<ID3D11Texture2D, _> = unsafe { swap_chain.GetBuffer(0) };
    let back_buffer = back_buffer
        .map_err(|e| classify_d3d_error("IDXGISwapChain::GetBuffer", e))
        .and_then(|buffer| create_render_target_view(device, &buffer));

    let composition = if composition {
        // SAFETY: The composition objects are created for and attached to a window of this
        // thread and the swap chain created above.
        let built = unsafe {
            DCompositionCreateDevice::<_, IDCompositionDevice>(&dxgi_device).and_then(|dcomp| {
                let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
                let visual = dcomp.CreateVisual()?;
                visual.SetContent(&swap_chain)?;
                target.SetRoot(&visual)?;
                dcomp.Commit()?;
                Ok(Composition {
                    device: dcomp,
                    _target: target,
                    _visual: visual,
                })
            })
        };
        Some(built.map_err(|e| classify_d3d_error("DirectComposition(overlay)", e)))
    } else {
        None
    };

    // The target owns the handle from here on, so the error paths below close it.
    let mut target = SwapChainTarget {
        swap_chain,
        frame_latency,
        latency_token: false,
        back_buffer: match back_buffer {
            Ok(view) => view,
            Err(err) => {
                // SAFETY: The handle was returned above and is not owned by anything yet.
                let _ = unsafe { CloseHandle(frame_latency) };
                return Err(err);
            }
        },
        composition: None,
    };
    target.composition = composition.transpose()?;
    Ok(target)
}

fn set_cloaked(hwnd: HWND, cloaked: bool) -> Result<(), WinError> {
    let value = BOOL::from(cloaked);
    // SAFETY: `DWMWA_CLOAK` takes a 4-byte `BOOL`, which `value` is.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const value).cast::<c_void>(),
            core::mem::size_of::<BOOL>() as u32,
        )
    }
    .map_err(|e| WinError::windows("DwmSetWindowAttribute(DWMWA_CLOAK)", e))
}

fn pointer_position(lparam: LPARAM) -> (i32, i32) {
    // The low and high words are signed client coordinates.
    (
        i32::from((lparam.0 & 0xFFFF) as u16 as i16),
        i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16),
    )
}

fn enqueue_input(queue: &mut VecDeque<OverlayInput>, event: OverlayInput) {
    if event.kind == OverlayInputKind::PointerMove
        && let Some(previous) = queue.back_mut()
        && previous.kind == OverlayInputKind::PointerMove
    {
        *previous = event;
    } else {
        queue.push_back(event);
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLOSE {
        // Only the engine destroys the window. The default handling would destroy it under a
        // swap chain that the engine still uses.
        return LRESULT(0);
    }
    // SAFETY: The user data is zero or points to the `InputState` that the `OverlayWindow`
    // owns until it clears this pointer.
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const InputState).as_ref() };
    if let Some(state) = state {
        let kind = match msg {
            WM_SETCURSOR => {
                // SAFETY: The cursor handle is a system cursor.
                unsafe { SetCursor(Some(state.cursor)) };
                return LRESULT(1);
            }
            WM_MOUSEMOVE => Some(OverlayInputKind::PointerMove),
            WM_LBUTTONDOWN => {
                // Take capture before the pump dispatches the next pointer message.
                if state.capture_press.get() {
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                Some(OverlayInputKind::PrimaryDown)
            }
            WM_LBUTTONUP => Some(OverlayInputKind::PrimaryUp),
            WM_RBUTTONDOWN | WM_CANCELMODE | WM_CAPTURECHANGED => Some(OverlayInputKind::Cancel),
            _ => None,
        };
        if let Some(kind) = kind {
            if let Ok(mut queue) = state.queue.try_borrow_mut() {
                enqueue_input(
                    &mut queue,
                    OverlayInput {
                        overlay: state.overlay,
                        kind,
                        position: pointer_position(lparam),
                        qpc: state.clock.now(),
                    },
                );
            }
            return LRESULT(0);
        }
    }
    // SAFETY: Unhandled messages go to the default procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::{
        OverlayId, OverlayInput, OverlayInputKind, VecDeque, enqueue_input, pointer_position,
    };

    #[test]
    fn busy_retries_share_one_draw_and_one_armed_fence() {
        let (mut draws, mut fences, mut retry) = (0u32, 0u32, false);
        for n in 0..=100 {
            let accepted = super::submit_frame(
                &mut retry,
                true,
                || {
                    draws += 1;
                    fences += 1;
                    Ok(())
                },
                || {
                    if n == 100 {
                        windows::Win32::Foundation::S_OK
                    } else {
                        super::DXGI_ERROR_WAS_STILL_DRAWING
                    }
                },
            )
            .unwrap();
            assert_eq!(accepted, n == 100);
            assert_eq!((draws, fences), (1, 1));
        }
        assert!(!retry);
    }

    #[test]
    fn only_busy_stage_presents_retry() {
        use super::{DXGI_ERROR_WAS_STILL_DRAWING, present_accepted};
        use windows::Win32::Foundation::{E_FAIL, S_OK};
        assert!(!present_accepted(true, DXGI_ERROR_WAS_STILL_DRAWING).unwrap());
        assert!(present_accepted(true, S_OK).unwrap());
        assert!(present_accepted(false, DXGI_ERROR_WAS_STILL_DRAWING).is_err());
        assert!(present_accepted(true, E_FAIL).is_err());
    }

    #[test]
    fn selection_skips_submitted_rows_even_in_the_pending_strip() {
        use super::{Rect, uncopied_rows};
        let rect = Rect::new(3, 10, 30, 25);
        assert_eq!(uncopied_rows(rect, 10), Some(rect));
        assert_eq!(uncopied_rows(rect, 19), Some(Rect::new(3, 19, 30, 16)));
        assert_eq!(uncopied_rows(rect, 35), None);
        assert_eq!(uncopied_rows(rect, 40), None);
    }

    #[test]
    fn moves_coalesce_without_crossing_buttons_or_cancel() {
        use OverlayInputKind::*;
        let mut inputs = VecDeque::new();
        for (index, kind) in [
            PointerMove,
            PrimaryDown,
            PointerMove,
            PointerMove,
            PrimaryUp,
            PointerMove,
            Cancel,
        ]
        .into_iter()
        .enumerate()
        {
            enqueue_input(
                &mut inputs,
                OverlayInput {
                    overlay: OverlayId(1),
                    kind,
                    position: (index as i32, 0),
                    qpc: index as i64,
                },
            );
        }
        assert_eq!(
            inputs.iter().map(|e| e.qpc).collect::<Vec<_>>(),
            [0, 1, 3, 4, 5, 6]
        );
        assert_eq!(inputs[2].position, (3, 0));
    }

    use windows::Win32::Foundation::LPARAM;

    #[test]
    fn pointer_position_decodes_signed_client_coordinates() {
        assert_eq!(pointer_position(LPARAM(0x0010_0020)), (0x20, 0x10));
        // A pointer left of and above the window has negative coordinates.
        assert_eq!(pointer_position(LPARAM(0xFFFE_FFFF)), (-1, -2));
    }

    #[test]
    fn gpu_overlay_shader_and_readback_match_all_display_rotations() {
        use super::{
            CaptureId, D3d11Device, DisplayRotation, OverlayConfig, OverlayId, OverlayRenderer,
            OverlayScene, OverlaySurface, OverlayWindow, Rect,
        };
        use screenz_core::Bgra8Image;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
        };

        let monitors = crate::monitor::enumerate_monitors().expect("enumerate monitors");
        let dev = D3d11Device::for_adapter_luid(monitors[0].adapter_luid).expect("D3D11 device");
        let renderer = OverlayRenderer::new(&dev).expect("overlay renderer");

        for (rot, desktop_size, sub) in [
            (
                DisplayRotation::Identity,
                (16u32, 10u32),
                Rect::new(3, 2, 7, 5),
            ),
            (
                DisplayRotation::Rotate90,
                (10u32, 16u32),
                Rect::new(2, 3, 5, 7),
            ),
            (
                DisplayRotation::Rotate180,
                (16u32, 10u32),
                Rect::new(4, 1, 6, 5),
            ),
            (
                DisplayRotation::Rotate270,
                (10u32, 16u32),
                Rect::new(1, 4, 6, 8),
            ),
        ] {
            let (dw, dh) = desktop_size;
            let (sw, sh) = rot.unrotated_dimensions(dw, dh);
            let mut upright = Bgra8Image::new_zeroed(dw, dh).unwrap();
            for dy in 0..dh {
                for dx in 0..dw {
                    let off = (dy * dw + dx) as usize * 4;
                    upright.pixels_mut()[off..off + 4].copy_from_slice(&[
                        (dx * 15) as u8,
                        (dy * 15) as u8,
                        ((dx + dy) * 7) as u8,
                        255,
                    ]);
                }
            }
            let mut scanout = Bgra8Image::new_zeroed(sw, sh).unwrap();
            for dy in 0..dh {
                for dx in 0..dw {
                    let (sx, sy) = match rot {
                        DisplayRotation::Identity | DisplayRotation::Unspecified => (dx, dy),
                        DisplayRotation::Rotate90 => (dy, dw - 1 - dx),
                        DisplayRotation::Rotate180 => (dw - 1 - dx, dh - 1 - dy),
                        DisplayRotation::Rotate270 => (dh - 1 - dy, dx),
                    };
                    let src = (dy * dw + dx) as usize * 4;
                    let dst = (sy * sw + sx) as usize * 4;
                    scanout.pixels_mut()[dst..dst + 4]
                        .copy_from_slice(&upright.pixels()[src..src + 4]);
                }
            }

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: sw,
                Height: sh,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: scanout.pixels().as_ptr().cast(),
                SysMemPitch: sw * 4,
                SysMemSlicePitch: 0,
            };
            let mut frozen = None;
            unsafe {
                dev.raw_device()
                    .CreateTexture2D(&tex_desc, Some(&init), Some(&mut frozen))
                    .expect("create frozen tex");
            }
            let frozen = frozen.unwrap();

            let cfg = OverlayConfig {
                surface: OverlaySurface::Offscreen,
                ..Default::default()
            };
            let mut overlay =
                OverlayWindow::create(OverlayId(1), cfg, Rect::new(0, 0, dw, dh), &dev, 1)
                    .expect("create offscreen overlay");
            let scene = OverlayScene {
                dim_factor: 1.0,
                selection: None,
                selection_border_width: 0.0,
                marker: None,
            };
            assert!(
                overlay
                    .draw_and_present(&dev, &renderer, false, &frozen, rot, &scene)
                    .expect("draw offscreen")
            );
            let rendered = overlay.read_offscreen(&dev).expect("read offscreen");
            assert_eq!(
                rendered.pixels(),
                upright.pixels(),
                "GPU overlay shader rotation mismatch for {rot:?}"
            );

            // Also test advance_copy + map_rotated_region end-to-end on the GPU.
            let staging = dev.create_staging_texture(sw, sh).expect("staging");
            loop {
                if overlay
                    .advance_copy(CaptureId(1), &dev, &frozen, &staging, rot, Some(sub))
                    .expect("advance_copy")
                {
                    break;
                }
                std::thread::yield_now();
            }
            let scan_sub = rot.to_scanout_rect(sub, desktop_size).unwrap();
            let pixels = loop {
                if let Some(p) = dev
                    .map_rotated_region(&staging, scan_sub, sub, rot)
                    .expect("map_rotated_region")
                {
                    break p.to_image().expect("to_image");
                }
                std::thread::yield_now();
            };
            assert_eq!(
                pixels.pixels(),
                upright.crop(sub).unwrap().pixels(),
                "GPU selection readback mismatch for {rot:?}"
            );
        }
    }
}
