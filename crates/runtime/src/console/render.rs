//! Dear ImGui's draw data into a Direct3D 12 command list the overlay hands over.

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use imgui::{DrawCmd, DrawCmdParams, DrawData, DrawIdx, DrawVert};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{PCSTR, s};

const SLOTS: usize = 8;

const VERTEX_SHADER: &str = r"
cbuffer vertexBuffer : register(b0) { float4x4 ProjectionMatrix; };
struct VS_INPUT { float2 pos : POSITION; float2 uv : TEXCOORD0; float4 col : COLOR0; };
struct PS_INPUT { float4 pos : SV_POSITION; float4 col : COLOR0; float2 uv : TEXCOORD0; };
PS_INPUT main(VS_INPUT input) {
    PS_INPUT output;
    output.pos = mul(ProjectionMatrix, float4(input.pos.xy, 0.f, 1.f));
    output.col = input.col;
    output.uv = input.uv;
    return output;
}";

const PIXEL_SHADER: &str = r"
struct PS_INPUT { float4 pos : SV_POSITION; float4 col : COLOR0; float2 uv : TEXCOORD0; };
SamplerState sampler0 : register(s0);
Texture2D texture0 : register(t0);
float4 main(PS_INPUT input) : SV_Target { return input.col * texture0.Sample(sampler0, input.uv); }";

struct Buffers {
    vertex: Option<ID3D12Resource>,
    index: Option<ID3D12Resource>,
    vertex_cap: usize,
    index_cap: usize,
}

pub struct Renderer {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    pipeline: Option<(u32, ID3D12PipelineState)>,
    heap: ID3D12DescriptorHeap,
    font: ID3D12Resource,
    font_upload: ID3D12Resource,
    font_size: (u32, u32, u32),
    font_ready: bool,
    vs: ID3DBlob,
    ps: ID3DBlob,
    slots: Vec<Buffers>,
    frame: usize,
}

fn borrowed<T: windows::core::Interface>(r: &T) -> ManuallyDrop<Option<T>> {
    unsafe { std::mem::transmute_copy(r) }
}

fn compile(source: &str, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    let result = unsafe {
        D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            PCSTR::null(),
            None,
            None,
            s!("main"),
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = result {
        let detail = errors
            .map(|b: ID3DBlob| unsafe {
                String::from_utf8_lossy(std::slice::from_raw_parts(
                    b.GetBufferPointer() as *const u8,
                    b.GetBufferSize(),
                ))
                .into_owned()
            })
            .unwrap_or_default();
        return Err(windows::core::Error::new(e.code(), detail));
    }
    code.ok_or_else(windows::core::Error::empty)
}

fn bytecode(blob: &ID3DBlob) -> D3D12_SHADER_BYTECODE {
    unsafe {
        D3D12_SHADER_BYTECODE {
            pShaderBytecode: blob.GetBufferPointer(),
            BytecodeLength: blob.GetBufferSize(),
        }
    }
}

fn buffer(
    device: &ID3D12Device,
    size: usize,
    heap: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> windows::core::Result<ID3D12Resource> {
    let props = D3D12_HEAP_PROPERTIES {
        Type: heap,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut out,
        )?
    };
    out.ok_or_else(windows::core::Error::empty)
}

impl Renderer {
    pub fn new(device: &ID3D12Device, ctx: &mut imgui::Context) -> windows::core::Result<Self> {
        let vs = compile(VERTEX_SHADER, s!("vs_5_0"))?;
        let ps = compile(PIXEL_SHADER, s!("ps_5_0"))?;

        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                        Num32BitValues: 16,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
            },
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: 1,
                        pDescriptorRanges: &range,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        let mut blob = None;
        unsafe {
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?
        };
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let root: ID3D12RootSignature = unsafe {
            device.CreateRootSignature(
                0,
                std::slice::from_raw_parts(
                    blob.GetBufferPointer() as *const u8,
                    blob.GetBufferSize(),
                ),
            )?
        };

        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?
        };

        let fonts = ctx.fonts();
        let atlas = fonts.build_rgba32_texture();
        let (width, height) = (atlas.width, atlas.height);
        let pitch = (width * 4).div_ceil(256) * 256;
        let font_upload = buffer(
            device,
            (pitch * height) as usize,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        unsafe {
            let mut mapped = std::ptr::null_mut();
            font_upload.Map(0, None, Some(&mut mapped))?;
            for row in 0..height as usize {
                std::ptr::copy_nonoverlapping(
                    atlas.data.as_ptr().add(row * width as usize * 4),
                    (mapped as *mut u8).add(row * pitch as usize),
                    width as usize * 4,
                );
            }
            font_upload.Unmap(0, None);
        }
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut font: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut font,
            )?
        };
        let font = font.ok_or_else(windows::core::Error::empty)?;
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        };
        unsafe {
            device.CreateShaderResourceView(
                &font,
                Some(&srv),
                heap.GetCPUDescriptorHandleForHeapStart(),
            )
        };
        fonts.tex_id = imgui::TextureId::new(1);

        Ok(Self {
            device: device.clone(),
            root,
            pipeline: None,
            heap,
            font,
            font_upload,
            font_size: (width, height, pitch),
            font_ready: false,
            vs,
            ps,
            slots: (0..SLOTS)
                .map(|_| Buffers {
                    vertex: None,
                    index: None,
                    vertex_cap: 0,
                    index_cap: 0,
                })
                .collect(),
            frame: 0,
        })
    }

    fn pipeline(&mut self, format: u32) -> windows::core::Result<ID3D12PipelineState> {
        if let Some((f, p)) = &self.pipeline
            && *f == format
        {
            return Ok(p.clone());
        }
        let elements = [
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: s!("POSITION"),
                Format: DXGI_FORMAT_R32G32_FLOAT,
                AlignedByteOffset: 0,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                ..Default::default()
            },
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: s!("TEXCOORD"),
                Format: DXGI_FORMAT_R32G32_FLOAT,
                AlignedByteOffset: 8,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                ..Default::default()
            },
            D3D12_INPUT_ELEMENT_DESC {
                SemanticName: s!("COLOR"),
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                AlignedByteOffset: 16,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                ..Default::default()
            },
        ];
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: borrowed(&self.root),
            VS: bytecode(&self.vs),
            PS: bytecode(&self.ps),
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: elements.as_ptr(),
                NumElements: elements.len() as u32,
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        desc.RTVFormats[0] = DXGI_FORMAT(format as i32);
        desc.BlendState.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            LogicOpEnable: false.into(),
            SrcBlend: D3D12_BLEND_SRC_ALPHA,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let pso: ID3D12PipelineState = unsafe { self.device.CreateGraphicsPipelineState(&desc)? };
        self.pipeline = Some((format, pso.clone()));
        Ok(pso)
    }

    fn upload_font(&mut self, list: &ID3D12GraphicsCommandList) {
        let (width, height, pitch) = self.font_size;
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: borrowed(&self.font),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: borrowed(&self.font_upload),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                        Width: width,
                        Height: height,
                        Depth: 1,
                        RowPitch: pitch,
                    },
                },
            },
        };
        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: borrowed(&self.font),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                }),
            },
        };
        unsafe {
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            list.ResourceBarrier(&[barrier]);
        }
        self.font_ready = true;
    }

    /// Records into `list` only: never closes or executes it.
    pub fn render(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        format: u32,
        draw: &DrawData,
    ) -> windows::core::Result<()> {
        if !self.font_ready {
            self.upload_font(list);
        }
        let [w, h] = draw.display_size;
        if w <= 0.0 || h <= 0.0 || draw.total_vtx_count == 0 {
            return Ok(());
        }
        let pso = self.pipeline(format)?;
        self.frame = (self.frame + 1) % SLOTS;
        let slot = &mut self.slots[self.frame];
        let vtx = draw.total_vtx_count as usize;
        let idx = draw.total_idx_count as usize;
        if slot.vertex_cap < vtx {
            slot.vertex_cap = vtx + 5000;
            slot.vertex = Some(buffer(
                &self.device,
                slot.vertex_cap * size_of::<DrawVert>(),
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?);
        }
        if slot.index_cap < idx {
            slot.index_cap = idx + 10000;
            slot.index = Some(buffer(
                &self.device,
                slot.index_cap * size_of::<DrawIdx>(),
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?);
        }
        let (Some(vb), Some(ib)) = (&slot.vertex, &slot.index) else {
            return Ok(());
        };
        unsafe {
            let mut vp = std::ptr::null_mut();
            let mut ip = std::ptr::null_mut();
            vb.Map(0, None, Some(&mut vp))?;
            ib.Map(0, None, Some(&mut ip))?;
            let (mut vp, mut ip) = (vp as *mut DrawVert, ip as *mut DrawIdx);
            for list in draw.draw_lists() {
                let v = list.vtx_buffer();
                let i = list.idx_buffer();
                std::ptr::copy_nonoverlapping(v.as_ptr(), vp, v.len());
                std::ptr::copy_nonoverlapping(i.as_ptr(), ip, i.len());
                vp = vp.add(v.len());
                ip = ip.add(i.len());
            }
            vb.Unmap(0, None);
            ib.Unmap(0, None);
        }

        let [l, t] = draw.display_pos;
        let (r, b) = (l + w, t + h);
        let mvp: [[f32; 4]; 4] = [
            [2.0 / (r - l), 0.0, 0.0, 0.0],
            [0.0, 2.0 / (t - b), 0.0, 0.0],
            [0.0, 0.0, 0.5, 0.0],
            [(r + l) / (l - r), (t + b) / (b - t), 0.5, 1.0],
        ];
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.RSSetViewports(&[D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: w,
                Height: h,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]);
            list.IASetVertexBuffers(
                0,
                Some(&[D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: vb.GetGPUVirtualAddress(),
                    SizeInBytes: (vtx * size_of::<DrawVert>()) as u32,
                    StrideInBytes: size_of::<DrawVert>() as u32,
                }]),
            );
            list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: ib.GetGPUVirtualAddress(),
                SizeInBytes: (idx * size_of::<DrawIdx>()) as u32,
                Format: if size_of::<DrawIdx>() == 2 {
                    DXGI_FORMAT_R16_UINT
                } else {
                    DXGI_FORMAT_R32_UINT
                },
            }));
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.SetPipelineState(&pso);
            list.SetGraphicsRootSignature(&self.root);
            list.SetGraphicsRoot32BitConstants(0, 16, mvp.as_ptr() as *const c_void, 0);
            list.SetGraphicsRootDescriptorTable(1, self.heap.GetGPUDescriptorHandleForHeapStart());
            list.OMSetBlendFactor(Some(&[0.0; 4]));
        }

        let (mut vtx_base, mut idx_base) = (0usize, 0usize);
        for dl in draw.draw_lists() {
            for cmd in dl.commands() {
                if let DrawCmd::Elements {
                    count,
                    cmd_params:
                        DrawCmdParams {
                            clip_rect,
                            vtx_offset,
                            idx_offset,
                            ..
                        },
                } = cmd
                {
                    let rect = RECT {
                        left: (clip_rect[0] - l) as i32,
                        top: (clip_rect[1] - t) as i32,
                        right: (clip_rect[2] - l) as i32,
                        bottom: (clip_rect[3] - t) as i32,
                    };
                    if rect.right <= rect.left || rect.bottom <= rect.top {
                        continue;
                    }
                    unsafe {
                        list.RSSetScissorRects(&[rect]);
                        list.DrawIndexedInstanced(
                            count as u32,
                            1,
                            (idx_base + idx_offset) as u32,
                            (vtx_base + vtx_offset) as i32,
                            0,
                        );
                    }
                }
            }
            vtx_base += dl.vtx_buffer().len();
            idx_base += dl.idx_buffer().len();
        }
        Ok(())
    }
}
