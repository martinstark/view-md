//! A fixed-height, virtualized grid. Geometry uses logical pixels so zoom
//! changes preserve the same row and column offsets.
mod records;

use crate::paint::{Frame, Painter, ct_to_argb, draw_buffer, sk_to_argb};
use crate::theme::Theme;
use cosmic_text::{Attrs, Buffer, Ellipsize, EllipsizeHeightLimit, Family, Metrics, Shaping};
use records::{Records, Row};
use std::time::{Duration, Instant};
use std::{collections::HashMap, fs::File, io::BufReader, path::Path};
use winit::keyboard::{Key, NamedKey};

const ROW: f32 = 32.;
const SAMPLE: usize = 64;
type Cell = (usize, usize);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
  Ascending,
  Descending,
}

pub struct Grid {
  sort: Option<(usize, Direction)>,
  found: bool,
  header: bool,
  pin: bool,
  bar_until: Option<Instant>,
  sep: u8,
  reader: Option<Records<BufReader<File>>>,
  rows: Vec<Row>,
  error: Option<String>,
  // Prefix sums, with a sentinel at the end.
  edges: Vec<f32>,
  x: f32,
  y: f32,
  w: f32,
  h: f32,
  scale: f32,
  selected: Cell,
  detail: Option<f32>,
  cache: HashMap<Cell, Buffer>,
}

impl Grid {
  pub fn open(path: &Path, sep: u8) -> Result<Self, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut grid = Self {
      sort: None,
      found: false,
      header: true,
      pin: false,
      bar_until: None,
      sep,
      reader: Some(Records::new(BufReader::new(file), sep)),
      rows: vec![],
      error: None,
      edges: vec![0.],
      x: 0.,
      y: 0.,
      w: 0.,
      h: 0.,
      scale: 1.,
      selected: (0, 0),
      detail: None,
      cache: HashMap::new(),
    };
    grid.ensure(SAMPLE);
    if let Some(err) = grid.error.take() {
      return Err(err);
    }
    for c in 0..grid.cols() {
      let len = grid
        .rows
        .iter()
        .map(|r| r.get(c).chars().take(36).count())
        .max()
        .unwrap_or(0);
      grid.edges[c + 1] = grid.edges[c] + (len as f32 * 8.5 + 32.).clamp(92., 308.);
    }
    crate::trace!(
      "grid_sample records={} columns={}",
      grid.rows.len(),
      grid.cols()
    );
    Ok(grid)
  }

  pub fn reload(&mut self, path: &Path) -> Result<(), String> {
    let mut next = Self::open(path, self.sep)?;
    next.ensure(self.selected.0 + 1);
    if let Some(e) = next.error.take() {
      return Err(e);
    }
    next.selected = (
      self.selected.0.min(next.rows.len().saturating_sub(1)),
      self.selected.1.min(next.cols().saturating_sub(1)),
    );
    next.header = self.header;
    if let Some((c, d)) = self.sort
      && c < next.cols()
    {
      next.order(Some((c, d)));
      if let Some(e) = next.error.take() {
        return Err(e);
      }
      next.selected.0 = self.selected.0.min(next.rows.len().saturating_sub(1));
    }
    next.pin = self.pin;
    next.x = self.x;
    next.y = self.y;
    *self = next;
    Ok(())
  }

  fn ensure(&mut self, count: usize) {
    while self.rows.len() < count {
      let Some(reader) = &mut self.reader else {
        break;
      };
      match reader.read() {
        Ok(Some(row)) => {
          while self.cols() < row.len() {
            self.edges.push(self.edges[self.cols()] + 152.)
          }
          self.rows.push(row)
        }
        end => {
          self.reader = None;
          if let Err(e) = end {
            self.error = Some(e)
          }
        }
      }
    }
  }

  fn cols(&self) -> usize {
    self.edges.len() - 1
  }
  fn clamp(&mut self) {
    self.ensure(((self.y + self.h) / ROW) as usize + 2);
    self.y = self
      .y
      .clamp(0., (self.rows.len() as f32 * ROW - self.h).max(0.));
    self.x = self.x.clamp(0., (self.edges[self.cols()] - self.w).max(0.));
  }
  pub fn value(&self) -> &str {
    self
      .rows
      .get(self.selected.0)
      .map(|r| r.get(self.selected.1))
      .unwrap_or("")
  }
  fn pinned(&self) -> f32 {
    if self.pin && self.cols() > 1 && self.edges[1] <= self.w * 0.4 {
      self.edges[1]
    } else {
      0.
    }
  }
  fn header_height(&self) -> f32 {
    if self.header && self.h >= ROW * 2. {
      ROW
    } else {
      0.
    }
  }
  fn reveal(&mut self) {
    let (r, c) = self.selected;
    let top = r as f32 * ROW;
    if r != 0 || self.header_height() == 0. {
      self.y = self
        .y
        .max(top + ROW - self.h)
        .min(top - self.header_height());
    }
    if c < self.cols() && (c != 0 || self.pinned() == 0.) {
      self.x = self
        .x
        .max(self.edges[c + 1] - self.w)
        .min(self.edges[c] - self.pinned());
    }
    self.clamp();
  }

  // Wheel scrolling leaves the selection alone. When keyboard navigation
  // resumes from an offscreen cell, start inside the current viewport.
  fn resume_navigation(&mut self) {
    let (r, c) = self.selected;
    let top = self.header_height();
    let pin = self.pinned();
    if (r > 0 || top == 0.)
      && ((r + 1) as f32 * ROW <= self.y + top || r as f32 * ROW >= self.y + self.h)
    {
      self.selected.0 =
        (((self.y + top) / ROW).ceil() as usize).min(self.rows.len().saturating_sub(1));
    }
    if c < self.cols()
      && (c > 0 || pin == 0.)
      && (self.edges[c + 1] <= self.x + pin || self.edges[c] >= self.x + self.w)
    {
      self.selected.1 = self
        .edges
        .partition_point(|&e| e < self.x + pin)
        .min(self.cols() - 1);
    }
  }

  pub fn click(&mut self, x: f32, y: f32) {
    if self.detail.take().is_some() {
      return;
    }
    let (x, y) = (x / self.scale, y / self.scale);
    if y >= self.h {
      return;
    }
    let r = if y < self.header_height() {
      0
    } else {
      ((y + self.y) / ROW) as usize
    };
    let c = self
      .edges
      .partition_point(|&e| e <= x + self.x)
      .saturating_sub(1);
    let c = if x < self.pinned() { 0 } else { c };
    if r < self.rows.len() && c < self.cols() {
      self.selected = (r, c);
    }
  }
  pub fn wheel(&mut self, dx: f32, dy: f32) {
    if let Some(y) = &mut self.detail {
      *y = (*y + dy / self.scale).max(0.);
      return;
    }
    if dx != 0. {
      self.show_bar()
    }
    self.x += dx / self.scale;
    self.y = (self.y + dy / self.scale).max(0.);
    self.clamp();
  }
  // Restore source order before every stable sort, including when
  // switching columns. No secondary index is required while reading.
  fn order(&mut self, sort: Option<(usize, Direction)>) {
    if self.sort.is_some() {
      self.rows.sort_unstable_by_key(|r| r.number);
    }
    self.sort = sort;
    if let Some((column, direction)) = sort {
      self.ensure(usize::MAX);
      let start = usize::from(self.header).min(self.rows.len());
      let rows = &mut self.rows[start..];
      let number = |r: &Row| r.get(column).parse::<f64>().ok().filter(|v| v.is_finite());
      let numeric = rows.iter().all(|r| number(r).is_some());
      rows.sort_by(|a, b| {
        let cmp = if numeric {
          number(a).unwrap().partial_cmp(&number(b).unwrap()).unwrap()
        } else {
          a.get(column).cmp(b.get(column))
        };
        if direction == Direction::Descending {
          cmp.reverse()
        } else {
          cmp
        }
      });
    }
    self.cache.clear();
    self.selected.0 = 0;
    self.y = 0.;
  }

  pub fn key(&mut self, key: Key<&str>) -> bool {
    use Key::{Character as Char, Named};
    use NamedKey::*;
    if let Some(y) = &mut self.detail {
      match key {
        Named(Escape | Enter) | Char("q") => self.detail = None,
        Char("j") | Named(ArrowDown) => *y += ROW,
        Char("k") | Named(ArrowUp) => *y = (*y - ROW).max(0.),
        Named(PageDown | Space) => *y += self.h,
        Named(PageUp) => *y = (*y - self.h).max(0.),
        _ => {}
      }
      return true;
    }
    match key {
      Char("s") if !self.rows.is_empty() => {
        let col = self.selected.1;
        let next = match self.sort {
          Some((c, Direction::Ascending)) if c == col => Some((col, Direction::Descending)),
          Some((c, Direction::Descending)) if c == col => None,
          _ => Some((col, Direction::Ascending)),
        };
        self.order(next);
        return true;
      }
      Char("n") => {
        if self.sort.is_some() {
          self.order(None)
        }
        self.header = !self.header;
        return true;
      }
      Char("p") => {
        self.pin = !self.pin;
        return true;
      }
      _ => {}
    }
    if matches!(
      key,
      Char("h" | "j" | "k" | "l" | "H" | "L" | "^" | "$" | "u" | "d" | "b" | "g" | "G")
        | Named(
          ArrowLeft | ArrowRight | ArrowUp | ArrowDown | PageUp | PageDown | Home | End | Space
        )
    ) {
      self.resume_navigation();
    }
    let last = self.cols().saturating_sub(1);
    let col = self.selected.1;
    let next = match key {
      Char("h") | Named(ArrowLeft) => Some(col.saturating_sub(1)),
      Char("l") | Named(ArrowRight) => Some((col + 1).min(last)),
      Char("^") => Some(0),
      Char("$") => Some(last),
      Char("H" | "L") => {
        let right = key == Char("L");
        let distance = self.w * 0.5 * if right { 1. } else { -1. };
        self.x += distance;
        let target = self.edges[col] + distance;
        let idx = self
          .edges
          .partition_point(|&e| e <= target)
          .saturating_sub(1);
        Some(if right {
          idx.max(col + 1).min(last)
        } else {
          idx.min(col.saturating_sub(1))
        })
      }
      _ => None,
    };
    if let Some(c) = next {
      self.show_bar();
      if c == 0 {
        self.x = 0.;
      }
      self.selected.1 = c;
      self.reveal();
      return true;
    }
    let page = (self.h / ROW).floor().max(1.) as usize;
    let step = match key {
      Char("j") | Named(ArrowDown) => 1,
      Char("k") | Named(ArrowUp) => -1,
      Char("d") => (page / 2).max(1) as isize,
      Char("u") => -((page / 2).max(1) as isize),
      Named(PageDown | Space) => page as isize,
      Char("b") | Named(PageUp) => -(page as isize),
      Char("g") | Named(Home) => isize::MIN,
      Char("G") | Named(End) => isize::MAX,
      Named(Enter) => {
        self.detail = Some(0.);
        return true;
      }
      _ => return false,
    };
    let target = self.selected.0.saturating_add_signed(step);
    self.ensure(target.saturating_add(1));
    if target == 0 {
      self.y = 0.;
    }
    self.selected.0 = target.min(self.rows.len().saturating_sub(1));
    self.reveal();
    true
  }
  pub fn deadline(&self) -> Option<Instant> {
    self.bar_until
  }
  fn show_bar(&mut self) {
    self.bar_until = Some(Instant::now() + Duration::from_millis(850));
  }

  fn paint_overflow(&mut self, f: &mut Frame, t: &Theme) {
    let s = self.scale;
    let left = self.pinned();
    let right = self.edges[self.cols()];
    let height = (self.h * s) as i32;
    let fade = (12. * s).ceil() as i32;
    for i in 0..fade {
      let alpha = (215 * (fade - i) / fade) as u8;
      if self.x > 0. {
        f.fill_rect_alpha((left * s) as i32 + i, 0, 1, height, sk_to_argb(t.bg), alpha);
      }
      if self.x + self.w < right {
        f.fill_rect_alpha(
          f.width as i32 - i - 1,
          0,
          1,
          height,
          sk_to_argb(t.bg),
          alpha,
        );
      }
    }
    if self.bar_until.is_some_and(|d| Instant::now() >= d) {
      self.bar_until = None
    }
    if self.bar_until.is_some() && self.w < right {
      let ratio = (self.w - left) / (right - left);
      let h = (3. * s).ceil() as i32;
      f.fill_rect(
        ((left + self.x * ratio) * s) as i32,
        height - h,
        ((self.w - left) * ratio * s).ceil().max(2.) as i32,
        h,
        ct_to_argb(t.link),
      );
    }
  }

  fn cells(&self) -> Vec<(Cell, f32, f32)> {
    // Paint frozen cells last, with an opaque background covering the
    // partially scrolled row/column behind them.
    let top = self.header_height();
    let pin = self.pinned();
    let first = ((self.y + top) / ROW) as usize;
    let left = self
      .edges
      .partition_point(|&e| e <= self.x + pin)
      .saturating_sub(1);
    let last = (((self.y + self.h) / ROW).ceil() as usize).min(self.rows.len());
    let right = self
      .edges
      .partition_point(|&e| e < self.x + self.w)
      .min(self.cols());
    let mut cells = vec![];
    for r in (first..last).chain((top > 0. && last > 0).then_some(0)) {
      let y = if r == 0 && top > 0. {
        0.
      } else {
        r as f32 * ROW - self.y
      };
      for c in (left..right).chain((pin > 0.).then_some(0)) {
        let x = if c == 0 && pin > 0. {
          0.
        } else {
          self.edges[c] - self.x
        };
        cells.push(((r, c), x, y))
      }
    }
    cells
  }
  // Stop at the next match. A common query in a large CSV can match
  // millions of cells, so never build an all-occurrences vector.
  pub fn find(&mut self, query: &str, advance: bool) {
    let needle = query.to_lowercase();
    let wrap = advance && self.found;
    let (mut row, mut skip) = if wrap {
      (self.selected.0, self.selected.1 + 1)
    } else {
      (0, 0)
    };
    let mut wrapped = false;
    self.found = false;
    if needle.is_empty() {
      return;
    }
    loop {
      self.ensure(row + 1);
      if row >= self.rows.len() {
        if wrap && !wrapped {
          row = 0;
          skip = 0;
          wrapped = true;
          continue;
        }
        break;
      }
      let hit = self.rows[row]
        .fields()
        .enumerate()
        .skip(skip)
        .find(|(_, s)| {
          if s.is_ascii() {
            s.as_bytes()
              .windows(needle.len())
              .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
          } else {
            s.to_lowercase().contains(&needle)
          }
        })
        .map(|(c, _)| c);
      if let Some(col) = hit {
        self.found = true;
        self.selected = (row, col);
        self.reveal();
        self.show_bar();
        break;
      }
      row += 1;
      skip = 0;
    }
  }

  pub fn hints(&self) -> Vec<crate::app::HintTarget> {
    use crate::app::{HintAction, HintTarget};
    let mut cells = self.cells();
    cells.sort_unstable_by_key(|v| v.0);
    cells
      .into_iter()
      .filter_map(|((r, c), x, y)| {
        let left = x.max(if c == 0 { 0. } else { self.pinned() });
        let top = y.max(if r == 0 { 0. } else { self.header_height() });
        let right = (x + self.edges[c + 1] - self.edges[c]).min(self.w);
        if right - left < 36. || (y + ROW).min(self.h) - top < 21. || c >= self.rows[r].len() {
          return None;
        }
        Some(HintTarget {
          action: HintAction::CopyCode(self.rows[r].get(c).to_owned()),
          badge_x: (left + 3.) * self.scale,
          badge_y: (top + 4.) * self.scale,
          align_right: false,
        })
      })
      .collect()
  }
  pub fn paint(&mut self, p: &mut Painter, f: &mut Frame, t: &Theme, s: f32, query: Option<&str>) {
    if s != self.scale {
      self.cache.clear();
      self.scale = s
    }
    let size = (f.width as f32 / s, (f.height as f32 / s - ROW).max(0.));
    let resized = self.w > 0. && size != (self.w, self.h);
    (self.w, self.h) = size;
    if resized {
      self.reveal()
    } else {
      self.clamp()
    }
    f.fill_solid(sk_to_argb(t.bg));
    let mut visible = HashMap::new();
    for (cell @ (r, c), x, y) in self.cells() {
      let width = (self.edges[c + 1] - self.edges[c]) * s;
      let (x, y) = (x * s, y * s);
      let (ix, iy, iw, ih) = (
        x.round() as i32,
        y.round() as i32,
        width.ceil() as i32,
        (ROW * s).ceil() as i32,
      );
      let active = cell == self.selected;
      let heading = self.header && r == 0;
      if heading || (self.pinned() > 0. && c == 0) {
        f.fill_rect(ix, iy, iw, ih, sk_to_argb(t.code_bg));
        f.fill_rect_alpha(
          ix,
          iy,
          iw,
          ih,
          ct_to_argb(t.link),
          if heading { 31 } else { 14 },
        );
        if heading {
          f.fill_rect(ix, iy + ih - 1, iw, 1, sk_to_argb(t.border));
        }
      } else if active || r % 2 == 1 {
        f.fill_rect(ix, iy, iw, ih, sk_to_argb(t.code_bg))
      }
      if active {
        f.fill_rect_alpha(ix, iy, iw, ih, ct_to_argb(t.link), 42);
        f.fill_rect(ix, iy + ih - 2, iw, 2, ct_to_argb(t.link));
      }
      f.fill_rect(ix + iw - 1, iy, 1, ih, sk_to_argb(t.rule));
      let buf = self
        .cache
        .remove(&cell)
        .unwrap_or_else(|| label(p, self.rows[r].get(c), width - 22. * s, s));
      draw_buffer(
        f,
        &buf,
        &mut p.fs,
        &mut p.swash,
        x + 11. * s,
        y + 6. * s,
        if active {
          t.link
        } else if heading {
          t.heading
        } else {
          t.fg
        },
      );
      visible.insert(cell, buf);
    }
    self.cache = visible;
    self.paint_overflow(f, t);
    let status = if let Some(q) = query {
      let result = if q.is_empty() {
        "Enter cycles matches".into()
      } else if self.found {
        format!("R{}   C{}", self.selected.0 + 1, self.selected.1 + 1)
      } else {
        "No matches".into()
      };
      format!("/{q}_      {result}")
    } else if let Some(e) = &self.error {
      e.clone()
    } else if self.rows.is_empty() {
      "Empty file".into()
    } else {
      format!(
        "{}R{}   C{}      {}",
        self.sort.map_or_else(String::new, |(col, dir)| format!(
          "C{} {}    ",
          col + 1,
          if dir == Direction::Ascending {
            "ascending"
          } else {
            "descending"
          }
        )),
        self.selected.0 + 1,
        self.selected.1 + 1,
        self.value().chars().take(256).collect::<String>()
      )
    };
    let y = self.h * s;
    f.fill_rect(
      0,
      y as i32,
      f.width as i32,
      f.height as i32,
      sk_to_argb(t.code_bg),
    );
    f.fill_rect(0, y as i32, f.width as i32, 1, sk_to_argb(t.border));
    let buf = label(p, &status, (self.w - 20.) * s, s);
    draw_buffer(
      f,
      &buf,
      &mut p.fs,
      &mut p.swash,
      10. * s,
      y + 6. * s,
      t.muted,
    );
    if let Some(offset) = &mut self.detail {
      let text = self
        .rows
        .get(self.selected.0)
        .map(|r| r.get(self.selected.1))
        .unwrap_or("");
      let buf = crate::layout::make_plain_buffer(
        &mut p.fs,
        text,
        16. * s,
        24. * s,
        ((self.w - 40.) * s).max(1.),
        crate::text::FONT_SANS,
      );
      *offset = offset.min((crate::layout::buffer_height(&buf) / s - self.h + 16.).max(0.));
      f.fill_solid(sk_to_argb(t.bg));
      draw_buffer(
        f,
        &buf,
        &mut p.fs,
        &mut p.swash,
        20. * s,
        (16. - *offset) * s,
        t.fg,
      );
    }
  }
}

fn label(p: &mut Painter, text: &str, width: f32, s: f32) -> Buffer {
  let mut b = Buffer::new(&mut p.fs, Metrics::new(14. * s, 20. * s));
  b.set_size(Some(width.max(1.)), None);
  b.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
  let preview = text
    .chars()
    .take(256)
    .collect::<String>()
    .replace("\r\n", " ")
    .replace(['\r', '\n', '\t'], " ");
  b.set_text(
    &preview,
    &Attrs::new().family(Family::Name(crate::text::FONT_SANS)),
    Shaping::Advanced,
    None,
  );
  b.shape_until_scroll(&mut p.fs, false);
  b
}

#[cfg(test)]
mod tests {
  use super::*;
  use winit::keyboard::Key::Character as Char;

  fn grid(text: &str) -> Grid {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.csv");
    std::fs::write(&path, text).unwrap();
    let mut grid = Grid::open(&path, b',').unwrap();
    grid.w = 280.;
    grid.h = ROW * 5.;
    grid
  }

  #[test]
  fn sample_is_bounded_and_late_fields_remain_searchable() {
    let mut g = grid(&format!(
      "id,x\n{}0099,a,b,c,d,Åland\n",
      "0012,xyz\n".repeat(200)
    ));
    assert_eq!(g.rows.len(), SAMPLE);
    let edges = g.edges.clone();
    g.find("åland", false);
    assert_eq!(g.selected, (201, 5));
    assert_eq!(g.value(), "Åland");
    assert_eq!(&g.edges[..edges.len()], &edges);
    assert!(g.x > 0. && g.y > 0.);
    assert!(g.cells().iter().any(|(cell, _, _)| *cell == g.selected));
    g.find("åland", true);
    assert_eq!(g.selected, (201, 5));
    g.find("0012", false);
    g.find("0012", true);
    assert_eq!(g.selected, (2, 0));
    g.find("absent", false);
    assert!(!g.found);
  }

  #[test]
  fn pinned_hit_testing_and_hints_follow_wheel_at_zoom() {
    let mut g = grid(&format!(
      "id,a,b,c,d,e\n{}",
      "0012,a,b,c,\"x\ny\",e\n".repeat(40)
    ));
    g.scale = 2.;
    g.key(Char("p"));
    g.wheel(368., ROW * 12.);
    assert_eq!(g.pinned(), 92.);
    for ((r, c), x, y) in g.cells() {
      if x + 40. >= g.w {
        continue;
      }
      g.click((x + 40.) * g.scale, (y + 8.) * g.scale);
      assert_eq!(g.selected, (r, c));
    }
    assert!(
      g.hints()
        .iter()
        .any(|hint| matches!(&hint.action,crate::app::HintAction::CopyCode(v) if v=="x\ny"))
    );
    g.key(Char("g"));
    assert_eq!(g.y, 0.);
    g.key(Char("$"));
    assert!(g.x > 0.);
    g.key(Char("^"));
    assert_eq!(g.x, 0.);
    g.w = 180.;
    assert_eq!(g.pinned(), 0.);
    g.key(Char("n"));
    assert_eq!(g.header_height(), 0.);
  }

  #[test]
  fn stable_sort_cycle_leaves_source_order_recoverable() {
    let mut g = grid("Qty,Name\n10,A\n2,C\n2,B\n");
    let ids = |g: &Grid| g.rows.iter().map(|r| r.number).collect::<Vec<_>>();
    g.key(Char("s"));
    assert_eq!(ids(&g), [1, 3, 4, 2]);
    g.key(Char("s"));
    assert_eq!(ids(&g), [1, 2, 3, 4]);
    g.key(Char("s"));
    assert!(g.sort.is_none());
    g.key(Char("n"));
    g.key(Char("s"));
    assert_eq!(ids(&g), [2, 3, 4, 1]);
    g.key(Char("n"));
    assert_eq!(ids(&g), [1, 2, 3, 4]);
  }

  #[test]
  fn failed_reload_preserves_view_and_late_errors_are_numbered() {
    let mut g = grid("a,b\n1,2");
    g.key(Char("j"));
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "a,b\n\"unfinished").unwrap();
    assert!(g.reload(file.path()).is_err());
    assert_eq!(g.value(), "1");
    std::fs::write(file.path(), "a,b\n3,4").unwrap();
    g.reload(file.path()).unwrap();
    assert_eq!(g.value(), "3");
    let mut g = grid(&format!("{}\"unfinished", "a,b\n".repeat(SAMPLE)));
    g.key(Char("G"));
    assert!(g.error.unwrap().starts_with("record 65:"));
  }

  #[test]
  fn empty_grid_handles_all_navigation() {
    let mut g = grid("");
    for key in ["p", "n", "G", "$", "L", "h", "j", "s"] {
      g.key(Char(key));
    }
    g.find("x", false);
    assert!(g.cells().is_empty());
    assert_eq!(g.value(), "");
  }
}
