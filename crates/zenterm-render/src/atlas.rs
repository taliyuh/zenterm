#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtlasEntry {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub bearing_x: i32,
    pub bearing_y: i32,
    pub is_color: bool,
}

/// Epochs are unique across all atlases, so a renderer that switches to a
/// different (shared) font engine can never mistake its atlas for the old one.
fn fresh_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub struct ShelfAtlas {
    pub id: u64,
    pub width: u32,
    pub height: u32,
    first_dim: u32,
    pub max_dim: u32,
    pub channels: usize,
    pub data: Vec<u8>,
    pub dirty: bool,
    /// Bumped whenever existing contents move or vanish (clear / grow):
    /// consumers must re-upload the whole texture.
    pub epoch: u64,
    /// Bumped on every insert.
    pub generation: u64,
    /// (generation, y0, y1) of each insert since the last epoch change.
    log: Vec<(u64, u32, u32)>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
}

impl ShelfAtlas {
    pub fn new(initial_dim: u32, max_dim: u32, channels: usize) -> Self {
        Self {
            id: fresh_epoch(),
            width: initial_dim,
            height: initial_dim,
            first_dim: initial_dim,
            max_dim,
            channels,
            data: vec![0u8; (initial_dim * initial_dim) as usize * channels],
            dirty: true,
            epoch: fresh_epoch(),
            generation: 0,
            log: Vec::new(),
            cursor_x: 1,
            cursor_y: 1,
            row_height: 0,
        }
    }

    /// Creates an atlas that allocates neither CPU backing memory nor GPU texture
    /// until the first glyph is inserted.
    pub fn new_lazy(first_dim: u32, max_dim: u32, channels: usize) -> Self {
        Self {
            id: fresh_epoch(),
            width: 0,
            height: 0,
            first_dim: first_dim.max(16),
            max_dim,
            channels,
            data: Vec::new(),
            dirty: false,
            epoch: fresh_epoch(),
            generation: 0,
            log: Vec::new(),
            cursor_x: 1,
            cursor_y: 1,
            row_height: 0,
        }
    }

    /// Rows `[y0, y1)` that changed after `since_generation` in the current
    /// epoch, or `None` if nothing changed.
    pub fn dirty_rows_since(&self, since_generation: u64) -> Option<(u32, u32)> {
        let start = self.log.partition_point(|&(g, _, _)| g <= since_generation);
        let changed = &self.log[start..];
        if changed.is_empty() {
            return None;
        }
        let y0 = changed.iter().map(|&(_, a, _)| a).min().unwrap_or(0);
        let y1 = changed.iter().map(|&(_, _, b)| b).max().unwrap_or(self.height);
        Some((y0, y1.min(self.height)))
    }

    pub fn clear(&mut self) {
        self.epoch = fresh_epoch();
        self.log.clear();
        self.data.fill(0);
        self.cursor_x = 1;
        self.cursor_y = 1;
        self.row_height = 0;
        self.dirty = true;
    }

    pub fn insert(
        &mut self,
        w: u32,
        h: u32,
        bearing_x: i32,
        bearing_y: i32,
        is_color: bool,
        src: &[u8],
    ) -> Option<AtlasEntry> {
        if w == 0 || h == 0 {
            return Some(AtlasEntry {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
                bearing_x,
                bearing_y,
                is_color,
            });
        }

        if self.width == 0 || self.height == 0 {
            let dim = self.first_dim;
            self.width = dim;
            self.height = dim;
            self.data = vec![0u8; (dim * dim) as usize * self.channels];
            self.epoch = fresh_epoch();
            self.log.clear();
            self.cursor_x = 1;
            self.cursor_y = 1;
            self.row_height = 0;
        }

        let pad = 1;
        if self.cursor_x + w + pad > self.width {
            self.cursor_x = 1;
            self.cursor_y += self.row_height + pad;
            self.row_height = 0;
        }
        if self.cursor_y + h + pad > self.height {
            if !self.grow() {
                return None;
            }
        }

        let x = self.cursor_x;
        let y = self.cursor_y;
        self.cursor_x += w + pad;
        self.row_height = self.row_height.max(h);

        let row_bytes = w as usize * self.channels;
        for row in 0..h {
            let dst_off = ((y + row) * self.width + x) as usize * self.channels;
            let src_off = row as usize * row_bytes;
            if src_off + row_bytes <= src.len() && dst_off + row_bytes <= self.data.len() {
                self.data[dst_off..dst_off + row_bytes]
                    .copy_from_slice(&src[src_off..src_off + row_bytes]);
            }
        }
        self.dirty = true;
        self.generation += 1;
        let y1 = y + h;
        if let Some(last) = self.log.last_mut() {
            if last.1 == y && last.2 == y1 {
                last.0 = self.generation;
            } else if self.log.len() >= 4096 {
                self.epoch = fresh_epoch();
                self.log.clear();
            } else {
                self.log.push((self.generation, y, y1));
            }
        } else {
            self.log.push((self.generation, y, y1));
        }

        Some(AtlasEntry {
            x,
            y,
            width: w,
            height: h,
            bearing_x,
            bearing_y,
            is_color,
        })
    }

    fn grow(&mut self) -> bool {
        let new_w = (self.width * 2).min(self.max_dim);
        let new_h = (self.height * 2).min(self.max_dim);
        if new_w == self.width && new_h == self.height {
            return false;
        }
        let mut next = vec![0u8; (new_w * new_h) as usize * self.channels];
        for row in 0..self.height {
            let old_off = (row * self.width) as usize * self.channels;
            let new_off = (row * new_w) as usize * self.channels;
            let len = self.width as usize * self.channels;
            next[new_off..new_off + len].copy_from_slice(&self.data[old_off..old_off + len]);
        }
        self.width = new_w;
        self.height = new_h;
        self.data = next;
        self.dirty = true;
        self.epoch = fresh_epoch();
        self.log.clear();
        true
    }
}
