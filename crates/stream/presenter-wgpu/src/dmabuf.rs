//! Linux-only EGL import. Producer synchronization and surface ownership live
//! in media::DmabufFrame; the presenter retains that frame through GPU completion.
use anyhow::{ensure, Context, Result};
use glow::HasContext;
use media::DmabufFrame;
use std::{ffi::c_void, os::fd::AsRawFd, ptr};

type CreateImage = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u32,
    *mut c_void,
    *const i32,
) -> *mut c_void;
type DestroyImage = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type BindImage = unsafe extern "system" fn(u32, *mut c_void);
const NV12: u32 = u32::from_le_bytes(*b"NV12");
const FORMATS: [u32; 2] = [u32::from_le_bytes(*b"R8  "), u32::from_le_bytes(*b"GR88")];
const MOD_INVALID: u64 = (1u64 << 56) - 1;

fn validate(frame: &DmabufFrame) -> Result<()> {
    let image = &frame.image;
    ensure!(image.fourcc == NV12, "DMA-BUF must be NV12");
    ensure!(
        frame.width >= 2 && frame.height >= 2 && frame.width % 2 == 0 && frame.height % 2 == 0,
        "DMA-BUF visible dimensions must be positive and even"
    );
    ensure!(
        image.allocation_width >= u32::from(frame.width)
            && image.allocation_height >= u32::from(frame.height)
            && image.allocation_width <= 4096
            && image.allocation_height <= 4096
            && image.allocation_width % 2 == 0
            && image.allocation_height % 2 == 0,
        "invalid DMA-BUF allocation dimensions"
    );
    ensure!(
        !image.objects.is_empty() && image.objects.len() <= 4,
        "invalid DMA-BUF object count"
    );
    for (p, plane) in image.planes.iter().enumerate() {
        let object = image
            .objects
            .get(plane.object_index as usize)
            .context("DMA-BUF plane object index")?;
        ensure!(
            plane.fourcc == FORMATS[p],
            "unsupported DMA-BUF plane {p} format {:#x}",
            plane.fourcc
        );
        ensure!(
            plane.stride >= image.allocation_width
                && plane.stride <= i32::MAX as u32
                && u64::from(plane.offset) < object.size
                && plane.offset <= i32::MAX as u32,
            "invalid DMA-BUF plane {p} layout"
        );
        // Non-linear layouts are driver-validated; a linear image must fit fully.
        if object.modifier == 0 {
            let rows = image.allocation_height >> p;
            let end = u64::from(plane.offset)
                + u64::from(rows - 1) * u64::from(plane.stride)
                + u64::from(image.allocation_width);
            ensure!(
                end <= object.size,
                "linear DMA-BUF plane {p} exceeds allocation"
            );
        }
    }
    Ok(())
}

pub(super) fn import(device: &wgpu::Device, frame: &DmabufFrame) -> Result<[wgpu::Texture; 2]> {
    validate(frame)?;
    Ok([
        import_plane(device, frame, 0)?,
        import_plane(device, frame, 1)?,
    ])
}

fn import_plane(device: &wgpu::Device, frame: &DmabufFrame, p: usize) -> Result<wgpu::Texture> {
    let image = &frame.image;
    let plane = image.planes[p];
    let object = &image.objects[plane.object_index as usize];
    let desc = wgpu::TextureDescriptor {
        label: Some("dmabuf-plane"),
        size: wgpu::Extent3d {
            width: image.allocation_width >> p,
            height: image.allocation_height >> p,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: [wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm][p],
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    // Never call a wgpu operation while its HAL device lock is held.
    let raw = unsafe {
        device.as_hal::<wgpu::hal::api::Gles, _, _>(|hal| -> Result<_> {
            let hal = hal.context("DMA-BUF presentation requires the GLES backend")?;
            let context = hal.context();
            let egl = context.egl_instance().context("missing EGL instance")?;
            let display = *context.raw_display().context("missing EGL display")?;
            let extensions = egl.query_string(Some(display), 0x3055)?.to_str()?;
            ensure!(
                extensions
                    .split_whitespace()
                    .any(|e| e == "EGL_EXT_image_dma_buf_import"),
                "EGL DMA-BUF import extension missing"
            );
            let modifiers = extensions
                .split_whitespace()
                .any(|e| e == "EGL_EXT_image_dma_buf_import_modifiers");
            ensure!(
                object.modifier == MOD_INVALID || modifiers,
                "EGL DMA-BUF modifiers extension missing"
            );
            let create: CreateImage = std::mem::transmute(
                egl.get_proc_address("eglCreateImageKHR")
                    .context("eglCreateImageKHR")?,
            );
            let destroy: DestroyImage = std::mem::transmute(
                egl.get_proc_address("eglDestroyImageKHR")
                    .context("eglDestroyImageKHR")?,
            );
            let bind: BindImage = std::mem::transmute(
                egl.get_proc_address("glEGLImageTargetTexture2DOES")
                    .context("glEGLImageTargetTexture2DOES")?,
            );
            let mut attrs = vec![
                0x3057,
                desc.size.width as i32,
                0x3056,
                desc.size.height as i32,
                0x3271,
                plane.fourcc as i32,
                0x3272,
                object.fd.as_raw_fd(),
                0x3273,
                plane.offset as i32,
                0x3274,
                plane.stride as i32,
            ];
            if object.modifier != MOD_INVALID {
                attrs.extend([
                    0x3443,
                    object.modifier as i32,
                    0x3444,
                    (object.modifier >> 32) as i32,
                ]);
            }
            attrs.push(0x3038); // EGL_NONE
            let gl = context.lock();
            ensure!(
                gl.supported_extensions().contains("GL_OES_EGL_image"),
                "GL_OES_EGL_image missing"
            );
            let imported = create(
                display.as_ptr(),
                ptr::null_mut(),
                0x3270,
                ptr::null_mut(),
                attrs.as_ptr(),
            );
            ensure!(
                !imported.is_null(),
                "eglCreateImageKHR failed for plane {p}: {:?}",
                egl.get_error()
            );
            let texture = match gl.create_texture() {
                Ok(texture) => texture,
                Err(err) => {
                    destroy(display.as_ptr(), imported);
                    anyhow::bail!("GL texture creation: {err}");
                }
            };
            let previous = gl.get_parameter_i32(glow::TEXTURE_BINDING_2D) as u32;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            bind(glow::TEXTURE_2D, imported);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            let error = gl.get_error();
            gl.bind_texture(
                glow::TEXTURE_2D,
                std::num::NonZeroU32::new(previous).map(glow::NativeTexture),
            );
            // The GL texture sibling retains the EGL image's storage after destroy.
            destroy(display.as_ptr(), imported);
            if error != glow::NO_ERROR {
                gl.delete_texture(texture);
                anyhow::bail!("EGL image plane {p} binding failed: GL {error:#x}");
            }
            Ok(hal.texture_from_raw(
                texture.0,
                &wgpu::hal::TextureDescriptor {
                    label: desc.label,
                    size: desc.size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: desc.dimension,
                    format: desc.format,
                    usage: wgpu::hal::TextureUses::RESOURCE,
                    memory_flags: wgpu::hal::MemoryFlags::empty(),
                    view_formats: vec![],
                },
                None,
            ))
        })
    }?;
    // Same device, matching descriptor, initialized by VAAPI before export.
    Ok(unsafe { device.create_texture_from_hal::<wgpu::hal::api::Gles>(raw, &desc) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use media::{DmabufImage, DmabufObject, DmabufPlane};
    use std::{fs::File, sync::Arc};

    fn descriptor() -> DmabufFrame {
        DmabufFrame {
            width: 66,
            height: 50,
            image: Arc::new(DmabufImage {
                // Validation only: import is never called on this fixture FD.
                objects: vec![DmabufObject {
                    fd: File::open("/dev/null").unwrap().into(),
                    size: 80 * 64 * 3 / 2,
                    modifier: 0,
                }],
                planes: [
                    DmabufPlane {
                        object_index: 0,
                        offset: 0,
                        stride: 80,
                        fourcc: FORMATS[0],
                    },
                    DmabufPlane {
                        object_index: 0,
                        offset: 80 * 64,
                        stride: 80,
                        fourcc: FORMATS[1],
                    },
                ],
                allocation_width: 80,
                allocation_height: 64,
                fourcc: NV12,
                lease: Arc::new(()),
            }),
        }
    }

    #[test]
    fn validates_crop_and_linear_bounds_before_any_driver_call() {
        assert!(validate(&descriptor()).is_ok());
        for case in 0..12 {
            let mut frame = descriptor();
            let image = Arc::get_mut(&mut frame.image).unwrap();
            match case {
                0 => image.fourcc = 0,
                1 => frame.width = 65,
                2 => frame.height = 0,
                3 => image.allocation_height = 48,
                4 => image.allocation_width = 4098,
                5 => image.objects.clear(),
                6 => image.planes[1].object_index = 1,
                7 => image.planes[1].fourcc = FORMATS[0],
                8 => image.planes[0].stride = 79,
                9 => image.planes[0].stride = u32::MAX,
                10 => image.planes[1].offset = image.objects[0].size as u32,
                11 => image.objects[0].size -= 1,
                _ => unreachable!(),
            }
            assert!(validate(&frame).is_err(), "invalid descriptor case {case}");
        }
    }
}
