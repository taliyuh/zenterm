use crate::atlas::{AtlasEntry, ShelfAtlas};
use crate::font::{clip_to_cols, CellMetrics, DrawGlyph, FontEngine};
use glow::HasContext;
use std::cell::RefCell;
use std::collections::HashMap;
use zenterm_config::ThemePalette;
use zenterm_vt::{CursorShape, LinkHit, QuickSelectMatch, RenderSnapshot, UnderlineStyle};

#[derive(Debug, Clone, Copy)]
pub struct PaneRenderState<'a> {
    pub is_focused: bool,
    pub window_focused: bool,
    pub cursor_blink_visible: bool,
    pub inactive_dim: f32,
    pub padding_x: u16,
    pub padding_y: u16,
    pub hovered_link: Option<&'a LinkHit>,
    pub ctrl_held: bool,
    pub quick_select: Option<(&'a [QuickSelectMatch], &'a str)>,
    pub ghost_text: Option<(usize, usize, &'a str)>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct QuadInstance {
    pos: [f32; 2],
    size: [f32; 2],
    color: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<QuadInstance>() == 20);

#[repr(C)]
#[derive(Clone, Copy)]
struct GlyphInstance {
    pos: [f32; 2],
    size: [f32; 2],
    uv_px: [u16; 4],
    color: [u8; 4],
}

const _: () = assert!(std::mem::size_of::<GlyphInstance>() == 28);

#[derive(Default)]
struct RenderScratch {
    quads: Vec<QuadInstance>,
    mono: Vec<GlyphInstance>,
    color: Vec<GlyphInstance>,
    qs_mono: Vec<GlyphInstance>,
    glyphs: Vec<DrawGlyph>,
    qs_glyphs: Vec<DrawGlyph>,
    row_overlays: Vec<QuadInstance>,
    image_verts: Vec<GlyphInstance>,
    note_colors: Vec<(usize, [u8; 4])>,
}

impl RenderScratch {
    fn clear_for_frame(&mut self) {
        self.quads.clear();
        self.mono.clear();
        self.color.clear();
        self.qs_mono.clear();
        self.glyphs.clear();
        self.qs_glyphs.clear();
        self.row_overlays.clear();
        self.image_verts.clear();
        self.note_colors.clear();
    }
}

/// What a GL texture currently holds of a (possibly shared) atlas.
#[derive(Debug, Clone, Copy, Default)]
struct AtlasSync {
    epoch: u64,
    generation: u64,
    size: (u32, u32),
}

struct SharedTexEntry {
    tex: glow::Texture,
    sync: AtlasSync,
    refs: usize,
}

thread_local! {
    static RENDER_SCRATCH: RefCell<RenderScratch> = RefCell::new(RenderScratch::default());
    static SHARED_ATLAS_TEX: RefCell<HashMap<u64, SharedTexEntry>> = RefCell::new(HashMap::new());
}

/// Instanced OpenGL renderer for coloured quads (backgrounds, decorations, cursor, hints)
/// and textured quads (monochrome R8 glyphs, colour RGBA8 emoji, inline images).
pub struct TerminalRenderer {
    quad_program: glow::Program,
    glyph_program: glow::Program,
    quad_vao: glow::VertexArray,
    quad_vbo: glow::Buffer,
    glyph_vao: glow::VertexArray,
    glyph_vbo: glow::Buffer,
    mono_atlas_id: Option<u64>,
    color_atlas_id: Option<u64>,
    local_mono_tex: Option<glow::Texture>,
    local_color_tex: Option<glow::Texture>,
    local_mono_sync: AtlasSync,
    local_color_sync: AtlasSync,
    image_textures: HashMap<u64, glow::Texture>,
    u_quad_viewport: Option<glow::UniformLocation>,
    u_glyph_viewport: Option<glow::UniformLocation>,
    u_glyph_tex_size: Option<glow::UniformLocation>,
    u_glyph_is_color: Option<glow::UniformLocation>,
    u_glyph_tex: Option<glow::UniformLocation>,
}

impl TerminalRenderer {
    /// # Safety
    /// Must be called with a current OpenGL 3.3 Core or OpenGL ES 3.0+ context.
    pub unsafe fn new(gl: &glow::Context) -> Result<Self, String> {
        let is_gles = gl.version().is_embedded;
        let header = if is_gles {
            "#version 300 es\nprecision highp float;\n"
        } else {
            "#version 330 core\n"
        };

        let quad_vs = format!(
            "{header}
            layout (location = 0) in vec2 a_pos;
            layout (location = 1) in vec2 a_size;
            layout (location = 2) in vec4 a_color;
            uniform vec2 u_viewport;
            out vec4 v_color;
            void main() {{
                vec2 corner = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));
                vec2 p = a_pos + corner * a_size;
                vec2 ndc = (p / u_viewport) * 2.0 - 1.0;
                ndc.y = -ndc.y;
                gl_Position = vec4(ndc, 0.0, 1.0);
                v_color = a_color;
            }}"
        );
        let quad_fs = format!(
            "{header}
            in vec4 v_color;
            out vec4 frag_color;
            void main() {{
                frag_color = vec4(v_color.rgb * v_color.a, v_color.a);
            }}"
        );

        let glyph_vs = format!(
            "{header}
            layout (location = 0) in vec2 a_pos;
            layout (location = 1) in vec2 a_size;
            layout (location = 2) in vec4 a_uv_px;
            layout (location = 3) in vec4 a_color;
            uniform vec2 u_viewport;
            uniform vec2 u_tex_size;
            out vec2 v_uv;
            out vec4 v_color;
            void main() {{
                vec2 corner = vec2(float(gl_VertexID & 1), float((gl_VertexID >> 1) & 1));
                vec2 p = a_pos + corner * a_size;
                vec2 ndc = (p / u_viewport) * 2.0 - 1.0;
                ndc.y = -ndc.y;
                gl_Position = vec4(ndc, 0.0, 1.0);
                v_uv = (a_uv_px.xy + corner * a_uv_px.zw) / u_tex_size;
                v_color = a_color;
            }}"
        );
        let glyph_fs = format!(
            "{header}
            in vec2 v_uv;
            in vec4 v_color;
            uniform sampler2D u_tex;
            uniform int u_is_color;
            out vec4 frag_color;
            void main() {{
                vec4 texel = texture(u_tex, v_uv);
                if (u_is_color == 1) {{
                    float a = texel.a * v_color.a;
                    frag_color = vec4(texel.rgb * a, a);
                }} else {{
                    float cov = pow(texel.r, 0.92);
                    float a = cov * v_color.a;
                    frag_color = vec4(v_color.rgb * a, a);
                }}
            }}"
        );

        let quad_program = compile_program(gl, &quad_vs, &quad_fs)?;
        let glyph_program = compile_program(gl, &glyph_vs, &glyph_fs)?;

        let quad_vao = gl.create_vertex_array()?;
        let quad_vbo = gl.create_buffer()?;
        gl.bind_vertex_array(Some(quad_vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(quad_vbo));
        let q_stride = std::mem::size_of::<QuadInstance>() as i32;
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, q_stride, 0);
        gl.vertex_attrib_divisor(0, 1);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, q_stride, 8);
        gl.vertex_attrib_divisor(1, 1);
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_BYTE, true, q_stride, 16);
        gl.vertex_attrib_divisor(2, 1);

        let glyph_vao = gl.create_vertex_array()?;
        let glyph_vbo = gl.create_buffer()?;
        gl.bind_vertex_array(Some(glyph_vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(glyph_vbo));
        let g_stride = std::mem::size_of::<GlyphInstance>() as i32;
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, g_stride, 0);
        gl.vertex_attrib_divisor(0, 1);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, g_stride, 8);
        gl.vertex_attrib_divisor(1, 1);
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(2, 4, glow::UNSIGNED_SHORT, false, g_stride, 16);
        gl.vertex_attrib_divisor(2, 1);
        gl.enable_vertex_attrib_array(3);
        gl.vertex_attrib_pointer_f32(3, 4, glow::UNSIGNED_BYTE, true, g_stride, 24);
        gl.vertex_attrib_divisor(3, 1);

        gl.bind_vertex_array(None);

        Ok(Self {
            u_quad_viewport: gl.get_uniform_location(quad_program, "u_viewport"),
            u_glyph_viewport: gl.get_uniform_location(glyph_program, "u_viewport"),
            u_glyph_tex_size: gl.get_uniform_location(glyph_program, "u_tex_size"),
            u_glyph_is_color: gl.get_uniform_location(glyph_program, "u_is_color"),
            u_glyph_tex: gl.get_uniform_location(glyph_program, "u_tex"),
            quad_program,
            glyph_program,
            quad_vao,
            quad_vbo,
            glyph_vao,
            glyph_vbo,
            mono_atlas_id: None,
            color_atlas_id: None,
            local_mono_tex: None,
            local_color_tex: None,
            local_mono_sync: AtlasSync::default(),
            local_color_sync: AtlasSync::default(),
            image_textures: HashMap::new(),
        })
    }

    /// # Safety
    /// Must be called with the same active GL context used to construct `self`.
    pub unsafe fn destroy(&self, gl: &glow::Context) {
        gl.delete_program(self.quad_program);
        gl.delete_program(self.glyph_program);
        gl.delete_vertex_array(self.quad_vao);
        gl.delete_buffer(self.quad_vbo);
        gl.delete_vertex_array(self.glyph_vao);
        gl.delete_buffer(self.glyph_vbo);
        if let Some(id) = self.mono_atlas_id {
            release_shared_atlas_tex(gl, id);
        }
        if let Some(id) = self.color_atlas_id {
            release_shared_atlas_tex(gl, id);
        }
        if let Some(tex) = self.local_mono_tex {
            gl.delete_texture(tex);
        }
        if let Some(tex) = self.local_color_tex {
            gl.delete_texture(tex);
        }
        for &tex in self.image_textures.values() {
            gl.delete_texture(tex);
        }
    }

    /// Computes balanced pixel margins for the terminal grid inside `viewport_px`,
    /// aligned to device pixels so glyphs stay razor-sharp under fractional scaling.
    pub fn grid_origin(
        viewport_px: (i32, i32),
        cols: usize,
        rows: usize,
        metrics: CellMetrics,
        pad_x_logical: u16,
        pad_y_logical: u16,
        scale_factor: f64,
    ) -> (i32, i32) {
        let min_x = (pad_x_logical as f64 * scale_factor).round() as i32;
        let min_y = (pad_y_logical as f64 * scale_factor).round() as i32;
        let grid_w = cols as i32 * metrics.cell_width as i32;
        let grid_h = rows as i32 * metrics.cell_height as i32;
        let extra_x = (viewport_px.0 - grid_w - min_x * 2).max(0) / 2;
        let extra_y = (viewport_px.1 - grid_h - min_y * 2).max(0) / 2;
        (min_x + extra_x, min_y + extra_y)
    }

    /// # Safety
    /// Must be called with the active GL context during `GLArea::render`.
    pub unsafe fn render(
        &mut self,
        gl: &glow::Context,
        fonts: &mut FontEngine,
        snapshot: &RenderSnapshot,
        viewport_px: (i32, i32),
        scale_factor: f64,
        theme: &ThemePalette,
        state: PaneRenderState<'_>,
    ) {
        let vw = viewport_px.0.max(1) as f32;
        let vh = viewport_px.1.max(1) as f32;
        gl.viewport(0, 0, viewport_px.0.max(1), viewport_px.1.max(1));
        gl.enable(glow::BLEND);
        gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);

        fonts.make_room();
        let metrics = fonts.metrics();
        let (ox, oy) = Self::grid_origin(
            viewport_px,
            snapshot.cols,
            snapshot.rows,
            metrics,
            state.padding_x,
            state.padding_y,
            scale_factor,
        );

        let clear_rgb = snapshot
            .edge_bg
            .unwrap_or([theme.bg.r, theme.bg.g, theme.bg.b]);
        let dim_t = if !state.is_focused && state.inactive_dim > 0.0 {
            Some((state.inactive_dim * (theme.dim_bg_mix / 0.35)).clamp(0.0, 0.7))
        } else {
            None
        };
        let clear_rgb = if let Some(t) = dim_t {
            mix_rgb(clear_rgb, [theme.shell.r, theme.shell.g, theme.shell.b], t)
        } else {
            clear_rgb
        };
        gl.clear_color(
            clear_rgb[0] as f32 / 255.0,
            clear_rgb[1] as f32 / 255.0,
            clear_rgb[2] as f32 / 255.0,
            1.0,
        );
        gl.clear(glow::COLOR_BUFFER_BIT);

        let mut scratch = RENDER_SCRATCH
            .try_with(|cell| cell.try_borrow_mut().ok().map(|mut g| std::mem::take(&mut *g)))
            .ok()
            .flatten()
            .unwrap_or_default();
        scratch.clear_for_frame();

        let cw = metrics.cell_width as f32;
        let ch = metrics.cell_height as f32;
        let sel_u8 = if state.is_focused {
            rgba_u8(theme.selection_bg.to_f32_array())
        } else {
            rgba_u8(theme.selection_bg_inactive.to_f32_array())
        };
        let sc = theme.search_current_bg.to_f32_array();
        let sc_u8 = rgba_u8([sc[0], sc[1], sc[2], 0.92]);
        let sm_u8 = rgba_u8(theme.search_match.to_f32_array());
        let link_u = theme.link_underline.to_f32_array();
        let link_u8 = rgba_u8([link_u[0], link_u[1], link_u[2], 1.0]);
        let uy_off = metrics.baseline as f32 + metrics.underline_offset as f32;
        let ut = metrics.underline_thickness as f32;
        let sy_off = metrics.baseline as f32 - ch * 0.28;
        let dim_shell = [theme.shell.r, theme.shell.g, theme.shell.b];

        // 1. Cell backgrounds (span-merged, skipping clear_rgb), selections, search, decorations
        let mut cell_base = 0usize;
        for row_cells in snapshot.cells.chunk_by(|a, b| a.row == b.row) {
            let row = row_cells[0].row;
            let y = oy as f32 + row as f32 * ch;
            let mut bg_span: Option<(u16, u16, [u8; 3])> = None;
            let mut ov_span: Option<(u16, u16, [u8; 4])> = None;
            let hovered_cols = state
                .hovered_link
                .and_then(|link| link.cells.iter().find(|&&(r, ..)| r == row as usize))
                .map(|&(_, first, last)| first..=last);

            for (offset, cell) in row_cells.iter().enumerate() {
                let cell_idx = cell_base + offset;
                let col = cell.col;
                let bg = if let Some(t) = dim_t {
                    mix_rgb(cell.bg, dim_shell, t)
                } else {
                    cell.bg
                };

                if bg != clear_rgb {
                    match bg_span {
                        Some((s, e, rgb)) if col == e && rgb == bg => {
                            bg_span = Some((s, e + 1, rgb));
                        }
                        Some((s, e, rgb)) => {
                            scratch.quads.push(QuadInstance {
                                pos: [ox as f32 + s as f32 * cw, y],
                                size: [(e - s) as f32 * cw, ch],
                                color: [rgb[0], rgb[1], rgb[2], 255],
                            });
                            bg_span = Some((col, col + 1, bg));
                        }
                        None => bg_span = Some((col, col + 1, bg)),
                    }
                } else if let Some((s, e, rgb)) = bg_span.take() {
                    scratch.quads.push(QuadInstance {
                        pos: [ox as f32 + s as f32 * cw, y],
                        size: [(e - s) as f32 * cw, ch],
                        color: [rgb[0], rgb[1], rgb[2], 255],
                    });
                }

                let overlay = if cell.selected() {
                    Some(sel_u8)
                } else if cell.search_current() {
                    Some(sc_u8)
                } else if cell.search_match() {
                    Some(sm_u8)
                } else {
                    None
                };

                if let Some(ov_col) = overlay {
                    match ov_span {
                        Some((s, e, c)) if col == e && c == ov_col => {
                            ov_span = Some((s, e + 1, c));
                        }
                        Some((s, e, c)) => {
                            scratch.row_overlays.push(QuadInstance {
                                pos: [ox as f32 + s as f32 * cw, y],
                                size: [(e - s) as f32 * cw, ch],
                                color: c,
                            });
                            ov_span = Some((col, col + 1, ov_col));
                        }
                        None => ov_span = Some((col, col + 1, ov_col)),
                    }
                } else if let Some((s, e, c)) = ov_span.take() {
                    scratch.row_overlays.push(QuadInstance {
                        pos: [ox as f32 + s as f32 * cw, y],
                        size: [(e - s) as f32 * cw, ch],
                        color: c,
                    });
                }

                let is_hovered_link = hovered_cols.as_ref().is_some_and(|cols| cols.contains(&(col as usize)))
                    || cell.has_hyperlink()
                        && state
                            .hovered_link
                            .is_some_and(|h| snapshot.hyperlink_for(cell_idx) == Some(h.uri.as_str()));
                let underline = cell.flags.underline_style();
                let has_underline = underline.is_some() || is_hovered_link;
                let has_strike = cell.flags.strikeout();

                if has_underline || has_strike {
                    let x = ox as f32 + col as f32 * cw;
                    let fg = effective_fg(cell, theme, state.is_focused, state.inactive_dim);
                    let fg_u8 = [fg[0], fg[1], fg[2], 255];
                    if has_underline {
                        let ucolor = if is_hovered_link && state.ctrl_held {
                            link_u8
                        } else if let Some(own) = snapshot.underline_color(cell_idx) {
                            let c = dimmed_fg(own, theme, state.is_focused, state.inactive_dim);
                            [c[0], c[1], c[2], 255]
                        } else {
                            fg_u8
                        };
                        match underline {
                            None | Some(UnderlineStyle::Single) => scratch.row_overlays.push(QuadInstance {
                                pos: [x, (y + uy_off).min(y + ch - ut)],
                                size: [cw, ut],
                                color: ucolor,
                            }),
                            Some(style) => {
                                if let Some(entry) = fonts.underline(style) {
                                    scratch.mono.push(glyph_at(&entry, x, y, ucolor));
                                }
                            }
                        }
                    }
                    if has_strike {
                        scratch.row_overlays.push(QuadInstance {
                            pos: [x, y + sy_off],
                            size: [cw, ut],
                            color: fg_u8,
                        });
                    }
                }
            }

            if let Some((s, e, rgb)) = bg_span {
                scratch.quads.push(QuadInstance {
                    pos: [ox as f32 + s as f32 * cw, y],
                    size: [(e - s) as f32 * cw, ch],
                    color: [rgb[0], rgb[1], rgb[2], 255],
                });
            }
            if let Some((s, e, c)) = ov_span {
                scratch.row_overlays.push(QuadInstance {
                    pos: [ox as f32 + s as f32 * cw, y],
                    size: [(e - s) as f32 * cw, ch],
                    color: c,
                });
            }
            if !scratch.row_overlays.is_empty() {
                scratch.quads.append(&mut scratch.row_overlays);
            }

            // 2. Shape & rasterise visible rows into atlases.
            if (row as usize) < snapshot.rows {
                let before = scratch.glyphs.len();
                fonts.shape_row_into(snapshot, cell_base, row_cells.len(), &mut scratch.glyphs);
                for g in &mut scratch.glyphs[before..] {
                    g.cell_idx += cell_base;
                }
            }
            cell_base += row_cells.len();
        }

        // Command-duration notes, right-aligned on their prompt line, drawn only
        // where that part of the line is empty (never over text or a TUI).
        let note_start = scratch.glyphs.len();
        if !snapshot.alt_screen && snapshot.cells.len() == snapshot.cols * snapshot.rows {
            for note in &snapshot.annotations {
                let len = note.text.chars().count();
                let Some(start_col) = snapshot.cols.checked_sub(len + 1) else {
                    continue;
                };
                if note.row >= snapshot.rows || start_col < 4 {
                    continue;
                }
                let row_cells = &snapshot.cells[note.row * snapshot.cols..(note.row + 1) * snapshot.cols];
                let free = row_cells[start_col - 2..].iter().all(|c| {
                    (c.c == ' ' || c.c == '\0')
                        && !c.has_zerowidth()
                        && c.default_bg()
                        && !c.selected()
                        && !c.search_match()
                });
                if !free {
                    continue;
                }
                let base = if note.failed { theme.error.dot } else { theme.fg };
                let rgb = mix_rgb([base.r, base.g, base.b], [theme.bg.r, theme.bg.g, theme.bg.b], 0.5);
                let color = [rgb[0], rgb[1], rgb[2], 255];
                let before = scratch.glyphs.len();
                fonts.shape_label_into(&note.text, note.row, start_col, false, &mut scratch.glyphs);
                scratch.note_colors.push((scratch.glyphs.len() - before, color));
            }
        }

        // Inline command suggestion ghost text right after the cursor
        if let Some((grow, gcol, gtext)) = state.ghost_text {
            if state.is_focused
                && state.window_focused
                && !snapshot.alt_screen
                && !gtext.is_empty()
                && grow < snapshot.rows
                && gcol < snapshot.cols
            {
                let clipped = clip_to_cols(gtext, snapshot.cols - gcol);
                let rgb = mix_rgb(
                    [theme.fg.r, theme.fg.g, theme.fg.b],
                    [theme.bg.r, theme.bg.g, theme.bg.b],
                    0.58,
                );
                let color = [rgb[0], rgb[1], rgb[2], 255];
                let before = scratch.glyphs.len();
                fonts.shape_label_into(clipped, grow, gcol, false, &mut scratch.glyphs);
                scratch.note_colors.push((scratch.glyphs.len() - before, color));
            }
        }

        // Upload only the atlas rows that changed (sharing GL textures across panes)
        let (mono_tex, color_tex) = self.sync_atlases(gl, fonts);

        let mw = fonts.mono_atlas.width.max(1) as f32;
        let mh = fonts.mono_atlas.height.max(1) as f32;
        let colw = fonts.color_atlas.width.max(1) as f32;
        let colh = fonts.color_atlas.height.max(1) as f32;

        let blinked_off = !state.cursor_blink_visible && state.is_focused && state.window_focused;
        let cursor = Some(&snapshot.cursor).filter(|c| c.visible && !blinked_off);
        let cursor_active = state.is_focused && state.window_focused;
        let cursor_idx = cursor.map_or(usize::MAX, |c| c.row * snapshot.cols + c.col);
        let cursor_rgb = snapshot.cursor.color.unwrap_or([theme.cursor.r, theme.cursor.g, theme.cursor.b]);
        // Under a solid block, the character shows in the text colour made for it.
        let block_text = (cursor_active && snapshot.cursor.shape == CursorShape::Block).then(|| {
            if snapshot.cursor.color.is_none() {
                [theme.cursor_text.r, theme.cursor_text.g, theme.cursor_text.b]
            } else if u32::from(cursor_rgb[0]) * 2 + u32::from(cursor_rgb[1]) * 5 + u32::from(cursor_rgb[2]) > 1080 {
                [0; 3]
            } else {
                [255; 3]
            }
        });

        // Cells that a Quick Select label takes the place of.
        let labels: Vec<std::ops::Range<usize>> = state.quick_select.map_or(Vec::new(), |(matches, typed)| {
            let shown = matches.iter().filter(|m| m.label.starts_with(typed));
            let cells = shown.map(|m| {
                let first = m.row * snapshot.cols + m.start_col;
                first..first + m.label.len()
            });
            cells.collect()
        });

        let mut note_iter = scratch.note_colors.iter().flat_map(|&(n, c)| std::iter::repeat_n(c, n));
        for (gi, g) in scratch.glyphs.iter().enumerate() {
            if gi >= note_start {
                let Some(color) = note_iter.next() else { break };
                let gx = ox as f32 + g.col as f32 * cw + g.entry.bearing_x as f32;
                let gy = oy as f32 + g.row as f32 * ch + metrics.baseline as f32 - g.entry.bearing_y as f32;
                let inst = GlyphInstance {
                    pos: [gx, gy],
                    size: [g.entry.width as f32, g.entry.height as f32],
                    uv_px: [
                        g.entry.x as u16,
                        g.entry.y as u16,
                        g.entry.width as u16,
                        g.entry.height as u16,
                    ],
                    color,
                };
                if g.entry.is_color {
                    scratch.color.push(inst);
                } else {
                    scratch.mono.push(inst);
                }
                continue;
            }
            if g.entry.width == 0 || g.entry.height == 0 || labels.iter().any(|l| l.contains(&g.cell_idx)) {
                continue;
            }
            let cell = snapshot.cells.get(g.cell_idx);
            let fg = if let Some(c) = cell {
                if let Some(text) = block_text.filter(|_| g.cell_idx == cursor_idx) {
                    text
                } else if c.search_current() {
                    [
                        theme.search_current_fg.r,
                        theme.search_current_fg.g,
                        theme.search_current_fg.b,
                    ]
                } else {
                    effective_fg(c, theme, state.is_focused, state.inactive_dim)
                }
            } else {
                g.fg
            };

            let gx = ox as f32 + g.col as f32 * cw + g.entry.bearing_x as f32;
            let gy = oy as f32 + g.row as f32 * ch + metrics.baseline as f32 - g.entry.bearing_y as f32;
            let color = if g.entry.is_color {
                [255, 255, 255, 255]
            } else {
                [fg[0], fg[1], fg[2], 255]
            };
            let inst = GlyphInstance {
                pos: [gx, gy],
                size: [g.entry.width as f32, g.entry.height as f32],
                uv_px: [
                    g.entry.x as u16,
                    g.entry.y as u16,
                    g.entry.width as u16,
                    g.entry.height as u16,
                ],
                color,
            };
            if g.entry.is_color {
                scratch.color.push(inst);
            } else {
                scratch.mono.push(inst);
            }
        }

        // 3. Cursor
        if let Some(cursor) = cursor {
            let cx = ox as f32 + cursor.col as f32 * cw;
            let cy = oy as f32 + cursor.row as f32 * ch;
            let wide = snapshot.cells.get(cursor_idx).is_some_and(|c| c.flags.wide_char());
            let w = if wide { 2.0 * cw } else { cw };
            let cc = [cursor_rgb[0], cursor_rgb[1], cursor_rgb[2], 255];
            let quads = &mut scratch.quads;
            let mut hollow = |t: f32, color: [u8; 4]| {
                push_quad_inst(quads, cx, cy, w, t, color);
                push_quad_inst(quads, cx, cy + ch - t, w, t, color);
                push_quad_inst(quads, cx, cy + t, t, ch - 2.0 * t, color);
                push_quad_inst(quads, cx + w - t, cy + t, t, ch - 2.0 * t, color);
            };
            let thin = (2.0 * scale_factor as f32).round().max(2.0);
            match cursor.shape {
                CursorShape::Hidden => {}
                _ if !cursor_active => {
                    hollow((scale_factor as f32).round().max(1.0), [theme.fg.r, theme.fg.g, theme.fg.b, 128]);
                }
                CursorShape::HollowBlock => hollow((1.5 * scale_factor as f32).round().max(1.0), cc),
                CursorShape::Beam => push_quad_inst(quads, cx, cy, thin, ch, cc),
                CursorShape::Underline => push_quad_inst(quads, cx, cy + ch - thin, w, thin, cc),
                CursorShape::Block => push_quad_inst(quads, cx, cy, w, ch, cc),
            }
        }

        // 4. QuickSelect overlay
        let mut qs_mono_tex = mono_tex;
        if let Some((qs_matches, typed_prefix)) = state.quick_select {
            // On a light page the same shade would look like a different theme.
            let shade = if theme.is_dark { 0.35 } else { 0.08 };
            push_quad_inst(&mut scratch.quads, 0.0, 0.0, vw, vh, rgba_u8([0.0, 0.0, 0.0, shade]));
            let accent_sub = rgba_u8(theme.accent_subtle.to_f32_array());
            let ac = theme.accent.to_f32_array();
            let accent_u8 = rgba_u8([ac[0], ac[1], ac[2], 1.0]);
            for m in qs_matches {
                if !m.label.starts_with(typed_prefix) {
                    continue;
                }
                let mx = ox as f32 + m.start_col as f32 * cw;
                let my = oy as f32 + m.row as f32 * ch;
                for row in m.row..=m.end_row {
                    let from = if row == m.row { m.start_col } else { 0 };
                    let to = if row == m.end_row { m.end_col + 1 } else { snapshot.cols };
                    let (x, y) = (ox as f32 + from as f32 * cw, oy as f32 + row as f32 * ch);
                    push_quad_inst(&mut scratch.quads, x, y, (to - from) as f32 * cw, ch, accent_sub);
                }
                let label_w = m.label.len().max(1) as f32 * cw;
                push_quad_inst(&mut scratch.quads, mx, my + 1.0, label_w, (ch - 2.0).max(4.0), accent_u8);
                fonts.shape_label_into(&m.label, m.row, m.start_col, true, &mut scratch.qs_glyphs);
            }
            let (m_tex2, _) = self.sync_atlases(gl, fonts);
            qs_mono_tex = m_tex2;
            for g in &scratch.qs_glyphs {
                let gx = ox as f32 + g.col as f32 * cw + g.entry.bearing_x as f32;
                let gy = oy as f32 + g.row as f32 * ch + metrics.baseline as f32 - g.entry.bearing_y as f32;
                scratch.qs_mono.push(GlyphInstance {
                    pos: [gx, gy],
                    size: [g.entry.width as f32, g.entry.height as f32],
                    uv_px: [
                        g.entry.x as u16,
                        g.entry.y as u16,
                        g.entry.width as u16,
                        g.entry.height as u16,
                    ],
                    color: [255, 255, 255, 255],
                });
            }
        }

        // Draw buffers
        self.draw_quads(gl, vw, vh, &scratch.quads);
        self.draw_inline_images(gl, vw, vh, ox as f32, oy as f32, cw, ch, &snapshot.images, &mut scratch.image_verts);
        if let Some(tex) = mono_tex {
            self.draw_textured(gl, vw, vh, mw, mh, tex, false, &scratch.mono);
        }
        if let Some(tex) = color_tex {
            self.draw_textured(gl, vw, vh, colw, colh, tex, true, &scratch.color);
        }
        if let Some(tex) = qs_mono_tex {
            let mw2 = fonts.mono_atlas.width.max(1) as f32;
            let mh2 = fonts.mono_atlas.height.max(1) as f32;
            self.draw_textured(gl, vw, vh, mw2, mh2, tex, false, &scratch.qs_mono);
        }

        let _ = RENDER_SCRATCH.try_with(|cell| {
            if let Ok(mut dst) = cell.try_borrow_mut() {
                *dst = scratch;
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_inline_images(
        &mut self,
        gl: &glow::Context,
        vw: f32,
        vh: f32,
        ox: f32,
        oy: f32,
        cw: f32,
        ch: f32,
        images: &[zenterm_vt::VisibleImage],
        verts: &mut Vec<GlyphInstance>,
    ) {
        if images.is_empty() {
            return;
        }
        if self.image_textures.len() > 16 {
            let active_ids: std::collections::HashSet<u64> =
                images.iter().map(|i| i.image_id).collect();
            let stale: Vec<u64> = self
                .image_textures
                .keys()
                .copied()
                .filter(|id| !active_ids.contains(id))
                .collect();
            for id in stale {
                if let Some(tex) = self.image_textures.remove(&id) {
                    gl.delete_texture(tex);
                }
            }
        }
        for img in images {
            let tex = if let Some(&t) = self.image_textures.get(&img.image_id) {
                t
            } else {
                let Ok(t) = create_texture(gl) else { continue };
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    img.width_px as i32,
                    img.height_px as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&img.rgba)),
                );
                self.image_textures.insert(img.image_id, t);
                t
            };
            verts.clear();
            let x = ox + img.col as f32 * cw;
            let y = oy + img.row as f32 * ch;
            let w = (img.cols.max(1) as f32 * cw).min(img.width_px as f32 * 2.0);
            let h = (img.rows.max(1) as f32 * ch).min(img.height_px as f32 * 2.0);
            verts.push(GlyphInstance {
                pos: [x, y],
                size: [w, h],
                uv_px: [0, 0, 1, 1],
                color: [255, 255, 255, 255],
            });
            self.draw_textured(gl, vw, vh, 1.0, 1.0, tex, true, verts);
        }
    }

    unsafe fn sync_atlases(
        &mut self,
        gl: &glow::Context,
        fonts: &mut FontEngine,
    ) -> (Option<glow::Texture>, Option<glow::Texture>) {
        let mono_tex = sync_maybe_shared(
            gl,
            &mut fonts.mono_atlas,
            &mut self.mono_atlas_id,
            &mut self.local_mono_tex,
            &mut self.local_mono_sync,
            glow::R8,
            glow::RED,
            1,
        );
        let color_tex = if fonts.color_atlas.width > 0 && fonts.color_atlas.height > 0 {
            sync_maybe_shared(
                gl,
                &mut fonts.color_atlas,
                &mut self.color_atlas_id,
                &mut self.local_color_tex,
                &mut self.local_color_sync,
                glow::RGBA8,
                glow::RGBA,
                4,
            )
        } else {
            None
        };
        (mono_tex, color_tex)
    }

    unsafe fn draw_quads(&self, gl: &glow::Context, vw: f32, vh: f32, instances: &[QuadInstance]) {
        if instances.is_empty() {
            return;
        }
        gl.use_program(Some(self.quad_program));
        gl.uniform_2_f32(self.u_quad_viewport.as_ref(), vw, vh);
        gl.bind_vertex_array(Some(self.quad_vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.quad_vbo));
        let bytes = std::slice::from_raw_parts(
            instances.as_ptr() as *const u8,
            std::mem::size_of_val(instances),
        );
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
        gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, instances.len() as i32);
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_textured(
        &self,
        gl: &glow::Context,
        vw: f32,
        vh: f32,
        tex_w: f32,
        tex_h: f32,
        tex: glow::Texture,
        is_color: bool,
        instances: &[GlyphInstance],
    ) {
        if instances.is_empty() {
            return;
        }
        gl.use_program(Some(self.glyph_program));
        gl.uniform_2_f32(self.u_glyph_viewport.as_ref(), vw, vh);
        gl.uniform_2_f32(self.u_glyph_tex_size.as_ref(), tex_w, tex_h);
        gl.uniform_1_i32(self.u_glyph_is_color.as_ref(), i32::from(is_color));
        gl.uniform_1_i32(self.u_glyph_tex.as_ref(), 0);

        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));

        gl.bind_vertex_array(Some(self.glyph_vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.glyph_vbo));
        let bytes = std::slice::from_raw_parts(
            instances.as_ptr() as *const u8,
            std::mem::size_of_val(instances),
        );
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
        gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, instances.len() as i32);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn sync_maybe_shared(
    gl: &glow::Context,
    atlas: &mut ShelfAtlas,
    bound_id: &mut Option<u64>,
    local_tex: &mut Option<glow::Texture>,
    local_sync: &mut AtlasSync,
    internal: u32,
    format: u32,
    channels: usize,
) -> Option<glow::Texture> {
    if atlas.width == 0 || atlas.height == 0 {
        return None;
    }
    let id = atlas.id;
    let shared_res = SHARED_ATLAS_TEX.try_with(|cell| {
        let mut map = cell.borrow_mut();
        if let Some(entry) = map.get_mut(&id) {
            if !gl.is_texture(entry.tex) {
                return None;
            }
            if *bound_id != Some(id) {
                entry.refs += 1;
                if let Some(old_id) = bound_id.replace(id) {
                    if let Some(old) = map.get_mut(&old_id) {
                        old.refs = old.refs.saturating_sub(1);
                        if old.refs == 0 {
                            let old_tex = old.tex;
                            map.remove(&old_id);
                            if gl.is_texture(old_tex) {
                                gl.delete_texture(old_tex);
                            }
                        }
                    }
                }
            }
            let entry = map.get_mut(&id).unwrap();
            sync_atlas(gl, entry.tex, atlas, &mut entry.sync, internal, format, channels);
            return Some(entry.tex);
        }

        let tex = create_texture(gl).ok()?;
        let mut sync = AtlasSync::default();
        sync_atlas(gl, tex, atlas, &mut sync, internal, format, channels);
        if let Some(old_id) = bound_id.replace(id) {
            if let Some(old) = map.get_mut(&old_id) {
                old.refs = old.refs.saturating_sub(1);
                if old.refs == 0 {
                    let old_tex = old.tex;
                    map.remove(&old_id);
                    if gl.is_texture(old_tex) {
                        gl.delete_texture(old_tex);
                    }
                }
            }
        }
        map.insert(id, SharedTexEntry { tex, sync, refs: 1 });
        Some(tex)
    });

    if let Ok(Some(tex)) = shared_res {
        return Some(tex);
    }

    // Fallback for unshared GL contexts where shared textures aren't visible.
    if local_tex.is_none() {
        *local_tex = create_texture(gl).ok();
    }
    let tex = (*local_tex)?;
    sync_atlas(gl, tex, atlas, local_sync, internal, format, channels);
    Some(tex)
}

unsafe fn release_shared_atlas_tex(gl: &glow::Context, id: u64) {
    let _ = SHARED_ATLAS_TEX.try_with(|cell| {
        let mut map = cell.borrow_mut();
        let remove = if let Some(entry) = map.get_mut(&id) {
            entry.refs = entry.refs.saturating_sub(1);
            entry.refs == 0
        } else {
            false
        };
        if remove {
            if let Some(entry) = map.remove(&id) {
                if gl.is_texture(entry.tex) {
                    gl.delete_texture(entry.tex);
                }
            }
        }
    });
}

/// Brings `tex` up to date with `atlas`: a full upload after a clear/grow,
/// otherwise only the band of rows touched by new glyphs.
unsafe fn sync_atlas(
    gl: &glow::Context,
    tex: glow::Texture,
    atlas: &mut ShelfAtlas,
    sync: &mut AtlasSync,
    internal: u32,
    format: u32,
    channels: usize,
) {
    let (w, h) = (atlas.width, atlas.height);
    if w == 0 || h == 0 {
        return;
    }
    let align = if channels == 1 { 1 } else { 4 };
    if sync.epoch != atlas.epoch || sync.size != (w, h) {
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, align);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            internal as i32,
            w as i32,
            h as i32,
            0,
            format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&atlas.data)),
        );
        *sync = AtlasSync { epoch: atlas.epoch, generation: atlas.generation, size: (w, h) };
    } else if let Some((y0, y1)) = atlas.dirty_rows_since(sync.generation) {
        let row_bytes = w as usize * channels;
        let band = &atlas.data[y0 as usize * row_bytes..y1 as usize * row_bytes];
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, align);
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            0,
            y0 as i32,
            w as i32,
            (y1 - y0) as i32,
            format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(band)),
        );
        sync.generation = atlas.generation;
    }
    atlas.dirty = false;
}

#[inline]
fn rgba_u8(c: [f32; 4]) -> [u8; 4] {
    [
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[inline]
fn push_quad_inst(verts: &mut Vec<QuadInstance>, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
    verts.push(QuadInstance {
        pos: [x, y],
        size: [w, h],
        color,
    });
}

/// Text colour of a cell. Text in an inactive pane fades towards the window
/// shell, as cell backgrounds do. Fading it towards the cell's own background
/// instead would make text on a coloured background disappear.
fn effective_fg(
    cell: &zenterm_vt::CellSnapshot,
    theme: &ThemePalette,
    is_focused: bool,
    inactive_dim: f32,
) -> [u8; 3] {
    let fg = if cell.flags.dim() { mix_rgb(cell.fg, cell.bg, 0.35) } else { cell.fg };
    dimmed_fg(fg, theme, is_focused, inactive_dim)
}

/// Places a bitmap that covers a whole cell, at the cell's corner.
fn glyph_at(entry: &AtlasEntry, x: f32, y: f32, color: [u8; 4]) -> GlyphInstance {
    let (w, h) = (entry.width, entry.height);
    GlyphInstance {
        pos: [x, y],
        size: [w as f32, h as f32],
        uv_px: [entry.x as u16, entry.y as u16, w as u16, h as u16],
        color,
    }
}

fn dimmed_fg(mut fg: [u8; 3], theme: &ThemePalette, is_focused: bool, inactive_dim: f32) -> [u8; 3] {
    if !is_focused && inactive_dim > 0.0 {
        let t = (inactive_dim * (theme.dim_fg_mix / 0.35)).clamp(0.0, 0.55);
        fg = mix_rgb(fg, [theme.shell.r, theme.shell.g, theme.shell.b], t);
    }
    fg
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    [
        (a[0] as f32 * inv + b[0] as f32 * t).round() as u8,
        (a[1] as f32 * inv + b[1] as f32 * t).round() as u8,
        (a[2] as f32 * inv + b[2] as f32 * t).round() as u8,
    ]
}

unsafe fn create_texture(gl: &glow::Context) -> Result<glow::Texture, String> {
    let tex = gl.create_texture()?;
    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
    gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
    Ok(tex)
}

unsafe fn compile_program(
    gl: &glow::Context,
    vs_src: &str,
    fs_src: &str,
) -> Result<glow::Program, String> {
    let vs = gl.create_shader(glow::VERTEX_SHADER)?;
    gl.shader_source(vs, vs_src);
    gl.compile_shader(vs);
    if !gl.get_shader_compile_status(vs) {
        let log = gl.get_shader_info_log(vs);
        gl.delete_shader(vs);
        return Err(format!("vertex shader error: {log}"));
    }

    let fs = gl.create_shader(glow::FRAGMENT_SHADER)?;
    gl.shader_source(fs, fs_src);
    gl.compile_shader(fs);
    if !gl.get_shader_compile_status(fs) {
        let log = gl.get_shader_info_log(fs);
        gl.delete_shader(vs);
        gl.delete_shader(fs);
        return Err(format!("fragment shader error: {log}"));
    }

    let prog = gl.create_program()?;
    gl.attach_shader(prog, vs);
    gl.attach_shader(prog, fs);
    gl.link_program(prog);
    gl.delete_shader(vs);
    gl.delete_shader(fs);
    if !gl.get_program_link_status(prog) {
        let log = gl.get_program_info_log(prog);
        gl.delete_program(prog);
        return Err(format!("shader link error: {log}"));
    }
    Ok(prog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zenterm_config::{AppearanceConfig, PasteConfig, RgbColor, SecurityConfig};
    use zenterm_vt::TerminalSession;

    fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
        let lum = |c: [u8; 3]| {
            let lin = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
        };
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_on_colored_backgrounds_stays_readable_in_inactive_panes() {
        let appearance = AppearanceConfig::default();
        for theme in [ThemePalette::dark(&appearance), ThemePalette::light(&appearance)] {
            let mut term =
                TerminalSession::new(16, 16, 100, SecurityConfig::default(), PasteConfig::default());
            for bg in 0..16 {
                term.feed(format!("\x1b[{};1H", bg + 1).as_bytes());
                for fg in 0..16 {
                    term.feed(format!("\x1b[38;5;{fg};48;5;{bg}mx").as_bytes());
                }
            }
            let RgbColor { r, g, b } = theme.shell;
            for cell in &term.snapshot(&theme, None, None).cells {
                let active = contrast(cell.fg, cell.bg);
                let dimmed = contrast(
                    effective_fg(cell, &theme, false, 0.35),
                    mix_rgb(cell.bg, [r, g, b], 0.35),
                );
                assert!(
                    active < 4.5 || dimmed >= 2.4,
                    "{:?} on {:?}: {active:.2} drops to {dimmed:.2}",
                    cell.fg,
                    cell.bg
                );
            }
        }
    }
}
