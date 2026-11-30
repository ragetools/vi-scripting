//! The console as the game shows it, drawn without the game: the runtime's own code on a Direct3D 12 frame,
//! natives answered by a stand-in, commands typed through the console's input. Written to a PNG, and beside it
//! `overlay.png`: the console closed, the example resources' ImGui window, clock and ESP over a stand-in camera.
//!
//! cargo run -p vi-scripting-runtime --example preview -- [out.png]

use std::fs::File;
use std::io::BufWriter;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::Arc;

use vi_scripting_runtime::console::{self, ui};
use vi_scripting_runtime::host;
use vi_scripting_runtime::natives::{Backend, Failure, db, float_cell, vec3_cells};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;
use windows::core::Interface;

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const PITCH: u32 = WIDTH * 4;
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;

const PED: [u64; 2] = [0x2A, 0x1];
const CAR: [u64; 2] = [0x55, 0x1];
const PED_AT: [f32; 3] = [-1032.25, 4518.5, 21.75];
const CAR_AT: [f32; 3] = [-1029.5, 4530.0, 21.2];

struct StandIn;

impl Backend for StandIn {
    fn bound(&self, _: u64) -> bool {
        true
    }

    fn invoke(&self, id: u64, args: &[u64], ret: &mut [u64]) -> Result<(), Failure> {
        let car = args.first() == Some(&CAR[0]);
        match db().by_id(id).map(|n| n.name) {
            Some("PLAYER_PED_ID") => ret[..2].copy_from_slice(&PED),
            Some("GET_CLOSEST_VEHICLE") => ret[..2].copy_from_slice(&CAR),
            Some("GET_ENTITY_COORDS") => {
                ret[..2].copy_from_slice(&vec3_cells(if car { CAR_AT } else { PED_AT }))
            }
            Some("GET_ENTITY_ROTATION") => {
                ret[..2].copy_from_slice(&vec3_cells([0.0, 0.0, if car { 0.9 } else { 0.2 }]))
            }
            Some("GET_ENTITY_MODEL") => ret[0] = if car { 2 } else { 1 },
            Some("GET_MODEL_DIMENSIONS") => {
                let (min, max) = if args.first() == Some(&2) {
                    ([-1.0f32, -2.4, -0.7], [1.0f32, 2.4, 0.8])
                } else {
                    ([-0.35, -0.25, -1.0], [0.35, 0.25, 0.9])
                };
                if let [_, lo, hi, ..] = args
                    && *lo != 0
                    && *hi != 0
                {
                    unsafe {
                        (*lo as *mut [f32; 3]).write_unaligned(min);
                        (*hi as *mut [f32; 3]).write_unaligned(max);
                    }
                }
            }
            Some("GET_FINAL_RENDERED_CAM_COORD") => ret[..2].copy_from_slice(&vec3_cells([
                PED_AT[0] + 1.5,
                PED_AT[1] - 7.0,
                PED_AT[2] + 1.6,
            ])),
            Some("GET_FINAL_RENDERED_CAM_ROT") => {
                ret[..2].copy_from_slice(&vec3_cells([-0.12, 0.0, 0.14]))
            }
            Some("GET_FINAL_RENDERED_CAM_FOV") => ret[0] = float_cell(50.0),
            Some("GET_ENTITY_HEALTH") => ret[0] = 200,
            Some("GET_CLOCK_HOURS") => ret[0] = 22,
            Some("GET_CLOCK_MINUTES") => ret[0] = 0,
            _ => {}
        }
        Ok(())
    }
}

struct Gpu {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    target: ID3D12Resource,
    rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    _heap: ID3D12DescriptorHeap,
    readback: ID3D12Resource,
    fence: ID3D12Fence,
    value: u64,
}

fn transition(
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

fn committed(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let mut out: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            desc,
            state,
            None,
            &mut out,
        )?;
    }
    out.ok_or_else(windows::core::Error::empty)
}

fn device() -> windows::core::Result<ID3D12Device> {
    let mut device: Option<ID3D12Device> = None;
    if unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.is_ok()
        && let Some(device) = device
    {
        return Ok(device);
    }
    let factory: IDXGIFactory4 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))? };
    let adapter: IDXGIAdapter = unsafe { factory.EnumWarpAdapter()? };
    let mut device: Option<ID3D12Device> = None;
    unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)? };
    device.ok_or_else(windows::core::Error::empty)
}

impl Gpu {
    fn new() -> windows::core::Result<Self> {
        let device = device()?;
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
            list.Close()?;
            let target = committed(
                &device,
                D3D12_HEAP_TYPE_DEFAULT,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(WIDTH),
                    Height: HEIGHT,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: FORMAT,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )?;
            let heap: ID3D12DescriptorHeap =
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })?;
            let rtv = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateRenderTargetView(&target, None, rtv);
            let readback = committed(
                &device,
                D3D12_HEAP_TYPE_READBACK,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(PITCH * HEIGHT),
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
            )?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Self {
                device,
                queue,
                allocator,
                list,
                target,
                rtv,
                _heap: heap,
                readback,
                fence,
                value: 0,
            })
        }
    }

    fn frame(&mut self, capture: bool) -> windows::core::Result<()> {
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, None)?;
            self.list
                .OMSetRenderTargets(1, Some(&self.rtv), false, None);
            self.list
                .ClearRenderTargetView(self.rtv, &[0.20, 0.27, 0.33, 1.0], None);
            self.list.RSSetViewports(&[D3D12_VIEWPORT {
                Width: WIDTH as f32,
                Height: HEIGHT as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]);
            self.list.RSSetScissorRects(&[RECT {
                left: 0,
                top: 0,
                right: WIDTH as i32,
                bottom: HEIGHT as i32,
            }]);
        }
        ui::render(&ui::Frame {
            device: &self.device,
            list: &self.list,
            width: WIDTH,
            height: HEIGHT,
            format: FORMAT.0 as u32,
            window: None,
        });
        unsafe {
            if capture {
                self.list.ResourceBarrier(&[transition(
                    &self.target,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: FORMAT,
                                Width: WIDTH,
                                Height: HEIGHT,
                                Depth: 1,
                                RowPitch: PITCH,
                            },
                        },
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.target),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                };
                self.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                self.list.ResourceBarrier(&[transition(
                    &self.target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_RENDER_TARGET,
                )]);
            }
            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.value += 1;
            self.queue.Signal(&self.fence, self.value)?;
            if self.fence.GetCompletedValue() < self.value {
                let event = CreateEventW(None, false, false, None)?;
                self.fence.SetEventOnCompletion(self.value, event)?;
                WaitForSingleObject(event, INFINITE);
            }
        }
        Ok(())
    }

    fn pixels(&self) -> windows::core::Result<Vec<u8>> {
        let mut mapped = std::ptr::null_mut();
        unsafe {
            self.readback.Map(0, None, Some(&mut mapped))?;
            let mut pixels =
                std::slice::from_raw_parts(mapped as *const u8, (PITCH * HEIGHT) as usize).to_vec();
            self.readback.Unmap(0, None);
            for alpha in pixels.iter_mut().skip(3).step_by(4) {
                *alpha = 255;
            }
            Ok(pixels)
        }
    }
}

/// Typed in one frame, Enter pressed and released in that same frame: the console must still take it.
fn typed(gpu: &mut Gpu, line: &str) -> windows::core::Result<()> {
    ui::type_text(line);
    ui::press(u32::from(VK_RETURN.0));
    for _ in 0..4 {
        gpu.frame(false)?;
    }
    host::tick();
    gpu.frame(false)
}

fn save(gpu: &Gpu, out: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(out)?), WIDTH, HEIGHT);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&gpu.pixels()?)?;
    println!("{}", out.display());
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::env::args().nth(1).map_or_else(
        || PathBuf::from("target/preview/console.png"),
        PathBuf::from,
    );
    let root = PathBuf::from("target/preview/vi-scripting");
    let _ = std::fs::remove_dir_all(&root);
    host::install(root, Arc::new(StandIn));
    console::warn("preview", "no game here: a stand-in answers the natives");
    host::tick();
    console::set_open(true);
    let mut gpu = Gpu::new()?;
    for _ in 0..2 {
        gpu.frame(false)?;
    }
    for line in [
        "status",
        "pos",
        "health",
        "time 22",
        "lua vector3(1, 2, 3) * 2, #vector3(3, 4, 0)",
        "native GET_ENTITY_HEALTH PlayerPedId()",
        "lua GetEntityCoords('not a ped')",
        "lua print('accents: \u{e9}t\u{e9}, \u{e0} bient\u{f4}t, \u{e7}a marche')",
        "restart hello",
        "resources",
    ] {
        typed(&mut gpu, line)?;
    }
    for _ in 0..90 {
        host::tick();
        gpu.frame(false)?;
    }
    ui::type_text("res");
    for _ in 0..3 {
        gpu.frame(false)?;
    }
    gpu.frame(true)?;
    save(&gpu, &out)?;
    console::set_open(false);
    console::queue("imgui".into());
    console::queue("esp".into());
    for _ in 0..6 {
        host::tick();
        gpu.frame(false)?;
    }
    gpu.frame(true)?;
    save(&gpu, &out.with_file_name("overlay.png"))
}
