use base64::Engine;
use flate2::read::ZlibDecoder;
use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::Arc;

pub const DEFAULT_IMAGE_BUDGET_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_IMAGE_DIM: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub id: u64,
    pub kitty_id: Option<u32>,
    pub width_px: u32,
    pub height_px: u32,
    pub rgba: Arc<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePlacement {
    pub image_id: u64,
    pub anchor_line: i32,
    pub anchor_col: usize,
    pub cols: usize,
    pub rows: usize,
    /// Drawn by a full-screen app, and gone when it quits.
    pub alt_screen: bool,
}

/// What the terminal has to do after a kitty graphics command.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct KittyResult {
    pub reply: Option<String>,
    /// Cells the cursor moves over: (columns, rows) of the new picture.
    pub advance: Option<(usize, usize)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleImage {
    pub image_id: u64,
    pub row: i32,
    pub col: usize,
    pub cols: usize,
    pub rows: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub rgba: Arc<Vec<u8>>,
}

#[derive(Debug, Default)]
struct PendingKitty {
    params: HashMap<String, String>,
    b64_buf: Vec<u8>,
}

#[derive(Debug)]
pub struct ImageStore {
    pub total_bytes: usize,
    pub max_bytes: usize,
    next_id: u64,
    order: VecDeque<u64>,
    images: HashMap<u64, InlineImage>,
    kitty_ids: HashMap<u32, u64>,
    placements: Vec<ImagePlacement>,
    pending_kitty: Option<PendingKitty>,
    cell_px: (u16, u16),
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::new(DEFAULT_IMAGE_BUDGET_BYTES)
    }
}

impl ImageStore {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            total_bytes: 0,
            max_bytes,
            next_id: 1,
            order: VecDeque::new(),
            images: HashMap::new(),
            kitty_ids: HashMap::new(),
            placements: Vec::new(),
            pending_kitty: None,
            cell_px: (10, 20),
        }
    }

    pub fn set_cell_size(&mut self, width: u16, height: u16) {
        if width > 0 && height > 0 {
            self.cell_px = (width, height);
        }
    }

    /// Calls `f` with the line each picture on the main screen starts on.
    pub fn for_each_anchor(&mut self, mut f: impl FnMut(&mut i32)) {
        for p in self.placements.iter_mut().filter(|p| !p.alt_screen) {
            f(&mut p.anchor_line);
        }
    }

    pub fn leave_alt_screen(&mut self) {
        self.placements.retain(|p| !p.alt_screen);
        self.gc_unreferenced();
    }

    pub fn clear(&mut self) {
        self.images.clear();
        self.kitty_ids.clear();
        self.placements.clear();
        self.order.clear();
        self.pending_kitty = None;
        self.total_bytes = 0;
    }

    pub fn image_count(&self) -> usize {
        self.images.len()
    }

    pub fn placement_count(&self) -> usize {
        self.placements.len()
    }

    pub fn shift_lines(&mut self, delta: i32, min_line: i32) {
        if self.placements.is_empty() {
            return;
        }
        for p in &mut self.placements {
            p.anchor_line -= delta;
        }
        self.placements.retain(|p| p.anchor_line + p.rows as i32 > min_line);
        self.gc_unreferenced();
    }

    pub fn visible_images(&self, display_offset: usize, screen_rows: usize, alt_screen: bool) -> Vec<VisibleImage> {
        let off = display_offset as i32;
        let rows_i = screen_rows as i32;
        let mut out = Vec::new();
        for p in self.placements.iter().filter(|p| p.alt_screen == alt_screen) {
            let vp_row = p.anchor_line + off;
            if vp_row + p.rows as i32 <= 0 || vp_row >= rows_i {
                continue;
            }
            if let Some(img) = self.images.get(&p.image_id) {
                out.push(VisibleImage {
                    image_id: img.id,
                    row: vp_row,
                    col: p.anchor_col,
                    cols: p.cols,
                    rows: p.rows,
                    width_px: img.width_px,
                    height_px: img.height_px,
                    rgba: Arc::clone(&img.rgba),
                });
            }
        }
        out
    }

    pub fn handle_kitty_chunk(
        &mut self,
        payload: &[u8],
        anchor_line: i32,
        anchor_col: usize,
        alt_screen: bool,
    ) -> KittyResult {
        let (header_bytes, data_bytes) = match payload.iter().position(|&b| b == b';') {
            Some(idx) => (&payload[..idx], &payload[idx + 1..]),
            None => (payload, &[][..]),
        };

        let header_str = String::from_utf8_lossy(header_bytes);
        let mut params = HashMap::new();
        for pair in header_str.split(',').filter(|s| !s.is_empty()) {
            if let Some((k, v)) = pair.split_once('=') {
                params.insert(k.trim().to_string(), v.trim().to_string());
            }
        }

        let more = params.get("m").map(String::as_str) == Some("1");

        if let Some(mut pending) = self.pending_kitty.take() {
            if pending.b64_buf.len() + data_bytes.len() <= 32 * 1024 * 1024 {
                pending.b64_buf.extend_from_slice(data_bytes);
            } else {
                // Exceeded safe encoded limit
                return KittyResult::default();
            }
            if more {
                self.pending_kitty = Some(pending);
                return KittyResult::default();
            }
            self.finish_kitty(pending.params, &pending.b64_buf, anchor_line, anchor_col, alt_screen)
        } else if more {
            let mut pending = PendingKitty {
                params,
                b64_buf: Vec::with_capacity(data_bytes.len()),
            };
            pending.b64_buf.extend_from_slice(data_bytes);
            self.pending_kitty = Some(pending);
            KittyResult::default()
        } else {
            self.finish_kitty(params, data_bytes, anchor_line, anchor_col, alt_screen)
        }
    }

    /// Runs a whole command and words the reply the app may be waiting for.
    fn finish_kitty(
        &mut self,
        params: HashMap<String, String>,
        b64_data: &[u8],
        anchor_line: i32,
        anchor_col: usize,
        alt_screen: bool,
    ) -> KittyResult {
        let param = |k: &str| params.get(k).cloned();
        let action = param("a").unwrap_or_else(|| "t".to_string());
        let quiet = param("q").and_then(|q| q.parse::<u8>().ok()).unwrap_or(0);
        let id = param("i").filter(|i| i.bytes().all(|b| b.is_ascii_digit()));
        let stays = param("C").as_deref() == Some("1");
        let placed_before = self.placements.len();
        let result = self.run_kitty(params, b64_data, anchor_line, anchor_col);
        let mut advance = None;
        if self.placements.len() > placed_before {
            let p = self.placements.last_mut().expect("just placed");
            p.alt_screen = alt_screen;
            advance = (!stays).then_some((p.cols, p.rows));
        }
        let answers = match &result {
            Ok(()) => quiet == 0 && action != "d",
            Err(_) => quiet < 2,
        };
        let reply = id.filter(|_| answers).map(|id| {
            format!("\x1b_Gi={id};{}\x1b\\", result.err().unwrap_or("OK"))
        });
        KittyResult { reply, advance }
    }

    fn run_kitty(
        &mut self,
        params: HashMap<String, String>,
        b64_data: &[u8],
        anchor_line: i32,
        anchor_col: usize,
    ) -> Result<(), &'static str> {
        let action = params.get("a").map(String::as_str).unwrap_or("t");
        let kitty_id = params.get("i").and_then(|s| s.parse::<u32>().ok());
        let cols = params.get("c").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
        let rows = params.get("r").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);

        match action {
            "d" => {
                if let Some(kid) = kitty_id {
                    if let Some(id) = self.kitty_ids.remove(&kid) {
                        self.remove_image(id);
                    }
                } else {
                    self.clear();
                }
                return Ok(());
            }
            "p" => {
                if let Some(kid) = kitty_id {
                    if let Some(&id) = self.kitty_ids.get(&kid) {
                        if let Some(img) = self.images.get(&id) {
                            let (dc, dr) = self.cell_span(img.width_px, img.height_px, cols, rows);
                            self.placements.push(ImagePlacement {
                                image_id: id,
                                anchor_line,
                                anchor_col,
                                cols: dc,
                                rows: dr,
                                alt_screen: false,
                            });
                            return Ok(());
                        }
                    }
                }
                return Err("ENOENT:no such image");
            }
            _ => {}
        }
        if params.get("t").is_some_and(|t| t != "d") {
            return Err("EINVAL:only direct transmission is supported");
        }

        let clean_b64: Vec<u8> = b64_data
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        let Ok(mut raw) = base64::engine::general_purpose::STANDARD.decode(&clean_b64) else {
            return Err("EINVAL:bad base64 data");
        };

        if params.get("o").map(String::as_str) == Some("z") {
            let mut decoder = ZlibDecoder::new(raw.as_slice());
            let mut decompressed = Vec::new();
            if decoder
                .by_ref()
                .take((self.max_bytes as u64).min(64 * 1024 * 1024) + 1)
                .read_to_end(&mut decompressed)
                .is_err()
            {
                return Err("EINVAL:bad compressed data");
            }
            if decompressed.len() > self.max_bytes {
                return Err("EFBIG:image too large");
            }
            raw = decompressed;
        }

        let format = params.get("f").map(String::as_str).unwrap_or("32");
        let decoded = match format {
            "100" => decode_png(&raw),
            "24" => {
                let w = params.get("s").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                let h = params.get("v").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                rgb_to_rgba(&raw, w, h)
            }
            _ => {
                let w = params.get("s").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                let h = params.get("v").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                validate_rgba(raw, w, h)
            }
        };

        let Some((w, h, rgba)) = decoded else {
            return Err("EINVAL:bad image data");
        };
        // A query only asks whether all this would work.
        if action == "q" {
            return Ok(());
        }

        let Some(img_id) = self.insert_image(kitty_id, w, h, rgba) else {
            return Err("EFBIG:image too large");
        };

        if action != "t" {
            let (dc, dr) = self.cell_span(w, h, cols, rows);
            self.placements.push(ImagePlacement {
                image_id: img_id,
                anchor_line,
                anchor_col,
                cols: dc,
                rows: dr,
                alt_screen: false,
            });
        }
        Ok(())
    }

    /// Places a sixel picture and returns how many rows it covers.
    pub fn handle_sixel(
        &mut self,
        payload: &[u8],
        anchor_line: i32,
        anchor_col: usize,
        alt_screen: bool,
    ) -> Option<usize> {
        let (w, h, rgba) = decode_sixel(payload)?;
        let image_id = self.insert_image(None, w, h, rgba)?;
        let (cols, rows) = self.cell_span(w, h, 0, 0);
        self.placements.push(ImagePlacement { image_id, anchor_line, anchor_col, cols, rows, alt_screen });
        Some(rows)
    }

    /// How many cells a picture covers. One dimension given keeps its proportions.
    fn cell_span(&self, w_px: u32, h_px: u32, cols: usize, rows: usize) -> (usize, usize) {
        let (cw, ch) = (f32::from(self.cell_px.0), f32::from(self.cell_px.1));
        let (w, h) = (w_px as f32, h_px as f32);
        let cells = |v: f32| (v.ceil() as usize).max(1);
        match (cols, rows) {
            (0, 0) => (cells(w / cw), cells(h / ch)),
            (c, 0) => (c, cells(h * (c as f32 * cw / w) / ch)),
            (0, r) => (cells(w * (r as f32 * ch / h) / cw), r),
            both => both,
        }
    }

    fn insert_image(
        &mut self,
        kitty_id: Option<u32>,
        width_px: u32,
        height_px: u32,
        rgba: Vec<u8>,
    ) -> Option<u64> {
        if width_px == 0
            || height_px == 0
            || width_px > MAX_IMAGE_DIM
            || height_px > MAX_IMAGE_DIM
        {
            return None;
        }
        let byte_len = rgba.len();
        if byte_len > self.max_bytes {
            return None;
        }

        if let Some(kid) = kitty_id {
            if let Some(old_id) = self.kitty_ids.remove(&kid) {
                self.remove_image(old_id);
            }
        }

        while self.total_bytes + byte_len > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.remove_image(oldest);
        }

        if self.total_bytes + byte_len > self.max_bytes {
            return None;
        }

        let id = self.next_id;
        self.next_id += 1;
        self.total_bytes += byte_len;
        self.order.push_back(id);
        if let Some(kid) = kitty_id {
            self.kitty_ids.insert(kid, id);
        }
        self.images.insert(
            id,
            InlineImage {
                id,
                kitty_id,
                width_px,
                height_px,
                rgba: Arc::new(rgba),
            },
        );
        Some(id)
    }

    fn remove_image(&mut self, id: u64) {
        if let Some(img) = self.images.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(img.rgba.len());
            if let Some(kid) = img.kitty_id {
                self.kitty_ids.remove(&kid);
            }
        }
        self.placements.retain(|p| p.image_id != id);
    }

    fn gc_unreferenced(&mut self) {
        let referenced: std::collections::HashSet<u64> =
            self.placements.iter().map(|p| p.image_id).collect();
        let to_remove: Vec<u64> = self
            .images
            .keys()
            .copied()
            // A picture with an id of its own may still be shown later.
            .filter(|id| !referenced.contains(id) && self.images[id].kitty_id.is_none())
            .collect();
        for id in to_remove {
            self.remove_image(id);
        }
        self.order.retain(|id| self.images.contains_key(id));
    }
}

fn validate_rgba(raw: Vec<u8>, w: u32, h: u32) -> Option<(u32, u32, Vec<u8>)> {
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return None;
    }
    let expected = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if raw.len() < expected {
        return None;
    }
    Some((w, h, raw[..expected].to_vec()))
}

fn rgb_to_rgba(raw: &[u8], w: u32, h: u32) -> Option<(u32, u32, Vec<u8>)> {
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return None;
    }
    let px = (w as usize).checked_mul(h as usize)?;
    if raw.len() < px.checked_mul(3)? {
        return None;
    }
    let mut out = Vec::with_capacity(px * 4);
    for chunk in raw[..px * 3].chunks_exact(3) {
        out.push(chunk[0]);
        out.push(chunk[1]);
        out.push(chunk[2]);
        out.push(255);
    }
    Some((w, h, out))
}

fn decode_png(raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(raw);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 || info.width > MAX_IMAGE_DIM || info.height > MAX_IMAGE_DIM {
        return None;
    }
    let buf_size = reader.output_buffer_size();
    if buf_size > DEFAULT_IMAGE_BUDGET_BYTES {
        return None;
    }
    let mut buf = vec![0u8; buf_size];
    let frame_info = reader.next_frame(&mut buf).ok()?;
    let data = &buf[..frame_info.buffer_size()];

    let rgba = match frame_info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((frame_info.width * frame_info.height * 4) as usize);
            for c in data.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((frame_info.width * frame_info.height * 4) as usize);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((frame_info.width * frame_info.height * 4) as usize);
            for c in data.chunks_exact(2) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        }
        _ => return None,
    };
    Some((frame_info.width, frame_info.height, rgba))
}

pub fn decode_sixel(payload: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let q_pos = payload.iter().position(|&b| b == b'q')?;
    let data = &payload[q_pos + 1..];

    let mut palette: HashMap<u16, [u8; 4]> = HashMap::new();
    palette.insert(0, [0, 0, 0, 255]);

    let mut cur_color = [255u8, 255, 255, 255];
    let mut band_y: usize = 0;
    let mut x: usize = 0;
    let mut max_w: usize = 0;
    let mut max_h: usize = 0;
    let mut pixels: HashMap<(usize, usize), [u8; 4]> = HashMap::new();

    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'$' => {
                x = 0;
                i += 1;
            }
            b'-' => {
                x = 0;
                band_y += 6;
                if band_y >= MAX_IMAGE_DIM as usize {
                    break;
                }
                i += 1;
            }
            b'#' => {
                i += 1;
                let start = i;
                while i < data.len() && (data[i].is_ascii_digit() || data[i] == b';') {
                    i += 1;
                }
                let spec = std::str::from_utf8(&data[start..i]).unwrap_or("");
                let nums: Vec<u16> = spec.split(';').filter_map(|s| s.parse().ok()).collect();
                if let Some(&reg) = nums.first() {
                    if nums.len() >= 5 && nums[1] == 2 {
                        let r = ((nums[2].min(100) as u32 * 255) / 100) as u8;
                        let g = ((nums[3].min(100) as u32 * 255) / 100) as u8;
                        let b = ((nums[4].min(100) as u32 * 255) / 100) as u8;
                        let col = [r, g, b, 255];
                        palette.insert(reg, col);
                        cur_color = col;
                    } else if let Some(&col) = palette.get(&reg) {
                        cur_color = col;
                    }
                }
            }
            b'!' => {
                i += 1;
                let start = i;
                while i < data.len() && data[i].is_ascii_digit() {
                    i += 1;
                }
                let count = std::str::from_utf8(&data[start..i])
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(1)
                    .min(MAX_IMAGE_DIM as usize);
                if i < data.len() && (0x3F..=0x7E).contains(&data[i]) {
                    let bits = data[i] - 0x3F;
                    i += 1;
                    for _ in 0..count {
                        if x >= MAX_IMAGE_DIM as usize {
                            break;
                        }
                        plot_sixel_column(&mut pixels, x, band_y, bits, cur_color, &mut max_h);
                        x += 1;
                        max_w = max_w.max(x);
                    }
                }
            }
            b'"' => {
                // Raster attributes `"Pan;Pad;Ph;Pv` — skip params
                i += 1;
                while i < data.len() && (data[i].is_ascii_digit() || data[i] == b';') {
                    i += 1;
                }
            }
            b @ 0x3F..=0x7E => {
                if x < MAX_IMAGE_DIM as usize {
                    plot_sixel_column(&mut pixels, x, band_y, b - 0x3F, cur_color, &mut max_h);
                    x += 1;
                    max_w = max_w.max(x);
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    if max_w == 0 || max_h == 0 {
        return None;
    }
    let w = max_w as u32;
    let h = max_h as u32;
    let mut rgba = vec![0u8; max_w * max_h * 4];
    for ((px, py), col) in pixels {
        let off = (py * max_w + px) * 4;
        if off + 4 <= rgba.len() {
            rgba[off..off + 4].copy_from_slice(&col);
        }
    }
    Some((w, h, rgba))
}

fn plot_sixel_column(
    pixels: &mut HashMap<(usize, usize), [u8; 4]>,
    x: usize,
    band_y: usize,
    bits: u8,
    col: [u8; 4],
    max_h: &mut usize,
) {
    for bit in 0..6 {
        if (bits & (1 << bit)) != 0 {
            let py = band_y + bit;
            if py < MAX_IMAGE_DIM as usize {
                pixels.insert((x, py), col);
                *max_h = (*max_h).max(py + 1);
            }
        }
    }
}
