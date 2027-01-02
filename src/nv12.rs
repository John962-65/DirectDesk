//! Native desktops can present two 8-bit planes without a full RGBA round trip.
//! FFmpeg's padded planes are only valid during its synchronous callback.
use crate::convert::NV12ToABGR;

fn dimensions(width: usize, height: usize) -> Option<usize> {
    if !(2..=16384).contains(&width)
        || !(2..=16384).contains(&height)
        || width % 2 != 0
        || height % 2 != 0
    {
        return None;
    }
    Some(width * height)
}

fn append_rows(output: &mut Vec<u8>, src: &[u8], width: usize, stride: usize, rows: usize) {
    if stride == width {
        output.extend_from_slice(&src[..width * rows]);
    } else {
        for row in src.chunks_exact(stride).take(rows) {
            output.extend_from_slice(&row[..width]);
        }
    }
}

pub(crate) fn pack(
    output: &mut Vec<u8>,
    width: usize,
    height: usize,
    y: &[u8],
    y_stride: usize,
    uv: &[u8],
    uv_stride: usize,
) -> bool {
    let Some(area) = dimensions(width, height) else {
        return false;
    };
    if y_stride < width
        || uv_stride < width
        || y.len() / y_stride < height
        || uv.len() / uv_stride < height / 2
    {
        return false;
    }
    let size = area + area / 2;
    if output
        .try_reserve(size.saturating_sub(output.len()))
        .is_err()
    {
        return false;
    }
    // Reuse the previous frame's capacity. Zero-filling before copying
    // would write another 12 MiB per 4K frame on the decode thread.
    output.clear();
    append_rows(output, y, width, y_stride, height);
    append_rows(output, uv, width, uv_stride, height / 2);
    true
}

// Convert this same frame if the native renderer cannot present it. The
// desktop might stay idle indefinitely after a single update.
pub fn to_rgba(packed: &[u8], width: usize, height: usize, output: &mut Vec<u8>) -> bool {
    let Some(area) = dimensions(width, height) else {
        return false;
    };
    if packed.len() != area + area / 2
        || output
            .try_reserve((area * 4).saturating_sub(output.len()))
            .is_err()
    {
        return false;
    }
    output.resize(area * 4, 0);
    let (y, uv) = packed.split_at(area);
    // SAFETY: tightly packed even dimensions and all three plane sizes
    // are checked above. The output does not alias either input plane.
    unsafe {
        NV12ToABGR(
            y.as_ptr(),
            width as i32,
            uv.as_ptr(),
            width as i32,
            output.as_mut_ptr(),
            (width * 4) as i32,
            width as i32,
            height as i32,
        ) == 0
    }
}

#[cfg(target_os = "linux")]
pub mod x11 {
    use crate::{x11::Rect, EncodeYuvFormat, Pixfmt};
    use std::convert::TryFrom;

    // The encoder alternates two buffers. Each spare is missing the current
    // damage and the damage applied to the other buffer on the last real grab.
    // A failed conversion or a format change always triggers a full conversion.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Damage {
        left: usize,
        top: usize,
        right: usize,
        bottom: usize,
    }

    impl Damage {
        pub fn local(origin: (i32, i32), changed: Rect, format: &EncodeYuvFormat) -> Option<Self> {
            if usize::from(changed.w) == format.w && usize::from(changed.h) == format.h {
                return None;
            }
            let x = usize::try_from(i32::from(changed.x).checked_sub(origin.0)?).ok()?;
            let y = usize::try_from(i32::from(changed.y).checked_sub(origin.1)?).ok()?;
            let right = (x + usize::from(changed.w)).next_multiple_of(2);
            let bottom = (y + usize::from(changed.h)).next_multiple_of(2);
            if right > format.w || bottom > format.h || changed.w == 0 || changed.h == 0 {
                return None;
            }
            // Each chroma pair covers a complete 2x2 block.
            Some(Self {
                left: x & !1,
                top: y & !1,
                right,
                bottom,
            })
        }

        #[cfg(feature = "hwcodec")]
        pub(crate) fn upload_region(self) -> [u32; 4] {
            [
                self.left as u32,
                self.top as u32,
                (self.right - self.left) as u32,
                (self.bottom - self.top) as u32,
            ]
        }

        pub fn union(self, other: Self) -> Self {
            Self {
                left: self.left.min(other.left),
                top: self.top.min(other.top),
                right: self.right.max(other.right),
                bottom: self.bottom.max(other.bottom),
            }
        }

        pub fn update(&self, bgra: &[u8], format: &EncodeYuvFormat, output: &mut [u8]) -> bool {
            let (w, h) = (format.w, format.h);
            let [y_pitch, uv_pitch, ..] = format.stride[..] else {
                return false;
            };
            if format.pixfmt != Pixfmt::NV12
                || w > 16384
                || h > 16384
                || w % 2 != 0
                || h % 2 != 0
                || self.right > w
                || self.bottom > h
                || w * h * 4 != bgra.len()
                || y_pitch < w
                || uv_pitch < w
                || y_pitch > 65536
                || uv_pitch > 65536
                || format.u < y_pitch * h
                || format.u > output.len()
                || output.len() - format.u < uv_pitch * (h / 2)
            {
                return false;
            }
            let width = self.right - self.left;
            let height = self.bottom - self.top;
            if width * height > w * h / 2 {
                return false;
            }
            let (y, uv) = output.split_at_mut(format.u);
            let stride = w * 4;
            let rows = &bgra[self.top * stride..self.bottom * stride];
            let y = &mut y[self.top * y_pitch..self.bottom * y_pitch];
            let uv = &mut uv[self.top / 2 * uv_pitch..self.bottom / 2 * uv_pitch];
            let convert = |bgra: &[u8], y: &mut [u8], uv: &mut [u8]| {
                // SAFETY: even, in-bounds 2x2 blocks with independent writable
                // planes. A chunk includes its entire first and last scanline.
                unsafe {
                    crate::ARGBToNV12(
                        bgra[self.left * 4..].as_ptr(),
                        stride as i32,
                        y[self.left..].as_mut_ptr(),
                        y_pitch as i32,
                        uv[self.left..].as_mut_ptr(),
                        uv_pitch as i32,
                        width as i32,
                        (bgra.len() / stride) as i32,
                    ) == 0
                }
            };
            if width * height >= 512 * 512 {
                if let Some(pool) = crate::convert::conversion_pool() {
                    use rayon::prelude::*;
                    let step = height
                        .div_ceil(pool.current_num_threads())
                        .next_multiple_of(2);
                    return pool.install(|| {
                        rows.par_chunks(step * stride)
                            .zip(y.par_chunks_mut(step * y_pitch))
                            .zip(uv.par_chunks_mut(step / 2 * uv_pitch))
                            .all(|((src, y), uv)| convert(src, y, uv))
                    });
                }
            }
            convert(rows, y, uv)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[cfg(feature = "hwcodec")]
        #[test]
        fn x11_encoder_borrows_only_the_requested_tightly_packed_bgra_frame() {
            use crate::{Frame, PixelBuffer};
            let mut layout = format();
            layout.pixfmt = Pixfmt::BGRA;
            layout.stride = vec![layout.w * 4];
            layout.u = 0;
            let data = vec![17; layout.w * layout.h * 4];
            let mut output = Vec::new();
            let mut scratch = Vec::new();
            let frame = Frame::PixelBuffer(PixelBuffer::new(&data, Pixfmt::BGRA, 64, 32));
            let input = frame.to(layout.clone(), &mut output, &mut scratch).unwrap();
            assert!(std::ptr::eq(input.yuv().unwrap(), data.as_slice()));
            assert!(output.is_empty() && scratch.is_empty());
            for (pixels, fmt, width, height) in [
                (&data[..], Pixfmt::RGBA, 64, 32),
                (&data[..], Pixfmt::BGRA, 32, 64),
                (&data[1..], Pixfmt::BGRA, 64, 32),
                (&data[..], Pixfmt::BGRA, 63, 32),
            ] {
                let frame = Frame::PixelBuffer(PixelBuffer::new(pixels, fmt, width, height));
                assert!(frame.to(layout.clone(), &mut output, &mut scratch).is_err());
            }
        }

        #[cfg(feature = "hwcodec")]
        #[test]
        fn x11_upload_clips_to_the_capture_origin_and_rejects_unsafe_rectangles() {
            let layout = format();
            let origin = (-64, 26);
            let patch = Rect {
                x: -61,
                y: 31,
                w: 12,
                h: 3,
            };
            let region = Damage::local(origin, patch, &layout).unwrap();
            assert_eq!(region.upload_region(), [2, 4, 14, 4]);
            for rect in [
                Rect { x: -65, ..patch },
                Rect { w: 0, ..patch },
                Rect { h: 31, ..patch },
                Rect { x: -1, ..patch },
                Rect {
                    x: -64,
                    y: 26,
                    w: 64,
                    h: 32,
                },
            ] {
                assert!(Damage::local(origin, rect, &layout).is_none());
            }
        }

        #[cfg(feature = "hwcodec")]
        #[test]
        #[ignore = "requires H.264 and HEVC on an NVIDIA GPU"]
        fn nvenc_recovery_frame_decodes_without_history() {
            use crate::{
                codec::{EncoderApi, EncoderCfg},
                hwcodec::{HwRamEncoder, HwRamEncoderConfig},
                EncodeInput,
            };
            use base::message_proto::video_frame::Union;
            use hwcodec::{
                ffmpeg::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA,
                ffmpeg_ram::decode::{DecodeContext, Decoder},
            };

            let (width, height) = (1920, 1080);
            for codec in ["h264", "hevc"] {
                let config = HwRamEncoderConfig {
                    name: format!("{codec}_nvenc"),
                    mc_name: None,
                    width,
                    height,
                    quality: 0.6,
                    keyframe_interval: None,
                    x11_upload: true,
                };
                let mut enc = HwRamEncoder::new(EncoderCfg::HWRAM(config), false).unwrap();
                assert_eq!(enc.yuvfmt().pixfmt, Pixfmt::BGRA);
                let mut pixels = vec![0; width * height * 4];
                for ms in [0, 17, 34, 51, 68] {
                    let recover = ms == 34 || ms == 68;
                    if recover {
                        assert!(enc.request_keyframe());
                    }
                    // Drop every packet preceding each recovery. Only the inner
                    // square changes. A second IDR uses the static replay path.
                    let input = if ms == 34 {
                        for y in 500..600 {
                            pixels[(y * width + 900) * 4..(y * width + 1000) * 4].fill(255);
                        }
                        EncodeInput::X11(&pixels, [900, 500, 100, 100])
                    } else {
                        EncodeInput::YUV(&pixels)
                    };
                    let frame = enc.encode_to_message(input, ms).unwrap();
                    let frames = match frame.union.unwrap() {
                        Union::H264s(v) | Union::H265s(v) => v.frames,
                        _ => panic!("unexpected codec"),
                    };
                    let packet = &frames[0];
                    assert_eq!(packet.pts, ms);
                    assert_eq!(packet.key, ms == 0 || recover);
                    if !recover {
                        continue;
                    }
                    let mut decoder = Decoder::new(DecodeContext {
                        name: codec.into(),
                        device_type: AV_HWDEVICE_TYPE_CUDA,
                        thread_count: 1,
                    })
                    .unwrap();
                    let output = &decoder.decode(&packet.data).unwrap()[0];
                    assert_eq!((output.width, output.height), (1920, 1080));
                    let luma = &output.data[0];
                    assert!(luma[550 * output.linesize[0] as usize + 950] > 200);
                    assert!(luma[0] < 40);
                }
            }
        }

        fn format() -> EncodeYuvFormat {
            EncodeYuvFormat {
                pixfmt: Pixfmt::NV12,
                w: 64,
                h: 32,
                stride: vec![80, 80],
                u: 80 * 32,
                v: 0,
            }
        }

        #[test]
        fn alternating_buffers_preserve_changes_and_chroma_on_an_offset_screen() {
            let layout = format();
            let origin = (-60, 12);
            let mut bgra = (0..layout.w * layout.h * 4)
                .map(|i| (i * 47 + i / 13) as u8)
                .collect::<Vec<_>>();
            let full = |image: &[u8]| {
                let captured = crate::PixelBuffer::new(image, Pixfmt::BGRA, layout.w, layout.h);
                let mut output = Vec::new();
                crate::convert_to_yuv(&captured, layout.clone(), &mut output, &mut Vec::new())
                    .unwrap();
                output
            };
            let mut buffers = [full(&bgra), Vec::new()];
            let mut last = None;
            // Odd origins and single-pixel writes can change a shared chroma pair.
            for (index, (x, y)) in [(1, 3), (20, 5), (17, 1), (54, 17), (63, 31)]
                .iter()
                .copied()
                .enumerate()
            {
                let changed = Rect {
                    x: x - 60,
                    y: y + 12,
                    w: 1,
                    h: 1,
                };
                let current = Damage::local(origin, changed, &layout).unwrap();
                let offset = (y as usize * layout.w + x as usize) * 4;
                bgra[offset..offset + 3].copy_from_slice(&[255, 2, 17]);
                let expected = full(&bgra);
                let spare = &mut buffers[(index + 1) % 2];
                if let Some(previous) = last {
                    assert!(current.union(previous).update(&bgra, &layout, spare));
                    assert_eq!(*spare, expected);
                } else {
                    *spare = expected;
                }
                last = Some(current);
            }
        }

        #[test]
        fn parallel_conversion_matches_full_frame_for_padded_odd_damage() {
            let layout = EncodeYuvFormat {
                pixfmt: Pixfmt::NV12,
                w: 1280,
                h: 720,
                stride: vec![1344, 1344],
                u: 1344 * 720,
                v: 0,
            };
            let rect = Rect {
                x: 111,
                y: 129,
                w: 677,
                h: 465,
            };
            let damage = Damage::local((0, 0), rect, &layout).unwrap();
            let mut pixels = vec![0; layout.w * layout.h * 4];
            let full = |image: &[u8]| {
                let frame = crate::PixelBuffer::new(image, Pixfmt::BGRA, layout.w, layout.h);
                let mut dest = Vec::new();
                crate::convert_to_yuv(&frame, layout.clone(), &mut dest, &mut Vec::new()).unwrap();
                dest
            };
            let mut actual = full(&pixels);
            for row in pixels.chunks_exact_mut(layout.w * 4).skip(129).take(465) {
                for (i, channel) in row[111 * 4..788 * 4].iter_mut().enumerate() {
                    *channel = (i * 77) as u8;
                }
            }
            assert!(damage.update(&pixels, &layout, &mut actual));
            assert!(actual == full(&pixels));
        }

        #[test]
        fn full_reads_invalid_rectangles_and_incomplete_buffers_force_full_conversion() {
            let layout = format();
            let full = Rect {
                x: 0,
                y: 0,
                w: 64,
                h: 32,
            };
            for region in [
                full,
                Rect {
                    x: -1,
                    w: 1,
                    ..full
                },
                Rect { h: 0, ..full },
                Rect { y: 1, w: 4, ..full },
            ] {
                assert!(Damage::local((0, 0), region, &layout).is_none());
            }
            let pixels = vec![0; layout.w * layout.h * 4];
            let partial = Damage::local((0, 0), Rect { w: 3, h: 3, ..full }, &layout).unwrap();
            let mut buffer = vec![0; layout.u * 3 / 2];
            assert!(!partial.update(&pixels, &layout, &mut buffer[1..]));
            assert!(!partial.update(&pixels[1..], &layout, &mut buffer));
            let invalid = EncodeYuvFormat {
                u: layout.u - 1,
                ..layout
            };
            assert!(!partial.update(&pixels, &invalid, &mut buffer));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_planes_omit_padding_and_keep_uv_order() {
        let mut frame = vec![0; 128];
        let y = [16, 235, 0, 0, 81, 81, 0, 0];
        assert!(pack(&mut frame, 2, 2, &y, 4, &[128, 128, 0, 0], 4));
        assert_eq!(frame, [16, 235, 81, 81, 128, 128]);
        let mut rgba = vec![];
        assert!(to_rgba(&frame, 2, 2, &mut rgba));
        assert_eq!(&rgba[..8], &[0, 0, 0, 255, 255, 255, 255, 255]);
        assert!(pack(&mut frame, 2, 2, &[81; 4], 2, &[90, 240], 2));
        assert!(to_rgba(&frame, 2, 2, &mut rgba));
        assert!(rgba[0] >= 250 && rgba[1] < 3 && rgba[2] < 3);
    }

    #[test]
    fn reused_planes_only_expose_the_visible_rows_after_resize() {
        let mut frame = vec![123; 32];
        let storage = frame.as_ptr();
        assert!(pack(&mut frame, 4, 2, &[17; 16], 4, &[128; 8], 4));
        assert_eq!(frame, [17, 17, 17, 17, 17, 17, 17, 17, 128, 128, 128, 128]);
        assert!(pack(&mut frame, 2, 2, &[41; 12], 4, &[200; 8], 4));
        assert_eq!(frame, [41, 41, 41, 41, 200, 200]);
        assert_eq!(frame.as_ptr(), storage);
    }

    #[test]
    fn reject_short_strides_odd_sizes_and_truncated_frames() {
        let mut out = vec![];
        assert!(!pack(&mut out, 2, 2, &[0; 4], 0, &[0; 2], 2));
        assert!(!pack(&mut out, 2, 2, &[0; 3], 2, &[0; 2], 2));
        assert!(!pack(&mut out, 2, 2, &[0; 4], 2, &[0; 3], 4));
        assert!(!pack(&mut out, 3, 2, &[0; 6], 3, &[0; 4], 4));
        assert!(!to_rgba(&[0; 5], 2, 2, &mut out));
        assert!(!to_rgba(&[], usize::MAX, 1, &mut out));
        assert!(out.is_empty());
    }
}
