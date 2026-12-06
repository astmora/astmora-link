//! Explicit hardware gate: VAAPI export -> EGL import -> production shader ->
//! RGBA readback. Readback is test-only, never a media fallback.
use super::*;
use media::{CpuNv12, VideoDecoder, VideoEncoder};

pub(super) fn fixture(w: u16, h: u16, index: u8) -> Vec<u8> {
    let (w, h) = (usize::from(w), usize::from(h));
    let mut bytes = vec![0; w * h * 3 / 2];
    for y in 0..h {
        for x in 0..w {
            bytes[y * w + x] = 40 + 40 * (x >= w / 2) as u8 + 80 * (y >= h / 2) as u8 + index;
        }
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            let off = w * h + y * w + x * 2;
            bytes[off] = 75 + 15 * (x >= w / 4) as u8 + 25 * (y >= h / 4) as u8 + index;
            bytes[off + 1] = 175 - 15 * (x >= w / 4) as u8 - 25 * (y >= h / 4) as u8 - index;
        }
    }
    bytes
}

/// Match `sample_chroma`: H.264/MPEG-2 4:2:0 left-sited x (-0.25), center y (-0.5),
/// bilinear tap of the half-resolution chroma plane with edges clamped.
fn chroma_bilinear(data: &[u8], w: usize, h: usize, x: usize, y: usize) -> (f32, f32) {
    let (uv_w, uv_h) = (w / 2, h / 2);
    let px = (x as f32 + 0.5) / w as f32 * uv_w as f32 - 0.25;
    let py = (y as f32 + 0.5) / h as f32 * uv_h as f32 - 0.5;
    let bx = px.floor() as i32;
    let by = py.floor() as i32;
    let (fx, fy) = (px - bx as f32, py - by as f32);
    let at = |ix: i32, iy: i32| {
        let cx = ix.clamp(0, uv_w as i32 - 1) as usize;
        let cy = iy.clamp(0, uv_h as i32 - 1) as usize;
        let off = w * h + cy * w + cx * 2;
        (f32::from(data[off]), f32::from(data[off + 1]))
    };
    let mix = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let (u00, v00) = at(bx, by);
    let (u10, v10) = at(bx + 1, by);
    let (u01, v01) = at(bx, by + 1);
    let (u11, v11) = at(bx + 1, by + 1);
    let u = mix(mix(u00, u10, fx), mix(u01, u11, fx), fy);
    let v = mix(mix(v00, v10, fx), mix(v01, v11, fx), fy);
    ((u - 128.0) / 224.0, (v - 128.0) / 224.0)
}

fn read_rgb(device: &wgpu::Device, queue: &wgpu::Queue, frame: &media::DmabufFrame) -> Vec<u8> {
    let (w, h) = (u32::from(frame.width), u32::from(frame.height));
    let textures = dmabuf::import(device, frame).unwrap();
    let views = textures
        .each_ref()
        .map(|t| t.create_view(&Default::default()));
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("test-production-nv709"),
        source: wgpu::ShaderSource::Wgsl(
            format!("const VISIBLE_SIZE: vec2f = vec2f({w}.0, {h}.0);\n{SHADER}").into(),
        ),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("test-nv709-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });
    let uv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("test-nv709-uv-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: std::num::NonZeroU64::new(16),
            },
            count: None,
        }],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("test-nv709-pl"),
        bind_group_layouts: &[&bgl, &uv_bgl],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&pl),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview: None,
        cache: None,
    });
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&views[0]),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&views[1]),
            },
        ],
    });
    let uv_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test-nv709-uv"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let init_uv: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    let init_uv_bytes: [u8; 16] = unsafe { std::mem::transmute(init_uv) };
    queue.write_buffer(&uv_buf, 0, &init_uv_bytes);
    let uv_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &uv_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uv_buf.as_entire_binding(),
        }],
    });
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let stride = (w * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(stride * h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let view = target.create_view(&Default::default());
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.set_bind_group(1, &uv_bg, &[]);
        pass.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(enc.finish()));
    let (tx, rx) = std::sync::mpsc::channel();
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            tx.send(result).unwrap();
        });
    device.poll(wgpu::Maintain::Wait);
    rx.recv().unwrap().unwrap();
    let mapped = buffer.slice(..).get_mapped_range();
    let rgb = mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..w as usize * 4].to_vec())
        .collect();
    drop(mapped);
    buffer.unmap();
    rgb
}

#[test]
#[ignore = "requires explicit MORADESK_TEST_VA_DEVICE and hardware EGL; run without DISPLAY/WAYLAND_DISPLAY"]
fn vaapi_egl_pixels_crop_and_retained_surface() {
    let node = std::env::var("MORADESK_TEST_VA_DEVICE").expect("explicit VAAPI device");
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::GL,
        ..Default::default()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    eprintln!("hardware pixel gate: {:?}", adapter.get_info());
    assert_ne!(adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
            .unwrap();
    for (w, h) in [(66, 50), (1920, 1080)] {
        let mut encoder =
            vaapi::Encoder::new(vaapi::Backend::LibX264, w, h, 120, 50_000_000).unwrap();
        let mut gpu = vaapi::Decoder::with_dmabuf(w, h, Some(&node)).unwrap();
        let mut cpu = vaapi::Decoder::new(vaapi::DecodeBackend::Software, w, h).unwrap();
        let mut retained = Vec::new();
        for index in 0..3 {
            let au = encoder
                .encode(
                    GpuFrame::CpuNv12(CpuNv12 {
                        data: Arc::new(fixture(w, h, index)),
                        width: w,
                        height: h,
                    }),
                    FrameMeta {
                        frame_id: u64::from(index),
                        pts_us: u64::from(index) * 8333,
                        idr: index == 0,
                    },
                    index == 0,
                )
                .unwrap();
            gpu.push(&au).unwrap();
            cpu.push(&au).unwrap();
            let (GpuFrame::Dmabuf(frame), meta) = gpu.take_frame().unwrap().unwrap() else {
                panic!("GPU output")
            };
            let (GpuFrame::CpuNv12(reference), cpu_meta) = cpu.take_frame().unwrap().unwrap()
            else {
                panic!("CPU reference")
            };
            assert_eq!(meta.frame_id, cpu_meta.frame_id);
            retained.push((frame, reference));
        }
        drop(gpu);
        let mut maximum = 0;
        for (frame, reference) in &retained {
            let actual = read_rgb(&device, &queue, frame);
            for (i, pixel) in actual.chunks_exact(4).enumerate() {
                let (x, y) = (i % usize::from(w), i / usize::from(w));
                let yl = (f32::from(reference.data[i]) - 16.0) / 219.0;
                let (u, v) = chroma_bilinear(&reference.data, usize::from(w), usize::from(h), x, y);
                let expected = [
                    yl + 1.5748 * v,
                    yl - 0.1873 * u - 0.4681 * v,
                    yl + 1.8556 * u,
                ];
                for c in 0..3 {
                    let error =
                        pixel[c].abs_diff((expected[c].clamp(0.0, 1.0) * 255.0).round() as u8);
                    maximum = maximum.max(error);
                    assert!(
                        error <= 2,
                        "{w}x{h} pixel ({x},{y}) channel {c}: {pixel:?} expected {expected:?}, error {error}"
                    );
                }
                assert_eq!(pixel[3], 255);
            }
        }
        eprintln!(
            "PIXEL_GATE visible={w}x{h} allocation={}x{} retained_frames={} max_rgb_error={maximum}",
            retained[0].0.image.allocation_width,
            retained[0].0.image.allocation_height,
            retained.len()
        );
    }
}

#[test]
#[ignore = "requires explicit MORADESK_TEST_VA_DEVICE and hardware EGL; run without DISPLAY/WAYLAND_DISPLAY"]
fn second_plane_egl_failure_releases_first_import_and_surface() {
    use std::{fs::File, os::fd::AsRawFd};

    let node = std::env::var("MORADESK_TEST_VA_DEVICE").expect("explicit VAAPI device");
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::GL,
        ..Default::default()
    });
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .unwrap();
    assert_ne!(adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let (device, _queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
            .unwrap();
    let mut encoder = vaapi::Encoder::new(vaapi::Backend::LibX264, 66, 50, 120, 2_000_000).unwrap();
    let au = encoder
        .encode(
            GpuFrame::CpuNv12(CpuNv12 {
                data: Arc::new(fixture(66, 50, 0)),
                width: 66,
                height: 50,
            }),
            FrameMeta {
                idr: true,
                ..Default::default()
            },
            true,
        )
        .unwrap();
    let mut decoder = vaapi::Decoder::with_dmabuf(66, 50, Some(&node)).unwrap();
    decoder.push(&au).unwrap();
    let (GpuFrame::Dmabuf(mut frame), _) = decoder.take_frame().unwrap().unwrap() else {
        panic!("DMA-BUF output expected")
    };
    drop(decoder);

    let image = Arc::get_mut(&mut frame.image).unwrap();
    let original_index = image.planes[1].object_index;
    let original_object = &image.objects[original_index as usize];
    let invalid = media::DmabufObject {
        fd: File::open("/dev/null").unwrap().into(),
        size: original_object.size,
        modifier: original_object.modifier,
    };
    image.planes[1].object_index = image.objects.len() as u32;
    image.objects.push(invalid);
    let live_textures = || {
        instance
            .generate_report()
            .unwrap()
            .hub
            .textures
            .num_kept_from_user
    };
    let baseline = live_textures();
    for _ in 0..16 {
        // Descriptor validation succeeds; Y imports from a real DMA-BUF, but
        // UV reaches EGL with a non-DMA-BUF FD. The first texture must unwind.
        let err = dmabuf::import(&device, &frame).unwrap_err();
        assert!(err.to_string().contains("plane 1"), "{err:#}");
        device.poll(wgpu::Maintain::Wait);
        assert_eq!(
            live_textures(),
            baseline,
            "partial import retained a texture"
        );
    }
    Arc::get_mut(&mut frame.image).unwrap().planes[1].object_index = original_index;
    drop(dmabuf::import(&device, &frame).expect("valid import after repeated failures"));
    device.poll(wgpu::Maintain::Wait);
    assert_eq!(live_textures(), baseline);
    let weak_image = Arc::downgrade(&frame.image);
    let weak_lease = Arc::downgrade(&frame.image.lease);
    let fds: Vec<_> = frame
        .image
        .objects
        .iter()
        .map(|o| o.fd.as_raw_fd())
        .collect();
    drop(frame);
    assert!(weak_image.upgrade().is_none());
    assert!(weak_lease.upgrade().is_none());
    for fd in fds {
        assert!(!std::path::Path::new(&format!("/proc/self/fd/{fd}")).exists());
    }
    eprintln!(
        "IMPORT_FAILURE_GATE repetitions=16 live_textures={baseline} recovery=true fds_closed=true lease_released=true"
    );
}
