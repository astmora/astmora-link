use super::*;
use std::sync::Arc;

// Odd macroblock alignment exercises FFmpeg's padded Y/U/V/NV12 strides.
const WIDTH: u16 = 66;
const HEIGHT: u16 = 50;

extern "C" {
    fn mlv_decoder_download_state(
        d: *const MlvDecoder,
        width: *mut c_int,
        height: *mut c_int,
        allocations: *mut usize,
    ) -> c_int;
}

fn download_state(decoder: &Decoder) -> (bool, i32, i32, usize) {
    let (mut width, mut height, mut allocations) = (0, 0, 0);
    let ready = unsafe {
        mlv_decoder_download_state(decoder.raw, &mut width, &mut height, &mut allocations)
    };
    assert!(ready >= 0);
    (ready == 1, width, height, allocations)
}

fn decoder(width: u16, height: u16) -> Decoder {
    match std::env::var("MORADESK_TEST_VA_DEVICE") {
        Ok(device) => Decoder::with_device(DecodeBackend::VAAPI, width, height, Some(&device)),
        Err(_) => Decoder::new(DecodeBackend::Software, width, height),
    }
    .unwrap()
}

fn encoder() -> Encoder {
    Encoder::new(Backend::LibX264, WIDTH, HEIGHT, 120, 2_000_000).unwrap()
}

fn fixture(index: u8) -> Vec<u8> {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let mut bytes = vec![0; w * h * 3 / 2];
    for y in 0..h {
        for x in 0..w {
            bytes[y * w + x] = 40 + 40 * (x >= 32) as u8 + 80 * (y >= 32) as u8 + index;
        }
    }
    for y in 0..h / 2 {
        for x in 0..w / 2 {
            let uv = w * h + y * w + x * 2;
            bytes[uv] = 75 + 15 * (x >= 16) as u8 + 25 * (y >= 16) as u8 + index;
            bytes[uv + 1] = 175 - 15 * (x >= 16) as u8 - 25 * (y >= 16) as u8 - index;
        }
    }
    bytes
}

fn encode(encoder: &mut Encoder, index: u8) -> EncodedAu {
    encoder
        .encode(
            GpuFrame::CpuNv12(CpuNv12 {
                data: Arc::new(fixture(index)),
                width: WIDTH,
                height: HEIGHT,
            }),
            FrameMeta {
                frame_id: 1000 + index as u64 * 3,
                pts_us: 123_456 + index as u64 * 8333,
                idr: false,
            },
            false,
        )
        .unwrap()
}

fn pixels_match(bytes: &[u8], index: u8) {
    let expected = fixture(index);
    assert_eq!(bytes.len(), expected.len());
    let max_error = bytes
        .iter()
        .zip(expected)
        .map(|(&a, b)| a.abs_diff(b))
        .max()
        .unwrap();
    assert!(max_error <= 6, "decoded pixel error {max_error}");
}

fn output(decoder: &mut Decoder, au: &EncodedAu) -> CpuNv12 {
    decoder.push(au).unwrap();
    let (frame, meta) = decoder.take_frame().unwrap().expect("one-in/one-out");
    assert_eq!(meta.frame_id, au.meta.frame_id);
    assert_eq!(meta.pts_us, au.meta.pts_us);
    assert_eq!(meta.idr, au.meta.idr);
    let GpuFrame::CpuNv12(frame) = frame else {
        panic!("explicit compact NV12 transition path expected");
    };
    assert_eq!((frame.width, frame.height), (WIDTH, HEIGHT));
    frame
}

#[test]
#[ignore = "requires MORADESK_TEST_VA_DEVICE and a VAAPI DRM device"]
fn dmabuf_retains_surfaces_across_threads_without_cpu_download() {
    use std::os::fd::AsRawFd;
    let device = std::env::var("MORADESK_TEST_VA_DEVICE").expect("explicit VAAPI test device");
    let mut decoder = Decoder::with_dmabuf(WIDTH, HEIGHT, Some(&device)).unwrap();
    let mut encoder = encoder();
    let mut held = Vec::new();
    for index in 0..12 {
        let au = encode(&mut encoder, index);
        decoder.push(&au).unwrap();
        let (frame, meta) = decoder.take_frame().unwrap().unwrap();
        assert_eq!(meta.frame_id, au.meta.frame_id);
        let GpuFrame::Dmabuf(frame) = frame else {
            panic!("DMA-BUF expected")
        };
        assert_eq!((frame.width, frame.height), (WIDTH, HEIGHT));
        assert_eq!(frame.image.fourcc, u32::from_le_bytes(*b"NV12"));
        assert_eq!(download_state(&decoder), (false, 0, 0, 0));
        assert_eq!(decoder.output.cached_buffers(), 0);
        held.push(frame);
    }
    let weak = Arc::downgrade(&held[0].image);
    drop(decoder);
    std::thread::spawn(move || {
        for frame in &held {
            for object in &frame.image.objects {
                assert!(
                    std::path::Path::new(&format!("/proc/self/fd/{}", object.fd.as_raw_fd()))
                        .exists()
                );
            }
        }
    })
    .join()
    .unwrap();
    assert!(
        weak.upgrade().is_none(),
        "surface lease released with final frame"
    );
}

#[test]
fn pixels_metadata_and_retained_frames_survive_eviction_and_decoder_drop() {
    let mut encoder = encoder();
    let mut decoder = decoder(WIDTH, HEIGHT);
    let held: Vec<_> = (0..12)
        .map(|index| {
            let frame = output(&mut decoder, &encode(&mut encoder, index));
            pixels_match(&frame.data, index);
            let snapshot = frame.data.as_ref().clone();
            (frame.clone(), snapshot)
        })
        .collect();
    assert_eq!(decoder.output.cached_buffers(), 4);
    drop(decoder);
    std::thread::spawn(move || {
        for (frame, snapshot) in held {
            assert_eq!(frame.data.as_slice(), snapshot);
        }
    })
    .join()
    .unwrap();
}

#[test]
fn empty_reads_allocate_no_pixel_storage_and_released_frames_are_reused() {
    let mut encoder = encoder();
    let mut decoder = decoder(WIDTH, HEIGHT);
    for _ in 0..256 {
        assert!(decoder.take_frame().unwrap().is_none());
    }
    assert_eq!(decoder.output.cached_buffers(), 0);
    let first = output(&mut decoder, &encode(&mut encoder, 0));
    let pointer = first.data.as_ptr();
    drop(first);
    assert!(decoder.take_frame().unwrap().is_none());
    let second = output(&mut decoder, &encode(&mut encoder, 1));
    assert_eq!(second.data.as_ptr(), pointer);
    pixels_match(&second.data, 1);
    let third = output(&mut decoder, &encode(&mut encoder, 2));
    assert_ne!(third.data.as_ptr(), pointer);
    pixels_match(&second.data, 1);
    pixels_match(&third.data, 2);
}

#[test]
fn ffi_copy_checks_readiness_exact_size_and_destination_before_writing() {
    let mut encoder = encoder();
    let mut decoder = decoder(WIDTH, HEIGHT);
    let len = WIDTH as usize * HEIGHT as usize * 3 / 2;
    let mut bytes = vec![0x5a; len + 16];
    let ptr = unsafe { bytes.as_mut_ptr().add(8) };
    assert!(unsafe { mlv_decoder_copy_nv12(decoder.raw, ptr, len) } < 0);
    decoder.push(&encode(&mut encoder, 0)).unwrap();
    let (mut pts, mut key) = (0, 0);
    assert_eq!(
        unsafe { mlv_decoder_receive(decoder.raw, &mut pts, &mut key) },
        1
    );
    for invalid_len in [0, len - 1, len + 1] {
        assert!(unsafe { mlv_decoder_copy_nv12(decoder.raw, ptr, invalid_len) } < 0);
    }
    assert!(unsafe { mlv_decoder_copy_nv12(decoder.raw, ptr::null_mut(), len) } < 0);
    assert_eq!(bytes, vec![0x5a; len + 16]);
    assert_eq!(unsafe { mlv_decoder_copy_nv12(decoder.raw, ptr, len) }, 0);
    assert_eq!(&bytes[..8], &[0x5a; 8]);
    assert_eq!(&bytes[len + 8..], &[0x5a; 8]);
    pixels_match(&bytes[8..len + 8], 0);
    let snapshot = bytes.clone();
    assert!(unsafe { mlv_decoder_copy_nv12(decoder.raw, ptr, len) } < 0);
    assert_eq!(
        unsafe { mlv_decoder_receive(decoder.raw, &mut pts, &mut key) },
        0
    );
    assert!(unsafe { mlv_decoder_copy_nv12(decoder.raw, ptr, len) } < 0);
    assert_eq!(bytes, snapshot);
}

#[test]
fn wrong_dimensions_and_unknown_pts_publish_no_storage() {
    let mut encoder = encoder();
    let au = encode(&mut encoder, 0);
    let mut wrong = decoder(WIDTH - 2, HEIGHT - 2);
    let rejected = wrong.push(&au).is_err() || wrong.take_frame().is_err();
    assert!(rejected);
    assert_eq!(wrong.output.cached_buffers(), 0);

    let mut decoder = decoder(WIDTH, HEIGHT);
    assert_eq!(
        unsafe { mlv_decoder_send(decoder.raw, au.data.as_ptr(), au.data.len(), 999) },
        0
    );
    assert!(decoder.take_frame().is_err());
    assert_eq!(decoder.output.cached_buffers(), 0);
    let next = output(&mut decoder, &encode(&mut encoder, 1));
    pixels_match(&next.data, 1);
}

#[test]
fn padded_download_storage_survives_empty_reads_and_is_reused() {
    let hardware = std::env::var_os("MORADESK_TEST_VA_DEVICE").is_some();
    let mut encoder = encoder();
    let mut decoder = decoder(WIDTH, HEIGHT);
    assert_eq!(download_state(&decoder), (false, 0, 0, 0));
    let mut held = Vec::new();
    for index in 0..12 {
        let frame = output(&mut decoder, &encode(&mut encoder, index));
        pixels_match(&frame.data, index);
        held.push((index, frame));
        let state = download_state(&decoder);
        if hardware {
            assert!(state.0);
            assert!(state.1 >= i32::from(WIDTH) && state.1 <= 128);
            assert!(state.2 >= i32::from(HEIGHT) && state.2 <= 64);
            assert!(state.1 > i32::from(WIDTH) || state.2 > i32::from(HEIGHT));
            assert_eq!(
                state.3, 1,
                "one full-allocation download buffer per decoder"
            );
        } else {
            assert_eq!(state, (false, 0, 0, 0));
        }
        for _ in 0..16 {
            assert!(decoder.take_frame().unwrap().is_none());
            assert_eq!(
                download_state(&decoder),
                state,
                "empty read retains storage"
            );
        }
    }
    drop(decoder);
    for (index, frame) in held {
        pixels_match(&frame.data, index);
    }
}
