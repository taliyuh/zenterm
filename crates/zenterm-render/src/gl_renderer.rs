use crate::font::{CellMetrics, DrawGlyph, FontEngine};
use glow::HasContext;
use std::collections::HashMap;
use zenterm_config::{CursorStyleConfig, ThemePalette};
use zenterm_vt::{CursorShape, QuickSelectMatch, RenderSnapshot};

#[derive(Debug, Clone, Copy)]
pub struct PaneRenderState<'a> {
    pub is_focused: bool,
    pub window_focused: bool,
    pub cursor_blink_visible: bool,
    pub cursor_style_override: CursorStyleConfig,
    pub inactive_dim: f32,
    pub padding_x: u16,
    pub padding_y: u16,
    pub hovered_link: Option<&'a str>,
    pub ctrl_held: bool,
    pub quick_select: Option<(&'a [QuickSelectMatch], &'a str)>,
}

/// Vertex layout for instanced colored quads (backgrounds, decorations, cursor, hints)
/// and textured quads (monochrome R8 glyphs, color RGBA8 emoji).
pub struct TerminalRenderer {
    quad_program: glow::Program,
    glyph_program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    mono_tex: glow::Texture,
    color_tex: glow::Texture,
    mono_tex_size: (u32, u32),
    color_tex_size: (u32, u32),
    image_textures: HashMap<u64, glow::Texture>,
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
            layout (location = 1) in vec4 a_color;
            uniform vec2 u_viewport;
            out vec4 v_color;
            void main() {{
                vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;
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
            layout (location = 1) in vec2 a_uv;
            layout (location = 2) in vec4 a_color;
            uniform vec2 u_viewport;
            out vec2 v_uv;
            out vec4 v_color;
            void main() {{
                vec2 ndc = (a_pos / u_viewport) * 2.0 - 1.0;
                ndc.y = -ndc.y;
                gl_Position = vec4(ndc, 0.0, 1.0);
                v_uv = a_uv;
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

        let vao = gl.create_vertex_array()?;
        let vbo = gl.create_buffer()?;
        let mono_tex = create_texture(gl)?;
        let color_tex = create_texture(gl)?;

        Ok(Self {
            quad_program,
            glyph_program,
            vao,
            vbo,
            mono_tex,
            color_tex,
            mono_tex_size: (0, 0),
            color_tex_size: (0, 0),
            image_textures: HashMap::new(),
        })
    }

    /// # Safety
    /// Must be called with the same active GL context used to construct `self`.
    pub unsafe fn destroy(&self, gl: &glow::Context) {
        gl.delete_program(self.quad_program);
        gl.delete_program(self.glyph_program);
        gl.delete_vertex_array(self.vao);
        gl.delete_buffer(self.vbo);
        gl.delete_texture(self.mono_tex);
        gl.delete_texture(self.color_tex);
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
        let clear_rgb = if !state.is_focused && state.inactive_dim > 0.0 {
            mix_rgb(
                clear_rgb,
                [theme.shell.r, theme.shell.g, theme.shell.b],
                state.inactive_dim * theme.dim_bg_mix / 0.35,
            )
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

        let mut quad_verts: Vec<f32> = Vec::with_capacity(snapshot.cells.len() * 6 * 6);
        let mut mono_verts: Vec<f32> = Vec::with_capacity(snapshot.cells.len() * 6 * 8);
        let mut color_verts: Vec<f32> = Vec::new();

        // Build row slices for ligature-aware shaping
        let mut rows_vec: Vec<Vec<&zenterm_vt::CellSnapshot>> = vec![Vec::new(); snapshot.rows];
        for cell in &snapshot.cells {
            if cell.row < snapshot.rows {
                rows_vec[cell.row].push(cell);
            }
        }
        for r in &mut rows_vec {
            r.sort_by_key(|c| c.col);
        }

        let cw = metrics.cell_width as f32;
        let ch = metrics.cell_height as f32;

        // 1. Cell backgrounds, selections, search highlights, underlines
        for cell in &snapshot.cells {
            let x = ox as f32 + cell.col as f32 * cw;
            let y = oy as f32 + cell.row as f32 * ch;

            let mut bg = cell.bg;
            if !state.is_focused && state.inactive_dim > 0.0 {
                bg = mix_rgb(
                    bg,
                    [theme.shell.r, theme.shell.g, theme.shell.b],
                    (state.inactive_dim * (theme.dim_bg_mix / 0.35)).clamp(0.0, 0.7),
                );
            }
            if !cell.default_bg || !state.is_focused {
                push_quad(
                    &mut quad_verts,
                    x,
                    y,
                    cw,
                    ch,
                    [bg[0] as f32 / 255.0, bg[1] as f32 / 255.0, bg[2] as f32 / 255.0, 1.0],
                );
            }

            if cell.selected {
                let sel = if state.is_focused {
                    theme.selection_bg.to_f32_array()
                } else {
                    theme.selection_bg_inactive.to_f32_array()
                };
                push_quad(&mut quad_verts, x, y, cw, ch, sel);
            } else if cell.search_current {
                let sc = theme.search_current_bg.to_f32_array();
                push_quad(&mut quad_verts, x, y, cw, ch, [sc[0], sc[1], sc[2], 0.92]);
            } else if cell.search_match {
                push_quad(&mut quad_verts, x, y, cw, ch, theme.search_match.to_f32_array());
            }

            let fg = effective_fg(cell, theme, state.is_focused, state.inactive_dim);
            let fg_f = [fg[0] as f32 / 255.0, fg[1] as f32 / 255.0, fg[2] as f32 / 255.0, 1.0];

            // Underlines & hyperlink hover
            let is_hovered_link = cell
                .hyperlink_uri
                .as_deref()
                .is_some_and(|u| state.hovered_link == Some(u));
            if cell.flags.underline
                || cell.flags.double_underline
                || cell.flags.undercurl
                || cell.flags.dotted_underline
                || cell.flags.dashed_underline
                || is_hovered_link
            {
                let uy = y + metrics.baseline as f32 + metrics.underline_offset as f32;
                let ut = metrics.underline_thickness as f32;
                let ucolor = if is_hovered_link && state.ctrl_held {
                    let a = theme.link_underline.to_f32_array();
                    [a[0], a[1], a[2], 1.0]
                } else {
                    fg_f
                };
                push_quad(&mut quad_verts, x, uy.min(y + ch - ut), cw, ut, ucolor);
            }

            if cell.flags.strikeout {
                let sy = y + metrics.baseline as f32 - ch * 0.28;
                push_quad(&mut quad_verts, x, sy, cw, metrics.underline_thickness as f32, fg_f);
            }
        }

        // 2. Shape & rasterize visible rows into atlases
        let mut shaped_glyphs: Vec<DrawGlyph> = Vec::with_capacity(snapshot.cells.len());
        for row_cells in &rows_vec {
            if !row_cells.is_empty() {
                shaped_glyphs.extend(fonts.shape_and_prepare_row(row_cells));
            }
        }

        // Sync atlases to GPU if dirty
        self.sync_atlases(gl, fonts);

        let mw = fonts.mono_atlas.width.max(1) as f32;
        let mh = fonts.mono_atlas.height.max(1) as f32;
        let colw = fonts.color_atlas.width.max(1) as f32;
        let colh = fonts.color_atlas.height.max(1) as f32;

        //Lookup map for cell states when coloring shaped glyphs
        let mut cell_lookup: Vec<Option<&zenterm_vt::CellSnapshot>> =
            vec![None; snapshot.cols * snapshot.rows];
        for cell in &snapshot.cells {
            if cell.row < snapshot.rows && cell.col < snapshot.cols {
                cell_lookup[cell.row * snapshot.cols + cell.col] = Some(cell);
            }
        }

        for g in &shaped_glyphs {
            if g.entry.width == 0 || g.entry.height == 0 {
                continue;
            }
            let cell = cell_lookup
                .get(g.row * snapshot.cols + g.col)
                .and_then(|o| *o);
            let fg = if let Some(c) = cell {
                if c.search_current {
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
            let gw = g.entry.width as f32;
            let gh = g.entry.height as f32;

            let col_f = [fg[0] as f32 / 255.0, fg[1] as f32 / 255.0, fg[2] as f32 / 255.0, 1.0];

            if g.entry.is_color {
                let u0 = g.entry.x as f32 / colw;
                let v0 = g.entry.y as f32 / colh;
                let u1 = (g.entry.x + g.entry.width) as f32 / colw;
                let v1 = (g.entry.y + g.entry.height) as f32 / colh;
                push_tex_quad(&mut color_verts, gx, gy, gw, gh, u0, v0, u1, v1, [1.0; 4]);
            } else {
                let u0 = g.entry.x as f32 / mw;
                let v0 = g.entry.y as f32 / mh;
                let u1 = (g.entry.x + g.entry.width) as f32 / mw;
                let v1 = (g.entry.y + g.entry.height) as f32 / mh;
                push_tex_quad(&mut mono_verts, gx, gy, gw, gh, u0, v0, u1, v1, col_f);
            }
        }

        // 3. Cursor
        if snapshot.cursor.visible && (state.cursor_blink_visible || !state.is_focused || !state.window_focused) {
            let cx = ox as f32 + snapshot.cursor.col as f32 * cw;
            let cy = oy as f32 + snapshot.cursor.row as f32 * ch;
            let cur_col = theme.cursor.to_f32_array();
            let cc = [cur_col[0], cur_col[1], cur_col[2], 1.0];

            if !state.window_focused || !state.is_focused {
                let fg_c = theme.fg.to_f32_array();
                let hollow = [fg_c[0], fg_c[1], fg_c[2], 0.50];
                let t = (1.0 * scale_factor as f32).round().max(1.0);
                push_quad(&mut quad_verts, cx, cy, cw, t, hollow);
                push_quad(&mut quad_verts, cx, cy + ch - t, cw, t, hollow);
                push_quad(&mut quad_verts, cx, cy, t, ch, hollow);
                push_quad(&mut quad_verts, cx + cw - t, cy, t, ch, hollow);
            } else {
                let effective_shape = match snapshot.cursor.shape {
                    CursorShape::Block if state.cursor_style_override == CursorStyleConfig::Bar => CursorShape::Beam,
                    CursorShape::Block if state.cursor_style_override == CursorStyleConfig::Underline => CursorShape::Underline,
                    other => other,
                };
                match effective_shape {
                    CursorShape::Beam => {
                        let w = (2.0 * scale_factor as f32).round().max(2.0);
                        push_quad(&mut quad_verts, cx, cy, w, ch, cc);
                    }
                    CursorShape::Underline => {
                        let h = (2.0 * scale_factor as f32).round().max(2.0);
                        push_quad(&mut quad_verts, cx, cy + ch - h, cw, h, cc);
                    }
                    CursorShape::Block => {
                        push_quad(&mut quad_verts, cx, cy, cw, ch, [cur_col[0], cur_col[1], cur_col[2], 0.88]);
                    }
                    CursorShape::HollowBlock => {
                        let t = (1.5 * scale_factor as f32).round().max(1.0);
                        push_quad(&mut quad_verts, cx, cy, cw, t, cc);
                        push_quad(&mut quad_verts, cx, cy + ch - t, cw, t, cc);
                        push_quad(&mut quad_verts, cx, cy, t, ch, cc);
                        push_quad(&mut quad_verts, cx + cw - t, cy, t, ch, cc);
                    }
                    CursorShape::Hidden => {}
                }
            }
        }

        // 4. QuickSelect overlay (dim + match backgrounds + hint badges + crisp hint glyphs)
        let mut qs_mono_verts: Vec<f32> = Vec::new();
        if let Some((qs_matches, typed_prefix)) = state.quick_select {
            push_quad(&mut quad_verts, 0.0, 0.0, vw, vh, [0.0, 0.0, 0.0, 0.35]);
            let mut qs_glyphs = Vec::new();
            for m in qs_matches {
                if !m.label.starts_with(typed_prefix) {
                    continue;
                }
                let mx = ox as f32 + m.start_col as f32 * cw;
                let my = oy as f32 + m.row as f32 * ch;
                let mw_px = (m.end_col - m.start_col + 1) as f32 * cw;
                push_quad(
                    &mut quad_verts,
                    mx,
                    my,
                    mw_px,
                    ch,
                    theme.accent_subtle.to_f32_array(),
                );
                let label_w = m.label.len().max(1) as f32 * cw;
                let ac = theme.accent.to_f32_array();
                push_quad(
                    &mut quad_verts,
                    mx,
                    my + 1.0,
                    label_w,
                    (ch - 2.0).max(4.0),
                    [ac[0], ac[1], ac[2], 1.0],
                );
                qs_glyphs.extend(fonts.shape_hint_label(&m.label, m.row, m.start_col));
            }
            self.sync_atlases(gl, fonts);
            let mw2 = fonts.mono_atlas.width.max(1) as f32;
            let mh2 = fonts.mono_atlas.height.max(1) as f32;
            for g in &qs_glyphs {
                let gx = ox as f32 + g.col as f32 * cw + g.entry.bearing_x as f32;
                let gy = oy as f32 + g.row as f32 * ch + metrics.baseline as f32 - g.entry.bearing_y as f32;
                let gw = g.entry.width as f32;
                let gh = g.entry.height as f32;
                let u0 = g.entry.x as f32 / mw2;
                let v0 = g.entry.y as f32 / mh2;
                let u1 = (g.entry.x + g.entry.width) as f32 / mw2;
                let v1 = (g.entry.y + g.entry.height) as f32 / mh2;
                push_tex_quad(&mut qs_mono_verts, gx, gy, gw, gh, u0, v0, u1, v1, [1.0, 1.0, 1.0, 1.0]);
            }
        }

        // Draw buffers
        self.draw_quads(gl, vw, vh, &quad_verts);
        self.draw_inline_images(gl, vw, vh, ox as f32, oy as f32, cw, ch, &snapshot.images);
        self.draw_textured(gl, vw, vh, self.mono_tex, false, &mono_verts);
        self.draw_textured(gl, vw, vh, self.color_tex, true, &color_verts);
        self.draw_textured(gl, vw, vh, self.mono_tex, false, &qs_mono_verts);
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
    ) {
        if images.is_empty() {
            return;
        }
        if self.image_textures.len() > 64 {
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
        let mut verts = Vec::with_capacity(8 * 6);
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
            push_tex_quad(&mut verts, x, y, w, h, 0.0, 0.0, 1.0, 1.0, [1.0; 4]);
            self.draw_textured(gl, vw, vh, tex, true, &verts);
        }
    }

    unsafe fn sync_atlases(&mut self, gl: &glow::Context, fonts: &mut FontEngine) {
        if fonts.mono_atlas.dirty {
            let w = fonts.mono_atlas.width;
            let h = fonts.mono_atlas.height;
            gl.bind_texture(glow::TEXTURE_2D, Some(self.mono_tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            if self.mono_tex_size != (w, h) {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::R8 as i32,
                    w as i32,
                    h as i32,
                    0,
                    glow::RED,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&fonts.mono_atlas.data)),
                );
                self.mono_tex_size = (w, h);
            } else {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    glow::RED,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&fonts.mono_atlas.data)),
                );
            }
            fonts.mono_atlas.dirty = false;
        }

        if fonts.color_atlas.dirty {
            let w = fonts.color_atlas.width;
            let h = fonts.color_atlas.height;
            gl.bind_texture(glow::TEXTURE_2D, Some(self.color_tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            if self.color_tex_size != (w, h) {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    w as i32,
                    h as i32,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&fonts.color_atlas.data)),
                );
                self.color_tex_size = (w, h);
            } else {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&fonts.color_atlas.data)),
                );
            }
            fonts.color_atlas.dirty = false;
        }
    }

    unsafe fn draw_quads(&self, gl: &glow::Context, vw: f32, vh: f32, verts: &[f32]) {
        if verts.is_empty() {
            return;
        }
        gl.use_program(Some(self.quad_program));
        if let Some(loc) = gl.get_uniform_location(self.quad_program, "u_viewport") {
            gl.uniform_2_f32(Some(&loc), vw, vh);
        }
        gl.bind_vertex_array(Some(self.vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
        let bytes = std::slice::from_raw_parts(verts.as_ptr() as *const u8, verts.len() * 4);
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);

        let stride = 6 * 4;
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 4, glow::FLOAT, false, stride, 2 * 4);
        gl.disable_vertex_attrib_array(2);

        gl.draw_arrays(glow::TRIANGLES, 0, (verts.len() / 6) as i32);
    }

    unsafe fn draw_textured(
        &self,
        gl: &glow::Context,
        vw: f32,
        vh: f32,
        tex: glow::Texture,
        is_color: bool,
        verts: &[f32],
    ) {
        if verts.is_empty() {
            return;
        }
        gl.use_program(Some(self.glyph_program));
        if let Some(loc) = gl.get_uniform_location(self.glyph_program, "u_viewport") {
            gl.uniform_2_f32(Some(&loc), vw, vh);
        }
        if let Some(loc) = gl.get_uniform_location(self.glyph_program, "u_is_color") {
            gl.uniform_1_i32(Some(&loc), i32::from(is_color));
        }
        if let Some(loc) = gl.get_uniform_location(self.glyph_program, "u_tex") {
            gl.uniform_1_i32(Some(&loc), 0);
        }

        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(tex));

        gl.bind_vertex_array(Some(self.vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
        let bytes = std::slice::from_raw_parts(verts.as_ptr() as *const u8, verts.len() * 4);
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);

        let stride = 8 * 4;
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
        gl.enable_vertex_attrib_array(1);
        gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 2 * 4);
        gl.enable_vertex_attrib_array(2);
        gl.vertex_attrib_pointer_f32(2, 4, glow::FLOAT, false, stride, 4 * 4);

        gl.draw_arrays(glow::TRIANGLES, 0, (verts.len() / 8) as i32);
    }
}

fn effective_fg(
    cell: &zenterm_vt::CellSnapshot,
    theme: &ThemePalette,
    is_focused: bool,
    inactive_dim: f32,
) -> [u8; 3] {
    let mut fg = cell.fg;
    if cell.flags.dim {
        fg = mix_rgb(fg, cell.bg, 0.35);
    }
    if !is_focused && inactive_dim > 0.0 {
        let t = (inactive_dim * (theme.dim_fg_mix / 0.35)).clamp(0.0, 0.55);
        fg = mix_rgb(fg, cell.bg, t);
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

fn push_quad(verts: &mut Vec<f32>, x: f32, y: f32, w: f32, h: f32, c: [f32; 4]) {
    let x1 = x + w;
    let y1 = y + h;
    let pts = [
        [x, y],
        [x1, y],
        [x1, y1],
        [x, y],
        [x1, y1],
        [x, y1],
    ];
    for p in pts {
        verts.push(p[0]);
        verts.push(p[1]);
        verts.extend_from_slice(&c);
    }
}

#[allow(clippy::too_many_arguments)]
fn push_tex_quad(
    verts: &mut Vec<f32>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    c: [f32; 4],
) {
    let x1 = x + w;
    let y1 = y + h;
    let pts = [
        (x, y, u0, v0),
        (x1, y, u1, v0),
        (x1, y1, u1, v1),
        (x, y, u0, v0),
        (x1, y1, u1, v1),
        (x, y1, u0, v1),
    ];
    for (px, py, pu, pv) in pts {
        verts.push(px);
        verts.push(py);
        verts.push(pu);
        verts.push(pv);
        verts.extend_from_slice(&c);
    }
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
