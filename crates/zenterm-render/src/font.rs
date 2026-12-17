use crate::atlas::{AtlasEntry, ShelfAtlas};
use crate::box_drawing::{is_procedural_glyph, rasterize_procedural};
use fontdb::{Database, Family, Query, Stretch, Style, Weight};
use rustybuzz::{ttf_parser::Tag, Feature, UnicodeBuffer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::hash::{BuildHasherDefault, Hasher};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::Format;
use swash::FontRef;
use zenterm_config::FontConfig;
use zenterm_vt::CellSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellMetrics {
    pub cell_width: u32,
    pub cell_height: u32,
    pub baseline: i32,
    pub underline_offset: i32,
    pub underline_thickness: u32,
    pub ppem_u32: u32,
}

/// A loaded font face. Font bytes are memory-mapped once per file for the whole
/// process and never unmapped, so faces can borrow them for `'static` and be
/// parsed exactly once instead of on every shaping call.
struct LoadedFont {
    data: &'static [u8],
    face_index: u32,
    rb_face: Option<rustybuzz::Face<'static>>,
}

impl LoadedFont {
    fn new(data: &'static [u8], face_index: u32) -> Self {
        Self {
            data,
            face_index,
            rb_face: rustybuzz::Face::from_slice(data, face_index),
        }
    }

    fn as_swash(&self) -> Option<FontRef<'static>> {
        FontRef::from_index(self.data, self.face_index as usize)
    }
}

thread_local! {
    /// System font database, scanned once per process (not once per pane).
    static FONT_DB: std::cell::OnceCell<Rc<Database>> = const { std::cell::OnceCell::new() };
    /// Font file bytes, keyed by path, shared by every engine.
    static FONT_BYTES: RefCell<HashMap<PathBuf, &'static [u8]>> = RefCell::new(HashMap::new());
    /// Live engines, so panes with identical font settings share glyph atlases.
    static ENGINES: RefCell<Vec<(FontConfig, u64, bool, Weak<RefCell<FontEngine>>)>> =
        const { RefCell::new(Vec::new()) };
}

fn shared_db() -> Rc<Database> {
    FONT_DB.with(|cell| {
        Rc::clone(cell.get_or_init(|| {
            let mut db = Database::new();
            db.load_system_fonts();
            Rc::new(db)
        }))
    })
}

fn map_font_file(path: &Path) -> Option<&'static [u8]> {
    if let Some(bytes) = FONT_BYTES.with(|m| m.borrow().get(path).copied()) {
        return Some(bytes);
    }
    let file = fs::File::open(path).ok()?;
    // Safety: font files are treated as read-only system assets. The mapping is
    // intentionally leaked so glyph data can be borrowed for the process lifetime.
    let bytes: &'static [u8] = match unsafe { memmap2::Mmap::map(&file) } {
        Ok(mmap) => {
            let leaked: &'static memmap2::Mmap = Box::leak(Box::new(mmap));
            &leaked[..]
        }
        Err(_) => Box::leak(fs::read(path).ok()?.into_boxed_slice()),
    };
    FONT_BYTES.with(|m| m.borrow_mut().insert(path.to_path_buf(), bytes));
    Some(bytes)
}

/// Small, fast non-cryptographic hasher (FxHash) for the hot shaping caches.
#[derive(Default, Clone, Copy)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

type FxBuild = BuildHasherDefault<FxHasher>;

/// One shaped glyph of a cached row: which cell (index into the row slice) it
/// belongs to and where it lives in the atlas.
#[derive(Debug, Clone, Copy)]
struct CachedGlyph {
    cell_idx: u32,
    entry: AtlasEntry,
}

const ROW_CACHE_LIMIT: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    font_idx: usize,
    glyph_id: u16,
    ppem_u32: u32,
    weight: u16,
    wide: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ProceduralKey {
    ch: char,
    cell_w: u32,
    cell_h: u32,
}

#[derive(Debug, Clone)]
pub struct DrawGlyph {
    /// Index of the owning cell within the row slice passed to shaping.
    pub cell_idx: usize,
    pub col: usize,
    pub row: usize,
    pub fg: [u8; 3],
    pub entry: AtlasEntry,
}

pub struct FontEngine {
    db: Rc<Database>,
    regular_idx: usize,
    bold_idx: usize,
    italic_idx: usize,
    bold_italic_idx: usize,
    fallback_indices: Vec<usize>,
    fonts: Vec<LoadedFont>,
    scale_ctx: ScaleContext,
    pub mono_atlas: ShelfAtlas,
    pub color_atlas: ShelfAtlas,
    glyph_cache: HashMap<GlyphKey, AtlasEntry, FxBuild>,
    proc_cache: HashMap<ProceduralKey, AtlasEntry, FxBuild>,
    /// Which font renders a char, keyed by (char, primary font index).
    font_for_char: HashMap<(char, usize), usize, FxBuild>,
    /// Shaped rows keyed by their exact content (chars + shaping-relevant flags).
    row_cache: HashMap<Box<[u32]>, Rc<[CachedGlyph]>, FxBuild>,
    row_key_buf: Vec<u32>,
    features: Vec<Feature>,
    config: FontConfig,
    scale_factor: f64,
    is_dark: bool,
    metrics: CellMetrics,
}

impl FontEngine {
    pub fn new(config: FontConfig, scale_factor: f64, is_dark: bool) -> Self {
        let mut engine = Self {
            db: shared_db(),
            regular_idx: 0,
            bold_idx: 0,
            italic_idx: 0,
            bold_italic_idx: 0,
            fallback_indices: Vec::new(),
            fonts: Vec::new(),
            scale_ctx: ScaleContext::new(),
            mono_atlas: ShelfAtlas::new(1024, 4096, 1),
            color_atlas: ShelfAtlas::new(512, 2048, 4),
            glyph_cache: HashMap::default(),
            proc_cache: HashMap::default(),
            font_for_char: HashMap::default(),
            row_cache: HashMap::default(),
            row_key_buf: Vec::new(),
            features: Vec::new(),
            config,
            scale_factor: scale_factor.max(0.5),
            is_dark,
            metrics: CellMetrics {
                cell_width: 10,
                cell_height: 20,
                baseline: 15,
                underline_offset: 3,
                underline_thickness: 1,
                ppem_u32: 18,
            },
        };
        engine.reload_fonts();
        engine.recompute_metrics();
        engine.rebuild_features();
        engine
    }

    /// Returns the engine shared by every pane with the same font settings,
    /// creating it on first use. Sharing avoids re-scanning system fonts,
    /// re-loading font files and duplicating glyph atlases per pane.
    pub fn shared(config: FontConfig, scale_factor: f64, is_dark: bool) -> Rc<RefCell<FontEngine>> {
        let scale_factor = scale_factor.max(0.5);
        let scale_bits = scale_factor.to_bits();
        let existing = ENGINES.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|(_, _, _, w)| w.strong_count() > 0);
            list.iter()
                .find(|(c, s, d, _)| *s == scale_bits && *d == is_dark && *c == config)
                .and_then(|(_, _, _, w)| w.upgrade())
        });
        if let Some(engine) = existing {
            return engine;
        }
        let engine = Rc::new(RefCell::new(FontEngine::new(config.clone(), scale_factor, is_dark)));
        ENGINES.with(|list| {
            list.borrow_mut()
                .push((config, scale_bits, is_dark, Rc::downgrade(&engine)))
        });
        engine
    }

    /// True if this engine was built for exactly these settings.
    pub fn matches(&self, config: &FontConfig, scale_factor: f64, is_dark: bool) -> bool {
        self.is_dark == is_dark
            && (self.scale_factor - scale_factor.max(0.5)).abs() <= 0.01
            && self.config == *config
    }

    fn rebuild_features(&mut self) {
        let on = u32::from(self.config.ligatures);
        self.features = vec![
            Feature::new(Tag::from_bytes(b"calt"), on, ..),
            Feature::new(Tag::from_bytes(b"clig"), on, ..),
            Feature::new(Tag::from_bytes(b"liga"), on, ..),
        ];
    }

    pub fn update(&mut self, config: FontConfig, scale_factor: f64, is_dark: bool) -> bool {
        let scale_factor = scale_factor.max(0.5);
        let fonts_changed = self.config.family != config.family
            || self.config.fallback != config.fallback
            || (self.config.size - config.size).abs() > 0.01
            || (self.config.line_height - config.line_height).abs() > 0.005
            || self.config.weight_dark != config.weight_dark
            || self.config.weight_light != config.weight_light
            || (self.scale_factor - scale_factor).abs() > 0.01
            || self.is_dark != is_dark;

        self.config = config;
        self.scale_factor = scale_factor;
        self.is_dark = is_dark;

        if fonts_changed {
            self.reload_fonts();
            self.recompute_metrics();
            self.glyph_cache.clear();
            self.proc_cache.clear();
            self.font_for_char.clear();
            self.row_cache.clear();
            self.mono_atlas.clear();
            self.color_atlas.clear();
        }
        if self.features.is_empty()
            || (self.features[0].value != 0) != self.config.ligatures
        {
            self.rebuild_features();
            self.row_cache.clear();
        }
        fonts_changed
    }

    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    pub fn ligatures_enabled(&self) -> bool {
        self.config.ligatures
    }

    fn active_weight(&self, bold: bool) -> u16 {
        let base = if self.is_dark {
            self.config.weight_dark
        } else {
            self.config.weight_light
        };
        if bold {
            (base + 200).min(800)
        } else {
            base
        }
    }

    fn ppem(&self) -> f32 {
        (self.config.size * (96.0 / 72.0) * self.scale_factor as f32).max(8.0)
    }

    fn reload_fonts(&mut self) {
        self.fonts.clear();
        self.fallback_indices.clear();

        let weight = if self.is_dark {
            Weight(self.config.weight_dark)
        } else {
            Weight(self.config.weight_light)
        };

        let family = self.config.family.clone();
        self.regular_idx = self
            .load_query(&family, weight, Style::Normal)
            .or_else(|| self.load_monospace_fallback())
            .unwrap_or(0);
        self.bold_idx = self
            .load_query(&family, Weight::BOLD, Style::Normal)
            .unwrap_or(self.regular_idx);
        self.italic_idx = self
            .load_query(&family, weight, Style::Italic)
            .unwrap_or(self.regular_idx);
        self.bold_italic_idx = self
            .load_query(&family, Weight::BOLD, Style::Italic)
            .unwrap_or(self.bold_idx);

        for fb in &self.config.fallback.clone() {
            if let Some(idx) = self.load_query(fb, Weight::NORMAL, Style::Normal) {
                if !self.fallback_indices.contains(&idx) && idx != self.regular_idx {
                    self.fallback_indices.push(idx);
                }
            }
        }
    }

    fn load_monospace_fallback(&mut self) -> Option<usize> {
        let q = Query {
            families: &[Family::Monospace],
            weight: Weight::NORMAL,
            stretch: Stretch::Normal,
            style: Style::Normal,
        };
        self.load_fontdb_id(self.db.query(&q)?)
    }

    fn load_query(&mut self, family: &str, weight: Weight, style: Style) -> Option<usize> {
        let fam = [Family::Name(family)];
        let q = Query {
            families: &fam,
            weight,
            stretch: Stretch::Normal,
            style,
        };
        let id = self.db.query(&q)?;
        self.load_fontdb_id(id)
    }

    fn load_fontdb_id(&mut self, id: fontdb::ID) -> Option<usize> {
        let face = self.db.face(id)?;
        let face_index = face.index;
        let data: &'static [u8] = match &face.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => map_font_file(path)?,
            fontdb::Source::Binary(bin) => Box::leak(bin.as_ref().as_ref().to_vec().into_boxed_slice()),
        };
        // Reuse an already-loaded face (e.g. bold == regular for variable fonts).
        if let Some(existing) = self
            .fonts
            .iter()
            .position(|f| std::ptr::eq(f.data, data) && f.face_index == face_index)
        {
            return Some(existing);
        }
        let idx = self.fonts.len();
        self.fonts.push(LoadedFont::new(data, face_index));
        Some(idx)
    }

    fn recompute_metrics(&mut self) {
        let ppem = self.ppem();
        let ppem_u32 = ppem.round().max(8.0) as u32;
        if let Some(font) = self.fonts.get(self.regular_idx).and_then(|f| f.as_swash()) {
            let gm = font.metrics(&[]);
            let scale = if gm.units_per_em > 0 {
                ppem / gm.units_per_em as f32
            } else {
                1.0
            };
            let zero_gid = font.charmap().map('0');
            let adv = font.glyph_metrics(&[]).advance_width(zero_gid) * scale;
            let cell_width = adv.round().max(4.0) as u32;
            let ascent = gm.ascent * scale;
            let descent = gm.descent * scale;
            let raw_h = (ascent + descent).max(ppem);
            let cell_height = (raw_h * self.config.line_height).round().max(8.0) as u32;
            let baseline = ((cell_height as f32 + ascent - descent) * 0.5).round() as i32;
            let underline_offset = (-gm.underline_offset * scale).round().max(1.0) as i32;
            let underline_thickness = (gm.stroke_size * scale).round().max(1.0) as u32;

            self.metrics = CellMetrics {
                cell_width,
                cell_height,
                baseline,
                underline_offset,
                underline_thickness,
                ppem_u32,
            };
        }
    }

    pub fn shape_and_prepare_row(&mut self, row_cells: &[CellSnapshot]) -> Vec<DrawGlyph> {
        let mut out = Vec::with_capacity(row_cells.len());
        self.shape_row_into(row_cells, &mut out);
        out
    }

    /// Shapes one row (cells in column order) and appends its glyphs to `out`.
    /// Rows are cached by content, so unchanged rows cost a hash lookup.
    pub fn shape_row_into(&mut self, row_cells: &[CellSnapshot], out: &mut Vec<DrawGlyph>) {
        let Some(first) = row_cells.first() else {
            return;
        };
        let row = first.row;

        let mut key = std::mem::take(&mut self.row_key_buf);
        key.clear();
        for c in row_cells {
            let bits = u32::from(c.flags.bold)
                | (u32::from(c.flags.italic) << 1)
                | (u32::from(c.flags.wide_char) << 2)
                | (u32::from(c.flags.wide_char_spacer) << 3);
            key.push(c.c as u32 | (bits << 21));
            for &zw in &c.zerowidth {
                key.push(zw as u32 | (1 << 30));
            }
            // Column positions matter for cached cell indices: mark gaps.
            key.push(c.col as u32 | (1 << 31));
        }

        let cached = self.row_cache.get(key.as_slice()).cloned();
        let glyphs = match cached {
            Some(g) => {
                self.row_key_buf = key;
                g
            }
            None => {
                let mut fresh = Vec::new();
                self.shape_row_uncached(row_cells, &mut fresh);
                let g: Rc<[CachedGlyph]> = fresh.into();
                if self.row_cache.len() >= ROW_CACHE_LIMIT {
                    self.row_cache.clear();
                }
                self.row_cache.insert(key.clone().into_boxed_slice(), Rc::clone(&g));
                self.row_key_buf = key;
                g
            }
        };

        out.reserve(glyphs.len());
        for g in glyphs.iter() {
            let cell = &row_cells[g.cell_idx as usize];
            out.push(DrawGlyph {
                cell_idx: g.cell_idx as usize,
                col: cell.col,
                row,
                fg: cell.fg,
                entry: g.entry,
            });
        }
    }

    fn shape_row_uncached(&mut self, row_cells: &[CellSnapshot], out: &mut Vec<CachedGlyph>) {
        let mut i = 0;
        let mut run_text = String::new();
        let mut byte_to_cell_idx = Vec::new();

        while i < row_cells.len() {
            let cell = &row_cells[i];
            if cell.flags.wide_char_spacer {
                i += 1;
                continue;
            }
            if is_procedural_glyph(cell.c) && cell.zerowidth.is_empty() {
                if let Some(entry) = self.ensure_procedural(cell.c) {
                    out.push(CachedGlyph { cell_idx: i as u32, entry });
                }
                i += 1;
                continue;
            }

            if cell.c == ' ' && cell.zerowidth.is_empty() {
                i += 1;
                continue;
            }

            // Group a run of contiguous non-procedural, non-space cells sharing bold/italic
            let bold = cell.flags.bold;
            let italic = cell.flags.italic;
            run_text.clear();
            byte_to_cell_idx.clear();

            while i < row_cells.len() {
                let c = &row_cells[i];
                if c.flags.wide_char_spacer {
                    i += 1;
                    continue;
                }
                if c.flags.bold != bold || c.flags.italic != italic {
                    break;
                }
                if (is_procedural_glyph(c.c) && c.zerowidth.is_empty())
                    || (c.c == ' ' && c.zerowidth.is_empty())
                {
                    break;
                }
                run_text.push(c.c);
                for &zw in &c.zerowidth {
                    run_text.push(zw);
                }
                while byte_to_cell_idx.len() < run_text.len() {
                    byte_to_cell_idx.push(i);
                }
                i += 1;
            }

            let primary_idx = match (bold, italic) {
                (false, false) => self.regular_idx,
                (true, false) => self.bold_idx,
                (false, true) => self.italic_idx,
                (true, true) => self.bold_italic_idx,
            };

            self.shape_run_into(&run_text, &byte_to_cell_idx, row_cells, primary_idx, bold, out);
        }
    }

    fn shape_run_into(
        &mut self,
        run_text: &str,
        byte_to_cell_idx: &[usize],
        row_cells: &[CellSnapshot],
        primary_idx: usize,
        bold: bool,
        out: &mut Vec<CachedGlyph>,
    ) {
        if run_text.is_empty() || self.fonts.is_empty() {
            return;
        }

        // Split into sub-runs by which font supports each cluster's base character
        let mut char_iter = run_text.char_indices().peekable();
        while let Some(&(seg_start, first_ch)) = char_iter.peek() {
            let font_idx = self.pick_font_for_char(first_ch, primary_idx);
            let mut seg_end = run_text.len();
            while let Some(&(pos, ch)) = char_iter.peek() {
                if pos > seg_start && self.pick_font_for_char(ch, primary_idx) != font_idx {
                    seg_end = pos;
                    break;
                }
                char_iter.next();
            }

            let segment = &run_text[seg_start..seg_end];
            let shaped = self.shape_with_font(segment, font_idx);
            let weight = self.active_weight(bold);

            for sg in shaped {
                let abs_byte = seg_start + sg.cluster;
                let cell_idx = byte_to_cell_idx
                    .get(abs_byte)
                    .copied()
                    .unwrap_or_else(|| *byte_to_cell_idx.last().unwrap_or(&0));
                let wide = row_cells[cell_idx].flags.wide_char;
                if let Some(entry) = self.ensure_glyph(font_idx, sg.glyph_id, weight, wide) {
                    if entry.width > 0 && entry.height > 0 {
                        out.push(CachedGlyph { cell_idx: cell_idx as u32, entry });
                    }
                }
            }
        }
    }

    fn pick_font_for_char(&mut self, ch: char, primary_idx: usize) -> usize {
        if ch.is_ascii() {
            return primary_idx;
        }
        if let Some(&idx) = self.font_for_char.get(&(ch, primary_idx)) {
            return idx;
        }
        let mut found = primary_idx;
        if !self.font_has_glyph(primary_idx, ch) {
            for &fb in &self.fallback_indices {
                if self.font_has_glyph(fb, ch) {
                    found = fb;
                    break;
                }
            }
        }
        self.font_for_char.insert((ch, primary_idx), found);
        found
    }

    fn font_has_glyph(&self, font_idx: usize, ch: char) -> bool {
        self.fonts
            .get(font_idx)
            .and_then(|f| f.as_swash())
            .map(|f| f.charmap().map(ch) != 0)
            .unwrap_or(false)
    }

    fn shape_with_font(&self, text: &str, font_idx: usize) -> Vec<ShapedGlyph> {
        let Some(face) = self.fonts.get(font_idx).and_then(|f| f.rb_face.as_ref()) else {
            return Vec::new();
        };
        let mut buf = UnicodeBuffer::new();
        buf.push_str(text);

        let glyph_buf = rustybuzz::shape(face, &self.features, buf);
        let infos = glyph_buf.glyph_infos();
        infos
            .iter()
            .map(|info| ShapedGlyph {
                glyph_id: info.glyph_id as u16,
                cluster: info.cluster as usize,
            })
            .collect()
    }

    fn ensure_procedural(&mut self, ch: char) -> Option<AtlasEntry> {
        let key = ProceduralKey {
            ch,
            cell_w: self.metrics.cell_width,
            cell_h: self.metrics.cell_height,
        };
        if let Some(&entry) = self.proc_cache.get(&key) {
            return Some(entry);
        }
        let bitmap = rasterize_procedural(ch, key.cell_w, key.cell_h)?;
        let entry = self.mono_atlas.insert(
            key.cell_w,
            key.cell_h,
            0,
            self.metrics.baseline,
            false,
            &bitmap,
        )?;
        self.proc_cache.insert(key, entry);
        Some(entry)
    }

    fn ensure_glyph(
        &mut self,
        font_idx: usize,
        glyph_id: u16,
        weight: u16,
        wide: bool,
    ) -> Option<AtlasEntry> {
        let key = GlyphKey {
            font_idx,
            glyph_id,
            ppem_u32: self.metrics.ppem_u32,
            weight,
            wide,
        };
        if let Some(&entry) = self.glyph_cache.get(&key) {
            return Some(entry);
        }

        let font_ref = self.fonts.get(font_idx)?.as_swash()?;
        let ppem = self.ppem();
        let target_w = if wide {
            self.metrics.cell_width * 2
        } else {
            self.metrics.cell_width
        };

        let mut scaler = self
            .scale_ctx
            .builder(font_ref)
            .size(ppem)
            .hint(true)
            .variations(&[("wght", weight as f32)])
            .build();

        let sources = [
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ];
        let image = Render::new(&sources)
            .format(Format::Alpha)
            .render(&mut scaler, glyph_id)?;

        let w = image.placement.width;
        let h = image.placement.height;
        let bx = image.placement.left;
        let by = image.placement.top;

        let entry = match image.content {
            Content::Color => {
                // Scale oversized color emoji to fit within the cell cleanly if needed
                let (sw, sh, scaled_data, sb_x, sb_y) =
                    fit_color_bitmap(&image.data, w, h, target_w, self.metrics.cell_height, self.metrics.baseline);
                self.color_atlas
                    .insert(sw, sh, sb_x, sb_y, true, &scaled_data)?
            }
            Content::Mask => {
                self.mono_atlas.insert(w, h, bx, by, false, &image.data)?
            }
            Content::SubpixelMask => {
                let alpha: Vec<u8> = image
                    .data
                    .chunks_exact(4)
                    .map(|px| ((px[0] as u16 + px[1] as u16 + px[2] as u16) / 3) as u8)
                    .collect();
                self.mono_atlas.insert(w, h, bx, by, false, &alpha)?
            }
        };

        self.glyph_cache.insert(key, entry);
        Some(entry)
    }

    pub fn shape_hint_label(&mut self, label: &str, row: usize, start_col: usize) -> Vec<DrawGlyph> {
        let mut out = Vec::with_capacity(label.len());
        self.shape_label_into(label, row, start_col, true, &mut out);
        out
    }

    /// Lays out a short UI label one glyph per cell (no ligatures), using only
    /// cached lookups once its glyphs are in the atlas.
    pub fn shape_label_into(
        &mut self,
        label: &str,
        row: usize,
        start_col: usize,
        bold: bool,
        out: &mut Vec<DrawGlyph>,
    ) {
        let weight = self.active_weight(bold);
        let primary = if bold { self.bold_idx } else { self.regular_idx };
        for (i, ch) in label.chars().enumerate() {
            if ch == ' ' {
                continue;
            }
            let font_idx = self.pick_font_for_char(ch, primary);
            let Some(glyph_id) = self
                .fonts
                .get(font_idx)
                .and_then(|f| f.as_swash())
                .map(|f| f.charmap().map(ch))
            else {
                continue;
            };
            if let Some(entry) = self.ensure_glyph(font_idx, glyph_id, weight, false) {
                if entry.width > 0 && entry.height > 0 {
                    out.push(DrawGlyph {
                        cell_idx: i,
                        col: start_col + i,
                        row,
                        fg: [255, 255, 255],
                        entry,
                    });
                }
            }
        }
    }

    pub fn sample_font_count(&self) -> usize {
        self.fonts.len()
    }
}

#[derive(Debug, Clone, Copy)]
struct ShapedGlyph {
    glyph_id: u16,
    cluster: usize,
}

fn fit_color_bitmap(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    max_w: u32,
    max_h: u32,
    baseline: i32,
) -> (u32, u32, Vec<u8>, i32, i32) {
    if src_w == 0 || src_h == 0 || (src_w <= max_w && src_h <= max_h) {
        return (src_w, src_h, rgba.to_vec(), 0, src_h as i32 - 2);
    }
    let scale = (max_w as f32 / src_w as f32).min(max_h as f32 / src_h as f32);
    let dst_w = (src_w as f32 * scale).round().max(1.0) as u32;
    let dst_h = (src_h as f32 * scale).round().max(1.0) as u32;
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for y in 0..dst_h {
        let sy = ((y as f32 / dst_h as f32) * src_h as f32).min((src_h - 1) as f32) as u32;
        for x in 0..dst_w {
            let sx = ((x as f32 / dst_w as f32) * src_w as f32).min((src_w - 1) as f32) as u32;
            let si = ((sy * src_w + sx) * 4) as usize;
            let di = ((y * dst_w + x) * 4) as usize;
            if si + 4 <= rgba.len() {
                out[di..di + 4].copy_from_slice(&rgba[si..si + 4]);
            }
        }
    }
    let top = (baseline - ((max_h as i32 - dst_h as i32) / 2)).max(dst_h as i32 - 2);
    (dst_w, dst_h, out, ((max_w - dst_w) / 2) as i32, top)
}
