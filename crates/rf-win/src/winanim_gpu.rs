//! Native D3D11 + DirectComposition + HLSL GPU Window Animations Renderer (`rf-win`).
//!
//! Zero DLL injection, 0% idle GPU/CPU:
//! - Uses a dedicated background presenter thread that sits parked on a channel until an `AnimJob`
//!   arrives.
//! - Creates a transparent, click-through, topmost DirectComposition swapchain window
//!   (`WS_EX_NOREDIRECTIONBITMAP | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`)
//!   on demand, runs real full-resolution HLSL shaders (`winanim.hlsl`) VSync-locked to `DwmFlush()`
//!   at native display refresh rate (60–280Hz), and destroys the presenter window & swapchain the
//!   moment the animation completes so idle VRAM/GPU returns to zero.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use rf_core::tiling::TileRect;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, D3D_SRV_DIMENSION_TEXTURE2D, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2,
    IDXGISwapChain1,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_TOPMOST, IsIconic,
    IsWindow, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SendMessageTimeoutW, SetWindowPos, ShowWindow, TranslateMessage, WM_NULL, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Interface, PCSTR, w};

use crate::winanim::{AnimKind, MinimizeStyle, OpenCloseStyle, WorkspaceStyle};

pub(crate) const SHADER_SRC: &str = include_str!("winanim.hlsl");

/// Full-resolution BGRA8888 bitmap ready for zero-copy upload to `ID3D11Texture2D`.
#[derive(Clone)]
pub struct BgraSurface {
    pub width: u32,
    pub height: u32,
    /// Straight BGRA bytes (`width * height * 4`, top-down, alpha = 255).
    pub bgra: Vec<u8>,
}

/// One GPU animation job executed directly on the D3D11 DirectComposition presenter thread.
pub struct AnimJob {
    pub kind: AnimKind,
    pub restore_hwnd: isize,
    pub monitor_rect: TileRect,
    pub window_rect: TileRect,
    pub dock_target: (i32, i32),
    pub neck_width: f32,
    pub dock_edge: u32,
    pub duration_ms: u32,
    pub minimize_style: MinimizeStyle,
    pub open_close_style: OpenCloseStyle,
    pub workspace_style: WorkspaceStyle,
    pub surface: BgraSurface,
    pub on_almost_done: Option<Box<dyn FnOnce() + Send>>,
}

enum Cmd {
    WarmUp,
    Play(AnimJob),
    Shutdown,
}

static TX: OnceLock<Sender<Cmd>> = OnceLock::new();

fn worker_tx() -> &'static Sender<Cmd> {
    TX.get_or_init(|| {
        let (tx, rx) = unbounded::<Cmd>();
        let _ = std::thread::Builder::new().name("rf-winanim-gpu".into()).spawn(move || run_worker(rx));
        tx
    })
}

/// Pre-warms D3D11 + DirectComposition + HLSL shaders on the worker thread at shell startup so
/// the very first window animation has zero compile stutter (0% idle GPU afterwards).
pub fn warm_up() {
    let _ = worker_tx().send(Cmd::WarmUp);
}

pub fn submit(job: AnimJob) {
    let _ = worker_tx().send(Cmd::Play(job));
}

pub fn shutdown_worker() {
    if let Some(tx) = TX.get() {
        let _ = tx.send(Cmd::Shutdown);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct QuadConstants {
    output_size: [f32; 2],
    rect_origin: [f32; 2],
    rect_size: [f32; 2],
    opacity: f32,
    corner_radius: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GenieConstants {
    output_size: [f32; 2],
    source_size: [f32; 2],
    source_origin: [f32; 2],
    dock_pos: [f32; 2],
    neck_width: f32,
    morph_time: f32,
    opacity: f32,
    spread: f32,
    edge: u32,
    steps: u32,
    pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ParticleConstants {
    output_size: [f32; 2],
    source_size: [f32; 2],
    source_origin: [f32; 2],
    progress: f32,
    block_size: u32,
    mode: u32,
    pad: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FxConstants {
    output_size: [f32; 2],
    source_size: [f32; 2],
    source_origin: [f32; 2],
    progress: f32,
    style: u32,
}

pub(crate) fn compile_shader(entry: &str, target: &str) -> windows::core::Result<ID3DBlob> {
    let entry_c = std::ffi::CString::new(entry).unwrap();
    let target_c = std::ffi::CString::new(target).unwrap();
    let mut blob = None;
    let mut err = None;
    let res = unsafe {
        D3DCompile(
            SHADER_SRC.as_ptr() as *const c_void,
            SHADER_SRC.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry_c.as_ptr() as *const u8),
            PCSTR(target_c.as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut blob,
            Some(&mut err),
        )
    };
    if let Err(e) = res {
        if let Some(eb) = err {
            let msg = unsafe {
                let ptr = eb.GetBufferPointer() as *const u8;
                let len = eb.GetBufferSize();
                String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
            };
            log::error!("winanim HLSL compile error ({entry}/{target}): {msg}");
        }
        return Err(e);
    }
    Ok(blob.unwrap())
}

struct GpuPipelines {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    dcomp: IDCompositionDevice,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    vs_quad: ID3D11VertexShader,
    ps_quad: ID3D11PixelShader,
    vs_genie: ID3D11VertexShader,
    ps_genie: ID3D11PixelShader,
    vs_particle: ID3D11VertexShader,
    ps_particle: ID3D11PixelShader,
    vs_fx: ID3D11VertexShader,
    ps_fx: ID3D11PixelShader,
    cb_quad: ID3D11Buffer,
    cb_genie: ID3D11Buffer,
    cb_particle: ID3D11Buffer,
    cb_fx: ID3D11Buffer,
}

impl GpuPipelines {
    fn create() -> windows::core::Result<Self> {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut ctx = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HINSTANCE::default().into(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
        }
        let device = device.unwrap();
        let ctx = ctx.unwrap();
        let dxgi_dev: IDXGIDevice = device.cast()?;
        let factory: IDXGIFactory2 = unsafe { CreateDXGIFactory1()? };
        let dcomp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_dev)? };

        let mk_vs = |name: &str| -> windows::core::Result<ID3D11VertexShader> {
            let b = compile_shader(name, "vs_4_0")?;
            let bytes = unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) };
            let mut vs = None;
            unsafe { device.CreateVertexShader(bytes, None, Some(&mut vs))? };
            Ok(vs.unwrap())
        };
        let mk_ps = |name: &str| -> windows::core::Result<ID3D11PixelShader> {
            let b = compile_shader(name, "ps_4_0")?;
            let bytes = unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) };
            let mut ps = None;
            unsafe { device.CreatePixelShader(bytes, None, Some(&mut ps))? };
            Ok(ps.unwrap())
        };
        let mk_cb = |bytes: usize| -> windows::core::Result<ID3D11Buffer> {
            let aligned = ((bytes + 15) / 16) * 16;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: aligned as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut buf = None;
            unsafe { device.CreateBuffer(&desc, None, Some(&mut buf))? };
            Ok(buf.unwrap())
        };

        let samp_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        unsafe { device.CreateSamplerState(&samp_desc, Some(&mut sampler))? };

        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE, // Premultiplied alpha
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend = None;
        unsafe { device.CreateBlendState(&blend_desc, Some(&mut blend))? };

        let rast_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            ..Default::default()
        };
        let mut raster = None;
        unsafe { device.CreateRasterizerState(&rast_desc, Some(&mut raster))? };

        Ok(Self {
            vs_quad: mk_vs("VSQuad")?,
            ps_quad: mk_ps("PSQuad")?,
            vs_genie: mk_vs("VSGenie")?,
            ps_genie: mk_ps("PSGenie")?,
            vs_particle: mk_vs("VSParticle")?,
            ps_particle: mk_ps("PSParticle")?,
            vs_fx: mk_vs("VSFx")?,
            ps_fx: mk_ps("PSFx")?,
            cb_quad: mk_cb(std::mem::size_of::<QuadConstants>())?,
            cb_genie: mk_cb(std::mem::size_of::<GenieConstants>())?,
            cb_particle: mk_cb(std::mem::size_of::<ParticleConstants>())?,
            cb_fx: mk_cb(std::mem::size_of::<FxConstants>())?,
            sampler: sampler.unwrap(),
            blend: blend.unwrap(),
            raster: raster.unwrap(),
            device,
            ctx,
            factory,
            dcomp,
        })
    }

    fn upload_surface(&self, s: &BgraSurface) -> windows::core::Result<ID3D11ShaderResourceView> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: s.width.max(1),
            Height: s.height.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: s.bgra.as_ptr() as *const c_void,
            SysMemPitch: s.width * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe { self.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex))? };
        let tex = tex.unwrap();
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
            },
        };
        let mut srv = None;
        unsafe { self.device.CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))? };
        Ok(srv.unwrap())
    }

    fn write_cb<T: Copy>(&self, buf: &ID3D11Buffer, val: &T) {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe { self.ctx.Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)) }.is_ok() {
            unsafe {
                std::ptr::copy_nonoverlapping(val as *const T as *const u8, mapped.pData as *mut u8, std::mem::size_of::<T>());
                self.ctx.Unmap(buf, 0);
            }
        }
    }
}

unsafe extern "system" fn overlay_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn ensure_class() -> HINSTANCE {
    static CLASS_INIT: OnceLock<isize> = OnceLock::new();
    let hinst = *CLASS_INIT.get_or_init(|| unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: hinst,
            lpszClassName: w!("RustyFilesWinAnimOverlay"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        hinst.0 as isize
    });
    HINSTANCE(hinst as *mut c_void)
}

struct Presenter {
    hwnd: HWND,
    swapchain: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    width: u32,
    height: u32,
}

impl Presenter {
    fn create(gpu: &GpuPipelines, mon: TileRect) -> windows::core::Result<Self> {
        let w = mon.width().max(64) as u32;
        let h = mon.height().max(64) as u32;
        let hinst = ensure_class();
        let ex = WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_TRANSPARENT
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE
            | WS_EX_TOPMOST;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                w!("RustyFilesWinAnimOverlay"),
                w!(""),
                WS_POPUP,
                mon.left,
                mon.top,
                w as i32,
                h as i32,
                None,
                None,
                Some(hinst),
                None,
            )?
        };
        crate::switcher::mark_shell_window(hwnd.0 as isize);

        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swapchain = unsafe { gpu.factory.CreateSwapChainForComposition(&gpu.device, &sc_desc, None)? };
        let backbuf: ID3D11Texture2D = unsafe { swapchain.GetBuffer(0)? };
        let mut rtv = None;
        unsafe { gpu.device.CreateRenderTargetView(&backbuf, None, Some(&mut rtv))? };
        let rtv = rtv.unwrap();

        let target = unsafe { gpu.dcomp.CreateTargetForHwnd(hwnd, true)? };
        let visual = unsafe { gpu.dcomp.CreateVisual()? };
        unsafe {
            visual.SetContent(&swapchain)?;
            target.SetRoot(&visual)?;
            // Stay hidden until Frame 0 is rendered & committed so there is zero blank flash.
        }

        Ok(Self { hwnd, swapchain, rtv, _target: target, _visual: visual, width: w, height: h })
    }

    fn show_topmost(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn pump_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let i = 1.0 - t.clamp(0.0, 1.0);
    1.0 - i * i * i
}

fn play_job(gpu: &GpuPipelines, mut job: AnimJob, rx: &Receiver<Cmd>) -> Option<Cmd> {
    let Ok(srv) = gpu.upload_surface(&job.surface) else {
        if let Some(cb) = job.on_almost_done.take() {
            cb();
        }
        return None;
    };
    let Ok(presenter) = Presenter::create(gpu, job.monitor_rect) else {
        if let Some(cb) = job.on_almost_done.take() {
            cb();
        }
        return None;
    };

    let out_w = presenter.width as f32;
    let out_h = presenter.height as f32;
    let wx = (job.window_rect.left - job.monitor_rect.left) as f32;
    let wy = (job.window_rect.top - job.monitor_rect.top) as f32;
    let ww = (job.window_rect.width().max(32)) as f32;
    let wh = (job.window_rect.height().max(32)) as f32;
    let dx = (job.dock_target.0 - job.monitor_rect.left) as f32;
    let dy = (job.dock_target.1 - job.monitor_rect.top) as f32;
    let neck_w = job.neck_width.clamp(22.0, 64.0);

    let vp = D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: out_w, Height: out_h, MinDepth: 0.0, MaxDepth: 1.0 };
    let dur = Duration::from_millis(job.duration_ms.clamp(90, 900) as u64);
    let mut started: Option<Instant> = None;
    let clear = [0.0f32, 0.0, 0.0, 0.0];
    let mut shown = false;

    loop {
        pump_messages();
        if let Ok(next_cmd) = rx.try_recv() {
            if let Some(cb) = job.on_almost_done.take() {
                cb();
            }
            return Some(next_cmd);
        }
        let elapsed = started.map_or(Duration::ZERO, |s| s.elapsed());
        let t = (elapsed.as_secs_f32() / dur.as_secs_f32()).clamp(0.0, 1.0);

        unsafe {
            gpu.ctx.OMSetRenderTargets(Some(&[Some(presenter.rtv.clone())]), None);
            gpu.ctx.ClearRenderTargetView(&presenter.rtv, &clear);
            gpu.ctx.RSSetViewports(Some(&[vp]));
            gpu.ctx.RSSetState(&gpu.raster);
            gpu.ctx.OMSetBlendState(&gpu.blend, None, 0xFFFF_FFFF);
            gpu.ctx.IASetInputLayout(None);
            gpu.ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            gpu.ctx.PSSetSamplers(0, Some(&[Some(gpu.sampler.clone())]));

            match job.kind {
                AnimKind::Minimize | AnimKind::Restore => {
                    let rev = job.kind == AnimKind::Restore;
                    match job.minimize_style {
                        MinimizeStyle::Genie => {
                            let p = if rev { 1.0 - t } else { t };
                            let steps: u32 = 128;
                            let cb = GenieConstants {
                                output_size: [out_w, out_h],
                                source_size: [ww, wh],
                                source_origin: [wx, wy],
                                dock_pos: [dx, dy],
                                neck_width: neck_w,
                                morph_time: p,
                                opacity: if rev { (0.35 + t * 1.4).clamp(0.0, 1.0) } else { (1.0 - p * p * 0.25).clamp(0.0, 1.0) },
                                spread: 0.44,
                                edge: job.dock_edge,
                                steps,
                                pad: [0.0; 2],
                            };
                            gpu.write_cb(&gpu.cb_genie, &cb);
                            gpu.ctx.VSSetShader(&gpu.vs_genie, None);
                            gpu.ctx.PSSetShader(&gpu.ps_genie, None);
                            gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb_genie.clone())]));
                            gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb_genie.clone())]));
                            gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                            gpu.ctx.Draw((steps + 1) * 2, 0);
                        }
                        MinimizeStyle::Scale | MinimizeStyle::Slide | MinimizeStyle::Swell => {
                            let p = ease_out_cubic(t);
                            let (scale, alpha, tx, ty) = match job.minimize_style {
                                MinimizeStyle::Slide => {
                                    let shift = if rev { (1.0 - p) * 110.0 } else { p * 120.0 };
                                    (1.0, if rev { p } else { 1.0 - p }, 0.0, shift)
                                }
                                MinimizeStyle::Swell => {
                                    let s = if rev {
                                        0.78 + 0.22 * p + (p * std::f32::consts::PI).sin() * 0.04
                                    } else if p < 0.22 {
                                        1.0 + p * 0.22
                                    } else {
                                        (1.05 * (1.0 - (p - 0.22) / 0.78)).max(0.05)
                                    };
                                    (s, if rev { p } else { 1.0 - p }, 0.0, 0.0)
                                }
                                _ => {
                                    let k = if rev { 1.0 - p } else { p };
                                    let s = (1.0 - 0.84 * k).max(0.08);
                                    (s, 1.0 - k, (dx - (wx + ww * 0.5)) * k, (dy - (wy + wh * 0.5)) * k)
                                }
                            };
                            let sw = ww * scale;
                            let sh = wh * scale;
                            let cx = wx + ww * 0.5 + tx;
                            let cy = wy + wh * 0.5 + ty;
                            let cb = QuadConstants {
                                output_size: [out_w, out_h],
                                rect_origin: [cx - sw * 0.5, cy - sh * 0.5],
                                rect_size: [sw, sh],
                                opacity: alpha,
                                corner_radius: 10.0 * scale,
                            };
                            gpu.write_cb(&gpu.cb_quad, &cb);
                            gpu.ctx.VSSetShader(&gpu.vs_quad, None);
                            gpu.ctx.PSSetShader(&gpu.ps_quad, None);
                            gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb_quad.clone())]));
                            gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb_quad.clone())]));
                            gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                            gpu.ctx.Draw(4, 0);
                        }
                        MinimizeStyle::Off => {}
                    }
                }
                AnimKind::Close | AnimKind::Open => {
                    match job.open_close_style {
                        OpenCloseStyle::ScaleFade | OpenCloseStyle::Slide => {
                            let p = ease_out_cubic(t);
                            let closing = job.kind == AnimKind::Close;
                            let (scale, alpha, oy) = if job.open_close_style == OpenCloseStyle::Slide {
                                (1.0, if closing { 1.0 - p } else { p }, if closing { p * 64.0 } else { (1.0 - p) * 48.0 })
                            } else if closing {
                                (1.0 - 0.10 * p, 1.0 - p, 0.0)
                            } else {
                                (0.92 + 0.08 * p, p, 0.0)
                            };
                            let sw = ww * scale;
                            let sh = wh * scale;
                            let cx = wx + ww * 0.5;
                            let cy = wy + wh * 0.5 + oy;
                            let cb = QuadConstants {
                                output_size: [out_w, out_h],
                                rect_origin: [cx - sw * 0.5, cy - sh * 0.5],
                                rect_size: [sw, sh],
                                opacity: alpha,
                                corner_radius: 10.0,
                            };
                            gpu.write_cb(&gpu.cb_quad, &cb);
                            gpu.ctx.VSSetShader(&gpu.vs_quad, None);
                            gpu.ctx.PSSetShader(&gpu.ps_quad, None);
                            gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb_quad.clone())]));
                            gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb_quad.clone())]));
                            gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                            gpu.ctx.Draw(4, 0);
                        }
                        OpenCloseStyle::SquareShatter | OpenCloseStyle::ThanosDissolve => {
                            let is_thanos = job.open_close_style == OpenCloseStyle::ThanosDissolve;
                            // Keep total GPU instances fast (~6k–14k) at any resolution from 1080p to 4K!
                            let target_cells = if is_thanos { 14000.0f32 } else { 2400.0f32 };
                            let block_size = (((ww * wh) / target_cells).sqrt().ceil() as u32).clamp(if is_thanos { 6 } else { 18 }, 48);
                            let cols = (ww as u32 + block_size - 1) / block_size;
                            let rows = (wh as u32 + block_size - 1) / block_size;
                            let count = cols.saturating_mul(rows).min(32000);
                            let cb = ParticleConstants {
                                output_size: [out_w, out_h],
                                source_size: [ww, wh],
                                source_origin: [wx, wy],
                                progress: t,
                                block_size,
                                mode: u32::from(is_thanos),
                                pad: [0.0; 3],
                            };
                            gpu.write_cb(&gpu.cb_particle, &cb);
                            gpu.ctx.VSSetShader(&gpu.vs_particle, None);
                            gpu.ctx.PSSetShader(&gpu.ps_particle, None);
                            gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb_particle.clone())]));
                            gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb_particle.clone())]));
                            gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                            gpu.ctx.DrawInstanced(4, count, 0, 0);
                        }
                        OpenCloseStyle::PerlinDissolve
                        | OpenCloseStyle::RetroTvOff
                        | OpenCloseStyle::CyberGlitch
                        | OpenCloseStyle::PixelMelt => {
                            let style = match job.open_close_style {
                                OpenCloseStyle::PerlinDissolve => 0u32,
                                OpenCloseStyle::RetroTvOff => 1u32,
                                OpenCloseStyle::CyberGlitch => 2u32,
                                OpenCloseStyle::PixelMelt => 3u32,
                                _ => 0u32,
                            };
                            let cb = FxConstants {
                                output_size: [out_w, out_h],
                                source_size: [ww, wh],
                                source_origin: [wx, wy],
                                progress: t,
                                style,
                            };
                            gpu.write_cb(&gpu.cb_fx, &cb);
                            gpu.ctx.VSSetShader(&gpu.vs_fx, None);
                            gpu.ctx.PSSetShader(&gpu.ps_fx, None);
                            gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb_fx.clone())]));
                            gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb_fx.clone())]));
                            gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                            gpu.ctx.Draw(4, 0);
                        }
                        OpenCloseStyle::Off => {}
                    }
                }
                AnimKind::WorkspaceLeft | AnimKind::WorkspaceRight => {
                    let p = ease_out_cubic(t);
                    let going_right = job.kind == AnimKind::WorkspaceRight;
                    let (ox, alpha) = match job.workspace_style {
                        WorkspaceStyle::Slide => {
                            let dir = if going_right { -1.0 } else { 1.0 };
                            (dir * out_w * p, (1.0 - p * 0.25).clamp(0.0, 1.0))
                        }
                        WorkspaceStyle::Fade => (0.0, 1.0 - p),
                        WorkspaceStyle::Off => (0.0, 0.0),
                    };
                    let cb = QuadConstants {
                        output_size: [out_w, out_h],
                        rect_origin: [ox, 0.0],
                        rect_size: [out_w, out_h],
                        opacity: alpha,
                        corner_radius: 0.0,
                    };
                    gpu.write_cb(&gpu.cb_quad, &cb);
                    gpu.ctx.VSSetShader(&gpu.vs_quad, None);
                    gpu.ctx.PSSetShader(&gpu.ps_quad, None);
                    gpu.ctx.VSSetConstantBuffers(0, Some(&[Some(gpu.cb_quad.clone())]));
                    gpu.ctx.PSSetConstantBuffers(0, Some(&[Some(gpu.cb_quad.clone())]));
                    gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                    gpu.ctx.Draw(4, 0);
                }
            }

            let _ = presenter.swapchain.Present(0, DXGI_PRESENT(0));
            let _ = gpu.dcomp.Commit();
            if !shown {
                presenter.show_topmost();
                shown = true;
                started = Some(Instant::now());
            }
            let _ = DwmFlush();
        }

        if t >= 1.0 {
            let revealed = if let Some(cb) = job.on_almost_done.take() {
                cb();
                true
            } else {
                false
            };
            if revealed && job.kind == AnimKind::Restore && job.restore_hwnd != 0 {
                let target = HWND(job.restore_hwnd as *mut c_void);
                let deadline = Instant::now() + Duration::from_millis(260);
                while Instant::now() < deadline {
                    pump_messages();
                    let ready = unsafe {
                        !IsWindow(Some(target)).as_bool()
                            || (!IsIconic(target).as_bool() && IsWindowVisible(target).as_bool())
                    };
                    if ready {
                        break;
                    }
                    unsafe {
                        let _ = DwmFlush();
                    }
                }
                unsafe {
                    if IsWindow(Some(target)).as_bool() {
                        let mut res = 0usize;
                        let _ = SendMessageTimeoutW(
                            target,
                            WM_NULL,
                            WPARAM(0),
                            LPARAM(0),
                            SMTO_ABORTIFHUNG | SMTO_BLOCK,
                            75,
                            Some(&mut res),
                        );
                    }
                    for _ in 0..3 {
                        pump_messages();
                        let _ = DwmFlush();
                    }
                }
            } else if revealed {
                unsafe {
                    let _ = DwmFlush();
                }
            }
            break;
        }
    }
    // Presenter drops cleanly here -> Hide + DestroyWindow -> 0 VRAM/GPU idle.
    None
}

fn run_worker(rx: Receiver<Cmd>) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut gpu: Option<GpuPipelines> = None;
    let mut pending: Option<Cmd> = None;
    loop {
        let cmd = match pending.take() {
            Some(c) => c,
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
        };
        match cmd {
            Cmd::Shutdown => break,
            Cmd::WarmUp => {
                if gpu.is_none() {
                    match GpuPipelines::create() {
                        Ok(p) => gpu = Some(p),
                        Err(e) => log::warn!("winanim_gpu: D3D11 warm-up failed: {e:?}"),
                    }
                }
            }
            Cmd::Play(job) => {
                if gpu.is_none() {
                    match GpuPipelines::create() {
                        Ok(p) => gpu = Some(p),
                        Err(e) => {
                            log::warn!("winanim_gpu: D3D11 init failed: {e:?}");
                            continue;
                        }
                    }
                }
                if let Some(ref g) = gpu {
                    pending = play_job(g, job, &rx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_hlsl_shaders_compile_cleanly() {
        for (entry, target) in [
            ("VSQuad", "vs_4_0"),
            ("PSQuad", "ps_4_0"),
            ("VSGenie", "vs_4_0"),
            ("PSGenie", "ps_4_0"),
            ("VSParticle", "vs_4_0"),
            ("PSParticle", "ps_4_0"),
            ("VSFx", "vs_4_0"),
            ("PSFx", "ps_4_0"),
        ] {
            let blob = compile_shader(entry, target).unwrap_or_else(|e| panic!("HLSL failed {entry}/{target}: {e:?}"));
            assert!(unsafe { blob.GetBufferSize() } > 32);
        }
    }
}
