//! The overlay: every swap chain present gets an open command list with its back buffer bound as render target 0
//! and the viewport and scissor set to the whole buffer; the list runs on the swap chain's queue before the real
//! Present. The hooks sit in the DXGI classes' vtables, read from throwaway objects (a WARP device and a hidden
//! window), so every swap chain of those classes is covered, VIctory's and the frame generators' alike. A swap
//! chain's queue comes from the factory call that made it, or else from the last direct queue that executed on
//! the presenting thread.

use std::cell::Cell;
use std::ffi::c_void;
use std::mem::{ManuallyDrop, offset_of};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, UnregisterClassW,
    WINDOW_EX_STYLE, WNDCLASSEXW, WS_POPUP,
};
use windows::core::{HRESULT, IUnknown, Interface, PCWSTR, w};

use crate::console;

pub struct PresentInfo {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub swap_chain: *mut c_void,
    pub device: *mut c_void,
    pub queue: *mut c_void,
    pub command_list: *mut c_void,
    pub back_buffer_index: u32,
}

pub type PresentHandler = fn(&PresentInfo);

type PresentRaw = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type Present1Raw = unsafe extern "system" fn(*mut c_void, u32, u32, *const c_void) -> HRESULT;
type ResizeRaw = unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32) -> HRESULT;
type Resize1Raw = unsafe extern "system" fn(
    *mut c_void,
    u32,
    u32,
    u32,
    i32,
    u32,
    *const u32,
    *const *mut c_void,
) -> HRESULT;
type CreateRaw =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, *mut *mut c_void) -> HRESULT;
type CreateForHwndRaw = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const c_void,
    *const c_void,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type CreateForCoreWindowRaw = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const c_void,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type CreateForCompositionRaw = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const c_void,
    *mut c_void,
    *mut *mut c_void,
) -> HRESULT;
type ExecuteRaw = unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void);

static PRESENT: AtomicUsize = AtomicUsize::new(0);
static PRESENT1: AtomicUsize = AtomicUsize::new(0);
static RESIZE: AtomicUsize = AtomicUsize::new(0);
static RESIZE1: AtomicUsize = AtomicUsize::new(0);
static CREATE: AtomicUsize = AtomicUsize::new(0);
static CREATE_FOR_HWND: AtomicUsize = AtomicUsize::new(0);
static CREATE_FOR_CORE_WINDOW: AtomicUsize = AtomicUsize::new(0);
static CREATE_FOR_COMPOSITION: AtomicUsize = AtomicUsize::new(0);
static EXECUTE: AtomicUsize = AtomicUsize::new(0);

static HANDLER: OnceLock<PresentHandler> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Another swap chain takes over once the one drawn on has not presented for this long.
const TAKEOVER: Duration = Duration::from_millis(1000);
const FENCE_WAIT_MS: u32 = 2000;

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static LAST_DIRECT: Cell<usize> = const { Cell::new(0) };
}

struct Depth;

impl Depth {
    fn enter() -> Self {
        DEPTH.set(DEPTH.get() + 1);
        Depth
    }
}

impl Drop for Depth {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
    }
}

struct Frames {
    size: (u32, u32, DXGI_FORMAT, u32),
    allocators: Vec<(ID3D12CommandAllocator, u64)>,
    list: ID3D12GraphicsCommandList,
    rtvs: ID3D12DescriptorHeap,
    rtv_size: usize,
}

struct Chain {
    swap_chain: usize,
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: HANDLE,
    fence_value: u64,
    last_present: Instant,
    frames: Option<Frames>,
}

struct State {
    queues: Vec<(usize, ID3D12CommandQueue)>,
    chain: Option<Chain>,
    disabled: bool,
    drawn: u64,
}

// SAFETY: D3D12 and DXGI objects are free-threaded; the state is only touched under its lock.
unsafe impl Send for State {}

static STATE: Mutex<State> = Mutex::new(State {
    queues: Vec::new(),
    chain: None,
    disabled: false,
    drawn: 0,
});

fn locked() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn original<T: Copy>(slot: &AtomicUsize) -> T {
    let address = slot.load(Ordering::Acquire);
    unsafe { std::mem::transmute_copy(&address) }
}

pub fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

impl Frames {
    fn new(
        device: &ID3D12Device,
        size: (u32, u32, DXGI_FORMAT, u32),
    ) -> windows::core::Result<Self> {
        unsafe {
            let rtvs: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: size.3,
                    ..Default::default()
                })?;
            let allocators = (0..size.3)
                .map(|_| {
                    device
                        .CreateCommandAllocator::<ID3D12CommandAllocator>(
                            D3D12_COMMAND_LIST_TYPE_DIRECT,
                        )
                        .map(|a| (a, 0))
                })
                .collect::<windows::core::Result<Vec<_>>>()?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocators[0].0,
                None,
            )?;
            list.Close()?;
            Ok(Self {
                size,
                allocators,
                list,
                rtv_size: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV)
                    as usize,
                rtvs,
            })
        }
    }
}

fn device_of(queue: &ID3D12CommandQueue) -> windows::core::Result<ID3D12Device> {
    let mut device: Option<ID3D12Device> = None;
    unsafe { queue.GetDevice(&mut device) }?;
    device.ok_or_else(windows::core::Error::empty)
}

impl Chain {
    fn new(swap_chain: usize, queue: ID3D12CommandQueue) -> windows::core::Result<Self> {
        unsafe {
            let device = device_of(&queue)?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            Ok(Self {
                swap_chain,
                device,
                queue,
                fence,
                event,
                fence_value: 0,
                last_present: Instant::now(),
                frames: None,
            })
        }
    }

    fn wait(&self, value: u64) {
        unsafe {
            if self.fence.GetCompletedValue() >= value
                || self.fence.SetEventOnCompletion(value, self.event).is_err()
            {
                return;
            }
            if WaitForSingleObject(self.event, FENCE_WAIT_MS) != WAIT_OBJECT_0 {
                console::warn("overlay", "the overlay's last frame did not finish in time");
            }
        }
    }

    fn release_frames(&mut self) {
        self.wait(self.fence_value);
        self.frames = None;
    }

    fn draw(
        &mut self,
        swap_chain: &IDXGISwapChain3,
        handler: PresentHandler,
    ) -> Result<(), String> {
        let desc = unsafe { swap_chain.GetDesc1() }.map_err(|e| format!("GetDesc1: {e}"))?;
        let size = (desc.Width, desc.Height, desc.Format, desc.BufferCount);
        if self.frames.as_ref().is_some_and(|f| f.size != size) {
            self.release_frames();
        }
        if self.frames.is_none() {
            self.frames =
                Some(Frames::new(&self.device, size).map_err(|e| format!("frame objects: {e}"))?);
        }
        let Some(frames) = self.frames.as_ref() else {
            return Ok(());
        };
        let index = unsafe { swap_chain.GetCurrentBackBufferIndex() };
        let Some((allocator, done)) = frames.allocators.get(index as usize).cloned() else {
            return Ok(());
        };
        let list = frames.list.clone();
        let rtv = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: unsafe { frames.rtvs.GetCPUDescriptorHandleForHeapStart() }.ptr
                + index as usize * frames.rtv_size,
        };
        let waiting = Instant::now();
        self.wait(done);
        crate::perf::OVERLAY_WAIT.add(waiting.elapsed());
        let back: ID3D12Resource =
            unsafe { swap_chain.GetBuffer(index) }.map_err(|e| format!("GetBuffer: {e}"))?;
        unsafe {
            self.device.CreateRenderTargetView(&back, None, rtv);
            allocator.Reset().map_err(|e| format!("allocator: {e}"))?;
            list.Reset(&allocator, None)
                .map_err(|e| format!("list: {e}"))?;
            list.ResourceBarrier(&[transition(
                &back,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: desc.Width as f32,
                Height: desc.Height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: desc.Width as i32,
                bottom: desc.Height as i32,
            }]);
        }
        let info = PresentInfo {
            width: desc.Width,
            height: desc.Height,
            format: desc.Format.0 as u32,
            swap_chain: swap_chain.as_raw(),
            device: self.device.as_raw(),
            queue: self.queue.as_raw(),
            command_list: list.as_raw(),
            back_buffer_index: index,
        };
        if catch_unwind(AssertUnwindSafe(|| handler(&info))).is_err() {
            console::error("overlay", "the overlay's frame panicked");
        }
        unsafe {
            list.ResourceBarrier(&[transition(
                &back,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_PRESENT,
            )]);
            list.Close()
                .map_err(|e| format!("the list did not close after the handler ({e})"))?;
            let lists = [Some(
                list.cast::<ID3D12CommandList>()
                    .map_err(|e| e.to_string())?,
            )];
            self.queue.ExecuteCommandLists(&lists);
            self.fence_value += 1;
            self.queue
                .Signal(&self.fence, self.fence_value)
                .map_err(|e| format!("Signal: {e}"))?;
        }
        if let Some(slot) = self
            .frames
            .as_mut()
            .and_then(|f| f.allocators.get_mut(index as usize))
        {
            slot.1 = self.fence_value;
        }
        Ok(())
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.wait(self.fence_value);
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

impl State {
    fn queue_for(
        &self,
        swap_chain: &IDXGISwapChain,
        last_direct: usize,
    ) -> Option<(ID3D12CommandQueue, &'static str)> {
        let key = swap_chain.as_raw() as usize;
        if let Some((_, q)) = self.queues.iter().find(|(k, _)| *k == key) {
            return Some((q.clone(), "creation hook"));
        }
        let raw = last_direct as *mut c_void;
        let queue = unsafe { ID3D12CommandQueue::from_raw_borrowed(&raw) }?;
        let theirs: ID3D12Device = unsafe { swap_chain.GetDevice() }.ok()?;
        let ours = device_of(queue).ok()?;
        (theirs == ours).then(|| (queue.clone(), "ExecuteCommandLists"))
    }

    fn frame(
        &mut self,
        swap_chain: &IDXGISwapChain,
        last_direct: usize,
        handler: PresentHandler,
    ) -> Result<(), String> {
        let key = swap_chain.as_raw() as usize;
        let current = self.chain.as_ref().map(|c| (c.swap_chain, c.last_present));
        let ours = match current {
            Some((sc, _)) if sc == key => true,
            Some((_, last)) if last.elapsed() < TAKEOVER => false,
            _ => match self.queue_for(swap_chain, last_direct) {
                Some((queue, source)) => {
                    self.chain = None;
                    self.chain = Some(Chain::new(key, queue).map_err(|e| format!("attach: {e}"))?);
                    console::info(
                        "overlay",
                        format!("drawing on swap chain {key:#x} (queue from the {source})"),
                    );
                    true
                }
                None => false,
            },
        };
        if !ours {
            return Ok(());
        }
        let Some(chain) = self.chain.as_mut() else {
            return Ok(());
        };
        crate::perf::PRESENT_GAP.add(chain.last_present.elapsed());
        chain.last_present = Instant::now();
        let swap_chain = swap_chain
            .cast::<IDXGISwapChain3>()
            .map_err(|e| format!("IDXGISwapChain3: {e}"))?;
        let drawing = Instant::now();
        chain.draw(&swap_chain, handler)?;
        crate::perf::OVERLAY.add(drawing.elapsed());
        self.drawn += 1;
        Ok(())
    }
}

fn on_present(this: *mut c_void, flags: u32) {
    let last_direct = LAST_DIRECT.replace(0);
    if DEPTH.get() > 0 || flags & DXGI_PRESENT_TEST.0 != 0 {
        return;
    }
    let Some(&handler) = HANDLER.get() else {
        return;
    };
    let Some(swap_chain) = (unsafe { IDXGISwapChain::from_raw_borrowed(&this) }) else {
        return;
    };
    let _depth = Depth::enter();
    let mut state = locked();
    if state.disabled {
        return;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        state.frame(swap_chain, last_direct, handler)
    }));
    let failure = match result {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e,
        Err(_) => "a panic".to_owned(),
    };
    state.disabled = true;
    state.chain = None;
    console::error("overlay", format!("overlay off for this run: {failure}"));
}

fn on_resize(this: *mut c_void) {
    if DEPTH.get() > 0 {
        return;
    }
    let mut state = locked();
    if let Some(chain) = state.chain.as_mut()
        && chain.swap_chain == this as usize
    {
        chain.release_frames();
    }
}

fn created(hr: HRESULT, device: *mut c_void, out: *mut *mut c_void) {
    if hr.is_err() || out.is_null() || DEPTH.get() > 0 {
        return;
    }
    let key = unsafe { *out } as usize;
    let Some(unknown) = (unsafe { IUnknown::from_raw_borrowed(&device) }) else {
        return;
    };
    let Ok(queue) = unknown.cast::<ID3D12CommandQueue>() else {
        return;
    };
    if key == 0 {
        return;
    }
    let mut state = locked();
    state.queues.retain(|(k, _)| *k != key);
    state.queues.push((key, queue));
    if state.chain.as_ref().is_some_and(|c| c.swap_chain == key) {
        state.chain = None;
    }
}

unsafe extern "system" fn hook_present(this: *mut c_void, sync: u32, flags: u32) -> HRESULT {
    on_present(this, flags);
    let _depth = Depth::enter();
    unsafe { original::<PresentRaw>(&PRESENT)(this, sync, flags) }
}

unsafe extern "system" fn hook_present1(
    this: *mut c_void,
    sync: u32,
    flags: u32,
    params: *const c_void,
) -> HRESULT {
    on_present(this, flags);
    let _depth = Depth::enter();
    unsafe { original::<Present1Raw>(&PRESENT1)(this, sync, flags, params) }
}

unsafe extern "system" fn hook_resize(
    this: *mut c_void,
    count: u32,
    width: u32,
    height: u32,
    format: i32,
    flags: u32,
) -> HRESULT {
    on_resize(this);
    let _depth = Depth::enter();
    unsafe { original::<ResizeRaw>(&RESIZE)(this, count, width, height, format, flags) }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn hook_resize1(
    this: *mut c_void,
    count: u32,
    width: u32,
    height: u32,
    format: i32,
    flags: u32,
    masks: *const u32,
    queues: *const *mut c_void,
) -> HRESULT {
    on_resize(this);
    let _depth = Depth::enter();
    unsafe {
        original::<Resize1Raw>(&RESIZE1)(this, count, width, height, format, flags, masks, queues)
    }
}

unsafe extern "system" fn hook_create(
    this: *mut c_void,
    device: *mut c_void,
    desc: *const c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    let hr = {
        let _depth = Depth::enter();
        unsafe { original::<CreateRaw>(&CREATE)(this, device, desc, out) }
    };
    created(hr, device, out);
    hr
}

unsafe extern "system" fn hook_create_for_hwnd(
    this: *mut c_void,
    device: *mut c_void,
    hwnd: *mut c_void,
    desc: *const c_void,
    fullscreen: *const c_void,
    output: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    let hr = {
        let _depth = Depth::enter();
        unsafe {
            original::<CreateForHwndRaw>(&CREATE_FOR_HWND)(
                this, device, hwnd, desc, fullscreen, output, out,
            )
        }
    };
    created(hr, device, out);
    hr
}

unsafe extern "system" fn hook_create_for_core_window(
    this: *mut c_void,
    device: *mut c_void,
    window: *mut c_void,
    desc: *const c_void,
    output: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    let hr = {
        let _depth = Depth::enter();
        unsafe {
            original::<CreateForCoreWindowRaw>(&CREATE_FOR_CORE_WINDOW)(
                this, device, window, desc, output, out,
            )
        }
    };
    created(hr, device, out);
    hr
}

unsafe extern "system" fn hook_create_for_composition(
    this: *mut c_void,
    device: *mut c_void,
    desc: *const c_void,
    output: *mut c_void,
    out: *mut *mut c_void,
) -> HRESULT {
    let hr = {
        let _depth = Depth::enter();
        unsafe {
            original::<CreateForCompositionRaw>(&CREATE_FOR_COMPOSITION)(
                this, device, desc, output, out,
            )
        }
    };
    created(hr, device, out);
    hr
}

unsafe extern "system" fn hook_execute(this: *mut c_void, count: u32, lists: *const *mut c_void) {
    if let Some(queue) = unsafe { ID3D12CommandQueue::from_raw_borrowed(&this) }
        && unsafe { queue.GetDesc() }.Type == D3D12_COMMAND_LIST_TYPE_DIRECT
    {
        LAST_DIRECT.set(this as usize);
    }
    unsafe { original::<ExecuteRaw>(&EXECUTE)(this, count, lists) }
}

const fn slot(offset: usize) -> usize {
    offset / size_of::<usize>()
}

/// Swaps one entry of `object`'s vtable for `detour`; `original` keeps what was there.
unsafe fn patch(
    object: *mut c_void,
    slot: usize,
    detour: usize,
    original: &AtomicUsize,
) -> Result<(), String> {
    let vtable = unsafe { *(object as *const *mut usize) };
    let entry = unsafe { vtable.add(slot) };
    let current = unsafe { entry.read() };
    if current == detour {
        return Ok(());
    }
    let mut old = PAGE_PROTECTION_FLAGS(0);
    unsafe { VirtualProtect(entry.cast(), size_of::<usize>(), PAGE_READWRITE, &mut old) }
        .map_err(|e| format!("VirtualProtect: {e}"))?;
    original.store(current, Ordering::Release);
    unsafe { (*(entry as *const AtomicUsize)).store(detour, Ordering::Release) };
    let mut ignored = PAGE_PROTECTION_FLAGS(0);
    unsafe {
        let _ = VirtualProtect(entry.cast(), size_of::<usize>(), old, &mut ignored);
    }
    Ok(())
}

const PROBE_CLASS: PCWSTR = w!("vi_scripting_probe");

unsafe extern "system" fn probe_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

pub fn hidden_window(width: i32, height: i32) -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(probe_proc),
            hInstance: instance.into(),
            lpszClassName: PROBE_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PROBE_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

pub fn close_window(hwnd: HWND) {
    unsafe {
        let _ = DestroyWindow(hwnd);
        if let Ok(instance) = GetModuleHandleW(None) {
            let _ = UnregisterClassW(PROBE_CLASS, Some(instance.into()));
        }
    }
}

pub fn warp_device(factory: &IDXGIFactory4) -> windows::core::Result<ID3D12Device> {
    unsafe {
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter()?;
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
        device.ok_or_else(windows::core::Error::empty)
    }
}

pub fn direct_queue(device: &ID3D12Device) -> windows::core::Result<ID3D12CommandQueue> {
    unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })
    }
}

pub fn swap_chain_desc(width: u32, height: u32) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: 2,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        ..Default::default()
    }
}

fn hook_all() -> Result<(), String> {
    let at = |what: &'static str| move |e: windows::core::Error| format!("{what}: {e}");
    let factory: IDXGIFactory4 =
        unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.map_err(at("factory"))?;
    let device = warp_device(&factory).map_err(at("WARP device"))?;
    let queue = direct_queue(&device).map_err(at("queue"))?;
    let hwnd = hidden_window(1, 1).map_err(at("window"))?;
    let made =
        unsafe { factory.CreateSwapChainForHwnd(&queue, hwnd, &swap_chain_desc(1, 1), None, None) };
    let result = made.map_err(at("swap chain")).and_then(|swap_chain| {
        let (chain, factory, queue) = (swap_chain.as_raw(), factory.as_raw(), queue.as_raw());
        let hooks: [(*mut c_void, usize, usize, &AtomicUsize); 9] = [
            (
                chain,
                slot(offset_of!(IDXGISwapChain_Vtbl, Present)),
                hook_present as PresentRaw as usize,
                &PRESENT,
            ),
            (
                chain,
                slot(offset_of!(IDXGISwapChain1_Vtbl, Present1)),
                hook_present1 as Present1Raw as usize,
                &PRESENT1,
            ),
            (
                chain,
                slot(offset_of!(IDXGISwapChain_Vtbl, ResizeBuffers)),
                hook_resize as ResizeRaw as usize,
                &RESIZE,
            ),
            (
                chain,
                slot(offset_of!(IDXGISwapChain3_Vtbl, ResizeBuffers1)),
                hook_resize1 as Resize1Raw as usize,
                &RESIZE1,
            ),
            (
                factory,
                slot(offset_of!(IDXGIFactory_Vtbl, CreateSwapChain)),
                hook_create as CreateRaw as usize,
                &CREATE,
            ),
            (
                factory,
                slot(offset_of!(IDXGIFactory2_Vtbl, CreateSwapChainForHwnd)),
                hook_create_for_hwnd as CreateForHwndRaw as usize,
                &CREATE_FOR_HWND,
            ),
            (
                factory,
                slot(offset_of!(IDXGIFactory2_Vtbl, CreateSwapChainForCoreWindow)),
                hook_create_for_core_window as CreateForCoreWindowRaw as usize,
                &CREATE_FOR_CORE_WINDOW,
            ),
            (
                factory,
                slot(offset_of!(
                    IDXGIFactory2_Vtbl,
                    CreateSwapChainForComposition
                )),
                hook_create_for_composition as CreateForCompositionRaw as usize,
                &CREATE_FOR_COMPOSITION,
            ),
            (
                queue,
                slot(offset_of!(ID3D12CommandQueue_Vtbl, ExecuteCommandLists)),
                hook_execute as ExecuteRaw as usize,
                &EXECUTE,
            ),
        ];
        hooks
            .into_iter()
            .try_for_each(|(object, slot, detour, original)| unsafe {
                patch(object, slot, detour, original)
            })
    });
    close_window(hwnd);
    result
}

/// # Safety
/// Called once, before the game creates its swap chain.
pub unsafe fn install(on_present: PresentHandler) -> Result<(), String> {
    if INSTALLED.swap(true, Ordering::AcqRel) {
        return Err("already installed".into());
    }
    let _ = HANDLER.set(on_present);
    hook_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    const SIZE: u32 = 64;
    const PITCH: u32 = SIZE * 4;
    const MAGENTA: [f32; 4] = [1.0, 0.0, 1.0, 1.0];

    struct Target {
        rtvs: ID3D12DescriptorHeap,
        readback: ID3D12Resource,
    }

    unsafe impl Send for Target {}

    static TARGET: Mutex<Option<Target>> = Mutex::new(None);
    static CALLS: AtomicU32 = AtomicU32::new(0);

    fn readback(device: &ID3D12Device) -> ID3D12Resource {
        unsafe {
            let mut out: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: u64::from(PITCH * SIZE),
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut out,
                )
                .unwrap();
            out.unwrap()
        }
    }

    fn handler(info: &PresentInfo) {
        CALLS.fetch_add(1, Ordering::SeqCst);
        assert_eq!((info.width, info.height), (SIZE, SIZE));
        let guard = TARGET.lock().unwrap();
        let target = guard.as_ref().unwrap();
        unsafe {
            let device = ID3D12Device::from_raw_borrowed(&info.device).unwrap();
            let list = ID3D12GraphicsCommandList::from_raw_borrowed(&info.command_list).unwrap();
            let chain = IDXGISwapChain3::from_raw_borrowed(&info.swap_chain).unwrap();
            let back: ID3D12Resource = chain.GetBuffer(info.back_buffer_index).unwrap();
            let rtv = target.rtvs.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&back, None, rtv);
            list.ClearRenderTargetView(rtv, &MAGENTA, None);
            list.ResourceBarrier(&[transition(
                &back,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&target.readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: SIZE,
                            Height: SIZE,
                            Depth: 1,
                            RowPitch: PITCH,
                        },
                    },
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.ResourceBarrier(&[transition(
                &back,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
        }
    }

    #[test]
    fn each_present_hands_an_open_list_executed_before_it() {
        unsafe { install(handler) }.unwrap();
        let factory: IDXGIFactory4 =
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.unwrap();
        let device = warp_device(&factory).unwrap();
        let queue = direct_queue(&device).unwrap();
        let rtvs = unsafe {
            device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
        }
        .unwrap();
        let target = readback(&device);
        *TARGET.lock().unwrap() = Some(Target {
            rtvs,
            readback: target.clone(),
        });
        let hwnd = hidden_window(SIZE as i32, SIZE as i32).unwrap();
        let chain = unsafe {
            factory.CreateSwapChainForHwnd(&queue, hwnd, &swap_chain_desc(SIZE, SIZE), None, None)
        }
        .unwrap();
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        for frame in 1..=3u64 {
            unsafe {
                let _ = chain.Present(0, DXGI_PRESENT(0));
                queue.Signal(&fence, frame).unwrap();
                while fence.GetCompletedValue() < frame {
                    std::thread::yield_now();
                }
                let mut p = std::ptr::null_mut();
                target.Map(0, None, Some(&mut p)).unwrap();
                let first = std::slice::from_raw_parts(p as *const u8, 4).to_vec();
                target.Unmap(0, None);
                assert_eq!(first, [255, 0, 255, 255], "frame {frame}");
            }
            assert_eq!(u64::from(CALLS.load(Ordering::SeqCst)), frame);
        }
        assert!(!locked().disabled);
        drop(chain);
        close_window(hwnd);
    }
}
