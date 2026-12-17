/// Procedural geometric rasterizer for box-drawing, block elements, and Powerline glyphs.
/// Renders into an `R8` coverage bitmap sized `cell_w x cell_h` so lines connect seamlessly
/// across cells even with `line_height = 1.15`.

pub fn is_procedural_glyph(c: char) -> bool {
    matches!(
        c as u32,
        0x2500..=0x257F | 0x2580..=0x259F | 0xE0B0..=0xE0B3
    )
}

pub fn rasterize_procedural(c: char, w: u32, h: u32) -> Option<Vec<u8>> {
    if !is_procedural_glyph(c) || w == 0 || h == 0 {
        return None;
    }
    let mut buf = vec![0u8; (w * h) as usize];
    let code = c as u32;
    let wi = w as i32;
    let hi = h as i32;
    let stroke = ((w.min(h) as f32) * 0.12).round().max(1.0) as i32;
    let heavy = (stroke * 2).max(stroke + 1);
    let cx = wi / 2;
    let cy = hi / 2;

    match code {
        // Light & heavy box lines + corners + tees + cross
        0x2500 => fill_hline(&mut buf, wi, hi, 0, wi, cy, stroke),        // ─
        0x2501 => fill_hline(&mut buf, wi, hi, 0, wi, cy, heavy),         // ━
        0x2502 => fill_vline(&mut buf, wi, hi, cx, 0, hi, stroke),        // │
        0x2503 => fill_vline(&mut buf, wi, hi, cx, 0, hi, heavy),         // ┃
        0x250C | 0x256D => {
            // ┌ / ╭
            fill_hline(&mut buf, wi, hi, cx - stroke / 2, wi, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, cy - stroke / 2, hi, stroke);
        }
        0x2510 | 0x256E => {
            // ┐ / ╮
            fill_hline(&mut buf, wi, hi, 0, cx + (stroke + 1) / 2, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, cy - stroke / 2, hi, stroke);
        }
        0x2514 | 0x2570 => {
            // └ / ╰
            fill_hline(&mut buf, wi, hi, cx - stroke / 2, wi, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, 0, cy + (stroke + 1) / 2, stroke);
        }
        0x2518 | 0x256F => {
            // ┘ / ╯
            fill_hline(&mut buf, wi, hi, 0, cx + (stroke + 1) / 2, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, 0, cy + (stroke + 1) / 2, stroke);
        }
        0x251C => {
            // ├
            fill_vline(&mut buf, wi, hi, cx, 0, hi, stroke);
            fill_hline(&mut buf, wi, hi, cx, wi, cy, stroke);
        }
        0x2524 => {
            // ┤
            fill_vline(&mut buf, wi, hi, cx, 0, hi, stroke);
            fill_hline(&mut buf, wi, hi, 0, cx + 1, cy, stroke);
        }
        0x252C => {
            // ┬
            fill_hline(&mut buf, wi, hi, 0, wi, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, cy, hi, stroke);
        }
        0x2534 => {
            // ┴
            fill_hline(&mut buf, wi, hi, 0, wi, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, 0, cy + 1, stroke);
        }
        0x253C => {
            // ┼
            fill_hline(&mut buf, wi, hi, 0, wi, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, 0, hi, stroke);
        }
        // Double lines
        0x2550 => {
            let off = (stroke + 1).max(2);
            fill_hline(&mut buf, wi, hi, 0, wi, cy - off / 2, stroke);
            fill_hline(&mut buf, wi, hi, 0, wi, cy + off / 2 + 1, stroke);
        }
        0x2551 => {
            let off = (stroke + 1).max(2);
            fill_vline(&mut buf, wi, hi, cx - off / 2, 0, hi, stroke);
            fill_vline(&mut buf, wi, hi, cx + off / 2 + 1, 0, hi, stroke);
        }
        0x2554 => {
            // ╔
            let off = (stroke + 1).max(2);
            fill_hline(&mut buf, wi, hi, cx - off / 2, wi, cy - off / 2, stroke);
            fill_hline(&mut buf, wi, hi, cx + off / 2 + 1, wi, cy + off / 2 + 1, stroke);
            fill_vline(&mut buf, wi, hi, cx - off / 2, cy - off / 2, hi, stroke);
            fill_vline(&mut buf, wi, hi, cx + off / 2 + 1, cy + off / 2 + 1, hi, stroke);
        }
        0x2557 => {
            // ╗
            let off = (stroke + 1).max(2);
            fill_hline(&mut buf, wi, hi, 0, cx + off / 2 + 2, cy - off / 2, stroke);
            fill_hline(&mut buf, wi, hi, 0, cx - off / 2 + 1, cy + off / 2 + 1, stroke);
            fill_vline(&mut buf, wi, hi, cx + off / 2 + 1, cy - off / 2, hi, stroke);
            fill_vline(&mut buf, wi, hi, cx - off / 2, cy + off / 2 + 1, hi, stroke);
        }
        0x255A => {
            // ╚
            let off = (stroke + 1).max(2);
            fill_hline(&mut buf, wi, hi, cx - off / 2, wi, cy + off / 2 + 1, stroke);
            fill_hline(&mut buf, wi, hi, cx + off / 2 + 1, wi, cy - off / 2, stroke);
            fill_vline(&mut buf, wi, hi, cx - off / 2, 0, cy + off / 2 + 2, stroke);
            fill_vline(&mut buf, wi, hi, cx + off / 2 + 1, 0, cy - off / 2 + 1, stroke);
        }
        0x255D => {
            // ╝
            let off = (stroke + 1).max(2);
            fill_hline(&mut buf, wi, hi, 0, cx + off / 2 + 2, cy + off / 2 + 1, stroke);
            fill_hline(&mut buf, wi, hi, 0, cx - off / 2 + 1, cy - off / 2, stroke);
            fill_vline(&mut buf, wi, hi, cx + off / 2 + 1, 0, cy + off / 2 + 2, stroke);
            fill_vline(&mut buf, wi, hi, cx - off / 2, 0, cy - off / 2 + 1, stroke);
        }
        // Any remaining box drawing fallback: draw clean light cross/arms via arm table
        0x2500..=0x257F => {
            fill_hline(&mut buf, wi, hi, 0, wi, cy, stroke);
            fill_vline(&mut buf, wi, hi, cx, 0, hi, stroke);
        }
        // Block elements
        0x2580 => fill_rect(&mut buf, wi, hi, 0, 0, wi, hi / 2, 255), // ▀
        0x2581..=0x2588 => {
            // ▁..█ (1/8..8/8 lower block)
            let eighths = (code - 0x2580) as i32;
            let top = hi - (hi * eighths) / 8;
            fill_rect(&mut buf, wi, hi, 0, top, wi, hi, 255);
        }
        0x2589..=0x258F => {
            // ▉..▏ (7/8..1/8 left block)
            let eighths = 8 - (code - 0x2588) as i32;
            let right = (wi * eighths) / 8;
            fill_rect(&mut buf, wi, hi, 0, 0, right, hi, 255);
        }
        0x2590 => fill_rect(&mut buf, wi, hi, wi / 2, 0, wi, hi, 255), // ▐
        0x2591 => fill_rect(&mut buf, wi, hi, 0, 0, wi, hi, 64),       // ░
        0x2592 => fill_rect(&mut buf, wi, hi, 0, 0, wi, hi, 128),      // ▒
        0x2593 => fill_rect(&mut buf, wi, hi, 0, 0, wi, hi, 192),      // ▓
        0x2594 => fill_rect(&mut buf, wi, hi, 0, 0, wi, hi / 8, 255),  // ▔
        0x2595 => fill_rect(&mut buf, wi, hi, wi - (wi / 8).max(1), 0, wi, hi, 255), // ▕
        0x2596..=0x259F => {
            // Quadrant combinations
            let (ul, ur, ll, lr) = quadrant_mask(code);
            if ul {
                fill_rect(&mut buf, wi, hi, 0, 0, cx, cy, 255);
            }
            if ur {
                fill_rect(&mut buf, wi, hi, cx, 0, wi, cy, 255);
            }
            if ll {
                fill_rect(&mut buf, wi, hi, 0, cy, cx, hi, 255);
            }
            if lr {
                fill_rect(&mut buf, wi, hi, cx, cy, wi, hi, 255);
            }
        }
        // Powerline triangles
        0xE0B0 => {
            // Right solid arrow
            for y in 0..hi {
                let dy = ((y as f32 + 0.5) / hi as f32 - 0.5).abs() * 2.0;
                let max_x = ((1.0 - dy) * wi as f32).round() as i32;
                for x in 0..max_x.clamp(0, wi) {
                    buf[(y * wi + x) as usize] = 255;
                }
            }
        }
        0xE0B2 => {
            // Left solid arrow
            for y in 0..hi {
                let dy = ((y as f32 + 0.5) / hi as f32 - 0.5).abs() * 2.0;
                let min_x = (dy * wi as f32).round() as i32;
                for x in min_x.clamp(0, wi)..wi {
                    buf[(y * wi + x) as usize] = 255;
                }
            }
        }
        0xE0B1 => {
            // Right thin chevron
            for y in 0..hi {
                let dy = ((y as f32 + 0.5) / hi as f32 - 0.5).abs() * 2.0;
                let edge_x = ((1.0 - dy) * wi as f32).round() as i32;
                for x in (edge_x - stroke)..edge_x {
                    if x >= 0 && x < wi {
                        buf[(y * wi + x) as usize] = 255;
                    }
                }
            }
        }
        0xE0B3 => {
            // Left thin chevron
            for y in 0..hi {
                let dy = ((y as f32 + 0.5) / hi as f32 - 0.5).abs() * 2.0;
                let edge_x = (dy * wi as f32).round() as i32;
                for x in edge_x..(edge_x + stroke) {
                    if x >= 0 && x < wi {
                        buf[(y * wi + x) as usize] = 255;
                    }
                }
            }
        }
        _ => return None,
    }
    Some(buf)
}

fn quadrant_mask(code: u32) -> (bool, bool, bool, bool) {
    match code {
        0x2596 => (false, false, true, false),
        0x2597 => (false, false, false, true),
        0x2598 => (true, false, false, false),
        0x2599 => (true, false, true, true),
        0x259A => (true, false, false, true),
        0x259B => (true, true, true, false),
        0x259C => (true, true, false, true),
        0x259D => (false, true, false, false),
        0x259E => (false, true, true, false),
        0x259F => (false, true, true, true),
        _ => (false, false, false, false),
    }
}

fn fill_rect(buf: &mut [u8], w: i32, h: i32, x0: i32, y0: i32, x1: i32, y1: i32, val: u8) {
    for y in y0.max(0)..y1.min(h) {
        for x in x0.max(0)..x1.min(w) {
            buf[(y * w + x) as usize] = val;
        }
    }
}

fn fill_hline(buf: &mut [u8], w: i32, h: i32, x0: i32, x1: i32, cy: i32, thickness: i32) {
    let top = cy - thickness / 2;
    fill_rect(buf, w, h, x0, top, x1, top + thickness, 255);
}

fn fill_vline(buf: &mut [u8], w: i32, h: i32, cx: i32, y0: i32, y1: i32, thickness: i32) {
    let left = cx - thickness / 2;
    fill_rect(buf, w, h, left, y0, left + thickness, y1, 255);
}
