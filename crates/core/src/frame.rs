//! Frame differencing, busy-region suppression and settle detection inputs.
//!
//! Capture backends deliver a low-resolution **luma** stream (on macOS,
//! ScreenCaptureKit scales and converts to `420YpCbCr` on the GPU, so the Y
//! plane *is* this buffer). The pipeline here:
//!
//! 1. diffs each frame against the previous one on a tile grid
//!    ([`FrameDiffer`]), optionally restricted to compositor dirty-rect hints;
//! 2. learns tiles that change continuously while the agent is idle — ad
//!    carousels, video, spinners — and suppresses them ([`BusyRegionTracker`]),
//!    so "wait until the UI settles" terminates on a busy page;
//! 3. emits a [`FrameSummary`] whose `changed` set excludes busy tiles.

use std::sync::Arc;

use crate::geometry::{IRect, Rect, image_pixels_to_rect};

/// A borrowed 8-bit luma frame.
#[derive(Clone, Copy, Debug)]
pub struct LumaView<'a> {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (≥ width).
    pub stride: usize,
    pub data: &'a [u8],
    /// Producer sequence number.
    pub seq: u64,
    /// Global-point region the full frame covers.
    pub region: Rect,
    /// Optional compositor dirty rects (frame pixels). Tiles outside every
    /// hint are assumed unchanged.
    pub hints: Option<&'a [IRect]>,
}

impl LumaView<'_> {
    pub fn is_valid(&self) -> bool {
        // Checked: an overflowing stride × height must not wrap to a small
        // length that the slice seems to cover.
        let end = (self.height as usize)
            .checked_sub(1)
            .and_then(|rows| self.stride.checked_mul(rows))
            .and_then(|start| start.checked_add(self.width as usize));
        self.width > 0
            && self.height > 0
            && self.stride >= self.width as usize
            && end.is_some_and(|end| self.data.len() >= end)
    }
}

/// A fixed-size bitset over a tile grid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileSet {
    cols: u32,
    rows: u32,
    bits: Vec<u64>,
}

impl TileSet {
    pub fn new(cols: u32, rows: u32) -> Self {
        let n = (cols as usize) * (rows as usize);
        Self {
            cols,
            rows,
            bits: vec![0; n.div_ceil(64)],
        }
    }

    pub fn cols(&self) -> u32 {
        self.cols
    }

    pub fn rows(&self) -> u32 {
        self.rows
    }

    pub fn len(&self) -> usize {
        (self.cols as usize) * (self.rows as usize)
    }

    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|w| *w == 0)
    }

    pub fn same_shape(&self, o: &TileSet) -> bool {
        self.cols == o.cols && self.rows == o.rows
    }

    pub fn set(&mut self, i: usize) {
        self.bits[i / 64] |= 1 << (i % 64);
    }

    pub fn clear(&mut self, i: usize) {
        self.bits[i / 64] &= !(1 << (i % 64));
    }

    pub fn get(&self, i: usize) -> bool {
        self.bits[i / 64] >> (i % 64) & 1 == 1
    }

    pub fn set_xy(&mut self, x: u32, y: u32) {
        self.set((y * self.cols + x) as usize);
    }

    pub fn get_xy(&self, x: u32, y: u32) -> bool {
        self.get((y * self.cols + x) as usize)
    }

    pub fn count(&self) -> u32 {
        self.bits.iter().map(|w| w.count_ones()).sum()
    }

    pub fn union_with(&mut self, o: &TileSet) {
        debug_assert!(self.same_shape(o));
        for (a, b) in self.bits.iter_mut().zip(&o.bits) {
            *a |= *b;
        }
    }

    pub fn subtract(&mut self, o: &TileSet) {
        debug_assert!(self.same_shape(o));
        for (a, b) in self.bits.iter_mut().zip(&o.bits) {
            *a &= !*b;
        }
    }

    pub fn iter_ones(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len()).filter(|i| self.get(*i))
    }

    /// Grow the set by one tile in all 8 directions.
    pub fn dilated(&self) -> TileSet {
        let mut out = self.clone();
        for i in self.iter_ones() {
            let (x, y) = ((i as u32) % self.cols, (i as u32) / self.cols);
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    let (nx, ny) = (i64::from(x) + dx, i64::from(y) + dy);
                    if nx >= 0 && ny >= 0 && nx < i64::from(self.cols) && ny < i64::from(self.rows)
                    {
                        out.set_xy(nx as u32, ny as u32);
                    }
                }
            }
        }
        out
    }

    /// Bounding boxes (in tile units) of 8-connected components.
    pub fn components(&self) -> Vec<IRect> {
        let mut seen = TileSet::new(self.cols, self.rows);
        let mut out = Vec::new();
        let mut stack = Vec::new();
        for start in self.iter_ones() {
            if seen.get(start) {
                continue;
            }
            seen.set(start);
            stack.push(start);
            let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
            while let Some(i) = stack.pop() {
                let (x, y) = ((i as u32) % self.cols, (i as u32) / self.cols);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                for dy in -1i64..=1 {
                    for dx in -1i64..=1 {
                        let (nx, ny) = (i64::from(x) + dx, i64::from(y) + dy);
                        if nx < 0
                            || ny < 0
                            || nx >= i64::from(self.cols)
                            || ny >= i64::from(self.rows)
                        {
                            continue;
                        }
                        let j = (ny as u32 * self.cols + nx as u32) as usize;
                        if self.get(j) && !seen.get(j) {
                            seen.set(j);
                            stack.push(j);
                        }
                    }
                }
            }
            out.push(IRect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1));
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameDiffConfig {
    /// Tile edge in frame pixels.
    pub tile: u32,
    /// Per-pixel absolute luma difference treated as noise.
    pub pixel_threshold: u8,
    /// Changed pixels needed to flag a tile.
    pub min_pixels: u32,
}

impl Default for FrameDiffConfig {
    fn default() -> Self {
        Self {
            tile: 16,
            pixel_threshold: 10,
            min_pixels: 2,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiffResult {
    pub changed: TileSet,
    pub changed_pixels: u64,
    /// First frame or geometry change: nothing to compare against.
    pub reset: bool,
}

/// Tile-grid frame differ. Keeps a packed copy of the previous frame.
#[derive(Debug)]
pub struct FrameDiffer {
    cfg: FrameDiffConfig,
    prev: Vec<u8>,
    width: u32,
    height: u32,
    cols: u32,
    rows: u32,
    primed: bool,
    counts: Vec<u32>,
}

impl FrameDiffer {
    pub fn new(cfg: FrameDiffConfig) -> Self {
        assert!(cfg.tile > 0, "tile size must be positive");
        Self {
            cfg,
            prev: Vec::new(),
            width: 0,
            height: 0,
            cols: 0,
            rows: 0,
            primed: false,
            counts: Vec::new(),
        }
    }

    pub fn grid(&self) -> (u32, u32) {
        (self.cols, self.rows)
    }

    /// Whether a first frame has set the grid and the reference image.
    pub fn is_primed(&self) -> bool {
        self.primed
    }

    pub fn config(&self) -> FrameDiffConfig {
        self.cfg
    }

    pub fn diff(&mut self, f: &LumaView<'_>) -> DiffResult {
        assert!(f.is_valid(), "invalid luma view");
        let (w, h, tile) = (f.width, f.height, self.cfg.tile);
        if !self.primed || w != self.width || h != self.height {
            self.width = w;
            self.height = h;
            self.cols = w.div_ceil(tile);
            self.rows = h.div_ceil(tile);
            self.prev.resize((w * h) as usize, 0);
            for y in 0..h as usize {
                self.prev[y * w as usize..(y + 1) * w as usize]
                    .copy_from_slice(&f.data[y * f.stride..y * f.stride + w as usize]);
            }
            self.counts = vec![0; self.cols as usize];
            self.primed = true;
            return DiffResult {
                changed: TileSet::new(self.cols, self.rows),
                changed_pixels: 0,
                reset: true,
            };
        }

        let hint_mask = f.hints.map(|hints| {
            let mut m = TileSet::new(self.cols, self.rows);
            for r in hints {
                let r = r.clip(w, h);
                if r.is_empty() {
                    continue;
                }
                for ty in r.y / tile..=(r.max_y() - 1) / tile {
                    for tx in r.x / tile..=(r.max_x() - 1) / tile {
                        m.set_xy(tx, ty);
                    }
                }
            }
            m
        });

        let thr = self.cfg.pixel_threshold;
        let mut changed = TileSet::new(self.cols, self.rows);
        let mut changed_pixels = 0u64;
        let wu = w as usize;
        for ty in 0..self.rows {
            self.counts.iter_mut().for_each(|c| *c = 0);
            let y_end = ((ty + 1) * tile).min(h);
            for y in ty * tile..y_end {
                let yu = y as usize;
                let cur = &f.data[yu * f.stride..yu * f.stride + wu];
                let prev = &mut self.prev[yu * wu..(yu + 1) * wu];
                for tx in 0..self.cols {
                    if let Some(m) = &hint_mask
                        && !m.get_xy(tx, ty)
                    {
                        continue;
                    }
                    let x0 = (tx * tile) as usize;
                    let x1 = (((tx + 1) * tile).min(w)) as usize;
                    let n: u32 = cur[x0..x1]
                        .iter()
                        .zip(&prev[x0..x1])
                        .map(|(a, b)| u32::from(a.abs_diff(*b) > thr))
                        .sum();
                    self.counts[tx as usize] += n;
                }
                prev.copy_from_slice(cur);
            }
            for tx in 0..self.cols {
                let n = self.counts[tx as usize];
                changed_pixels += u64::from(n);
                if n >= self.cfg.min_pixels {
                    changed.set_xy(tx, ty);
                }
            }
        }
        DiffResult {
            changed,
            changed_pixels,
            reset: false,
        }
    }
}

/// Busy-region learning: fast attack, slow release.
///
/// A tile becomes busy once its own changes (while the agent is idle)
/// push its change-rate average above `on_rate`: with the defaults, two
/// consecutive changed frames do, a single change or a blinking caret does
/// not. It is released only after `hold_frames` frames without any change,
/// so a sweeping animation (marquee, carousel, shimmer) stays suppressed
/// along its whole track between passes instead of leaking at its leading
/// edge.
///
/// Nothing is declared busy during the first `min_frames` frames, but what
/// they show still counts: a tile that qualified during the warm-up is busy
/// once it ends, unless it has been quiet for `hold_frames` since.
///
/// Only tiles seen changing can be learned. A track is fully covered once
/// the animation has crossed all of it during the stream, so a stripe that
/// jumps back to the start of its track can leak once on its first return
/// to tiles that were behind it when the stream began.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BusyConfig {
    /// EMA smoothing factor per frame.
    pub alpha: f32,
    /// Change rate above which a tile becomes busy.
    pub on_rate: f32,
    /// Consecutive unchanged frames after which a busy tile is released.
    pub hold_frames: u32,
    /// Frames observed before anything is declared busy (evidence from
    /// them still counts).
    pub min_frames: u32,
}

impl Default for BusyConfig {
    fn default() -> Self {
        Self {
            alpha: 0.1,
            on_rate: 0.15,
            hold_frames: 45,
            min_frames: 12,
        }
    }
}

/// Learns tiles that change continuously on their own (while the agent is
/// idle) and exposes a dilated suppression mask.
#[derive(Debug)]
pub struct BusyRegionTracker {
    cfg: BusyConfig,
    rate: Vec<f32>,
    /// Frames since each tile last changed.
    quiet: Vec<u32>,
    /// Tiles that qualified and have not been quiet for `hold_frames`
    /// since, warm-up included.
    hot: TileSet,
    /// `hot` once the warm-up is over, empty before.
    busy: TileSet,
    mask: TileSet,
    frames: u32,
}

impl BusyRegionTracker {
    pub fn new(cfg: BusyConfig, cols: u32, rows: u32) -> Self {
        Self {
            cfg,
            rate: vec![0.0; (cols * rows) as usize],
            quiet: vec![0; (cols * rows) as usize],
            hot: TileSet::new(cols, rows),
            busy: TileSet::new(cols, rows),
            mask: TileSet::new(cols, rows),
            frames: 0,
        }
    }

    /// Feed one frame's changed tiles. With `learning == false` (agent
    /// acting) statistics are frozen so our own effects are never learned.
    pub fn observe(&mut self, changed: &TileSet, learning: bool) {
        if !learning {
            return;
        }
        self.frames = self.frames.saturating_add(1);
        let a = self.cfg.alpha;
        let mut dirty = false;
        for i in 0..self.rate.len() {
            let hit = changed.get(i);
            self.rate[i] = (1.0 - a) * self.rate[i] + if hit { a } else { 0.0 };
            self.quiet[i] = if hit {
                0
            } else {
                self.quiet[i].saturating_add(1)
            };
            let was = self.hot.get(i);
            if !was && self.rate[i] > self.cfg.on_rate {
                self.hot.set(i);
                dirty = true;
            } else if was && self.quiet[i] >= self.cfg.hold_frames {
                self.hot.clear(i);
                dirty = true;
            }
        }
        // The warm-up ends on this frame: expose what it learned.
        let warm = self.frames >= self.cfg.min_frames;
        if warm && (dirty || self.frames == self.cfg.min_frames) {
            self.busy = self.hot.clone();
            self.mask = self.busy.dilated();
        }
    }

    pub fn busy(&self) -> &TileSet {
        &self.busy
    }

    /// Busy tiles dilated by one tile (partial-coverage edges included).
    pub fn mask(&self) -> &TileSet {
        &self.mask
    }
}

/// Per-frame result published to the event bus.
#[derive(Clone, Debug)]
pub struct FrameSummary {
    pub seq: u64,
    pub reset: bool,
    pub tiles_total: u32,
    /// Tiles inside the busy suppression mask.
    pub busy_tiles: u32,
    /// Changed tiles excluding the busy mask.
    pub changed: Arc<TileSet>,
    pub changed_tiles: u32,
    /// Changed tiles including busy ones.
    pub raw_changed_tiles: u32,
    /// `changed_tiles` as a percentage of non-busy tiles.
    pub changed_pct: f32,
    /// Dirty regions (non-busy) in global points.
    pub dirty: Vec<Rect>,
}

/// Differ + busy tracker.
#[derive(Debug)]
pub struct FramePipeline {
    diff_cfg: FrameDiffConfig,
    busy_cfg: BusyConfig,
    differ: FrameDiffer,
    busy: Option<BusyRegionTracker>,
    /// Geometry of the last real frame: (width, height, global region).
    last: Option<(u32, u32, Rect)>,
}

impl Default for FramePipeline {
    fn default() -> Self {
        Self::new(FrameDiffConfig::default(), BusyConfig::default())
    }
}

impl FramePipeline {
    pub fn new(diff_cfg: FrameDiffConfig, busy_cfg: BusyConfig) -> Self {
        Self {
            diff_cfg,
            busy_cfg,
            differ: FrameDiffer::new(diff_cfg),
            busy: None,
            last: None,
        }
    }

    pub fn busy_mask(&self) -> Option<&TileSet> {
        self.busy.as_ref().map(BusyRegionTracker::mask)
    }

    /// The suppressed (busy) regions, in global points.
    pub fn busy_rects(&self) -> Vec<Rect> {
        let (Some(mask), Some((w, h, region))) = (self.busy_mask(), self.last) else {
            return Vec::new();
        };
        let tile = self.diff_cfg.tile;
        mask.components()
            .into_iter()
            .map(|t| {
                let px = IRect::new(t.x * tile, t.y * tile, t.w * tile, t.h * tile).clip(w, h);
                image_pixels_to_rect(&px, &region, w, h)
            })
            .collect()
    }

    /// A frame the compositor reports as identical to the previous one
    /// (ScreenCaptureKit's idle frames): a quiet frame with nothing to diff,
    /// which still teaches the busy tracker that nothing moved. `None`
    /// until a real frame has primed the grid.
    pub fn process_unchanged(&mut self, seq: u64, agent_active: bool) -> Option<FrameSummary> {
        if !self.differ.is_primed() {
            return None;
        }
        let (cols, rows) = self.differ.grid();
        let none = TileSet::new(cols, rows);
        let busy = self.busy.as_mut()?;
        busy.observe(&none, !agent_active);
        Some(FrameSummary {
            seq,
            reset: false,
            tiles_total: cols * rows,
            busy_tiles: busy.mask().count(),
            changed: Arc::new(none),
            changed_tiles: 0,
            raw_changed_tiles: 0,
            changed_pct: 0.0,
            dirty: Vec::new(),
        })
    }

    pub fn process(&mut self, f: &LumaView<'_>, agent_active: bool) -> FrameSummary {
        let d = self.differ.diff(f);
        self.last = Some((f.width, f.height, f.region));
        let (cols, rows) = self.differ.grid();
        if d.reset
            || self
                .busy
                .as_ref()
                .is_none_or(|b| !b.mask.same_shape(&d.changed))
        {
            self.busy = Some(BusyRegionTracker::new(self.busy_cfg, cols, rows));
        }
        let busy = self.busy.as_mut().expect("initialized above");
        if !d.reset {
            busy.observe(&d.changed, !agent_active);
        }
        let mut changed = d.changed.clone();
        changed.subtract(busy.mask());
        let tiles_total = cols * rows;
        let busy_tiles = busy.mask().count();
        let changed_tiles = changed.count();
        let nonbusy = tiles_total.saturating_sub(busy_tiles).max(1);
        let tile = self.diff_cfg.tile;
        let dirty = changed
            .components()
            .into_iter()
            .map(|t| {
                let px = IRect::new(t.x * tile, t.y * tile, t.w * tile, t.h * tile)
                    .clip(f.width, f.height);
                image_pixels_to_rect(&px, &f.region, f.width, f.height)
            })
            .collect();
        FrameSummary {
            seq: f.seq,
            reset: d.reset,
            tiles_total,
            busy_tiles,
            changed_tiles,
            raw_changed_tiles: d.changed.count(),
            changed_pct: changed_tiles as f32 * 100.0 / nonbusy as f32,
            changed: Arc::new(changed),
            dirty,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn view(data: &[u8], w: u32, h: u32, seq: u64) -> LumaView<'_> {
        LumaView {
            width: w,
            height: h,
            stride: w as usize,
            data,
            seq,
            region: Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
            hints: None,
        }
    }

    #[test]
    fn a_view_whose_byte_count_overflows_is_invalid() {
        let data = [0u8; 8];
        let mut v = view(&data, 1, 3, 0);
        v.stride = usize::MAX / 2 + 1;
        assert!(!v.is_valid());
        v.stride = usize::MAX;
        v.height = 2;
        assert!(!v.is_valid());
        assert!(view(&data, 4, 2, 0).is_valid());
        assert!(!view(&data, 4, 3, 0).is_valid());
    }

    #[test]
    fn detects_changed_tiles_and_ignores_noise() {
        let (w, h) = (64u32, 48u32);
        let mut a = vec![100u8; (w * h) as usize];
        let mut d = FrameDiffer::new(FrameDiffConfig::default());
        assert!(d.diff(&view(&a, w, h, 0)).reset);
        // Sub-threshold noise everywhere.
        for (i, p) in a.iter_mut().enumerate() {
            *p = 100 + (i % 5) as u8;
        }
        let r = d.diff(&view(&a, w, h, 1));
        assert!(r.changed.is_empty());
        // Real change inside tile (2,1).
        for y in 20..24 {
            for x in 36..40 {
                a[y * w as usize + x] = 250;
            }
        }
        let r = d.diff(&view(&a, w, h, 2));
        assert_eq!(r.changed.iter_ones().collect::<Vec<_>>(), vec![(4 + 2)]);
        assert_eq!(r.changed_pixels, 16);
    }

    #[test]
    fn strided_frames_and_partial_tiles() {
        let (w, h, stride) = (20u32, 10u32, 32usize);
        let mut buf = vec![0u8; stride * h as usize];
        let mut d = FrameDiffer::new(FrameDiffConfig {
            tile: 16,
            pixel_threshold: 10,
            min_pixels: 1,
        });
        fn v(b: &[u8], w: u32, h: u32, stride: usize) -> LumaView<'_> {
            LumaView {
                width: w,
                height: h,
                stride,
                data: b,
                seq: 0,
                region: Rect::new(0.0, 0.0, 20.0, 10.0),
                hints: None,
            }
        }
        d.diff(&v(&buf, w, h, stride));
        // Padding bytes beyond `width` must be ignored.
        buf[25] = 255;
        assert!(d.diff(&v(&buf, w, h, stride)).changed.is_empty());
        buf[9 * stride + 19] = 255; // bottom-right pixel, in the partial tile
        let r = d.diff(&v(&buf, w, h, stride));
        assert!(r.changed.get_xy(1, 0));
    }

    #[test]
    fn busy_banner_is_learned_and_suppressed() {
        let (w, h) = (160u32, 96u32);
        let mut p = FramePipeline::default();
        let mut buf = vec![50u8; (w * h) as usize];
        // Banner occupies x 32..96, y 16..32 and animates every frame.
        let draw_banner = |buf: &mut [u8], t: u32| {
            for y in 16..32u32 {
                for x in 32..96u32 {
                    buf[(y * w + x) as usize] = if (x + t * 3) % 12 < 6 { 220 } else { 30 };
                }
            }
        };
        let mut last = None;
        for t in 0..40 {
            draw_banner(&mut buf, t);
            last = Some(p.process(&view(&buf, w, h, u64::from(t)), false));
        }
        let s = last.unwrap();
        assert!(s.raw_changed_tiles > 0, "banner keeps changing");
        assert_eq!(s.changed_tiles, 0, "but it is suppressed once learned");
        assert!(s.busy_tiles >= 8);
        // In global points (here 1 px = 1 pt), around the banner only
        // (dilated by at most one tile).
        let busy = p.busy_rects();
        assert!(!busy.is_empty());
        let around = Rect::new(32.0 - 16.0, 16.0 - 16.0, 64.0 + 32.0, 16.0 + 32.0);
        for r in &busy {
            assert!(r.x >= around.x && r.max_x() <= around.max_x(), "{r:?}");
            assert!(r.y >= around.y && r.max_y() <= around.max_y(), "{r:?}");
        }
        // A real change elsewhere still registers while the agent acts.
        for y in 70..80u32 {
            for x in 120..140u32 {
                buf[(y * w + x) as usize] = 255;
            }
        }
        draw_banner(&mut buf, 41);
        let s = p.process(&view(&buf, w, h, 41), true);
        assert!(s.changed_tiles >= 2);
        assert!(!s.dirty.is_empty());
        assert!(s.dirty.iter().all(|r| r.x >= 112.0));
    }

    #[test]
    fn unchanged_frames_are_quiet_and_let_busy_regions_decay() {
        let (w, h) = (160u32, 96u32);
        let mut p = FramePipeline::default();
        assert!(
            p.process_unchanged(0, false).is_none(),
            "nothing to compare yet"
        );
        let mut buf = vec![50u8; (w * h) as usize];
        for t in 0..40u32 {
            for y in 16..32u32 {
                for x in 32..96u32 {
                    buf[(y * w + x) as usize] = if (x + t * 3) % 12 < 6 { 220 } else { 30 };
                }
            }
            p.process(&view(&buf, w, h, u64::from(t)), false);
        }
        let busy = p.busy_mask().unwrap().count();
        assert!(busy >= 8);
        let s = p.process_unchanged(40, false).unwrap();
        assert_eq!((s.changed_tiles, s.raw_changed_tiles), (0, 0));
        assert!(!s.reset && s.dirty.is_empty());
        assert_eq!(s.tiles_total, p.differ.grid().0 * p.differ.grid().1);
        // The banner stopped: unchanged frames release it, as real frames
        // without change would.
        for seq in 41..200 {
            p.process_unchanged(seq, false).unwrap();
        }
        assert_eq!(p.busy_mask().unwrap().count(), 0);
        // And the reference image is untouched: the same pixels again are
        // still no change.
        let s = p.process(&view(&buf, w, h, 200), false);
        assert_eq!(s.raw_changed_tiles, 0);
    }

    /// The fixture's banner as seen through a window-cropped stream: a
    /// 59 px stripe sweeping a 256 px banner every 36 frames, then jumping
    /// back to the left edge. Each tile changes only while an edge of the
    /// stripe passes over it.
    fn sweep_frame(t: u32) -> Vec<u8> {
        let (w, h) = (256u32, 96u32);
        let mut buf = vec![40u8; (w * h) as usize];
        let left = (t % 36) as f64 * (256.0 + 59.0) / 36.0 - 59.0;
        for y in 16..34u32 {
            for x in 0..w {
                let xf = f64::from(x);
                if xf >= left && xf < left + 59.0 {
                    buf[(y * w + x) as usize] = 230;
                }
            }
        }
        buf
    }

    /// Whatever phase the stream starts in, the busy region covers the
    /// stripe's whole track within two passes, and from then on nothing
    /// leaks. (Quiet frames alone come sooner, halfway through the first
    /// pass, while tiles behind the stripe have not been seen moving yet.)
    #[test]
    fn a_sweeping_stripe_is_suppressed_along_its_whole_track_from_any_phase() {
        const PERIOD: u32 = 36;
        let (w, h) = (256u32, 96u32);
        for phase in 0..PERIOD {
            let mut p = FramePipeline::default();
            let mut covered_at = None;
            for t in phase..phase + 5 * PERIOD {
                let s = p.process(&view(&sweep_frame(t), w, h, u64::from(t)), false);
                let mask = p.busy_mask().unwrap();
                // The stripe's tile rows (y 16..34) in every column.
                let covers = (0..mask.cols()).all(|c| mask.get_xy(c, 1) && mask.get_xy(c, 2));
                match covered_at {
                    None if covers => covered_at = Some(t - phase),
                    None => {}
                    Some(at) => assert_eq!(
                        s.changed_tiles,
                        0,
                        "phase {phase}: leaked {} frames after the track was covered",
                        t - phase - at
                    ),
                }
            }
            let at = covered_at.unwrap_or_else(|| panic!("phase {phase}: track never covered"));
            assert!(at <= 2 * PERIOD, "phase {phase}: covered after {at} frames");
            // Nothing else is busy: the stripe's rows (tile rows 1-2) plus
            // the one-tile dilation, y 0..64.
            let busy = p.busy_rects();
            assert!(
                busy.iter().all(|r| r.y >= 0.0 && r.max_y() <= 64.0),
                "phase {phase}: {busy:?}"
            );
        }
    }

    /// The stream starts while the stripe's trailing edge is leaving the
    /// first tile column (frames 1-3 of the warm-up). That evidence must
    /// still count once the warm-up ends; it used to decay below `on_rate`
    /// before `min_frames`, so the column leaked when the stripe came back.
    #[test]
    fn an_animation_seen_during_the_warm_up_is_not_forgotten() {
        let (w, h) = (256u32, 96u32);
        let min_frames = BusyConfig::default().min_frames;
        let mut p = FramePipeline::default();
        // Frame 6 primes the differ; frames 7.. are observed.
        for t in 6..=6 + min_frames {
            let s = p.process(&view(&sweep_frame(t), w, h, u64::from(t)), false);
            if t < 6 + min_frames {
                assert_eq!(s.busy_tiles, 0, "nothing is busy during the warm-up");
            }
        }
        let tracker = p.busy.as_ref().unwrap();
        for col in 0..3 {
            assert!(
                tracker.busy().get_xy(col, 1),
                "column {col} was crossed during the warm-up: {:?}",
                p.busy_rects()
            );
        }
    }

    #[test]
    fn a_blinking_caret_and_a_one_off_change_are_not_busy() {
        let (w, h) = (64u32, 64u32);
        let mut p = FramePipeline::default();
        let mut buf = vec![50u8; (w * h) as usize];
        for t in 0..120u32 {
            // Caret at x 20..22, y 20..36: toggles every 15 frames.
            let on = (t / 15) % 2 == 0;
            for y in 20..36u32 {
                for x in 20..22u32 {
                    buf[(y * w + x) as usize] = if on { 0 } else { 50 };
                }
            }
            // A one-off change at frame 60.
            if t == 60 {
                for y in 40..56u32 {
                    for x in 40..56u32 {
                        buf[(y * w + x) as usize] = 255;
                    }
                }
            }
            p.process(&view(&buf, w, h, u64::from(t)), false);
        }
        assert_eq!(p.busy_mask().unwrap().count(), 0, "{:?}", p.busy_rects());
    }

    #[test]
    fn agent_activity_is_not_learned_as_busy() {
        let (w, h) = (64u32, 64u32);
        let mut p = FramePipeline::default();
        let mut buf = vec![0u8; (w * h) as usize];
        for t in 0..60u32 {
            buf[0] = if t % 2 == 0 { 0 } else { 255 };
            buf[1] = buf[0];
            p.process(&view(&buf, w, h, u64::from(t)), true);
        }
        assert_eq!(p.busy_mask().unwrap().count(), 0);
    }

    #[test]
    fn components_merge_touching_tiles() {
        let mut t = TileSet::new(8, 8);
        t.set_xy(1, 1);
        t.set_xy(2, 2); // diagonal neighbour → same component
        t.set_xy(6, 6);
        let mut c = t.components();
        c.sort_by_key(|r| (r.x, r.y));
        assert_eq!(c, vec![IRect::new(1, 1, 2, 2), IRect::new(6, 6, 1, 1)]);
    }

    proptest! {
        /// Restricting the diff to hints that cover every real change gives
        /// the same answer as a full diff.
        #[test]
        fn hinted_diff_matches_full_diff(
            changes in proptest::collection::vec((0u32..96, 0u32..64, 0u8..=255), 0..20),
        ) {
            let (w, h) = (96u32, 64u32);
            let a = vec![128u8; (w * h) as usize];
            let mut b = a.clone();
            let mut hints = Vec::new();
            for (x, y, v) in &changes {
                b[(y * w + x) as usize] = *v;
                hints.push(IRect::new(*x, *y, 1, 1));
            }
            let mut full = FrameDiffer::new(FrameDiffConfig { min_pixels: 1, ..Default::default() });
            let mut hinted = FrameDiffer::new(FrameDiffConfig { min_pixels: 1, ..Default::default() });
            full.diff(&view(&a, w, h, 0));
            hinted.diff(&view(&a, w, h, 0));
            let rf = full.diff(&view(&b, w, h, 1));
            let mut hv = view(&b, w, h, 1);
            hv.hints = Some(&hints);
            let rh = hinted.diff(&hv);
            prop_assert_eq!(rf.changed, rh.changed);
        }
    }
}
