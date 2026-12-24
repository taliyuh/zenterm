//! Draws box lines, blocks, Braille dots, Powerline shapes and underlines from
//! geometry instead of a font, as coverage bitmaps the size of a cell, so that
//! they meet the neighbouring cells exactly at any size and line height.

use zenterm_vt::UnderlineStyle;

#[inline]
pub fn is_procedural_glyph(c: char) -> bool {
    let c = c as u32;
    c >= 0x2500 && matches!(c, 0x2500..=0x259F | 0x2800..=0x28FF | 0xE0B0..=0xE0BF | 0x1FB00..=0x1FB3B)
}

/// What the arms of a box character look like: left, right, up, down.
/// `.` none, `l` light, `h` heavy, `d` double. Starts at U+250C.
#[rustfmt::skip]
const CORNERS_TO_CROSSES: [&[u8; 4]; 64] = [
    b".l.l", b".h.l", b".l.h", b".h.h", b"l..l", b"h..l", b"l..h", b"h..h", // ┌┍┎┏┐┑┒┓
    b".ll.", b".hl.", b".lh.", b".hh.", b"l.l.", b"h.l.", b"l.h.", b"h.h.", // └┕┖┗┘┙┚┛
    b".lll", b".hll", b".lhl", b".llh", b".lhh", b".hhl", b".hlh", b".hhh", // ├┝┞┟┠┡┢┣
    b"l.ll", b"h.ll", b"l.hl", b"l.lh", b"l.hh", b"h.hl", b"h.lh", b"h.hh", // ┤┥┦┧┨┩┪┫
    b"ll.l", b"hl.l", b"lh.l", b"hh.l", b"ll.h", b"hl.h", b"lh.h", b"hh.h", // ┬┭┮┯┰┱┲┳
    b"lll.", b"hll.", b"lhl.", b"hhl.", b"llh.", b"hlh.", b"lhh.", b"hhh.", // ┴┵┶┷┸┹┺┻
    b"llll", b"hlll", b"lhll", b"hhll", b"llhl", b"lllh", b"llhh", b"hlhl", // ┼┽┾┿╀╁╂╃
    b"lhhl", b"hllh", b"lhlh", b"hhhl", b"hhlh", b"hlhh", b"lhhh", b"hhhh", // ╄╅╆╇╈╉╊╋
];

/// The same for U+2550 to U+256C.
#[rustfmt::skip]
const DOUBLES: [&[u8; 4]; 29] = [
    b"dd..", b"..dd", b".d.l", b".l.d", b".d.d", b"d..l", b"l..d", b"d..d", // ═║╒╓╔╕╖╗
    b".dl.", b".ld.", b".dd.", b"d.l.", b"l.d.", b"d.d.", b".dll", b".ldd", // ╘╙╚╛╜╝╞╟
    b".ddd", b"d.ll", b"l.dd", b"d.dd", b"dd.l", b"ll.d", b"dd.d", b"ddl.", // ╠╡╢╣╤╥╦╧
    b"lld.", b"ddd.", b"ddll", b"lldd", b"dddd",                            // ╨╩╪╫╬
];

/// The same for U+2574 to U+257F.
#[rustfmt::skip]
const HALVES: [&[u8; 4]; 12] = [
    b"l...", b"..l.", b".l..", b"...l", b"h...", b"..h.", b".h..", b"...h", // ╴╵╶╷╸╹╺╻
    b"lh..", b"..lh", b"hl..", b"..hl",                                     // ╼╽╾╿
];

pub fn rasterize_procedural(c: char, w: u32, h: u32) -> Option<Vec<u8>> {
    if !is_procedural_glyph(c) || w == 0 || h == 0 {
        return None;
    }
    let mut cell = Cell::new(w, h);
    let (wi, hi) = (w as i32, h as i32);
    let (wf, hf) = (w as f32, h as f32);
    let light = cell.light();
    let t = light as f32;
    let code = c as u32;
    let table = |of: &[&'static [u8; 4]], first: u32| of[(code - first) as usize];

    match code {
        0x2500 => cell.arms(b"ll.."),
        0x2501 => cell.arms(b"hh.."),
        0x2502 => cell.arms(b"..ll"),
        0x2503 => cell.arms(b"..hh"),
        // ┄┅┆┇ ┈┉┊┋ ╌╍╎╏: pairs of light and heavy, across and then down.
        0x2504..=0x250B | 0x254C..=0x254F => {
            let count = match code {
                0x2504..=0x2507 => 3,
                0x2508..=0x250B => 4,
                _ => 2,
            };
            cell.dashes(count, code & 2 != 0, code & 1 != 0);
        }
        0x250C..=0x254B => cell.arms(table(&CORNERS_TO_CROSSES, 0x250C)),
        0x2550..=0x256C => cell.arms(table(&DOUBLES, 0x2550)),
        0x256D..=0x2570 => {
            // ╭╮╯╰: a quarter circle, and straight on to the edge.
            let (cx, cy) = cell.centre();
            let right = matches!(code, 0x256D | 0x2570);
            let down = matches!(code, 0x256D | 0x256E);
            let r = (if right { wf - cx } else { cx }).min(if down { hf - cy } else { cy });
            cell.shape(|x, y| {
                let dx = if right { x - cx } else { cx - x };
                let dy = if down { y - cy } else { cy - y };
                let distance = if dx > r {
                    dy.abs()
                } else if dy > r {
                    dx.abs()
                } else {
                    ((dx - r).hypot(dy - r) - r).abs()
                };
                distance <= t / 2.0
            });
        }
        0x2571..=0x2573 => {
            let slant = wf.hypot(hf);
            let rising = |x: f32, y: f32| (x * hf + y * wf - wf * hf).abs() / slant <= t / 2.0;
            let falling = |x: f32, y: f32| (x * hf - y * wf).abs() / slant <= t / 2.0;
            cell.shape(|x, y| (code != 0x2572 && rising(x, y)) || (code != 0x2571 && falling(x, y)));
        }
        0x2574..=0x257F => cell.arms(table(&HALVES, 0x2574)),
        0x2580 => cell.rect(0, 0, wi, hi / 2, 255),
        0x2581..=0x2588 => {
            // ▁..█: eighths from the bottom
            let eighths = (code - 0x2580) as i32;
            cell.rect(0, hi - (hi * eighths + 4) / 8, wi, hi, 255);
        }
        0x2589..=0x258F => {
            // ▉..▏: eighths from the left
            let eighths = 8 - (code - 0x2588) as i32;
            cell.rect(0, 0, ((wi * eighths + 4) / 8).max(1), hi, 255);
        }
        0x2590 => cell.rect(wi / 2, 0, wi, hi, 255),
        0x2591 => cell.rect(0, 0, wi, hi, 64),
        0x2592 => cell.rect(0, 0, wi, hi, 128),
        0x2593 => cell.rect(0, 0, wi, hi, 192),
        0x2594 => cell.rect(0, 0, wi, (hi / 8).max(1), 255),
        0x2595 => cell.rect(wi - (wi / 8).max(1), 0, wi, hi, 255),
        0x2596..=0x259F => {
            // ▖▗▘▙▚▛▜▝▞▟, as bits: upper left, upper right, lower left, lower right
            let mask = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(code - 0x2596) as usize];
            cell.blocks(mask, 2);
        }
        0x1FB00..=0x1FB3B => {
            // Sixths. Those that look like a half or a full block are left out.
            let mut mask = code - 0x1FB00 + 1;
            mask += u32::from(mask >= 0b010101);
            mask += u32::from(mask >= 0b101010);
            cell.blocks(mask, 3);
        }
        0x2800..=0x28FF => {
            const COLUMN_AND_ROW: [(u8, u8); 8] =
                [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)];
            let r = (wf / 4.0).min(hf / 8.0) * 0.72;
            for (bit, (col, row)) in COLUMN_AND_ROW.into_iter().enumerate() {
                if code & (1 << bit) != 0 {
                    let (x0, y0) = ((f32::from(col) + 0.5) * wf / 2.0, (f32::from(row) + 0.5) * hf / 4.0);
                    cell.shape(|x, y| (x - x0).hypot(y - y0) <= r);
                }
            }
        }
        0xE0B0..=0xE0B7 => {
            // Triangles, then half circles; each filled or outlined, right or left.
            let outline = code & 1 != 0;
            let round = code >= 0xE0B4;
            let to_left = code & 2 != 0;
            let tilt = 1.0_f32.hypot(2.0 * wf / hf);
            cell.shape(|x, y| {
                let x = if to_left { wf - x } else { x };
                let v = (2.0 * y / hf - 1.0).abs();
                let inside = if round {
                    (1.0 - (x / wf).hypot(v)) * wf
                } else {
                    (wf - x - v * wf) / tilt
                };
                inside >= 0.0 && (!outline || inside <= t)
            });
        }
        0xE0B8..=0xE0BF => {
            // Half cells cut along a diagonal, filled or just the diagonal.
            let outline = code & 1 != 0;
            let falling = matches!(code, 0xE0B8 | 0xE0B9 | 0xE0BE | 0xE0BF);
            let lower = code <= 0xE0BB;
            cell.shape(|x, y| {
                let edge = if falling { x * hf / wf } else { hf - x * hf / wf };
                if outline {
                    (y - edge).abs() * wf / wf.hypot(hf) <= t / 2.0
                } else {
                    (y >= edge) == lower
                }
            });
        }
        _ => return None,
    }
    Some(cell.px)
}

/// An underline for one cell; it continues seamlessly in the next.
pub fn rasterize_underline(style: UnderlineStyle, w: u32, h: u32, top: i32, thickness: u32) -> Vec<u8> {
    let mut cell = Cell::new(w, h);
    let (wi, hi) = (w as i32, h as i32);
    let t = thickness as i32;
    let top = top.min(hi - t);
    match style {
        UnderlineStyle::Single => cell.rect(0, top, wi, top + t, 255),
        UnderlineStyle::Double => {
            let first = top.min(hi - 3 * t);
            cell.rect(0, first, wi, first + t, 255);
            cell.rect(0, first + 2 * t, wi, first + 3 * t, 255);
        }
        UnderlineStyle::Dotted => {
            let count = (wi / (2 * t)).max(1);
            for i in 0..count {
                let x = wi * i / count;
                cell.rect(x, top, x + t, top + t, 255);
            }
        }
        UnderlineStyle::Dashed => {
            let gap = (wi / 3).max(1);
            cell.rect(gap / 2, top, wi - (gap - gap / 2), top + t, 255);
        }
        UnderlineStyle::Curly => {
            let (w, t) = (w as f32, t as f32);
            let height = (h as f32 * 0.07).max(t);
            // As low as it goes without being cut off.
            let middle = (top as f32 + t / 2.0).min(h as f32 - height - t / 2.0);
            cell.shape(|x, y| {
                let angle = x / w * std::f32::consts::TAU;
                let slope = height * angle.cos() * std::f32::consts::TAU / w;
                (y - middle - height * angle.sin()).abs() <= t / 2.0 * 1.0_f32.hypot(slope)
            });
        }
    }
    cell.px
}

struct Cell {
    px: Vec<u8>,
    w: i32,
    h: i32,
}

impl Cell {
    fn new(w: u32, h: u32) -> Self {
        Self { px: vec![0; (w * h) as usize], w: w as i32, h: h as i32 }
    }

    fn light(&self) -> i32 {
        (self.w.min(self.h) as f32 * 0.12).round().max(1.0) as i32
    }

    /// First and last pixel (exclusive) of a line of this thickness through the middle.
    fn middle(size: i32, thickness: i32) -> (i32, i32) {
        let from = (size - thickness + 1) / 2;
        (from, from + thickness)
    }

    /// The middle of the light lines, which other shapes have to meet.
    fn centre(&self) -> (f32, f32) {
        let t = self.light();
        let half = t as f32 / 2.0;
        (Self::middle(self.w, t).0 as f32 + half, Self::middle(self.h, t).0 as f32 + half)
    }

    fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, coverage: u8) {
        let (x0, x1) = (x0.clamp(0, self.w), x1.clamp(0, self.w));
        if x0 >= x1 {
            return;
        }
        for y in y0.max(0)..y1.min(self.h) {
            let row = (y * self.w) as usize;
            self.px[row + x0 as usize..row + x1 as usize].fill(coverage);
        }
    }

    /// Fills where `inside` says so, with smooth edges.
    fn shape(&mut self, inside: impl Fn(f32, f32) -> bool) {
        const N: i32 = 8;
        for y in 0..self.h {
            for x in 0..self.w {
                let hits = (0..N * N)
                    .filter(|i| {
                        let at = |start: i32, step: i32| start as f32 + (step as f32 + 0.5) / N as f32;
                        inside(at(x, i % N), at(y, i / N))
                    })
                    .count() as i32;
                let px = &mut self.px[(y * self.w + x) as usize];
                *px = (*px).max((hits * 255 / (N * N)) as u8);
            }
        }
    }

    /// Two columns of blocks, one bit each, row by row from the top left.
    fn blocks(&mut self, mask: u32, rows: i32) {
        for bit in (0..2 * rows).filter(|bit| mask & (1 << bit) != 0) {
            let (col, row) = (bit % 2, bit / 2);
            let (w, h) = (self.w, self.h);
            self.rect(w * col / 2, h * row / rows, w * (col + 1) / 2, h * (row + 1) / rows, 255);
        }
    }

    fn dashes(&mut self, count: i32, down: bool, heavy: bool) {
        let t = self.light() * if heavy { 2 } else { 1 };
        let length = if down { self.h } else { self.w };
        let gap = (length / count / 3).max(1);
        for i in 0..count {
            let from = length * i / count + gap / 2;
            let to = length * (i + 1) / count - (gap - gap / 2);
            if down {
                let (x0, x1) = Self::middle(self.w, t);
                self.rect(x0, from, x1, to, 255);
            } else {
                let (y0, y1) = Self::middle(self.h, t);
                self.rect(from, y0, to, y1, 255);
            }
        }
    }

    fn arms(&mut self, [left, right, up, down]: &[u8; 4]) {
        let light = self.light();
        let thickness = |kind: u8| match kind {
            b'l' => light,
            b'h' => 2 * light,
            // Two light lines with as much space between them.
            b'd' => 3 * light,
            _ => 0,
        };
        // In each direction, an arm reaches to the far side of the lines it meets.
        let across = Self::middle(self.w, thickness(*up).max(thickness(*down)));
        let along = Self::middle(self.h, thickness(*left).max(thickness(*right)));
        let (w, h) = (self.w, self.h);
        let sides = |kind: u8, size: i32| Self::middle(size, thickness(kind));

        for (kind, from, to) in [(*left, 0, across.1), (*right, across.0, w)] {
            if kind != b'.' {
                let (y0, y1) = sides(kind, h);
                self.rect(from, y0, to, y1, 255);
            }
        }
        for (kind, from, to) in [(*up, 0, along.1), (*down, along.0, h)] {
            if kind != b'.' {
                let (x0, x1) = sides(kind, w);
                self.rect(x0, from, x1, to, 255);
            }
        }
        if ![left, right, up, down].contains(&&b'd') {
            return;
        }

        // Clear the space between double lines, then redraw the single lines
        // that cross it.
        let gap_x = Self::middle(w, light);
        let gap_y = Self::middle(h, light);
        let double_down = *up == b'd' || *down == b'd';
        let double_across = *left == b'd' || *right == b'd';
        let (inner_x, inner_y) = (if double_down { gap_x } else { across }, if double_across { gap_y } else { along });
        for (kind, from, to) in [(*left, 0, inner_x.1), (*right, inner_x.0, w)] {
            if kind == b'd' {
                self.rect(from, gap_y.0, to, gap_y.1, 0);
            }
        }
        for (kind, from, to) in [(*up, 0, inner_y.1), (*down, inner_y.0, h)] {
            if kind == b'd' {
                self.rect(gap_x.0, from, gap_x.1, to, 0);
            }
        }
        // A line that ends at the double one stops at its nearer side; at a
        // corner or a crossing it goes through.
        if !double_down {
            let from = if *up == b'l' { 0 } else { along.0 };
            let to = if *down == b'l' { h } else { along.1 };
            let ends = *left == b'd' && *right == b'd' && (*up == b'.' || *down == b'.');
            let (from, to) = match (ends, *up) {
                (true, b'.') => (gap_y.1, to),
                (true, _) => (from, gap_y.0),
                _ => (from, to),
            };
            if *up == b'l' || *down == b'l' {
                self.rect(gap_x.0, from, gap_x.1, to, 255);
            }
        }
        if !double_across {
            let from = if *left == b'l' { 0 } else { across.0 };
            let to = if *right == b'l' { w } else { across.1 };
            let ends = *up == b'd' && *down == b'd' && (*left == b'.' || *right == b'.');
            let (from, to) = match (ends, *left) {
                (true, b'.') => (gap_x.1, to),
                (true, _) => (from, gap_x.0),
                _ => (from, to),
            };
            if *left == b'l' || *right == b'l' {
                self.rect(from, gap_y.0, to, gap_y.1, 255);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(c: char, w: u32, h: u32) -> Vec<String> {
        rasterize_procedural(c, w, h)
            .unwrap()
            .chunks(w as usize)
            .map(|row| row.iter().map(|&p| if p > 127 { '#' } else { '.' }).collect())
            .collect()
    }

    #[test]
    fn double_lines_join_like_double_lines() {
        assert_eq!(picture('╬', 9, 9), ["...#.#...", "...#.#...", "...#.#...", "####.####", ".........", "####.####", "...#.#...", "...#.#...", "...#.#..."]);
        assert_eq!(picture('╔', 9, 9), [".........", ".........", ".........", "...######", "...#.....", "...#.####", "...#.#...", "...#.#...", "...#.#..."]);
        assert_eq!(picture('╤', 9, 9), [".........", ".........", ".........", "#########", ".........", "#########", "....#....", "....#....", "....#...."]);
        assert_eq!(picture('╪', 9, 9), ["....#....", "....#....", "....#....", "#########", "....#....", "#########", "....#....", "....#....", "....#...."]);
        assert_eq!(picture('╒', 9, 9), [".........", ".........", ".........", "....#####", "....#....", "....#####", "....#....", "....#....", "....#...."]);
        assert_eq!(picture('╢', 9, 9), ["...#.#...", "...#.#...", "...#.#...", "...#.#...", "####.#...", "...#.#...", "...#.#...", "...#.#...", "...#.#..."]);
    }

    /// Every pair of characters whose arms point at each other must touch, and
    /// nothing may stick out where there is no arm.
    #[test]
    fn arms_reach_exactly_the_edges_they_point_at() {
        for (w, h) in [(8, 17), (9, 19), (11, 25), (17, 38), (22, 50)] {
            for (first, table) in [(0x250C, &CORNERS_TO_CROSSES[..]), (0x2550, &DOUBLES[..]), (0x2574, &HALVES[..])] {
                for (i, arms) in table.iter().enumerate() {
                    let c = char::from_u32(first + i as u32).unwrap();
                    let px = rasterize_procedural(c, w, h).unwrap();
                    let at = |x: u32, y: u32| px[(y * w + x) as usize] > 0;
                    let edges = [
                        (0..h).any(|y| at(0, y)),
                        (0..h).any(|y| at(w - 1, y)),
                        (0..w).any(|x| at(x, 0)),
                        (0..w).any(|x| at(x, h - 1)),
                    ];
                    assert_eq!(edges, arms.map(|a| a != b'.'), "{c} at {w}x{h}");
                }
            }
            // Rounded corners meet straight lines.
            let line = rasterize_procedural('│', w, h).unwrap();
            let corner = rasterize_procedural('╭', w, h).unwrap();
            let last = ((h - 1) * w) as usize;
            assert_eq!(line[last..], corner[last..], "{w}x{h}");
        }
    }

    #[test]
    fn every_procedural_character_draws_something() {
        for c in (0x2500..=0x1FB3B).filter_map(char::from_u32).filter(|&c| is_procedural_glyph(c)) {
            let px = rasterize_procedural(c, 10, 22).unwrap();
            assert_eq!(px.iter().any(|&p| p > 60), c != '\u{2800}', "{c:?}");
        }
        for style in [UnderlineStyle::Single, UnderlineStyle::Double, UnderlineStyle::Curly, UnderlineStyle::Dotted, UnderlineStyle::Dashed] {
            assert!(rasterize_underline(style, 10, 22, 19, 1).iter().any(|&p| p > 200), "{style:?}");
        }
    }
}
