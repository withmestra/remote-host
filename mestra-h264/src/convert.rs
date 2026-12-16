// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Small, dependency-free converters to NV12 (BT.601 limited range, the MFT default).
//! Plain Rust, not tuned; RustDesk already converts with libyuv before the seam, so the
//! production path feeds NV12 or I420 and never touches `bgra_to_nv12`.

use crate::Error;

fn check(len: usize, want: usize) -> Result<(), Error> {
    if len < want {
        Err(Error::Frame(format!("frame is {len} bytes, need {want}")))
    } else {
        Ok(())
    }
}

/// I420 (Y, U, V planes, tightly packed) to NV12 into `dst`.
pub fn i420_to_nv12(src: &[u8], w: usize, h: usize, dst: &mut Vec<u8>) -> Result<(), Error> {
    let ysz = w * h;
    let csz = ysz / 4;
    check(src.len(), ysz + 2 * csz)?;
    dst.clear();
    dst.extend_from_slice(&src[..ysz]);
    let (u, v) = (&src[ysz..ysz + csz], &src[ysz + csz..ysz + 2 * csz]);
    for i in 0..csz {
        dst.push(u[i]);
        dst.push(v[i]);
    }
    Ok(())
}

/// BGRA (stride in bytes) to NV12, chroma averaged over each 2x2 block.
pub fn bgra_to_nv12(src: &[u8], w: usize, h: usize, stride: usize, dst: &mut Vec<u8>) -> Result<(), Error> {
    if w % 2 != 0 || h % 2 != 0 || stride < w * 4 {
        return Err(Error::Frame("odd size or short stride".into()));
    }
    check(src.len(), stride * (h - 1) + w * 4)?;
    dst.clear();
    dst.resize(w * h * 3 / 2, 0);
    let (yp, uv) = dst.split_at_mut(w * h);
    let px = |x: usize, y: usize| {
        let o = y * stride + x * 4;
        (src[o + 2] as i32, src[o + 1] as i32, src[o] as i32)
    };
    for y in 0..h {
        for x in 0..w {
            let (r, g, b) = px(x, y);
            yp[y * w + x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(0, 255) as u8;
        }
    }
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = px(x + dx, y + dy);
                r += p.0;
                g += p.1;
                b += p.2;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let o = (y / 2) * w + x;
            uv[o] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv[o + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i420_interleaves() {
        // 4x2: Y=8, U=2, V=2
        let src = [1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 20, 21];
        let mut d = Vec::new();
        i420_to_nv12(&src, 4, 2, &mut d).unwrap();
        assert_eq!(d, [1, 2, 3, 4, 5, 6, 7, 8, 10, 20, 11, 21]);
        assert!(i420_to_nv12(&src[..5], 4, 2, &mut d).is_err());
    }

    #[test]
    fn bgra_white_black_red() {
        let mut d = Vec::new();
        let white = [255u8; 2 * 2 * 4];
        bgra_to_nv12(&white, 2, 2, 8, &mut d).unwrap();
        assert_eq!(&d[..4], &[235; 4]);
        assert_eq!(&d[4..], &[128, 128]);
        let black: Vec<u8> = [0, 0, 0, 255].repeat(4);
        bgra_to_nv12(&black, 2, 2, 8, &mut d).unwrap();
        assert_eq!(&d[..4], &[16; 4]);
        let red: Vec<u8> = [0, 0, 255, 255].repeat(4);
        bgra_to_nv12(&red, 2, 2, 8, &mut d).unwrap();
        assert_eq!(d[0], 82);
        assert!(d[5] > 200 && d[4] < 100); // V high, U low
    }

    #[test]
    fn bgra_honours_stride_and_rejects_short() {
        let mut d = Vec::new();
        // 2x2, stride 12: padding bytes (0xFF) after each row must be ignored
        let mut src = vec![0u8; 24]; // black pixels
        src[8..12].fill(0xFF);
        src[20..24].fill(0xFF);
        bgra_to_nv12(&src, 2, 2, 12, &mut d).unwrap();
        assert_eq!(&d[..4], &[16; 4]);
        assert!(bgra_to_nv12(&src[..10], 2, 2, 12, &mut d).is_err());
        assert!(bgra_to_nv12(&src, 2, 2, 4, &mut d).is_err());
    }
}
