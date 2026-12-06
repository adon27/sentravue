//! A minimal H.264 encoder that needs no codec library.
//!
//! It produces a standards-conforming Constrained Baseline stream:
//! - IDR pictures made of I_PCM macroblocks (raw samples, no compression),
//! - P pictures in which every macroblock is skipped (a repeat of the
//!   previous picture, a few bytes long).
//!
//! That gives real key frames and real non-key frames, which is what the
//! VMS needs to exercise depacketisation, key-frame gating and decoding.

/// MSB-first bit writer for RBSP data.
struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    filled: u8,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter { bytes: Vec::new(), current: 0, filled: 0 }
    }

    fn bit(&mut self, b: bool) {
        self.current = (self.current << 1) | b as u8;
        self.filled += 1;
        if self.filled == 8 {
            self.bytes.push(self.current);
            self.current = 0;
            self.filled = 0;
        }
    }

    fn bits(&mut self, value: u32, count: u8) {
        for i in (0..count).rev() {
            self.bit((value >> i) & 1 == 1);
        }
    }

    /// Unsigned Exp-Golomb.
    fn ue(&mut self, value: u32) {
        let v = value + 1;
        let len = 32 - v.leading_zeros() as u8;
        self.bits(0, len - 1);
        self.bits(v, len);
    }

    /// Signed Exp-Golomb.
    fn se(&mut self, value: i32) {
        self.ue(if value > 0 { (value as u32) * 2 - 1 } else { (-value) as u32 * 2 });
    }

    fn align_zero(&mut self) {
        while self.filled != 0 {
            self.bit(false);
        }
    }

    fn raw(&mut self, data: &[u8]) {
        debug_assert_eq!(self.filled, 0);
        self.bytes.extend_from_slice(data);
    }

    /// rbsp_trailing_bits: a stop bit, then zero bits to the byte boundary.
    fn trailing(mut self) -> Vec<u8> {
        self.bit(true);
        self.align_zero();
        self.bytes
    }
}

/// Builds a NAL unit: header byte plus payload with emulation prevention.
fn nal(header: u8, rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + rbsp.len() / 64 + 2);
    out.push(header);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

pub const PROFILE_IDC: u8 = 66;
pub const CONSTRAINTS: u8 = 0xC0;
pub const LEVEL_IDC: u8 = 31;

/// Sequence parameter set for `width` x `height` (multiples of 16).
pub fn sps(width: u32, height: u32) -> Vec<u8> {
    assert!(width.is_multiple_of(16) && height.is_multiple_of(16) && width > 0 && height > 0);
    let mut w = BitWriter::new();
    w.bits(PROFILE_IDC as u32, 8);
    w.bits(CONSTRAINTS as u32, 8);
    w.bits(LEVEL_IDC as u32, 8);
    w.ue(0); // seq_parameter_set_id
    w.ue(0); // log2_max_frame_num_minus4 -> 4-bit frame_num
    w.ue(2); // pic_order_cnt_type: output order equals decode order
    w.ue(1); // max_num_ref_frames
    w.bit(false); // gaps_in_frame_num_value_allowed_flag
    w.ue(width / 16 - 1);
    w.ue(height / 16 - 1);
    w.bit(true); // frame_mbs_only_flag
    w.bit(true); // direct_8x8_inference_flag
    w.bit(false); // frame_cropping_flag
    w.bit(false); // vui_parameters_present_flag
    nal(0x67, &w.trailing())
}

pub fn pps() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.ue(0); // pic_parameter_set_id
    w.ue(0); // seq_parameter_set_id
    w.bit(false); // entropy_coding_mode_flag (CAVLC)
    w.bit(false); // bottom_field_pic_order_in_frame_present_flag
    w.ue(0); // num_slice_groups_minus1
    w.ue(0); // num_ref_idx_l0_default_active_minus1
    w.ue(0); // num_ref_idx_l1_default_active_minus1
    w.bit(false); // weighted_pred_flag
    w.bits(0, 2); // weighted_bipred_idc
    w.se(0); // pic_init_qp_minus26
    w.se(0); // pic_init_qs_minus26
    w.se(0); // chroma_qp_index_offset
    w.bit(true); // deblocking_filter_control_present_flag
    w.bit(false); // constrained_intra_pred_flag
    w.bit(false); // redundant_pic_cnt_present_flag
    nal(0x68, &w.trailing())
}

/// A picture in planar YUV 4:2:0.
pub struct Yuv {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

/// IDR slice of I_PCM macroblocks covering the whole picture.
pub fn idr(picture: &Yuv, idr_pic_id: u32) -> Vec<u8> {
    let (mbw, mbh) = (picture.width as usize / 16, picture.height as usize / 16);
    let (w, cw) = (picture.width as usize, picture.width as usize / 2);
    let mut b = BitWriter::new();
    b.ue(0); // first_mb_in_slice
    b.ue(7); // slice_type: I (all slices of the picture)
    b.ue(0); // pic_parameter_set_id
    b.bits(0, 4); // frame_num
    b.ue(idr_pic_id);
    b.bit(false); // no_output_of_prior_pics_flag
    b.bit(false); // long_term_reference_flag
    b.se(0); // slice_qp_delta
    b.ue(1); // disable_deblocking_filter_idc
    for my in 0..mbh {
        for mx in 0..mbw {
            b.ue(25); // mb_type I_PCM
            b.align_zero(); // pcm_alignment_zero_bit
            for row in 0..16 {
                let start = (my * 16 + row) * w + mx * 16;
                b.raw(&picture.y[start..start + 16]);
            }
            for plane in [&picture.u, &picture.v] {
                for row in 0..8 {
                    let start = (my * 8 + row) * cw + mx * 8;
                    b.raw(&plane[start..start + 8]);
                }
            }
        }
    }
    nal(0x65, &b.trailing())
}

/// P slice in which every macroblock is skipped.
pub fn p_skip(width: u32, height: u32, frame_num: u32) -> Vec<u8> {
    let mbs = (width / 16) * (height / 16);
    let mut b = BitWriter::new();
    b.ue(0); // first_mb_in_slice
    b.ue(5); // slice_type: P (all slices of the picture)
    b.ue(0); // pic_parameter_set_id
    b.bits(frame_num & 0xF, 4);
    b.bit(false); // num_ref_idx_active_override_flag
    b.bit(false); // ref_pic_list_modification_flag_l0
    b.bit(false); // adaptive_ref_pic_marking_mode_flag
    b.se(0); // slice_qp_delta
    b.ue(1); // disable_deblocking_filter_idc
    b.ue(mbs); // mb_skip_run
    nal(0x41, &b.trailing())
}

/// Test picture: colour bars with a channel-specific tint, a channel
/// marker and a block whose position depends on `step`.
pub fn test_picture(width: u32, height: u32, variant: u32, step: u32) -> Yuv {
    const BARS: [(u8, u8, u8); 8] = [
        (180, 128, 128),
        (162, 44, 142),
        (131, 156, 44),
        (112, 72, 58),
        (84, 184, 198),
        (65, 100, 212),
        (35, 212, 114),
        (16, 128, 128),
    ];
    let (w, h) = (width as usize, height as usize);
    let mut y = vec![0u8; w * h];
    let mut u = vec![128u8; w * h / 4];
    let mut v = vec![128u8; w * h / 4];
    let shift = (variant % 8) as usize;
    for py in 0..h {
        for px in 0..w {
            let bar = (px * 8 / w + shift) % 8;
            // Lower third: grey ramp, so luminance errors are visible.
            y[py * w + px] = if py > h * 2 / 3 { (16 + px * 219 / w) as u8 } else { BARS[bar].0 };
        }
    }
    for py in 0..h / 2 {
        for px in 0..w / 2 {
            if py * 2 <= h * 2 / 3 {
                let bar = (px * 16 / w + shift) % 8;
                u[py * (w / 2) + px] = BARS[bar].1;
                v[py * (w / 2) + px] = BARS[bar].2;
            }
        }
    }
    // Moving block.
    let size = (h / 6).max(8);
    let travel = w - size;
    let bx = (step as usize * travel / 8) % travel.max(1);
    let by = h / 3;
    for py in by..(by + size).min(h) {
        for px in bx..bx + size {
            y[py * w + px] = 235;
        }
    }
    for py in by / 2..((by + size) / 2).min(h / 2) {
        for px in bx / 2..(bx + size) / 2 {
            u[py * (w / 2) + px] = 128;
            v[py * (w / 2) + px] = 128;
        }
    }
    // Channel marker: `variant + 1` small squares in the top-left corner.
    let cell = (h / 24).max(4);
    for i in 0..=(variant as usize % 16) {
        let x0 = cell + i * cell * 2;
        if x0 + cell >= w {
            break;
        }
        for py in cell..cell * 2 {
            for px in x0..x0 + cell {
                y[py * w + px] = 16;
            }
        }
    }
    Yuv { width, height, y, u, v }
}

/// A photo as 8-bit RGB, loaded from a binary PPM (P6) file.
#[derive(Debug)]
pub struct Photo {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
}

impl Photo {
    /// Reads a binary PPM (`P6`, 8 bits per channel).
    pub fn from_ppm(data: &[u8]) -> Option<Photo> {
        let mut pos = 0;
        let mut token = || -> Option<String> {
            loop {
                while pos < data.len() && data[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                if pos < data.len() && data[pos] == b'#' {
                    while pos < data.len() && data[pos] != b'\n' {
                        pos += 1;
                    }
                } else {
                    break;
                }
            }
            let start = pos;
            while pos < data.len() && !data[pos].is_ascii_whitespace() {
                pos += 1;
            }
            (pos > start).then(|| String::from_utf8_lossy(&data[start..pos]).into_owned())
        };
        if token()? != "P6" {
            return None;
        }
        let width: usize = token()?.parse().ok()?;
        let height: usize = token()?.parse().ok()?;
        if token()? != "255" || width == 0 || height == 0 {
            return None;
        }
        let start = pos + 1;
        let rgb = data.get(start..start + width * height * 3)?.to_vec();
        Some(Photo { width, height, rgb })
    }
}

/// A photo as a camera picture: the centre part with the aspect ratio of
/// the stream, reduced by averaging. `step` changes the luma by at most one
/// level, like sensor noise, so the pictures of one cycle differ.
pub fn photo_picture(photo: &Photo, width: u32, height: u32, step: u32) -> Yuv {
    let (w, h) = (width as usize, height as usize);
    // Source rectangle (cover): same aspect ratio as w:h, centred.
    let (mut sw, mut sh) = (photo.width, photo.height);
    if sw * h > sh * w {
        sw = sh * w / h;
    } else {
        sh = sw * h / w;
    }
    let (ox, oy) = ((photo.width - sw) / 2, (photo.height - sh) / 2);
    let mut rgb = vec![0i32; w * h * 3];
    for py in 0..h {
        let (y0, y1) = (oy + py * sh / h, (oy + (py + 1) * sh / h).max(oy + py * sh / h + 1));
        for px in 0..w {
            let (x0, x1) = (ox + px * sw / w, (ox + (px + 1) * sw / w).max(ox + px * sw / w + 1));
            let (mut r, mut g, mut b, mut n) = (0, 0, 0, 0);
            for sy in y0..y1.min(photo.height) {
                for sx in x0..x1.min(photo.width) {
                    let i = (sy * photo.width + sx) * 3;
                    r += photo.rgb[i] as i32;
                    g += photo.rgb[i + 1] as i32;
                    b += photo.rgb[i + 2] as i32;
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = (py * w + px) * 3;
            rgb[o] = r / n;
            rgb[o + 1] = g / n;
            rgb[o + 2] = b / n;
        }
    }
    let mut y_plane = vec![0u8; w * h];
    for i in 0..w * h {
        let (r, g, b) = (rgb[i * 3], rgb[i * 3 + 1], rgb[i * 3 + 2]);
        let noise = ((i as u32 ^ step.wrapping_mul(0x9E37_79B9)).wrapping_mul(2_654_435_761) >> 31) as i32;
        y_plane[i] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16 + noise).clamp(16, 235) as u8;
    }
    let mut u = vec![128u8; w * h / 4];
    let mut v = vec![128u8; w * h / 4];
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let i = ((cy * 2 + dy) * w + cx * 2 + dx) * 3;
                r += rgb[i];
                g += rgb[i + 1];
                b += rgb[i + 2];
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            u[cy * (w / 2) + cx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            v[cy * (w / 2) + cx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
        }
    }
    Yuv { width, height, y: y_plane, u, v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_codes() {
        let mut w = BitWriter::new();
        w.ue(0); // 1
        w.ue(1); // 010
        w.ue(2); // 011
        w.ue(25); // 000011010
        w.se(-1); // ue(2) = 011
        w.se(1); // ue(1) = 010
        let bytes = w.trailing();
        // 1 010 011 000011010 011 010 1(stop) -> 10100110 00011010 01101010 (padded)
        assert_eq!(bytes, vec![0b1010_0110, 0b0001_1010, 0b0110_1010]);
    }

    #[test]
    fn emulation_prevention_is_inserted() {
        let n = nal(0x65, &[0, 0, 0, 0, 0, 1, 0, 0, 3, 0, 0, 4]);
        assert_eq!(n, vec![0x65, 0, 0, 3, 0, 0, 3, 0, 1, 0, 0, 3, 3, 0, 0, 4]);
        // No start code can appear inside a NAL unit.
        assert!(!n.windows(3).any(|w| w == [0, 0, 1] || w == [0, 0, 0]));
    }

    #[test]
    fn idr_has_expected_size_and_no_start_codes() {
        let pic = test_picture(64, 48, 0, 0);
        let n = idr(&pic, 0);
        assert_eq!(n[0], 0x65);
        // 12 macroblocks x 384 raw bytes, plus small headers.
        assert!(n.len() >= 12 * 384 && n.len() < 12 * 384 + 400, "{}", n.len());
        assert!(!n.windows(3).any(|w| w == [0, 0, 1]));
    }

    #[test]
    fn photo_is_cropped_scaled_and_read_from_ppm() {
        // 8x4 photo: left half red, right half blue.
        let mut ppm = b"P6\n# test\n8 4\n255\n".to_vec();
        for _ in 0..4 {
            for x in 0..8 {
                ppm.extend_from_slice(if x < 4 { &[200, 20, 20] } else { &[20, 20, 200] });
            }
        }
        let photo = Photo::from_ppm(&ppm).expect("valid ppm");
        assert_eq!((photo.width, photo.height), (8, 4));
        assert!(Photo::from_ppm(b"P5\n1 1\n255\n\0").is_none());
        // 4:3 picture from an 2:1 photo: the centre 16:12-ish part is used.
        let pic = photo_picture(&photo, 16, 12, 0);
        assert_eq!(pic.y.len(), 16 * 12);
        assert!(pic.v[0] > 140 && pic.u[0] < 120, "left is red");
        let last = pic.u.len() - 1;
        assert!(pic.u[last] > 140 && pic.v[last] < 120, "right is blue");
        assert_ne!(photo_picture(&photo, 16, 12, 0).y, photo_picture(&photo, 16, 12, 1).y);
    }

    #[test]
    fn p_skip_is_tiny() {
        let n = p_skip(640, 480, 3);
        assert_eq!(n[0], 0x41);
        assert!(n.len() < 12);
    }

    #[test]
    fn parameter_sets_start_with_correct_headers() {
        let s = sps(640, 480);
        assert_eq!(&s[..4], &[0x67, PROFILE_IDC, CONSTRAINTS, LEVEL_IDC]);
        assert_eq!(pps()[0], 0x68);
    }
}
