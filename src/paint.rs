use std::path::Path as FsPath;

use cosmic_text::{Buffer, Color, Cursor, FontSystem, SwashCache, SwashContent};
use image::RgbaImage;
use tiny_skia::{Color as SkColor, FillRule, Path, PathBuilder, Pixmap, Transform};

use crate::doc::CellAlign;
use crate::images::ImageStore;
use crate::layout::{LaidBlock, LaidDoc, LaidKind, TableCellLayout, TableRowLayout, UnderlineRun};
use crate::theme::Theme;

/// One search match passed from `App` into the painter. Mirrors
/// `app::SearchMatch` but without the laid-block index (already
/// pulled out by `SearchHits`).
#[derive(Clone, Copy)]
pub struct SearchHit {
  pub line_i: usize,
  pub byte_start: usize,
  pub byte_end: usize,
  pub active: bool,
}

/// Per-laid-block view of the current search's matches. Construct
/// once per redraw, look up by laid-block index. Hides the matches
/// vector layout from the painter.
pub struct SearchHits<'a> {
  pub by_block: &'a [Vec<SearchHit>],
}

impl<'a> SearchHits<'a> {
  pub fn for_block(&self, idx: usize) -> Option<&'a [SearchHit]> {
    self.by_block.get(idx).map(|v| v.as_slice())
  }
}

/// u32-ARGB paint surface. Wraps the softbuffer slice directly so paint
/// writes go straight to the wl_shm-backed buffer with no BGRA→u32
/// conversion pass at the end. Format is `0x00RRGGBB` per pixel
/// (Wayland ignores the alpha byte). Coordinate origin is top-left.
pub struct Frame<'a> {
  pub data: &'a mut [u32],
  pub width: u32,
  pub height: u32,
}

impl<'a> Frame<'a> {
  pub fn new(data: &'a mut [u32], width: u32, height: u32) -> Self {
    debug_assert!(data.len() >= (width as usize) * (height as usize));
    Self {
      data,
      width,
      height,
    }
  }

  /// Solid-fill the entire buffer. Single u32 store loop — much cheaper
  /// than tiny-skia's `Pixmap::fill` because no premultiplication and
  /// no row-by-row Rect traversal.
  pub fn fill_solid(&mut self, color: u32) {
    self.data.fill(color);
  }

  /// Solid-color axis-aligned rect. Clips to frame bounds. No alpha.
  pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
    let fw = self.width as i32;
    let fh = self.height as i32;
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(fw);
    let y1 = (y + h).min(fh);
    if x0 >= x1 || y0 >= y1 {
      return;
    }
    let stride = self.width as usize;
    for ry in y0..y1 {
      let row_start = (ry as usize) * stride + (x0 as usize);
      let row_end = row_start + (x1 - x0) as usize;
      self.data[row_start..row_end].fill(color);
    }
  }

  /// Translucent axis-aligned rect fill. Blends `color_rgb` (top 24
  /// bits) onto the frame using `alpha` (0..=255) as coverage. Used for
  /// inline-code pills and selection rects whose theme colors carry a
  /// non-opaque alpha. Substantially cheaper than the `composite_pixmap`
  /// path for axis-aligned rects because no scratch allocation and no
  /// per-pixel premul reconstruction.
  pub fn fill_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, color_rgb: u32, alpha: u8) {
    if alpha == 0 {
      return;
    }
    if alpha == 255 {
      self.fill_rect(x, y, w, h, color_rgb);
      return;
    }
    let fw = self.width as i32;
    let fh = self.height as i32;
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(fw);
    let y1 = (y + h).min(fh);
    if x0 >= x1 || y0 >= y1 {
      return;
    }
    let sa = alpha as u32;
    let inv = 255 - sa;
    // Pre-multiply src once, blend per-pixel.
    let sr = ((color_rgb >> 16) & 0xFF) * sa;
    let sg = ((color_rgb >> 8) & 0xFF) * sa;
    let sb = (color_rgb & 0xFF) * sa;
    let stride = self.width as usize;
    for ry in y0..y1 {
      let row_start = (ry as usize) * stride;
      for rx in x0..x1 {
        let idx = row_start + rx as usize;
        let dst = self.data[idx];
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let r = (sr + dr * inv) / 255;
        let g = (sg + dg * inv) / 255;
        let b = (sb + db * inv) / 255;
        self.data[idx] = (r << 16) | (g << 8) | b;
      }
    }
  }

  /// Composite a tiny-skia `Pixmap` (RGBA8 premultiplied) into the frame
  /// at `(x, y)`. Used for the few elements that go through tiny-skia's
  /// path rasterizer — rounded code-block backgrounds, task-box strokes,
  /// help-overlay card. Source covers a small bounding box; per-pixel
  /// blend cost is bounded by the path's footprint, not the whole frame.
  pub fn composite_pixmap(&mut self, x: i32, y: i32, pm: &Pixmap) {
    let pw = pm.width() as i32;
    let ph = pm.height() as i32;
    let src = pm.data();
    let fw = self.width as i32;
    let fh = self.height as i32;
    let stride = self.width as usize;
    for sy in 0..ph {
      let dy = y + sy;
      if dy < 0 || dy >= fh {
        continue;
      }
      let dst_row = (dy as usize) * stride;
      let src_row = (sy as usize) * (pw as usize) * 4;
      for sx in 0..pw {
        let dx = x + sx;
        if dx < 0 || dx >= fw {
          continue;
        }
        let si = src_row + (sx as usize) * 4;
        let a = src[si + 3] as u32;
        if a == 0 {
          continue;
        }
        let r = src[si] as u32;
        let g = src[si + 1] as u32;
        let b = src[si + 2] as u32;
        let didx = dst_row + dx as usize;
        if a == 255 {
          self.data[didx] = (r << 16) | (g << 8) | b;
          continue;
        }
        // Source RGBA is premultiplied. Composite over opaque dst:
        //   dst = src + dst * (1 - a)
        let inv = 255 - a;
        let dst = self.data[didx];
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let nr = (r + dr * inv / 255).min(255);
        let ng = (g + dg * inv / 255).min(255);
        let nb = (b + db * inv / 255).min(255);
        self.data[didx] = (nr << 16) | (ng << 8) | nb;
      }
    }
  }
}

#[inline]
pub(crate) fn sk_to_argb(c: SkColor) -> u32 {
  let r = (c.red() * 255.0) as u32;
  let g = (c.green() * 255.0) as u32;
  let b = (c.blue() * 255.0) as u32;
  (r << 16) | (g << 8) | b
}

/// Extract `(rgb24, alpha8)` from a tiny-skia color. Used by translucent
/// axis-aligned rects (inline-code pills, selection bg) so we preserve
/// the theme's intended alpha instead of rendering as opaque.
#[inline]
fn sk_to_rgba(c: SkColor) -> (u32, u8) {
  let r = (c.red() * 255.0) as u32;
  let g = (c.green() * 255.0) as u32;
  let b = (c.blue() * 255.0) as u32;
  let a = (c.alpha() * 255.0) as u8;
  ((r << 16) | (g << 8) | b, a)
}

#[inline]
pub(crate) fn ct_to_argb(c: Color) -> u32 {
  ((c.r() as u32) << 16) | ((c.g() as u32) << 8) | (c.b() as u32)
}

/// Convert a tiny-skia `SkColor` (RGBA float channels) to a cosmic-text
/// `Color` (RGBA u8). Drops alpha, since text colors in this app
/// always render fully opaque against their badge backgrounds.
#[inline]
fn sk_to_ct(c: SkColor) -> Color {
  Color::rgb(
    (c.red() * 255.0) as u8,
    (c.green() * 255.0) as u8,
    (c.blue() * 255.0) as u8,
  )
}

/// Linear blend of two colors as u8 channels. Returns the cosmic-text
/// `Color` corresponding to `(1 - t) * a + t * b`. Used to derive
/// the dim-prefix color when narrow-as-you-type narrows the visible
/// hint set: midpoint of (badge bg, label fg) reads as a faded label.
#[inline]
fn blend_sk_ct(a: SkColor, b: Color, t: f32) -> Color {
  let ar = a.red() * 255.0;
  let ag = a.green() * 255.0;
  let ab = a.blue() * 255.0;
  let br = b.r() as f32;
  let bg = b.g() as f32;
  let bb = b.b() as f32;
  Color::rgb(
    ((1.0 - t) * ar + t * br) as u8,
    ((1.0 - t) * ag + t * bg) as u8,
    ((1.0 - t) * ab + t * bb) as u8,
  )
}

/// Geometric and typographic constants shared by hint badges and
/// toasts. Multiplied by `zoom × dpi_scale` at use sites so badges
/// track +/- zoom and HiDPI the same way other overlays do.
const HINT_BADGE_FS: f32 = 11.0;
const HINT_BADGE_LH: f32 = 14.0;
const HINT_BADGE_PAD_X: f32 = 5.0;
const HINT_BADGE_PAD_Y: f32 = 2.0;
const HINT_BADGE_RADIUS: f32 = 3.0;
const HINT_BADGE_BORDER_W: f32 = 1.0;
/// Visual gap between badge and the element it labels when
/// `align_right` keeps the badge outside the element.
const HINT_BADGE_GAP: f32 = 2.0;
/// Minimum distance from any frame edge for hint and toast badges.
/// Even if the natural anchor sits flush against a window edge, the
/// badge gets pushed inward by this much so it never tucks into the
/// surface bezel. Multiplied by `scale` at the clamp site.
const HINT_BADGE_EDGE_INSET: f32 = 8.0;

/// Render an opaque, anti-aliased rounded-rect fill via a per-call
/// scratch `Pixmap` and composite into the frame. The path's bounding
/// box is the scratch size, which keeps the per-pixel blend cost
/// bounded to the path's footprint instead of the whole frame.
fn fill_rounded_rect_aa(frame: &mut Frame, x: i32, y: i32, w: u32, h: u32, r: f32, color: SkColor) {
  if w == 0 || h == 0 {
    return;
  }
  // Clip the scratch pixmap to the frame's visible vertical window. A
  // block taller than the viewport (e.g. a multi-MB JSON code block:
  // 35 k lines × 21 px ≈ 700 k px tall) would otherwise allocate a
  // gigabyte-scale pixmap and AA-fill the whole path even though all
  // but a sliver is off-screen. Horizontal clipping isn't needed: code
  // blocks fit the content column.
  let frame_h = frame.height as i32;
  let visible_top = y.max(0);
  let visible_bot = (y + h as i32).min(frame_h);
  if visible_top >= visible_bot {
    return;
  }
  let visible_h = (visible_bot - visible_top) as u32;
  let Some(mut pm) = Pixmap::new(w, visible_h) else {
    return;
  };
  // Anchor the path against the original block: shift its top-left up by
  // (visible_top - y) so the rounded corners line up at the block's true
  // edges, even when those edges sit off-screen.
  let path_y = (y - visible_top) as f32;
  let Some(path) = rounded_rect(0.0, path_y, w as f32, h as f32, r) else {
    return;
  };
  let mut paint = tiny_skia::Paint::default();
  paint.set_color(color);
  paint.anti_alias = true;
  pm.fill_path(
    &path,
    &paint,
    FillRule::Winding,
    Transform::identity(),
    None,
  );
  frame.composite_pixmap(x, visible_top, &pm);
}

/// Anti-aliased rounded-rect stroke (outline). Same approach as
/// `fill_rounded_rect_aa`: scratch pixmap sized to the path bbox.
fn stroke_rounded_rect_aa(
  frame: &mut Frame,
  x: i32,
  y: i32,
  w: u32,
  h: u32,
  r: f32,
  color: SkColor,
  stroke_w: f32,
) {
  if w == 0 || h == 0 {
    return;
  }
  let frame_h = frame.height as i32;
  let visible_top = y.max(0);
  let visible_bot = (y + h as i32).min(frame_h);
  if visible_top >= visible_bot {
    return;
  }
  let visible_h = (visible_bot - visible_top) as u32;
  let Some(mut pm) = Pixmap::new(w, visible_h) else {
    return;
  };
  let path_y = (y - visible_top) as f32;
  let Some(path) = rounded_rect(0.0, path_y, w as f32, h as f32, r) else {
    return;
  };
  let mut paint = tiny_skia::Paint::default();
  paint.set_color(color);
  paint.anti_alias = true;
  let stroke = tiny_skia::Stroke {
    width: stroke_w,
    ..Default::default()
  };
  pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
  frame.composite_pixmap(x, visible_top, &pm);
}

pub struct Painter {
  pub fs: FontSystem,
  pub swash: SwashCache,
}

impl Painter {
  pub fn new(fs: FontSystem) -> Self {
    Self::with_cache(fs, SwashCache::new())
  }

  /// Construct a painter with a pre-built (typically pre-warmed)
  /// SwashCache. Used by the speculative layout thread to deliver an
  /// already-rasterized cache so the first paint's glyph lookups all
  /// hit warm.
  pub fn with_cache(fs: FontSystem, swash: SwashCache) -> Self {
    Self { fs, swash }
  }

  pub fn paint_doc(
    &mut self,
    frame: &mut Frame,
    doc: &LaidDoc,
    theme: &Theme,
    scroll_y: f32,
    images: &ImageStore,
    anim_elapsed_ms: u128,
    search_hits: Option<&SearchHits<'_>>,
  ) {
    frame.fill_solid(sk_to_argb(theme.bg));
    let h = frame.height as f32;
    for (idx, block) in doc.blocks.iter().enumerate() {
      let by = block.y - scroll_y;
      if by + block.h < 0.0 || by > h {
        continue;
      }
      let block_hits = search_hits.and_then(|sh| sh.for_block(idx));
      paint_block(
        frame,
        block,
        by,
        theme,
        &mut self.fs,
        &mut self.swash,
        images,
        anim_elapsed_ms,
        block_hits,
      );
    }
  }

  pub fn paint_blank(&mut self, frame: &mut Frame, theme: &Theme) {
    frame.fill_solid(sk_to_argb(theme.bg));
  }

  pub fn paint_selection(
    &mut self,
    frame: &mut Frame,
    doc: &LaidDoc,
    sel: &crate::app::Selection,
    theme: &Theme,
    scroll_y: f32,
  ) {
    let (start, end) = sel.ordered();
    let bg = if theme.is_dark {
      SkColor::from_rgba8(0x40, 0x60, 0x90, 0x70)
    } else {
      SkColor::from_rgba8(0xa0, 0xc0, 0xff, 0x80)
    };

    if start.block_idx == end.block_idx {
      paint_block_selection(
        frame,
        &doc.blocks[start.block_idx],
        scroll_y,
        Some(&start.cursor),
        Some(&end.cursor),
        bg,
      );
      return;
    }
    paint_block_selection(
      frame,
      &doc.blocks[start.block_idx],
      scroll_y,
      Some(&start.cursor),
      None,
      bg,
    );
    for i in (start.block_idx + 1)..end.block_idx {
      paint_block_selection(frame, &doc.blocks[i], scroll_y, None, None, bg);
    }
    paint_block_selection(
      frame,
      &doc.blocks[end.block_idx],
      scroll_y,
      None,
      Some(&end.cursor),
      bg,
    );
  }

  /// Search overlay: a small bottom-center bar with `/<query>` on
  /// the left and `<i> / <n>` (or `no matches`) on the right.
  /// Drawn on top of the doc, beneath the help overlay scrim if
  /// both are somehow active. Scales linearly with `scale` so the
  /// overlay tracks +/- zoom and HiDPI.
  pub fn paint_search_overlay(
    &mut self,
    frame: &mut Frame,
    theme: &Theme,
    query: &str,
    current: Option<usize>,
    total: usize,
    scale: f32,
  ) {
    let card_w = 480.0 * scale;
    let card_h = 36.0 * scale;
    let pad_x = 14.0 * scale;
    let bottom_margin = 24.0 * scale;
    let radius = 8.0 * scale;
    let right_col_w = 80.0 * scale;
    let cx = (frame.width as f32 - card_w) / 2.0;
    let cy = frame.height as f32 - card_h - bottom_margin;

    let card_bg = if theme.is_dark {
      SkColor::from_rgba8(0x16, 0x1b, 0x22, 0xff)
    } else {
      SkColor::from_rgba8(0xff, 0xff, 0xff, 0xff)
    };
    fill_rounded_rect_aa(
      frame,
      cx as i32,
      cy as i32,
      card_w as u32,
      card_h as u32,
      radius,
      card_bg,
    );
    stroke_rounded_rect_aa(
      frame,
      cx as i32,
      cy as i32,
      card_w as u32,
      card_h as u32,
      radius,
      theme.border,
      1.0 * scale,
    );

    // Left: "/<query>_". Trailing underscore stands in for a cursor
    // so the user sees their input continues here.
    let left = format!("/{}_", query);
    let left_fs = 14.0 * scale;
    let left_lh = 18.0 * scale;
    let left_buf = crate::layout::make_plain_buffer(
      &mut self.fs,
      &left,
      left_fs,
      left_lh,
      card_w - pad_x * 2.0 - right_col_w,
      crate::text::FONT_SANS,
    );
    draw_buffer(
      frame,
      &left_buf,
      &mut self.fs,
      &mut self.swash,
      cx + pad_x,
      cy + (card_h - left_lh) / 2.0,
      theme.fg,
    );

    // Right: "<i> / <n>" or "no matches" or " " (empty query).
    let right_text = if query.is_empty() {
      String::new()
    } else if total == 0 {
      "no matches".to_string()
    } else {
      let i = current.map(|c| c + 1).unwrap_or(0);
      format!("{i} / {total}")
    };
    if !right_text.is_empty() {
      let right_fs = 12.0 * scale;
      let right_lh = 16.0 * scale;
      let right_buf = crate::layout::make_plain_buffer(
        &mut self.fs,
        &right_text,
        right_fs,
        right_lh,
        right_col_w,
        crate::text::FONT_SANS,
      );
      // Right-align: measure and place at card right minus measured width.
      let measured = right_buf
        .layout_runs()
        .next()
        .map(|r| r.line_w)
        .unwrap_or(0.0);
      draw_buffer(
        frame,
        &right_buf,
        &mut self.fs,
        &mut self.swash,
        cx + card_w - pad_x - measured,
        cy + (card_h - right_lh) / 2.0,
        theme.muted,
      );
    }
  }

  pub fn paint_help_overlay(&mut self, frame: &mut Frame, theme: &Theme, scale: f32, grid: bool) {
    // Dim the doc behind. Translucent black via alpha-composite — too
    // visible to skip the alpha math, so go through the scratch-pixmap
    // path the same way other AA fills do.
    let scrim = SkColor::from_rgba8(0, 0, 0, 0x8c);
    let scrim_pm = {
      let mut pm = Pixmap::new(frame.width.max(1), frame.height.max(1)).expect("scrim pm");
      pm.fill(scrim);
      pm
    };
    frame.composite_pixmap(0, 0, &scrim_pm);

    let entries: &[(&str, &str)] = if grid {
      &[
        ("h / l  or  ← / →", "previous / next column"),
        ("H / L", "half screen left / right"),
        ("^ / $", "first / last column"),
        ("Shift + wheel", "scroll horizontally"),
        ("j / k  or  ↓ / ↑", "next / previous row"),
        ("d / u   Space / b", "half page or full page"),
        ("g / G", "first / last row"),
        ("Enter / Esc", "inspect cell / return"),
        ("Ctrl+C", "copy selected cell"),
        ("f", "copy by hint"),
        ("/", "search, Enter for next"),
        ("n", "toggle header row"),
        ("p", "pin / unpin first column"),
        ("s", "sort up / down / restore"),
        ("t   + / - / 0", "theme and zoom"),
        ("? / F1", "toggle this help"),
        ("q / Esc", "quit"),
      ]
    } else {
      &[
        ("q / Esc", "quit"),
        ("t", "toggle theme"),
        ("+ / -", "zoom in / out"),
        ("0", "reset zoom"),
        ("j / k", "line down / up"),
        ("d / u", "half page down / up"),
        ("Space / b", "full page down / up"),
        ("g / G", "top / bottom"),
        ("] / [", "next / prev heading"),
        ("} / {", "next / prev block"),
        ("y", "yank visible code block"),
        ("/", "search; Enter cycles, Esc closes"),
        ("f", "hint mode (link / code / footnote)"),
        ("? / F1", "toggle this help"),
      ]
    };
    let scale = scale
      .min(frame.width as f32 / 428.)
      .min(frame.height as f32 / (96. + entries.len() as f32 * 22.))
      .max(0.1);
    let card_w = 420.0 * scale;
    let row_h = 22.0 * scale;
    let pad = 28.0 * scale;
    let title_h = 32.0 * scale;
    let card_h = title_h + pad + entries.len() as f32 * row_h + pad;
    let radius = 10.0 * scale;
    let key_col_w = 160.0 * scale;
    let key_col_gap = 170.0 * scale;
    let desc_col_w = card_w - 200.0 * scale;
    let title_fs = 12.0 * scale;
    let title_lh = 14.0 * scale;
    let row_fs = 13.0 * scale;
    let title_y_adj = 6.0 * scale;

    let cx = (frame.width as f32 - card_w) / 2.0;
    let cy = (frame.height as f32 - card_h) / 2.0;

    let card_bg = if theme.is_dark {
      SkColor::from_rgba8(0x16, 0x1b, 0x22, 0xff)
    } else {
      SkColor::from_rgba8(0xff, 0xff, 0xff, 0xff)
    };
    fill_rounded_rect_aa(
      frame,
      cx as i32,
      cy as i32,
      card_w as u32,
      card_h as u32,
      radius,
      card_bg,
    );
    stroke_rounded_rect_aa(
      frame,
      cx as i32,
      cy as i32,
      card_w as u32,
      card_h as u32,
      radius,
      theme.border,
      1.0 * scale,
    );

    let title = crate::layout::make_plain_buffer(
      &mut self.fs,
      if grid { "CSV / TSV" } else { "KEYBINDS" },
      title_fs,
      title_lh,
      card_w - pad * 2.0,
      crate::text::FONT_SANS,
    );
    draw_buffer(
      frame,
      &title,
      &mut self.fs,
      &mut self.swash,
      cx + pad,
      cy + pad - title_y_adj,
      theme.muted,
    );

    let mut row_y = cy + pad + title_h;
    for (key, desc) in entries {
      let key_buf = crate::layout::make_plain_buffer(
        &mut self.fs,
        key,
        row_fs,
        row_h,
        key_col_w,
        crate::text::FONT_MONO,
      );
      let desc_buf = crate::layout::make_plain_buffer(
        &mut self.fs,
        desc,
        row_fs,
        row_h,
        desc_col_w,
        crate::text::FONT_SANS,
      );
      draw_buffer(
        frame,
        &key_buf,
        &mut self.fs,
        &mut self.swash,
        cx + pad,
        row_y,
        theme.link,
      );
      draw_buffer(
        frame,
        &desc_buf,
        &mut self.fs,
        &mut self.swash,
        cx + pad + key_col_gap,
        row_y,
        theme.fg,
      );
      row_y += row_h;
    }
  }

  /// Paint vimium-style hint badges. Each badge sits at its target's
  /// captured `(badge_x, badge_y)`, offset by `-scroll_y` for live
  /// scroll-while-frozen safety (scroll is suppressed by the input
  /// FSM today, but the painter doesn't need to know that). When the
  /// user has typed a prefix, only labels still matching are drawn,
  /// with the typed prefix in a muted color so progress is visible.
  /// Vimium-style hint badges. Bg = `theme.link` (the same color
  /// used for hyperlinks in body text — the badge reads as
  /// "interactive" because that hue already means "interactive"
  /// here); fg = `theme.bg` so labels punch hard against the link
  /// blue in either theme. When the user has typed a prefix, only
  /// labels still matching are drawn, with the typed prefix in a
  /// midpoint-blended color so progress is visible.
  pub fn paint_hints(
    &mut self,
    frame: &mut Frame,
    theme: &Theme,
    hint: &crate::app::HintState,
    scroll_y: f32,
    scale: f32,
  ) {
    let bg = ct_to_sk(theme.link);
    let fg = sk_to_ct(theme.bg);
    let fg_dim = blend_sk_ct(bg, fg, 0.5);
    let typed = &hint.typed;

    for (target, label) in hint.targets.iter().zip(hint.labels.iter()) {
      if !label.starts_with(typed) {
        continue;
      }
      let runs: Vec<(&str, Color)> = if typed.is_empty() {
        vec![(label.as_str(), fg)]
      } else {
        let plen = typed.len();
        vec![(&label[..plen], fg_dim), (&label[plen..], fg)]
      };
      self.paint_badge(
        frame,
        &runs,
        target.badge_x,
        target.badge_y,
        target.align_right,
        bg,
        theme.border,
        scroll_y,
        scale,
      );
    }
  }

  /// Acknowledgement badge ("Opened" / "Copied") shown for ~1 s
  /// after firing a hint or yanking via `y`. Same shape as the
  /// hint badges so the badge feels like a *state change* of the
  /// just-pressed key — only the color hue differs:
  ///
  ///   - "Copied" → `theme.alert_tip` (green): clipboard success.
  ///   - "Opened" → `theme.alert_note` (blue): navigation handed off.
  pub fn paint_toast(
    &mut self,
    frame: &mut Frame,
    theme: &Theme,
    toast: &crate::app::Toast,
    scroll_y: f32,
    scale: f32,
  ) {
    let (br, bgch, bb) = match toast.kind {
      crate::app::ToastKind::Copied => theme.alert_tip,
      crate::app::ToastKind::Opened => theme.alert_note,
    };
    let bg = SkColor::from_rgba8(br, bgch, bb, 0xff);
    let fg = sk_to_ct(theme.bg);
    let text = toast.kind.text();
    self.paint_badge(
      frame,
      &[(text, fg)],
      toast.badge_x,
      toast.badge_y,
      toast.align_right,
      bg,
      theme.border,
      scroll_y,
      scale,
    );
  }

  /// Shared rounded-rect badge renderer. `runs` is the rich-text
  /// content (1 run for plain labels, 2 runs for narrow-mode hint
  /// badges); `bg` fills the badge interior and `border` strokes a
  /// 1 px outline. `align_right=true` puts the badge to the LEFT of
  /// `(badge_x_anchor, badge_y_anchor)` (used for inline link/code
  /// hints so the element stays unobscured); `false` puts the badge
  /// at that point exactly (used for code-block hints where the
  /// anchor sits in the block's left padding gutter).
  fn paint_badge(
    &mut self,
    frame: &mut Frame,
    runs: &[(&str, Color)],
    badge_x_anchor: f32,
    badge_y_anchor: f32,
    align_right: bool,
    bg: SkColor,
    border: SkColor,
    scroll_y: f32,
    scale: f32,
  ) {
    let fs = HINT_BADGE_FS * scale;
    let lh = HINT_BADGE_LH * scale;
    let pad_x = HINT_BADGE_PAD_X * scale;
    let pad_y = HINT_BADGE_PAD_Y * scale;
    let radius = HINT_BADGE_RADIUS * scale;
    let border_w = (HINT_BADGE_BORDER_W * scale).max(1.0);
    let gap = HINT_BADGE_GAP * scale;

    // Total label byte length sets a generous initial buffer width;
    // we measure post-shape to size the badge precisely.
    let total_len: usize = runs.iter().map(|(s, _)| s.len()).sum();
    let buf_w = (total_len as f32 * fs) + pad_x * 2.0 + 16.0;
    let mut buf = cosmic_text::Buffer::new(&mut self.fs, cosmic_text::Metrics::new(fs, lh));
    buf.set_size(Some(buf_w), None);
    let base_attrs = cosmic_text::Attrs::new()
      .family(cosmic_text::Family::Name(crate::text::FONT_SANS))
      .font_features(crate::text::sans_features())
      .weight(cosmic_text::Weight::BOLD);
    let default_color = runs.first().map(|(_, c)| *c).unwrap_or(Color::rgb(0, 0, 0));
    if runs.len() == 1 {
      buf.set_text(
        runs[0].0,
        &base_attrs.clone().color(runs[0].1),
        cosmic_text::Shaping::Advanced,
        None,
      );
    } else {
      let rich: Vec<(&str, cosmic_text::Attrs)> = runs
        .iter()
        .map(|(s, c)| (*s, base_attrs.clone().color(*c)))
        .collect();
      buf.set_rich_text(
        rich,
        &base_attrs.clone().color(default_color),
        cosmic_text::Shaping::Advanced,
        None,
      );
    }
    buf.shape_until_scroll(&mut self.fs, false);

    let measured = buf.layout_runs().map(|r| r.line_w).fold(0.0_f32, f32::max);
    let badge_w = measured + pad_x * 2.0;
    let badge_h = lh + pad_y * 2.0;

    let bx = if align_right {
      badge_x_anchor - badge_w - gap
    } else {
      badge_x_anchor
    };
    let by = badge_y_anchor - scroll_y;
    // Final on-surface clamp with an 8 px inset on all four edges.
    // With `align_right`, an element at the very left edge produces
    // a negative `bx`; clamping pushes the badge back on-screen,
    // which then overlaps the element — accepted fallback when
    // there's literally no left-side room. The inset also nudges
    // viewport-clipped code-block badges inward from the very top.
    let inset = HINT_BADGE_EDGE_INSET * scale;
    let max_x = (frame.width as f32 - badge_w - inset).max(inset);
    let bx = bx.clamp(inset, max_x);
    let max_y = (frame.height as f32 - badge_h - inset).max(inset);
    let by = by.clamp(inset, max_y);

    fill_rounded_rect_aa(
      frame,
      bx as i32,
      by as i32,
      badge_w as u32,
      badge_h as u32,
      radius,
      bg,
    );
    stroke_rounded_rect_aa(
      frame,
      bx as i32,
      by as i32,
      badge_w as u32,
      badge_h as u32,
      radius,
      border,
      border_w,
    );
    draw_buffer(
      frame,
      &buf,
      &mut self.fs,
      &mut self.swash,
      bx + pad_x,
      by + pad_y,
      default_color,
    );
  }
}

fn paint_block(
  frame: &mut Frame,
  block: &LaidBlock,
  y: f32,
  theme: &Theme,
  fs: &mut FontSystem,
  swash: &mut SwashCache,
  images: &ImageStore,
  anim_elapsed_ms: u128,
  hits: Option<&[SearchHit]>,
) {
  match &block.kind {
    LaidKind::Text {
      buffer,
      color,
      underlines,
      strikes,
      code_runs,
      ..
    } => {
      for c in code_runs {
        draw_run_pills(frame, buffer, block.x, y, c, theme.inline_code_bg);
      }
      if let Some(hits) = hits {
        draw_search_highlights(frame, buffer, block.x, y, hits, theme);
      }
      draw_buffer(frame, buffer, fs, swash, block.x, y, *color);
      for u in underlines {
        draw_run_lines(frame, buffer, block.x, y, u, *color, LinePos::Underline);
      }
      for s in strikes {
        draw_run_lines(frame, buffer, block.x, y, s, *color, LinePos::Strike);
      }
    }
    LaidKind::Rule => {
      let w = frame.width as f32 - block.x * 2.0;
      frame.fill_rect(
        block.x as i32,
        y as i32,
        w as i32,
        1,
        sk_to_argb(theme.rule),
      );
    }
    LaidKind::Bar { color, width } => {
      frame.fill_rect(
        block.x as i32,
        y as i32,
        *width as i32,
        block.h as i32,
        sk_to_argb(*color),
      );
    }
    LaidKind::TaskBox { checked } => paint_task_box(frame, block.x, y, block.h, *checked, theme),
    LaidKind::CodeBlock {
      buffer,
      bg,
      width,
      pad_x,
      pad_y,
      lang_label,
      lang_label_color,
      chunk_role,
      ..
    } => {
      fill_chunk_bg(
        frame,
        block.x as i32,
        y as i32,
        *width as u32,
        block.h as u32,
        *bg,
        *chunk_role,
      );
      if let Some(label) = lang_label {
        let label_w = label
          .layout_runs()
          .map(|r| r.line_w)
          .fold(0.0_f32, f32::max);
        let lx = block.x + *width - label_w - *pad_x;
        let ly = y + 6.0;
        draw_buffer(frame, label, fs, swash, lx, ly, *lang_label_color);
      }
      if let Some(hits) = hits {
        draw_search_highlights(frame, buffer, block.x + *pad_x, y + *pad_y, hits, theme);
      }
      draw_buffer(
        frame,
        buffer,
        fs,
        swash,
        block.x + *pad_x,
        y + *pad_y,
        cosmic_text::Color::rgb(0xe6, 0xed, 0xf3),
      );
    }
    LaidKind::Table {
      block_w,
      rows,
      border,
      header_bg,
      alt_bg: _,
    } => paint_table(
      frame, fs, swash, block.x, y, *block_w, rows, *border, *header_bg, theme,
    ),
    LaidKind::Frontmatter {
      buffer,
      bg,
      width,
      pad_x,
      pad_y,
    } => {
      fill_rounded_rect_aa(
        frame,
        block.x as i32,
        y as i32,
        *width as u32,
        block.h as u32,
        6.0,
        *bg,
      );
      draw_buffer(
        frame,
        buffer,
        fs,
        swash,
        block.x + *pad_x,
        y + *pad_y,
        theme.muted,
      );
    }
    LaidKind::Image {
      path,
      alt: _,
      width,
      height,
    } => paint_image(
      frame,
      block.x,
      y,
      *width,
      *height,
      path.as_deref(),
      images,
      theme,
      anim_elapsed_ms,
    ),
    LaidKind::JsonChunkPlaceholder {
      bg,
      width,
      chunk_role,
      ..
    } => {
      // Pre-shape stand-in: just the bg fill, no text. Paint usually
      // doesn't see this — `materialize_visible_chunks` runs first and
      // converts any placeholder overlapping the viewport to a real
      // CodeBlock — but if a fast scroll outpaces materialization we
      // at least keep the column filled instead of flashing the page
      // background through.
      fill_chunk_bg(
        frame,
        block.x as i32,
        y as i32,
        *width as u32,
        block.h as u32,
        *bg,
        Some(*chunk_role),
      );
    }
  }
}

/// Background fill for a code block, honoring a possible `chunk_role`.
/// Round only the outward-facing corners so chunks stitch together
/// seamlessly: First rounds the top, Last rounds the bottom, Middle is
/// flat. `None` (un-chunked code blocks) rounds all four corners.
fn fill_chunk_bg(
  frame: &mut Frame,
  x: i32,
  y: i32,
  w: u32,
  h: u32,
  bg: SkColor,
  chunk_role: Option<crate::doc::ChunkRole>,
) {
  use crate::doc::ChunkRole;
  let (round_top, round_bot) = match chunk_role {
    None => (true, true),
    Some(ChunkRole::First) => (true, false),
    Some(ChunkRole::Middle) => (false, false),
    Some(ChunkRole::Last) => (false, true),
  };
  match (round_top, round_bot) {
    (true, true) => fill_rounded_rect_aa(frame, x, y, w, h, 6.0, bg),
    (false, false) => {
      // Both edges flat — viewport-clip and use the cheap axis-aligned
      // fill, mirroring the same clamp `fill_rounded_rect_aa` does so a
      // tall placeholder doesn't pretend to fill billions of off-screen
      // pixels.
      let frame_h = frame.height as i32;
      let visible_top = y.max(0);
      let visible_bot = (y + h as i32).min(frame_h);
      if visible_top >= visible_bot {
        return;
      }
      frame.fill_rect(
        x,
        visible_top,
        w as i32,
        visible_bot - visible_top,
        sk_to_argb(bg),
      );
    }
    _ => fill_partial_rounded_rect_aa(frame, x, y, w, h, 6.0, bg, round_top, round_bot),
  }
}

/// Same clip-and-fill recipe as `fill_rounded_rect_aa` but with a path
/// that rounds only the requested edges. Lets a chunk render its own
/// outward corner without affecting the inward edge it shares with a
/// neighbor.
fn fill_partial_rounded_rect_aa(
  frame: &mut Frame,
  x: i32,
  y: i32,
  w: u32,
  h: u32,
  r: f32,
  color: SkColor,
  round_top: bool,
  round_bot: bool,
) {
  if w == 0 || h == 0 {
    return;
  }
  let frame_h = frame.height as i32;
  let visible_top = y.max(0);
  let visible_bot = (y + h as i32).min(frame_h);
  if visible_top >= visible_bot {
    return;
  }
  let visible_h = (visible_bot - visible_top) as u32;
  let Some(mut pm) = Pixmap::new(w, visible_h) else {
    return;
  };
  let path_y = (y - visible_top) as f32;
  let Some(path) = rounded_rect_partial(0.0, path_y, w as f32, h as f32, r, round_top, round_bot)
  else {
    return;
  };
  let mut paint = tiny_skia::Paint::default();
  paint.set_color(color);
  paint.anti_alias = true;
  pm.fill_path(
    &path,
    &paint,
    FillRule::Winding,
    Transform::identity(),
    None,
  );
  frame.composite_pixmap(x, visible_top, &pm);
}

fn rounded_rect_partial(
  x: f32,
  y: f32,
  w: f32,
  h: f32,
  r: f32,
  round_top: bool,
  round_bot: bool,
) -> Option<Path> {
  let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
  let mut pb = PathBuilder::new();
  if round_top {
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
  } else {
    pb.move_to(x, y);
    pb.line_to(x + w, y);
  }
  if round_bot {
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
  } else {
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
  }
  if round_top {
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
  } else {
    pb.line_to(x, y);
  }
  pb.close();
  pb.finish()
}

/// Block-image painter. If frames are loaded, blits the active frame
/// (animated images pick by `anim_elapsed_ms`; static images use frame
/// 0). Otherwise paints a subdued placeholder rect at the same
/// dimensions so the layout is stable while the bg decoder works.
fn paint_image(
  frame: &mut Frame,
  x: f32,
  y: f32,
  width: f32,
  height: f32,
  path: Option<&FsPath>,
  images: &ImageStore,
  theme: &Theme,
  anim_elapsed_ms: u128,
) {
  let entry = path.and_then(|p| images.get_frames(p));
  match entry {
    Some((frames, total_ms)) if !frames.is_empty() => {
      let idx = crate::images::pick_frame_index(&frames, total_ms, anim_elapsed_ms);
      blit_image_scaled(frame, &frames[idx].buffer, x, y, width, height);
    }
    _ => {
      // Subtle placeholder: code-block-bg colored rect at the same
      // dimensions so the page doesn't jump when the real pixels arrive.
      frame.fill_rect(
        x as i32,
        y as i32,
        width as i32,
        height as i32,
        sk_to_argb(theme.code_bg),
      );
    }
  }
}

/// Nearest-neighbor downscale + alpha blend RGBA8 source onto the u32
/// 0x00RRGGBB Frame. Optimized for the common case where the image is
/// downscaled (display_w <= img.width) — a single integer-step iteration
/// per dest pixel, no allocations.
fn blit_image_scaled(frame: &mut Frame, img: &RgbaImage, dx: f32, dy: f32, dw: f32, dh: f32) {
  if dw < 1.0 || dh < 1.0 {
    return;
  }
  let img_w = img.width();
  let img_h = img.height();
  if img_w == 0 || img_h == 0 {
    return;
  }
  let dx_i = dx as i32;
  let dy_i = dy as i32;
  let dw_i = dw as i32;
  let dh_i = dh as i32;
  let fw = frame.width as i32;
  let fh = frame.height as i32;
  let x0 = dx_i.max(0);
  let y0 = dy_i.max(0);
  let x1 = (dx_i + dw_i).min(fw);
  let y1 = (dy_i + dh_i).min(fh);
  if x0 >= x1 || y0 >= y1 {
    return;
  }
  let inv_dw = (img_w as f32) / dw;
  let inv_dh = (img_h as f32) / dh;
  let stride = frame.width as usize;
  let raw = img.as_raw();
  let img_w_us = img_w as usize;
  let img_h_us = img_h as usize;
  for ry in y0..y1 {
    let sy = (((ry as f32 - dy) * inv_dh) as usize).min(img_h_us - 1);
    let src_row_base = sy * img_w_us * 4;
    let dst_row_base = ry as usize * stride;
    for rx in x0..x1 {
      let sx = (((rx as f32 - dx) * inv_dw) as usize).min(img_w_us - 1);
      let si = src_row_base + sx * 4;
      let r = raw[si] as u32;
      let g = raw[si + 1] as u32;
      let b = raw[si + 2] as u32;
      let a = raw[si + 3] as u32;
      let di = dst_row_base + rx as usize;
      if a == 255 {
        frame.data[di] = (r << 16) | (g << 8) | b;
      } else if a > 0 {
        let dst = frame.data[di];
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let inv = 255 - a;
        let or = (r * a + dr * inv) / 255;
        let og = (g * a + dg * inv) / 255;
        let ob = (b * a + db * inv) / 255;
        frame.data[di] = (or << 16) | (og << 8) | ob;
      }
    }
  }
}

fn paint_table(
  frame: &mut Frame,
  fs: &mut FontSystem,
  swash: &mut SwashCache,
  x0: f32,
  y0: f32,
  block_w: f32,
  rows: &[TableRowLayout],
  border: SkColor,
  header_bg: SkColor,
  theme: &Theme,
) {
  let total_h = rows.last().map(|r| r.y_top + r.h).unwrap_or(0.0);
  let border_argb = sk_to_argb(border);

  // Header background
  if let Some(first) = rows.first()
    && first.is_header
  {
    frame.fill_rect(
      x0 as i32,
      y0 as i32,
      block_w as i32,
      first.h as i32,
      sk_to_argb(header_bg),
    );
  }

  // Outer border + horizontal lines (1px each)
  frame.fill_rect(x0 as i32, y0 as i32, block_w as i32, 1, border_argb);
  frame.fill_rect(
    x0 as i32,
    (y0 + total_h - 1.0) as i32,
    block_w as i32,
    1,
    border_argb,
  );
  for r in rows.iter().skip(1) {
    frame.fill_rect(
      x0 as i32,
      (y0 + r.y_top) as i32,
      block_w as i32,
      1,
      border_argb,
    );
  }
  // left + right
  frame.fill_rect(x0 as i32, y0 as i32, 1, total_h as i32, border_argb);
  frame.fill_rect(
    (x0 + block_w - 1.0) as i32,
    y0 as i32,
    1,
    total_h as i32,
    border_argb,
  );
  // vertical column lines
  if let Some(first) = rows.first() {
    for cell in first.cells.iter().skip(1) {
      frame.fill_rect(
        (x0 + cell.x) as i32,
        y0 as i32,
        1,
        total_h as i32,
        border_argb,
      );
    }
  }

  // Cell content
  for r in rows.iter() {
    for c in r.cells.iter() {
      paint_table_cell(frame, fs, swash, x0, y0 + r.y_top, c, theme);
    }
  }
}

fn paint_table_cell(
  frame: &mut Frame,
  fs: &mut FontSystem,
  swash: &mut SwashCache,
  table_x0: f32,
  row_y0: f32,
  cell: &TableCellLayout,
  theme: &Theme,
) {
  let pad_x = (cell.w * 0.04).clamp(6.0, 24.0);
  let pad_y = (pad_x * 0.7).max(6.0);

  let cell_text_w = (cell.w - pad_x * 2.0).max(0.0);
  let actual_text_w = cell
    .buffer
    .layout_runs()
    .map(|r| r.line_w)
    .fold(0.0_f32, f32::max);
  let extra = (cell_text_w - actual_text_w).max(0.0);
  let dx = match cell.align {
    CellAlign::Left => 0.0,
    CellAlign::Center => extra / 2.0,
    CellAlign::Right => extra,
  };
  let cx = table_x0 + cell.x + pad_x + dx;
  let cy = row_y0 + pad_y;

  for c in &cell.code_runs {
    draw_run_pills(frame, &cell.buffer, cx, cy, c, theme.inline_code_bg);
  }
  draw_buffer(frame, &cell.buffer, fs, swash, cx, cy, cell.color);
  for u in &cell.underlines {
    draw_run_lines(
      frame,
      &cell.buffer,
      cx,
      cy,
      u,
      cell.color,
      LinePos::Underline,
    );
  }
  for s in &cell.strikes {
    draw_run_lines(frame, &cell.buffer, cx, cy, s, cell.color, LinePos::Strike);
  }
}

#[derive(Clone, Copy)]
enum LinePos {
  Underline,
  Strike,
}

fn draw_run_lines(
  frame: &mut Frame,
  buf: &Buffer,
  ox: f32,
  oy: f32,
  range: &UnderlineRun,
  color: Color,
  pos: LinePos,
) {
  let metrics = buf.metrics();
  let font_size = metrics.font_size;
  let line_height = metrics.line_height;
  let frame_h = frame.height as f32;
  for run in buf.layout_runs() {
    let run_top = oy + run.line_top;
    if run_top + line_height < 0.0 {
      continue;
    }
    if run_top > frame_h {
      break;
    }
    let mut x_start: Option<f32> = None;
    let mut x_end: Option<f32> = None;
    for g in run.glyphs.iter() {
      if g.end <= range.byte_start || g.start >= range.byte_end {
        continue;
      }
      let gx0 = g.x;
      let gx1 = g.x + g.w;
      x_start = Some(x_start.map(|s| s.min(gx0)).unwrap_or(gx0));
      x_end = Some(x_end.map(|s| s.max(gx1)).unwrap_or(gx1));
    }
    if let (Some(xs), Some(xe)) = (x_start, x_end) {
      let baseline_y = run.line_y;
      let underline_y = match pos {
        LinePos::Underline => baseline_y + 2.0,
        LinePos::Strike => baseline_y - font_size * 0.36,
      };
      let thickness = (font_size * 0.06).max(1.0).round();
      frame.fill_rect(
        (ox + xs) as i32,
        (oy + underline_y) as i32,
        (xe - xs).max(1.0) as i32,
        thickness as i32,
        ct_to_argb(color),
      );
    }
  }
}

/// Draw the per-glyph background rects for search matches in a
/// buffer. Inactive matches use a muted yellow tint; the active
/// match uses a saturated orange. Drawn before glyphs paint so
/// the text reads on top, matching browser find-in-page UX.
fn draw_search_highlights(
  frame: &mut Frame,
  buf: &Buffer,
  ox: f32,
  oy: f32,
  hits: &[SearchHit],
  theme: &Theme,
) {
  let (active_rgb, active_a, other_rgb, other_a) = if theme.is_dark {
    (0xf2_a8_29, 0xb0_u8, 0x6b_5a_18, 0x90_u8)
  } else {
    (0xff_b3_00, 0xa0_u8, 0xff_e0_80, 0xc8_u8)
  };
  for hit in hits {
    let (rgb, a) = if hit.active {
      (active_rgb, active_a)
    } else {
      (other_rgb, other_a)
    };
    draw_byte_range_rect(
      frame,
      buf,
      ox,
      oy,
      hit.line_i,
      hit.byte_start,
      hit.byte_end,
      rgb,
      a,
    );
  }
}

/// Fill an alpha-rect behind the glyphs covering a byte range within
/// a specific BufferLine. Unlike `draw_run_pills`, this filters by
/// `line_i` so byte ranges don't bleed across lines in multi-line
/// buffers (e.g. code blocks).
fn draw_byte_range_rect(
  frame: &mut Frame,
  buf: &Buffer,
  ox: f32,
  oy: f32,
  line_i: usize,
  byte_start: usize,
  byte_end: usize,
  rgb: u32,
  alpha: u8,
) {
  let line_height = buf.metrics().line_height;
  let frame_h = frame.height as f32;
  for run in buf.layout_runs() {
    // Mirror the cull in `draw_buffer`: skip runs above the viewport and
    // stop once we're past the bottom. Search-hit highlights walk every
    // run today; on the JSON doc that's 35 k iterations per match.
    let run_top = oy + run.line_top;
    if run_top + line_height < 0.0 {
      continue;
    }
    if run_top > frame_h {
      break;
    }
    if run.line_i != line_i {
      continue;
    }
    let mut x_start: Option<f32> = None;
    let mut x_end: Option<f32> = None;
    for g in run.glyphs.iter() {
      if g.end <= byte_start || g.start >= byte_end {
        continue;
      }
      let gx0 = g.x;
      let gx1 = g.x + g.w;
      x_start = Some(x_start.map(|s| s.min(gx0)).unwrap_or(gx0));
      x_end = Some(x_end.map(|s| s.max(gx1)).unwrap_or(gx1));
    }
    if let (Some(xs), Some(xe)) = (x_start, x_end) {
      frame.fill_rect_alpha(
        (ox + xs - 1.0) as i32,
        (oy + run.line_top) as i32,
        ((xe - xs) + 2.0) as i32,
        line_height as i32,
        rgb,
        alpha,
      );
    }
  }
}

fn draw_run_pills(
  frame: &mut Frame,
  buf: &Buffer,
  ox: f32,
  oy: f32,
  range: &UnderlineRun,
  bg: SkColor,
) {
  let line_height = buf.metrics().line_height;
  let (rgb, alpha) = sk_to_rgba(bg);
  let frame_h = frame.height as f32;
  for run in buf.layout_runs() {
    let run_top = oy + run.line_top;
    if run_top + line_height < 0.0 {
      continue;
    }
    if run_top > frame_h {
      break;
    }
    let mut x_start: Option<f32> = None;
    let mut x_end: Option<f32> = None;
    for g in run.glyphs.iter() {
      if g.end <= range.byte_start || g.start >= range.byte_end {
        continue;
      }
      let gx0 = g.x;
      let gx1 = g.x + g.w;
      x_start = Some(x_start.map(|s| s.min(gx0)).unwrap_or(gx0));
      x_end = Some(x_end.map(|s| s.max(gx1)).unwrap_or(gx1));
    }
    if let (Some(xs), Some(xe)) = (x_start, x_end) {
      let pad_x = 3.0;
      let pad_y = 1.0;
      let pill_top = run.line_top;
      let pill_h = line_height - 2.0;
      // theme.inline_code_bg carries a translucent alpha (0x33 light /
      // 0x40 dark). fill_rect_alpha blends it correctly onto the doc
      // bg — preserves the muted-pill look from before the u32 paint
      // refactor.
      frame.fill_rect_alpha(
        (ox + xs - pad_x) as i32,
        (oy + pill_top + pad_y) as i32,
        ((xe - xs) + pad_x * 2.0) as i32,
        (pill_h - pad_y * 2.0) as i32,
        rgb,
        alpha,
      );
    }
  }
}

fn paint_task_box(frame: &mut Frame, x: f32, y: f32, size: f32, checked: bool, theme: &Theme) {
  let outline = ct_to_sk(theme.muted);
  let stroke_w = (size * 0.12).max(1.5).round();

  // Snap outer box to integer pixels. Without this, fractional `x`,
  // `y`, `size` get truncated independently per channel and the
  // rendered outer box drifts vs. the inner fill.
  let ox = x.round() as i32;
  let oy = y.round() as i32;
  let outer = size.round() as i32;

  stroke_rounded_rect_aa(
    frame,
    ox,
    oy,
    outer as u32,
    outer as u32,
    size * 0.18,
    outline,
    stroke_w,
  );

  if checked {
    // Use a single integer `pad` for all four sides — symmetric by
    // construction. Inner is then `outer - 2*pad`, which means the
    // gap between outer-box and inner-fill is exactly `pad` pixels
    // on top, bottom, left, and right at every zoom level.
    let pad = (size * 0.28).round() as i32;
    let pad = pad.max(2);
    let inner = (outer - 2 * pad).max(1);
    frame.fill_rect(ox + pad, oy + pad, inner, inner, ct_to_argb(theme.link));
  }
}

fn ct_to_sk(c: Color) -> SkColor {
  SkColor::from_rgba8(c.r(), c.g(), c.b(), c.a())
}

fn paint_block_selection(
  frame: &mut Frame,
  block: &LaidBlock,
  scroll_y: f32,
  start: Option<&Cursor>,
  end: Option<&Cursor>,
  bg: SkColor,
) {
  let (buffer, ox, oy) = match &block.kind {
    LaidKind::Text { buffer, .. } => (buffer, block.x, block.y - scroll_y),
    LaidKind::CodeBlock {
      buffer,
      pad_x,
      pad_y,
      ..
    } => (buffer, block.x + *pad_x, block.y - scroll_y + *pad_y),
    _ => return,
  };
  let line_height = buffer.metrics().line_height;
  let lh = line_height;
  // Selection bg is translucent (alpha 0x70 / 0x80). fill_rect_alpha
  // does the per-pixel blend without a scratch pixmap — cheaper than
  // composite_pixmap for axis-aligned rects.
  let (rgb, alpha) = sk_to_rgba(bg);
  let frame_h = frame.height as f32;
  for run in buffer.layout_runs() {
    let run_top = oy + run.line_top;
    if run_top + line_height < 0.0 {
      continue;
    }
    if run_top > frame_h {
      break;
    }
    let line_idx = run.line_i;
    let after_start = start.is_none_or(|s| line_idx > s.line);
    let before_end = end.is_none_or(|e| line_idx < e.line);
    let on_start = start.is_some_and(|s| line_idx == s.line);
    let on_end = end.is_some_and(|e| line_idx == e.line);

    if !after_start && !on_start && !on_end {
      continue;
    }
    if !before_end && !on_end && !on_start {
      continue;
    }

    let x_start = if on_start {
      cursor_x_in_run(&run, start.unwrap().index).unwrap_or(0.0)
    } else {
      0.0
    };
    let x_end = if on_end {
      cursor_x_in_run(&run, end.unwrap().index).unwrap_or(run.line_w)
    } else {
      run.line_w.max(8.0)
    };
    let xs = x_start.min(x_end);
    let xe = x_start.max(x_end);
    if xe <= xs {
      continue;
    }

    let rect_x = (ox + xs) as i32;
    let rect_y = (oy + run.line_top) as i32;
    let rect_w = (xe - xs).max(1.0) as i32;
    let rect_h = lh.max(1.0) as i32;
    frame.fill_rect_alpha(rect_x, rect_y, rect_w, rect_h, rgb, alpha);
  }
}

fn cursor_x_in_run(run: &cosmic_text::LayoutRun, byte_idx: usize) -> Option<f32> {
  if run.glyphs.is_empty() {
    return Some(0.0);
  }
  for g in run.glyphs.iter() {
    if byte_idx <= g.start {
      return Some(g.x);
    }
    if byte_idx <= g.end {
      let span = (g.end - g.start).max(1);
      let frac = (byte_idx - g.start) as f32 / span as f32;
      return Some(g.x + g.w * frac);
    }
  }
  let last = run.glyphs.last().unwrap();
  Some(last.x + last.w)
}

pub(crate) fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
  let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
  let mut pb = PathBuilder::new();
  pb.move_to(x + r, y);
  pb.line_to(x + w - r, y);
  pb.quad_to(x + w, y, x + w, y + r);
  pb.line_to(x + w, y + h - r);
  pb.quad_to(x + w, y + h, x + w - r, y + h);
  pb.line_to(x + r, y + h);
  pb.quad_to(x, y + h, x, y + h - r);
  pb.line_to(x, y + r);
  pb.quad_to(x, y, x + r, y);
  pb.close();
  pb.finish()
}

pub fn draw_buffer(
  frame: &mut Frame,
  buf: &Buffer,
  fs: &mut FontSystem,
  swash: &mut SwashCache,
  ox: f32,
  oy: f32,
  color: Color,
) {
  // Iterate the cached glyph bitmap directly via `swash.get_image(...)`
  // and write blended u32 pixels straight into the frame buffer — no
  // intermediate BGRA pixmap pass. cosmic-text's own docs note "use
  // `with_image` for better performance"; we keep the same blending
  // semantics but skip per-row and per-pixel callback overhead, and
  // skip the BGRA→u32 conversion that the old Pixmap-based pipeline
  // required at the end of each frame.
  let stride = frame.width as usize;
  let fw = frame.width as i32;
  let fh = frame.height as i32;
  let line_h = buf.metrics().line_height;
  let frame_h = frame.height as f32;
  let oy_f = oy;
  let ox = ox as i32;
  let oy = oy as i32;
  for run in buf.layout_runs() {
    // Per-run viewport cull. `layout_runs` is y-sorted by `line_top`, so
    // once we cross the bottom edge we can stop. Without this, a giant
    // buffer (e.g. JSON doc with 35 k lines) re-iterates every run and
    // probes the swash cache per glyph every frame.
    let run_top = oy_f + run.line_top;
    if run_top + line_h < 0.0 {
      continue;
    }
    if run_top > frame_h {
      break;
    }
    for glyph in run.glyphs.iter() {
      let physical = glyph.physical((0., run.line_y), 1.0);
      let glyph_color = glyph.color_opt.unwrap_or(color);
      let Some(image) = swash.get_image(fs, physical.cache_key).as_ref() else {
        continue;
      };
      let img_w = image.placement.width as i32;
      let img_h = image.placement.height as i32;
      if img_w == 0 || img_h == 0 {
        continue;
      }
      let base_x = physical.x + image.placement.left + ox;
      let base_y = physical.y - image.placement.top + oy;
      match image.content {
        SwashContent::Mask => {
          paint_mask_glyph(
            frame.data,
            stride,
            fw,
            fh,
            base_x,
            base_y,
            img_w,
            img_h,
            &image.data,
            glyph_color,
          );
        }
        SwashContent::Color => {
          paint_color_glyph(
            frame.data,
            stride,
            fw,
            fh,
            base_x,
            base_y,
            img_w,
            img_h,
            &image.data,
          );
        }
        SwashContent::SubpixelMask => {}
      }
    }
  }
}

/// Composite a per-pixel alpha mask (single byte/pixel) onto the u32
/// frame using `glyph_color` for RGB. This is the path 99%+ of glyphs
/// take — regular text is single-channel coverage.
fn paint_mask_glyph(
  data: &mut [u32],
  stride: usize,
  fw: i32,
  fh: i32,
  base_x: i32,
  base_y: i32,
  img_w: i32,
  img_h: i32,
  alpha: &[u8],
  color: Color,
) {
  let sr = color.r() as u32;
  let sg = color.g() as u32;
  let sb = color.b() as u32;
  let mut row_off = 0_usize;
  for off_y in 0..img_h {
    let fy = base_y + off_y;
    if fy < 0 || fy >= fh {
      row_off += img_w as usize;
      continue;
    }
    let row_base = (fy as usize) * stride;
    for off_x in 0..img_w {
      let sa = alpha[row_off + off_x as usize] as u32;
      if sa == 0 {
        continue;
      }
      let fx = base_x + off_x;
      if fx < 0 || fx >= fw {
        continue;
      }
      let idx = row_base + fx as usize;
      blend_mask_argb(data, idx, sr, sg, sb, sa);
    }
    row_off += img_w as usize;
  }
}

/// Color-emoji or other content delivered as RGBA8 per pixel.
fn paint_color_glyph(
  data: &mut [u32],
  stride: usize,
  fw: i32,
  fh: i32,
  base_x: i32,
  base_y: i32,
  img_w: i32,
  img_h: i32,
  rgba: &[u8],
) {
  let mut row_off = 0_usize;
  let src_stride = img_w as usize * 4;
  for off_y in 0..img_h {
    let fy = base_y + off_y;
    if fy < 0 || fy >= fh {
      row_off += src_stride;
      continue;
    }
    let row_base = (fy as usize) * stride;
    for off_x in 0..img_w {
      let i = row_off + off_x as usize * 4;
      let sa = rgba[i + 3] as u32;
      if sa == 0 {
        continue;
      }
      let fx = base_x + off_x;
      if fx < 0 || fx >= fw {
        continue;
      }
      let sr = rgba[i] as u32;
      let sg = rgba[i + 1] as u32;
      let sb = rgba[i + 2] as u32;
      let idx = row_base + fx as usize;
      // Source RGBA is premultiplied. Composite onto opaque dst:
      //   dst = src + dst * (1 - a)
      let inv = 255 - sa;
      let dst = data[idx];
      let dr = (dst >> 16) & 0xFF;
      let dg = (dst >> 8) & 0xFF;
      let db = dst & 0xFF;
      let r = (sr + dr * inv / 255).min(255);
      let g = (sg + dg * inv / 255).min(255);
      let b = (sb + db * inv / 255).min(255);
      data[idx] = (r << 16) | (g << 8) | b;
    }
    row_off += src_stride;
  }
}

/// Alpha-blend `(sr, sg, sb)` with coverage `sa` (0..=255) onto the
/// u32 ARGB pixel at `data[idx]`. Frame pixels are always opaque (we
/// fill bg first), so we don't track destination alpha.
#[inline(always)]
fn blend_mask_argb(data: &mut [u32], idx: usize, sr: u32, sg: u32, sb: u32, sa: u32) {
  let inv = 255 - sa;
  let dst = data[idx];
  let dr = (dst >> 16) & 0xFF;
  let dg = (dst >> 8) & 0xFF;
  let db = dst & 0xFF;
  let r = (sr * sa + dr * inv) / 255;
  let g = (sg * sa + dg * inv) / 255;
  let b = (sb * sa + db * inv) / 255;
  data[idx] = (r << 16) | (g << 8) | b;
}

/// Walk the laid doc and call `swash.get_image(...)` on every glyph
/// whose block falls within the first `viewport_h` physical pixels.
/// Each `get_image` call rasterizes the glyph through swash and stores
/// the result in the cache; subsequent paint-time lookups become
/// O(1) hashmap hits. Designed to run on the speculative-layout
/// background thread so the rasterization cost is paid in parallel with
/// main-thread window/event-loop setup instead of inline during the
/// first paint.
pub fn warm_glyph_cache(
  swash: &mut SwashCache,
  fs: &mut FontSystem,
  laid: &LaidDoc,
  viewport_h: f32,
) {
  for block in &laid.blocks {
    if block.y >= viewport_h {
      // Blocks are layered top-down; once we pass the viewport bottom
      // there's nothing visible left to warm.
      break;
    }
    warm_block(swash, fs, block);
  }
}

/// Parallel warm: round-robins blocks across `1 + worker_fs.len()` lanes.
/// Each lane uses its own (FontSystem, SwashCache); after warming, the
/// worker SwashCaches are drained into `main_swash`. Keys are portable
/// across our FontSystems because all of them load identical fonts in
/// identical order — same property item-2 (parallel layout) relies on.
pub fn warm_glyph_cache_parallel(
  main_swash: &mut SwashCache,
  main_fs: &mut FontSystem,
  worker_fs: &mut [FontSystem],
  worker_swashes: &mut [SwashCache],
  laid: &LaidDoc,
  viewport_h: f32,
) {
  assert_eq!(worker_fs.len(), worker_swashes.len());
  let n_lanes = 1 + worker_fs.len();
  let blocks = &laid.blocks;
  std::thread::scope(|s| {
    let handles: Vec<_> = worker_fs
      .iter_mut()
      .zip(worker_swashes.iter_mut())
      .enumerate()
      .map(|(lane, (wfs, wsw))| {
        let lane_idx = lane + 1;
        s.spawn(move || {
          for (i, block) in blocks.iter().enumerate() {
            if i % n_lanes != lane_idx {
              continue;
            }
            if block.y >= viewport_h {
              // Per-lane monotone y: once past viewport, all remaining
              // on this lane are also past.
              break;
            }
            warm_block(wsw, wfs, block);
          }
        })
      })
      .collect();
    // Caller thread runs lane 0 in parallel with workers.
    for (i, block) in blocks.iter().enumerate() {
      if i % n_lanes != 0 {
        continue;
      }
      if block.y >= viewport_h {
        break;
      }
      warm_block(main_swash, main_fs, block);
    }
    for h in handles {
      h.join().expect("warm worker panicked");
    }
  });
  // Merge worker caches into main. `or_insert` keeps main's entry when
  // duplicates exist (rare — only happens if two lanes warmed the same
  // glyph_id × size, e.g. headings on different lanes that share a font
  // size and chars).
  for w_swash in worker_swashes.iter_mut() {
    let img = std::mem::take(&mut w_swash.image_cache);
    for (k, v) in img {
      main_swash.image_cache.entry(k).or_insert(v);
    }
    let oc = std::mem::take(&mut w_swash.outline_command_cache);
    for (k, v) in oc {
      main_swash.outline_command_cache.entry(k).or_insert(v);
    }
  }
}

fn warm_block(swash: &mut SwashCache, fs: &mut FontSystem, block: &LaidBlock) {
  match &block.kind {
    LaidKind::Text { buffer, .. } => warm_buffer(swash, fs, buffer),
    LaidKind::CodeBlock {
      buffer, lang_label, ..
    } => {
      warm_buffer(swash, fs, buffer);
      if let Some(label) = lang_label.as_ref() {
        warm_buffer(swash, fs, label);
      }
    }
    LaidKind::Table { rows, .. } => {
      for row in rows {
        for cell in &row.cells {
          warm_buffer(swash, fs, &cell.buffer);
        }
      }
    }
    _ => {}
  }
}

fn warm_buffer(swash: &mut SwashCache, fs: &mut FontSystem, buf: &Buffer) {
  for run in buf.layout_runs() {
    for glyph in run.glyphs.iter() {
      let physical = glyph.physical((0., run.line_y), 1.0);
      let _ = swash.get_image(fs, physical.cache_key);
    }
  }
}
