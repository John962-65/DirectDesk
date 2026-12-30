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

fn copy_rows(dst: &mut [u8], src: &[u8], width: usize, stride: usize) {
    if stride == width {
        dst.copy_from_slice(&src[..dst.len()]);
    } else {
        for (out, row) in dst.chunks_exact_mut(width).zip(src.chunks_exact(stride)) {
            out.copy_from_slice(&row[..width]);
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
    output.resize(size, 0);
    let (luma, chroma) = output.split_at_mut(area);
    copy_rows(luma, y, width, y_stride);
    copy_rows(chroma, uv, width, uv_stride);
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
