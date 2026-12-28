//! The overlay that deskmage draws itself, on the platforms whose overlay
//! is a plain transparent window (Linux, Windows): what is on it, where,
//! and its pixels. macOS draws the same scene with Core Animation, and
//! the layout here follows it: the mode pill, the agent's cursor,
//! guide-mode highlights, and the review card with its spotlight.
//!
//! The scene is in global points. A surface maps them to its pixels by
//! its origin and scale, and renders by region, so a cursor step repaints
//! a few hundred pixels, not the screen.
//!
//! The review card decides nothing by itself: a click counts only on one
//! of its two buttons, only [`DWELL`] after it appeared (a click already
//! in flight is not a decision), and the backend passes only physical
//! clicks. Its frame is a guard rect: synthetic input never clicks it.
//!
//! A paused or stopped pill lets the agent go on, on the same terms: a
//! physical click, after the dwell, on a rectangle synthetic input never
//! clicks. (On macOS too, where the menu bar offers it as well.)
//!
//! What is drawn follows what is so: a pill grows to its new width and its
//! words roll, a card fades in. The rectangles that take or refuse clicks
//! are where things end up, from the first moment, and what is on its way
//! out takes none. At rest nothing moves, and nobody needs to look.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use ab_glyph::{
    Font as _, FontVec, GlyphId, OutlineCurve, OutlinedGlyph, PxScale, ScaleFont, VariableFont,
};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Stroke, Transform};

use crate::geometry::{IRect, Point, Rect};
use crate::platform::{OverlayCommand, PillMode, ReviewCard, ReviewDecision};

mod motion;
mod writing;

use motion::Spring;
pub use motion::{Dirty, Motion};
use writing::{east_asian, in_a_word, on_the_line, region, unseen};

/// A rendered region: premultiplied RGBA.
pub use tiny_skia::Pixmap;

/// The review card's width (points). It is as high as its text needs.
pub const CARD: f64 = 380.0;
/// A click on the card counts only this long after it appeared.
pub const DWELL: Duration = Duration::from_millis(350);
/// The pill's distance from the top of the primary screen, below the
/// panels desktops put there.
pub const PILL_TOP: f64 = 44.0;

/// A colour, alpha not premultiplied.
type Rgba = [u8; 4];

const ACCENT: Rgba = [64, 140, 255, 255];
const DANGER: Rgba = [255, 107, 51, 255];
const WHITE: Rgba = [255, 255, 255, 255];

/// What the card keeps free around its text and buttons, and the height of
/// a line of its title and of its detail.
const EDGE: f64 = 18.0;
const LINE: (f64, f64) = (19.0, 16.0);

/// How far the soft shadow of the pill and the card reaches.
const SHADOW: f64 = 18.0;

fn alpha(c: Rgba, a: u8) -> Rgba {
    [c[0], c[1], c[2], a]
}

/// `c` with `share` of its opacity.
fn faded(c: Rgba, share: f64) -> Rgba {
    alpha(c, (f64::from(c[3]) * share.clamp(0.0, 1.0)).round() as u8)
}

/// `share` of the way from `a` to `b`.
fn mixed(a: Rgba, b: Rgba, share: f64) -> Rgba {
    std::array::from_fn(|i| {
        (f64::from(a[i]) + (f64::from(b[i]) - f64::from(a[i])) * share).round() as u8
    })
}

/// The pill's dot, by mode (the system colours macOS uses).
pub fn mode_color(mode: PillMode) -> [u8; 4] {
    match mode {
        PillMode::Listening => [10, 132, 255, 255],
        PillMode::Thinking => [191, 90, 242, 255],
        PillMode::Guide => [64, 200, 224, 255],
        PillMode::Act => [48, 209, 88, 255],
        PillMode::Review => DANGER,
        PillMode::Paused => [255, 214, 10, 255],
        PillMode::Stopped => [255, 69, 58, 255],
        PillMode::Idle => [142, 142, 147, 255],
    }
}

fn mode_name(mode: PillMode) -> &'static str {
    match mode {
        PillMode::Idle => "Idle",
        PillMode::Listening => "Listening",
        PillMode::Thinking => "Thinking",
        PillMode::Guide => "Guide",
        PillMode::Act => "Act",
        PillMode::Review => "Review",
        PillMode::Paused => "Paused",
        PillMode::Stopped => "Stopped",
    }
}

/// Text widths, for layout.
pub trait Measure {
    /// The width of `text` at `size` (points).
    fn width(&self, text: &str, size: f64, bold: bool) -> f64;
}

/// The desktop's own font, regular and (where there is one) bold, and behind
/// it the fonts that have the letters it lacks. None is bundled: the overlay
/// uses what the desktop has.
pub struct Font {
    regular: FontVec,
    bold: Option<FontVec>,
    spares: Vec<Spare>,
}

/// Font files looked for, best first: regular and bold. The ones desktops
/// draw themselves with come first (Ubuntu's, GNOME's, KDE's, Windows'). A
/// file that holds all weights is named twice.
const FONTS: [(&str, Option<&str>); 15] = [
    (
        "UbuntuSans[wdth,wght].ttf",
        Some("UbuntuSans[wdth,wght].ttf"),
    ),
    ("Ubuntu-R.ttf", Some("Ubuntu-B.ttf")),
    ("AdwaitaSans-Regular.ttf", Some("AdwaitaSans-Regular.ttf")),
    ("Cantarell-VF.otf", Some("Cantarell-VF.otf")),
    ("Cantarell-Regular.otf", Some("Cantarell-Bold.otf")),
    ("NotoSans-Regular.ttf", Some("NotoSans-Bold.ttf")),
    ("NotoSans[wght].ttf", Some("NotoSans[wght].ttf")),
    ("SegUIVar.ttf", Some("SegUIVar.ttf")),
    ("segoeui.ttf", Some("segoeuib.ttf")),
    ("DejaVuSans.ttf", Some("DejaVuSans-Bold.ttf")),
    (
        "LiberationSans-Regular.ttf",
        Some("LiberationSans-Bold.ttf"),
    ),
    ("FreeSans.ttf", Some("FreeSansBold.ttf")),
    ("arial.ttf", Some("arialbd.ttf")),
    ("Arial.ttf", Some("Arial Bold.ttf")),
    ("Helvetica.ttc", None),
];

/// Is `file` of the font that a desktop calls `name`, such as "Noto Sans 10"?
fn called(file: &str, name: &str) -> bool {
    let plain = |s: &str| -> String {
        let letters = s.chars().filter(char::is_ascii_alphabetic);
        letters.map(|c| c.to_ascii_lowercase()).collect()
    };
    let family = file.split(['-', '[', '.']).next().unwrap_or(file);
    plain(name).starts_with(&plain(family))
}

/// Fonts of many alphabets and signs, and of single ones, for a letter that
/// the desktop's own lacks, best first.
const SPARES: [&str; 15] = [
    "DejaVuSans",
    "NotoSans",
    "segoeui",
    "seguisym",
    "NotoSansArabic",
    "NotoSansHebrew",
    "NotoSansDevanagari",
    "Lohit-Devanagari",
    "Nirmala",
    "NotoSansThai",
    "LeelawUI",
    "FreeSans",
    "NotoSansSymbols2",
    "NotoSansSymbols",
    "NotoSansMath",
];

/// The same for Chinese, Japanese and Korean.
const EAST_ASIAN: [&str; 14] = [
    "NotoSansCJK",
    "NotoSansCJK-VF",
    "SourceHanSans",
    "wqy-microhei",
    "DroidSansFallbackFull",
    "wqy-zenhei",
    "NotoSansSC",
    "NotoSansJP",
    "NotoSansKR",
    "NanumGothic",
    "msyh",
    "YuGothM",
    "malgun",
    "msgothic",
];

/// The font that a file has in its normal weight: "NotoSansThai" for
/// "NotoSansThai-Regular.ttf" and for "NotoSansThai[wght].ttf".
fn normal(file: &str) -> &str {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let stem = stem.split('[').next().unwrap_or(stem);
    stem.strip_suffix("-Regular").unwrap_or(stem)
}

/// A font whose file is read when a letter is first missing from the
/// desktop's own: one with all of Chinese has 20 MB.
struct Spare {
    path: PathBuf,
    east_asian: bool,
    face: OnceLock<Option<FontVec>>,
}

impl Spare {
    fn new(path: PathBuf, east_asian: bool) -> Spare {
        Spare {
            path,
            east_asian,
            face: OnceLock::new(),
        }
    }

    fn face(&self) -> Option<&FontVec> {
        let read = |index| {
            let data = std::fs::read(&self.path).ok()?;
            weighing(FontVec::try_from_vec_and_index(data, index).ok()?, REGULAR)
        };
        let locale = || {
            ["LC_ALL", "LC_CTYPE", "LANG"]
                .iter()
                .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
                .unwrap_or_default()
        };
        let ours = || self.east_asian.then(|| region(&locale()));
        self.face
            .get_or_init(|| ours().and_then(read).or_else(|| read(0)))
            .as_ref()
    }
}

/// The weights of a font that has all of them in one file.
const REGULAR: f32 = 400.0;
const BOLD: f32 = 700.0;

/// `face` at a weight: such a file may start at its thinnest. (One with a
/// single weight stays as it is.)
fn weighing(mut face: FontVec, weight: f32) -> Option<FontVec> {
    face.set_variation(b"wght", weight);
    Some(face)
}

/// A letter of a line of text: its glyph, from which face, at which scale,
/// and how far from the start of the line.
struct Letter<'a> {
    face: &'a FontVec,
    id: GlyphId,
    scale: PxScale,
    x: f64,
    /// It is to be bold, and its face is not.
    thicken: bool,
}

impl Letter<'_> {
    /// Its shape, with its origin `at` a point of the picture.
    fn shape(&self, at: ab_glyph::Point) -> Option<OutlinedGlyph> {
        let mut outline = self.face.outline(self.id)?;
        if self.thicken {
            // Drawn twice, a little apart: a stem is wider than that.
            let apart = self.face.units_per_em()? / 24.0;
            let moved = |p: ab_glyph::Point| ab_glyph::point(p.x + apart, p.y);
            let again: Vec<OutlineCurve> = outline
                .curves
                .iter()
                .map(|curve| match *curve {
                    OutlineCurve::Line(a, b) => OutlineCurve::Line(moved(a), moved(b)),
                    OutlineCurve::Quad(a, b, c) => OutlineCurve::Quad(moved(a), moved(b), moved(c)),
                    OutlineCurve::Cubic(a, b, c, d) => {
                        OutlineCurve::Cubic(moved(a), moved(b), moved(c), moved(d))
                    }
                })
                .collect();
            outline.curves.extend(again);
            outline.bounds.max.x += apart;
        }
        let glyph = self.id.with_scale_and_position(self.scale, at);
        let factor = self.face.as_scaled(self.scale).scale_factor();
        Some(OutlinedGlyph::new(glyph, outline, factor))
    }
}

impl Font {
    pub fn from_bytes(regular: Vec<u8>, bold: Option<Vec<u8>>) -> Option<Font> {
        let face = |data, weight| weighing(FontVec::try_from_vec(data).ok()?, weight);
        Some(Font {
            regular: face(regular, REGULAR)?,
            bold: bold.and_then(|b| face(b, BOLD)),
            spares: Vec::new(),
        })
    }

    /// The font directories of Linux, Windows and macOS.
    pub fn system_dirs() -> Vec<PathBuf> {
        let mut dirs = vec![
            PathBuf::from("/usr/share/fonts"),
            PathBuf::from("/usr/local/share/fonts"),
            PathBuf::from("/System/Library/Fonts/Supplemental"),
            PathBuf::from("/System/Library/Fonts"),
            PathBuf::from("/Library/Fonts"),
        ];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join(".local/share/fonts"));
        }
        let windir =
            std::env::var_os("WINDIR").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        dirs.push(windir.join("Fonts"));
        dirs
    }

    /// The font files in `dirs` that the overlay can use, by name (searched
    /// four levels deep).
    fn files(dirs: &[PathBuf]) -> BTreeMap<String, PathBuf> {
        fn wanted(name: &str) -> bool {
            FONTS.iter().any(|(r, b)| *r == name || *b == Some(name))
                || SPARES.contains(&normal(name))
                || EAST_ASIAN.contains(&normal(name))
        }
        fn walk(dir: &Path, depth: u32, found: &mut BTreeMap<String, PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for e in entries.flatten() {
                let path = e.path();
                if path.is_dir() {
                    if depth > 0 {
                        walk(&path, depth - 1, found);
                    }
                } else if let Some(name) = path.file_name().and_then(|n| n.to_str())
                    && wanted(name)
                {
                    found.entry(name.to_string()).or_insert(path);
                }
            }
        }
        let mut found = BTreeMap::new();
        for d in dirs {
            walk(d, 4, &mut found);
        }
        found
    }

    /// Of these files, the font called `name`, else the best: regular and
    /// bold.
    fn best(
        files: &BTreeMap<String, PathBuf>,
        name: Option<&str>,
    ) -> Option<(PathBuf, Option<PathBuf>)> {
        let first = |name: Option<&str>| {
            let these = FONTS
                .iter()
                .filter(|(r, _)| name.is_none_or(|n| called(r, n)));
            these.into_iter().find_map(|(r, b)| {
                let regular = files.get(*r)?.clone();
                Some((regular, b.and_then(|b| files.get(b).cloned())))
            })
        };
        name.and_then(|n| first(Some(n))).or_else(|| first(None))
    }

    /// The font in `dirs` that a desktop calls `name`, else the best known
    /// one: regular and bold.
    pub fn find(dirs: &[PathBuf], name: Option<&str>) -> Option<(PathBuf, Option<PathBuf>)> {
        Self::best(&Self::files(dirs), name)
    }

    /// The desktop's font, if it has one deskmage knows. `name` is what the
    /// desktop calls the font of its windows, if it says.
    pub fn system(name: Option<&str>) -> Option<Font> {
        let files = Self::files(&Self::system_dirs());
        let (regular, bold) = Self::best(&files, name)?;
        let bold = bold.and_then(|b| std::fs::read(b).ok());
        let mut font = Self::from_bytes(std::fs::read(&regular).ok()?, bold)?;
        let spares = |names: &[&str], east_asian| -> Vec<Spare> {
            let of = |name: &str| files.iter().find(|(f, _)| normal(f) == name);
            let paths = names.iter().filter_map(|n| of(n)).map(|(_, p)| p);
            let others = paths.filter(|p| **p != regular).cloned();
            others.map(|p| Spare::new(p, east_asian)).collect()
        };
        font.spares = spares(&SPARES, false);
        font.spares.extend(spares(&EAST_ASIAN, true));
        Some(font)
    }

    fn face(&self, bold: bool) -> &FontVec {
        if bold {
            self.bold.as_ref().unwrap_or(&self.regular)
        } else {
            &self.regular
        }
    }

    /// The face that has all these letters, the desktop's own or else the
    /// first spare one, and whether it has to be thickened to be bold.
    fn with(&self, letters: &[char], bold: bool) -> Option<(&FontVec, bool)> {
        let all = |f: &&FontVec| letters.iter().all(|c| f.glyph_id(*c).0 != 0);
        let own = Some(self.face(bold)).filter(all);
        own.map(|f| (f, bold && self.bold.is_none())).or_else(|| {
            let theirs = letters.iter().any(|c| east_asian(*c));
            let kin = self.spares.iter().filter(|s| s.east_asian == theirs);
            kin.filter_map(Spare::face).find(all).map(|f| (f, bold))
        })
    }

    /// Sets `text` in a line, at `size` pixels: hands each letter to `put`,
    /// until that says false. The line's width.
    fn set<'a>(
        &'a self,
        text: &str,
        size: f64,
        bold: bool,
        mut put: impl FnMut(Letter<'a>) -> bool,
    ) -> f64 {
        // A shape that only a font with all of Arabic's has.
        let joins = || self.with(&['\u{fefb}'], bold).is_some();
        let line = on_the_line(text, joins);
        let line: Vec<char> = line.chars().filter(|c| !unseen(*c)).collect();
        let mut x = 0.0;
        let mut last: Option<(&FontVec, PxScale, GlyphId)> = None;
        // A word comes from one font, if one has all its letters. (Segoe UI
        // Variable has two of Hebrew's.) A letter that no font has is the
        // empty box of the desktop's own.
        for word in line.chunk_by(|a, b| in_a_word(*a) && in_a_word(*b)) {
            let whole = self.with(word, bold);
            for c in word {
                let of = whole.or_else(|| self.with(&[*c], bold));
                let (face, thicken) = of.unwrap_or((self.face(bold), false));
                let id = face.glyph_id(*c);
                let same = last.filter(|(f, ..)| std::ptr::eq(*f, face));
                let scale = same.map_or_else(|| em(face, size), |(_, scale, _)| scale);
                let sized = face.as_scaled(scale);
                if let Some((_, _, before)) = same {
                    x += f64::from(sized.kern(before, id));
                }
                if !put(Letter {
                    face,
                    id,
                    scale,
                    x,
                    thicken,
                }) {
                    return x;
                }
                x += f64::from(sized.h_advance(id));
                last = Some((face, scale, id));
            }
        }
        x
    }
}

/// The scale that makes `face`'s em `size` high, which is what a font size
/// means. `PxScale` itself is the height of a whole line.
fn em(face: &FontVec, size: f64) -> PxScale {
    let line = face
        .units_per_em()
        .map_or(1.0, |em| face.height_unscaled() / em);
    PxScale::from(size as f32 * line)
}

impl Measure for Font {
    fn width(&self, text: &str, size: f64, bold: bool) -> f64 {
        self.set(text, size, bold, |_| true)
    }
}

/// `text`, shortened with an ellipsis to fit `max` points.
pub fn fit(m: &dyn Measure, text: &str, size: f64, bold: bool, max: f64) -> String {
    if m.width(text, size, bold) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut n = chars.len();
    while n > 0 {
        n -= 1;
        let s: String = chars[..n].iter().collect::<String>().trim_end().to_string() + "…";
        if m.width(&s, size, bold) <= max {
            return s;
        }
    }
    "…".to_string()
}

/// `text` in lines of at most `max` points, at most `lines` of them; the
/// last ends with an ellipsis if text is left over.
pub fn wrap(
    m: &dyn Measure,
    text: &str,
    size: f64,
    bold: bool,
    max: f64,
    lines: usize,
) -> Vec<String> {
    let width = |s: &str| m.width(s, size, bold);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut overflow = false;
    'words: for word in text.split_whitespace() {
        let tried = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if width(&tried) <= max {
            line = tried;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        // A word wider than a line is broken where it must be.
        let mut rest: Vec<char> = word.chars().collect();
        loop {
            if out.len() >= lines {
                overflow = true;
                break 'words;
            }
            let all: String = rest.iter().collect();
            if width(&all) <= max {
                line = all;
                break;
            }
            let mut n = rest.len();
            while n > 1 && width(&rest[..n].iter().collect::<String>()) > max {
                n -= 1;
            }
            out.push(rest[..n].iter().collect());
            rest.drain(..n);
        }
    }
    if !line.is_empty() {
        if out.len() < lines {
            out.push(line);
        } else {
            overflow = true;
        }
    }
    if overflow && let Some(last) = out.last_mut() {
        *last = fit(m, &format!("{last} …"), size, bold, max);
    }
    out
}

/// The agent's cursor: a critically damped spring toward its target.
#[derive(Clone, Copy, Debug)]
struct Cursor {
    pos: Point,
    vel: (f64, f64),
    target: Point,
    moving: bool,
    look: Spring,
}

/// The pill as it is drawn, on its way to what the scene's pill says.
#[derive(Clone, Debug)]
struct PillLook {
    label: (PillMode, String),
    /// What it said before, rolling out as `roll` goes from 0 to 1.
    before: Option<(PillMode, String)>,
    roll: Spring,
    width: Spring,
    look: Spring,
}

/// The arrow, tip at the origin, y down (as on macOS).
const ARROW: [(f64, f64); 7] = [
    (0.0, 0.0),
    (0.0, 18.0),
    (4.6, 13.8),
    (7.8, 20.6),
    (10.6, 19.4),
    (7.4, 12.8),
    (13.2, 12.8),
];

fn cursor_bounds(p: Point) -> Rect {
    Rect::new(p.x - 4.0, p.y - 4.0, 22.0, 30.0)
}

#[derive(Clone, Debug)]
struct Highlight {
    rect: Rect,
    label: Option<String>,
    look: Spring,
}

/// A highlight's parts: the ring, the label's bubble and its arrow.
#[derive(Clone, Debug, PartialEq)]
pub struct HighlightLayout {
    pub ring: Rect,
    pub bubble: Option<(Rect, String, Point, Point)>,
}

impl HighlightLayout {
    fn bounds(&self) -> Rect {
        let mut b = self.ring.outset(3.0);
        if let Some((r, _, from, to)) = &self.bubble {
            b = b.union(&r.outset(2.0));
            let (x0, x1) = (from.x.min(to.x), from.x.max(to.x));
            let (y0, y1) = (from.y.min(to.y), from.y.max(to.y));
            b = b.union(&Rect::new(x0, y0, x1 - x0, y1 - y0).outset(8.0));
        }
        b
    }

    /// The ring closes in on its target as it comes.
    fn coming(&self, look: &Spring) -> HighlightLayout {
        HighlightLayout {
            ring: self.ring.outset(10.0 * (1.0 - look.share())),
            bubble: self.bubble.clone(),
        }
    }
}

/// A review card on screen.
#[derive(Clone, Debug)]
pub struct Card {
    pub card: ReviewCard,
    pub frame: Rect,
    pub cancel: Rect,
    pub proceed: Rect,
    /// The screen it is on, which its spotlight dims.
    pub screen: Rect,
    /// Its text, by line.
    title: Vec<String>,
    detail: Vec<String>,
    shown: Instant,
    look: Spring,
    /// How much of its dwell has passed, from 0 to 1, as its buttons show it.
    armed: f64,
}

impl Card {
    /// All it changes on screen, its spotlight too.
    fn bounds(&self) -> Rect {
        if self.card.target.is_some() {
            self.screen.union(&self.moves())
        } else {
            self.moves()
        }
    }

    /// The part that moves. (The spotlight does not: fading it would
    /// repaint the whole screen, frame by frame.)
    fn moves(&self) -> Rect {
        self.frame.outset(SHADOW)
    }
}

/// Where a card `h` high goes: by its target (below it if there is room,
/// else above), or high in the middle of the primary screen.
pub fn place_card(screens: &[Rect], target: Option<Rect>, h: f64) -> (Rect, Rect) {
    let screen = target
        .and_then(|t| screens.iter().find(|s| s.contains(t.center())))
        .or(screens.first())
        .copied()
        .unwrap_or(Rect::new(0.0, 0.0, 1280.0, 800.0));
    let b = screen.outset(-12.0);
    let w = CARD;
    let (x, y) = match target {
        Some(t) => {
            let below = t.max_y() + 14.0 + h < b.max_y();
            (
                (t.center().x - w / 2.0).max(b.x).min(b.max_x() - w),
                if below {
                    t.max_y() + 14.0
                } else {
                    (t.y - 14.0 - h).max(b.y)
                },
            )
        }
        None => (b.center().x - w / 2.0, b.y + 110.0),
    };
    (Rect::new(x, y, w, h), screen)
}

/// A physical click the overlay acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// On a review card's button.
    Review(ReviewDecision),
    /// On a paused or stopped pill: the user wants the agent back.
    Resume,
}

/// What the overlay shows.
pub struct Scene {
    /// The surface: the global points it covers and its pixels per point.
    surface: Rect,
    scale: f64,
    /// Displays, primary first.
    screens: Vec<Rect>,
    pill: Option<(PillMode, String)>,
    /// Where the pill is, and since when it resumes (paused or stopped).
    pill_at: Option<Rect>,
    resumable_since: Option<Instant>,
    cursor: Option<Cursor>,
    highlights: BTreeMap<u32, Highlight>,
    card: Option<Card>,
    /// How long a card or a resuming pill waits before a click counts.
    dwell: Duration,
    motion: Motion,
    pill_look: Option<PillLook>,
    leaving: Leaving,
}

/// What is gone, and still fading.
#[derive(Default)]
struct Leaving {
    cursor: Option<Cursor>,
    highlights: Vec<(HighlightLayout, Spring)>,
    cards: Vec<Card>,
}

impl Scene {
    pub fn new(surface: Rect, scale: f64, screens: Vec<Rect>) -> Scene {
        Scene {
            surface,
            scale,
            screens: if screens.is_empty() {
                vec![surface]
            } else {
                screens
            },
            pill: None,
            pill_at: None,
            resumable_since: None,
            cursor: None,
            highlights: BTreeMap::new(),
            card: None,
            dwell: DWELL,
            motion: Motion::default(),
            pill_look: None,
            leaving: Leaving::default(),
        }
    }

    /// What may move (everything, by default).
    pub fn set_motion(&mut self, motion: Motion) {
        self.motion = motion;
    }

    /// Change the dwell ([`DWELL`] by default).
    pub fn set_dwell(&mut self, dwell: Duration) {
        self.dwell = dwell;
    }

    pub fn surface(&self) -> Rect {
        self.surface
    }

    /// The whole surface, in its pixels.
    pub fn pixels(&self) -> IRect {
        IRect::new(
            0,
            0,
            (self.surface.w * self.scale).round() as u32,
            (self.surface.h * self.scale).round() as u32,
        )
    }

    /// `r`'s pixels on the surface, rounded outward and clipped to it.
    pub fn to_pixels(&self, r: Rect) -> Option<IRect> {
        let s = self.scale;
        let full = self.pixels();
        let x0 = (((r.x - self.surface.x) * s).floor()).max(0.0);
        let y0 = (((r.y - self.surface.y) * s).floor()).max(0.0);
        let x1 = (((r.max_x() - self.surface.x) * s).ceil()).min(f64::from(full.w));
        let y1 = (((r.max_y() - self.surface.y) * s).ceil()).min(f64::from(full.h));
        (x1 > x0 && y1 > y0)
            .then(|| IRect::new(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// The global points of surface pixel `(x, y)`.
    pub fn to_point(&self, x: f64, y: f64) -> Point {
        Point::new(
            self.surface.x + x / self.scale,
            self.surface.y + y / self.scale,
        )
    }

    pub fn card(&self) -> Option<&Card> {
        self.card.as_ref()
    }

    /// Regions synthetic input must never click: the card, and a pill
    /// that resumes.
    pub fn guard_rects(&self) -> Vec<Rect> {
        let mut out: Vec<Rect> = self.card.iter().map(|c| c.frame).collect();
        if self.resumable_since.is_some() {
            out.extend(self.pill_at);
        }
        out
    }

    /// Does a click on the pill resume the agent (it is paused or stopped)?
    pub fn resumable(&self) -> bool {
        self.resumable_since.is_some()
    }

    /// Where the overlay takes clicks (everywhere else they pass through).
    pub fn input_rects(&self) -> Vec<Rect> {
        self.guard_rects()
    }

    /// Every region something is drawn in.
    pub fn drawn(&self, m: &dyn Measure) -> Vec<Rect> {
        let mut out = Vec::new();
        out.extend(self.pill_bounds());
        let cursors = self.cursor.iter().chain(&self.leaving.cursor);
        out.extend(cursors.map(|c| cursor_bounds(c.pos)));
        for h in self.highlights.values() {
            out.push(self.layout_of(h, m).coming(&h.look).bounds());
        }
        out.extend(self.leaving.highlights.iter().map(|(l, _)| l.bounds()));
        out.extend(self.card.as_ref().map(Card::bounds));
        out.extend(self.leaving.cards.iter().map(Card::moves));
        out
    }

    /// Where the pill is drawn now, on its way to [`Scene::pill_rect`].
    fn pill_drawn(&self) -> Option<Rect> {
        let l = self.pill_look.as_ref()?;
        let p = self.screens[0];
        let w = l.width.at;
        let y = p.y + PILL_TOP - 10.0 * (1.0 - l.look.share());
        Some(Rect::new(p.center().x - w / 2.0, y, w, 32.0))
    }

    fn pill_bounds(&self) -> Option<Rect> {
        self.pill_drawn().map(|r| r.outset(SHADOW))
    }

    /// Send the drawn pill to what the pill now says.
    fn pill_changed(&mut self, m: &dyn Measure) {
        let Some((mode, text)) = &self.pill else {
            if let Some(l) = &mut self.pill_look {
                l.look.leave();
            }
            return;
        };
        let label = (*mode, self.pill_text(*mode, text, m));
        let width = self.pill_at.map_or(0.0, |r| r.w);
        let Some(l) = &mut self.pill_look else {
            let mut roll = Spring::coming();
            roll.finish();
            self.pill_look = Some(PillLook {
                label,
                before: None,
                roll,
                width: Spring::length((width * 0.7).max(60.0), width),
                look: Spring::coming(),
            });
            return;
        };
        l.look.stay();
        l.width.to = width;
        if l.label == label {
            return;
        }
        // Words added to the ones there (someone is speaking) stay in place.
        let goes_on = l.label.0 == label.0 && label.1.starts_with(l.label.1.trim_end_matches('…'));
        let was = std::mem::replace(&mut l.label, label);
        if goes_on {
            return;
        }
        // What is still more to be seen rolls out: not a label that had
        // barely come.
        if l.before.is_none() || l.roll.at > 0.5 {
            l.before = Some(was);
            l.roll = Spring::coming();
        }
    }

    /// Where only the cursor may move, all else is at its end at once.
    fn jump(&mut self) {
        if self.motion == Motion::Full {
            return;
        }
        if let Some(l) = &mut self.pill_look {
            for s in [&mut l.roll, &mut l.width, &mut l.look] {
                s.finish();
            }
        }
        for h in self.highlights.values_mut() {
            h.look.finish();
        }
        if let Some(c) = &mut self.card {
            c.look.finish();
            c.armed = 1.0;
        }
        self.leaving = Leaving::default();
        if let Some(c) = &mut self.cursor {
            c.look.finish();
            if self.motion == Motion::None {
                (c.pos, c.vel, c.moving) = (c.target, (0.0, 0.0), false);
            }
        }
        self.settle();
    }

    /// Forget what has gone.
    fn settle(&mut self) {
        let gone = |s: &Spring| s.to == 0.0 && !s.moving();
        if self.pill_look.as_ref().is_some_and(|l| gone(&l.look)) {
            self.pill_look = None;
        }
        if let Some(l) = &mut self.pill_look
            && !l.roll.moving()
        {
            l.before = None;
        }
        if self.leaving.cursor.is_some_and(|c| gone(&c.look)) {
            self.leaving.cursor = None;
        }
        self.leaving.highlights.retain(|(_, look)| !gone(look));
        self.leaving.cards.retain(|c| !gone(&c.look));
    }

    pub fn pill_rect(&self, m: &dyn Measure) -> Option<Rect> {
        let (mode, text) = self.pill.as_ref()?;
        let shown = self.pill_text(*mode, text, m);
        let w = (m.width(&shown, 13.0, false).ceil() + 46.0).min(520.0);
        let p = self.screens[0];
        Some(Rect::new(p.center().x - w / 2.0, p.y + PILL_TOP, w, 32.0))
    }

    fn pill_text(&self, mode: PillMode, text: &str, m: &dyn Measure) -> String {
        let shown = if text.is_empty() {
            mode_name(mode)
        } else {
            text
        };
        fit(m, shown, 13.0, false, 520.0 - 46.0)
    }

    fn screen_of(&self, p: Point) -> Rect {
        self.screens
            .iter()
            .find(|s| s.contains(p))
            .copied()
            .unwrap_or(self.screens[0])
    }

    pub fn highlight_layout(&self, id: u32, m: &dyn Measure) -> Option<HighlightLayout> {
        self.highlights.get(&id).map(|h| self.layout_of(h, m))
    }

    fn layout_of(&self, h: &Highlight, m: &dyn Measure) -> HighlightLayout {
        let ring = h.rect.outset(5.0);
        let bubble = h.label.as_ref().filter(|l| !l.is_empty()).map(|label| {
            let screen = self.screen_of(ring.center());
            let label = fit(m, label, 13.0, true, screen.w - 40.0);
            let bw = m.width(&label, 13.0, true).ceil() + 20.0;
            let bh = 26.0;
            let above = ring.y - bh - 18.0 > screen.y + 4.0;
            let by = if above {
                ring.y - bh - 18.0
            } else {
                ring.max_y() + 18.0
            };
            let bx = (ring.center().x - bw / 2.0)
                .max(screen.x + 4.0)
                .min(screen.max_x() - bw - 4.0);
            let r = Rect::new(bx, by, bw, bh);
            let from = Point::new(r.center().x, if above { r.max_y() } else { r.y });
            let to = Point::new(
                ring.center().x,
                if above {
                    ring.y - 2.0
                } else {
                    ring.max_y() + 2.0
                },
            );
            (r, label, from, to)
        });
        HighlightLayout { ring, bubble }
    }

    /// Apply `cmd`; returns the region to repaint.
    pub fn apply(&mut self, cmd: OverlayCommand, now: Instant, m: &dyn Measure) -> Option<Rect> {
        let (pill, cursor) = (
            matches!(cmd, OverlayCommand::Pill { .. }),
            matches!(cmd, OverlayCommand::Cursor { .. }),
        );
        let dirty = self.change(cmd, now, m);
        self.jump();
        // What did not move there, but jumped, is drawn at its end too.
        let there = if pill {
            self.pill_bounds()
        } else {
            let c = self.cursor.filter(|_| cursor);
            c.map(|c| cursor_bounds(c.pos))
        };
        join(dirty, there)
    }

    fn change(&mut self, cmd: OverlayCommand, now: Instant, m: &dyn Measure) -> Option<Rect> {
        match cmd {
            OverlayCommand::Pill { mode, text } => {
                let old = self.pill_bounds();
                let resumes = matches!(mode, PillMode::Paused | PillMode::Stopped);
                self.pill = (!(mode == PillMode::Idle && text.is_empty())).then_some((mode, text));
                let new = self.pill_rect(m);
                self.pill_at = new;
                // The dwell runs from when it became a control, not from
                // each change of its text.
                self.resumable_since = match (resumes, self.resumable_since) {
                    (false, _) => None,
                    (true, Some(t)) => Some(t),
                    (true, None) => Some(now),
                };
                self.pill_changed(m);
                join(old, self.pill_bounds())
            }
            OverlayCommand::Cursor { at, visible } => {
                let old = self.cursor.map(|c| cursor_bounds(c.pos));
                if !visible || !at.is_finite() {
                    if let Some(mut c) = self.cursor.take() {
                        c.look.leave();
                        self.leaving.cursor = Some(c);
                    }
                    return old;
                }
                let c = self.cursor.get_or_insert(Cursor {
                    // First appearance: from a little way off, so the
                    // motion reads.
                    pos: Point::new(at.x - 40.0, at.y - 40.0),
                    vel: (0.0, 0.0),
                    target: at,
                    moving: true,
                    look: Spring::coming(),
                });
                c.target = at;
                c.moving = true;
                join(old, Some(cursor_bounds(c.pos)))
            }
            OverlayCommand::Highlight { id, rect, label } => {
                let same = |h: &Highlight| h.rect == rect && h.label == label;
                if self.highlights.get(&id).is_some_and(same) {
                    return None;
                }
                let old = self.highlights.remove(&id);
                let old = old.map(|h| self.fade_out(h, m));
                let look = Spring::coming();
                self.highlights.insert(id, Highlight { rect, label, look });
                let new = self.highlight_layout(id, m);
                join(old, new.map(|l| l.coming(&look).bounds()))
            }
            OverlayCommand::ClearHighlights => {
                let there = std::mem::take(&mut self.highlights);
                let mut all = None;
                for h in there.into_values() {
                    all = join(all, Some(self.fade_out(h, m)));
                }
                all
            }
            OverlayCommand::Review { card } => {
                let old = self.card.as_ref().map(Card::bounds);
                self.dismiss();
                self.card = card.map(|card| {
                    let title = wrap(m, &card.title, 15.0, true, CARD - 2.0 * EDGE, 2);
                    let detail = wrap(m, &card.detail, 12.0, false, CARD - 2.0 * EDGE, 3);
                    let text = LINE.0 * title.len() as f64 + LINE.1 * detail.len() as f64;
                    let gap = if detail.is_empty() { 0.0 } else { 6.0 };
                    let h = EDGE + text + gap + 18.0 + 34.0 + EDGE;
                    let (frame, screen) = place_card(&self.screens, card.target, h);
                    let button = |right: f64| {
                        let y = frame.max_y() - EDGE - 34.0;
                        Rect::new(frame.max_x() - EDGE - right, y, 104.0, 34.0)
                    };
                    Card {
                        title,
                        detail,
                        cancel: button(2.0 * 104.0 + 10.0),
                        proceed: button(104.0),
                        frame,
                        screen,
                        card,
                        shown: now,
                        look: Spring::coming(),
                        armed: 0.0,
                    }
                });
                join(old, self.card.as_ref().map(Card::bounds))
            }
        }
    }

    /// Let `h` fade as it stands; returns where that is.
    fn fade_out(&mut self, h: Highlight, m: &dyn Measure) -> Rect {
        let l = self.layout_of(&h, m).coming(&h.look);
        let (bounds, mut look) = (l.bounds(), h.look);
        look.leave();
        self.leaving.highlights.push((l, look));
        bounds
    }

    /// Take the card down: from now on it is only something that fades.
    fn dismiss(&mut self) {
        if let Some(mut c) = self.card.take() {
            c.look.leave();
            self.leaving.cards.push(c);
        }
    }

    /// Is anything still on its way?
    pub fn animating(&self) -> bool {
        let pill = self.pill_look.iter();
        self.cursor.is_some_and(|c| c.moving || c.look.moving())
            || pill
                .flat_map(|l| [&l.roll, &l.width, &l.look])
                .any(Spring::moving)
            || self.highlights.values().any(|h| h.look.moving())
            || self
                .card
                .as_ref()
                .is_some_and(|c| c.look.moving() || c.armed < 1.0)
            || self.leaving.cursor.is_some()
            || !self.leaving.highlights.is_empty()
            || !self.leaving.cards.is_empty()
    }

    /// Move everything `dt` along; returns the regions to repaint.
    pub fn advance(&mut self, dt: Duration, m: &dyn Measure) -> Vec<Rect> {
        let mut dirty = Dirty::default();
        // A frame that came late does not make a jump.
        let dt = dt.as_secs_f64().clamp(0.0, 0.1);
        if let Some(r) = self.glide(dt) {
            dirty.add(r);
        }
        if let Some(c) = &mut self.leaving.cursor
            && c.look.step(dt)
        {
            dirty.add(cursor_bounds(c.pos));
        }
        let before = self.pill_bounds();
        if let Some(l) = &mut self.pill_look {
            // Each of them, not up to the first that moves.
            let moved = [&mut l.roll, &mut l.width, &mut l.look].map(|s| s.step(dt));
            if moved.contains(&true)
                && let Some(r) = join(before, self.pill_bounds())
            {
                dirty.add(r);
            }
        }
        // A ring closes in: where it was covers where it is.
        for h in self.highlights.values().filter(|h| h.look.moving()) {
            dirty.add(self.layout_of(h, m).coming(&h.look).bounds());
        }
        for h in self.highlights.values_mut() {
            h.look.step(dt);
        }
        for (l, look) in &mut self.leaving.highlights {
            look.step(dt);
            dirty.add(l.bounds());
        }
        if let Some(c) = &mut self.card {
            let arming = c.armed < 1.0;
            c.armed = (c.armed + dt / self.dwell.as_secs_f64().max(0.001)).min(1.0);
            if c.look.step(dt) || arming {
                dirty.add(c.moves());
            }
        }
        for c in &mut self.leaving.cards {
            c.look.step(dt);
            dirty.add(c.moves());
        }
        self.settle();
        dirty.take()
    }

    /// `dirty` as one region, if something is drawn between its regions that
    /// is in none of them. A compositor may repaint what lies between two
    /// regions, and leave out the overlay there (picom does, under load):
    /// that would be a hole in a card's spotlight.
    pub fn without_gaps(&self, dirty: Vec<Rect>, m: &dyn Measure) -> Vec<Rect> {
        let Some(all) = dirty.iter().copied().reduce(|a, b| a.union(&b)) else {
            return dirty;
        };
        let repainted = |r: &Rect| dirty.iter().any(|d| d.intersection(r) == Some(*r));
        let drawn = self.drawn(m);
        let mut there = drawn.iter().filter_map(|r| r.intersection(&all));
        if there.all(|r| repainted(&r)) {
            dirty
        } else {
            vec![all]
        }
    }

    /// Move the cursor `dt` seconds along.
    fn glide(&mut self, dt: f64) -> Option<Rect> {
        let c = self.cursor.as_mut()?;
        let old = cursor_bounds(c.pos);
        if !c.moving {
            return c.look.step(dt).then_some(old);
        }
        c.look.step(dt);
        let w = 22.0;
        let mut left = dt;
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let ax = -w * w * (c.pos.x - c.target.x) - 2.0 * w * c.vel.0;
            let ay = -w * w * (c.pos.y - c.target.y) - 2.0 * w * c.vel.1;
            c.vel.0 += ax * h;
            c.vel.1 += ay * h;
            c.pos.x += c.vel.0 * h;
            c.pos.y += c.vel.1 * h;
            left -= h;
        }
        if c.pos.distance(c.target) < 0.3 && c.vel.0.hypot(c.vel.1) < 3.0 {
            c.pos = c.target;
            c.vel = (0.0, 0.0);
            c.moving = false;
        }
        Some(old.union(&cursor_bounds(c.pos)))
    }

    pub fn cursor(&self) -> Option<Point> {
        self.cursor.map(|c| c.pos)
    }

    /// Is the card taking decisions yet?
    pub fn armed(&self, now: Instant) -> bool {
        self.card
            .as_ref()
            .is_some_and(|c| now.duration_since(c.shown) >= self.dwell)
    }

    /// A physical click at `at`: a decision if it is on an armed card's
    /// button (the card then goes away, and the region to repaint comes
    /// with it), or a resume if it is on a paused or stopped pill shown
    /// for the dwell.
    pub fn click(&mut self, at: Point, now: Instant) -> Option<(Click, Rect)> {
        if self.card.is_none() {
            let since = self.resumable_since?;
            let on = self.pill_at.is_some_and(|r| r.contains(at));
            return (on && now.duration_since(since) >= self.dwell)
                .then(|| (Click::Resume, self.pill_at.unwrap_or_default()));
        }
        if !self.armed(now) {
            return None;
        }
        let c = self.card.as_ref()?;
        let id = c.card.request_id;
        let d = if c.proceed.contains(at) {
            ReviewDecision::Continue(id)
        } else if c.cancel.contains(at) {
            ReviewDecision::Cancel(id)
        } else {
            return None;
        };
        let dirty = c.bounds();
        self.dismiss();
        self.jump();
        Some((Click::Review(d), dirty))
    }

    /// The pixels of `region` (surface pixels), premultiplied RGBA.
    pub fn render(&self, region: IRect, font: &Font) -> Option<Pixmap> {
        let mut pm = Pixmap::new(region.w, region.h)?;
        let s = self.scale;
        let area = Rect::new(
            self.surface.x + f64::from(region.x) / s,
            self.surface.y + f64::from(region.y) / s,
            f64::from(region.w) / s,
            f64::from(region.h) / s,
        );
        let mut p = Painter {
            pm: &mut pm,
            t: Transform::from_row(
                s as f32,
                0.0,
                0.0,
                s as f32,
                (-(self.surface.x * s) - f64::from(region.x)) as f32,
                (-(self.surface.y * s) - f64::from(region.y)) as f32,
            ),
            origin: (
                self.surface.x * s + f64::from(region.x),
                self.surface.y * s + f64::from(region.y),
            ),
            scale: s,
            font,
            until: f64::INFINITY,
        };
        // Bottom to top: spotlight, highlights, card, pill, cursor.
        if let Some(c) = &self.card
            && let Some(t) = c.card.target
            && c.screen.intersects(&area)
        {
            let hole = t.outset(6.0);
            let mut pb = PathBuilder::new();
            pb.push_rect(rect(c.screen)?);
            rounded(&mut pb, hole, 8.0);
            if let Some(path) = pb.finish() {
                p.fill(&path, [0, 0, 0, 71], FillRule::EvenOdd);
            }
            p.stroke_rounded(hole, 8.0, DANGER, 3.0);
        }
        for (l, look) in &self.leaving.highlights {
            p.highlight(l, look.share(), &area);
        }
        for h in self.highlights.values() {
            let l = self.layout_of(h, font).coming(&h.look);
            p.highlight(&l, h.look.share(), &area);
        }
        for c in self.leaving.cards.iter().chain(&self.card) {
            p.card(c, &area);
        }
        if let Some(l) = &self.pill_look
            && let Some(r) = self.pill_drawn()
            && r.outset(SHADOW).intersects(&area)
        {
            p.pill(l, r);
        }
        for c in self.leaving.cursor.iter().chain(&self.cursor) {
            p.cursor(c, &area);
        }
        Some(pm)
    }
}

fn join(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.union(&b)),
        (a, b) => a.or(b),
    }
}

fn rect(r: Rect) -> Option<tiny_skia::Rect> {
    tiny_skia::Rect::from_xywh(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

/// A rounded rectangle, as a sub-path.
fn rounded(pb: &mut PathBuilder, r: Rect, radius: f64) {
    let rad = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let k = rad * (1.0 - 0.552_284_75);
    let (x0, y0, x1, y1) = (r.x, r.y, r.max_x(), r.max_y());
    let f = |v: f64| v as f32;
    pb.move_to(f(x0 + rad), f(y0));
    pb.line_to(f(x1 - rad), f(y0));
    pb.cubic_to(f(x1 - k), f(y0), f(x1), f(y0 + k), f(x1), f(y0 + rad));
    pb.line_to(f(x1), f(y1 - rad));
    pb.cubic_to(f(x1), f(y1 - k), f(x1 - k), f(y1), f(x1 - rad), f(y1));
    pb.line_to(f(x0 + rad), f(y1));
    pb.cubic_to(f(x0 + k), f(y1), f(x0), f(y1 - k), f(x0), f(y1 - rad));
    pb.line_to(f(x0), f(y0 + rad));
    pb.cubic_to(f(x0), f(y0 + k), f(x0 + k), f(y0), f(x0 + rad), f(y0));
    pb.close();
}

struct Painter<'a> {
    pm: &'a mut Pixmap,
    t: Transform,
    /// The region's top-left, in surface pixels (for text).
    origin: (f64, f64),
    scale: f64,
    font: &'a Font,
    /// Text ends here (global points), softly.
    until: f64,
}

fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], c[3]);
    p.anti_alias = true;
    p
}

impl Painter<'_> {
    fn fill(&mut self, path: &tiny_skia::Path, c: Rgba, rule: FillRule) {
        self.pm.fill_path(path, &paint(c), rule, self.t, None);
    }

    fn stroke(&mut self, path: &tiny_skia::Path, c: Rgba, width: f64) {
        let stroke = Stroke {
            width: width as f32,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        self.pm.stroke_path(path, &paint(c), &stroke, self.t, None);
    }

    fn fill_rounded(&mut self, r: Rect, radius: f64, c: Rgba) {
        let mut pb = PathBuilder::new();
        rounded(&mut pb, r, radius);
        if let Some(path) = pb.finish() {
            self.fill(&path, c, FillRule::Winding);
        }
    }

    fn stroke_rounded(&mut self, r: Rect, radius: f64, c: Rgba, width: f64) {
        let mut pb = PathBuilder::new();
        rounded(&mut pb, r, radius);
        if let Some(path) = pb.finish() {
            self.stroke(&path, c, width);
        }
    }

    /// A soft shadow around `r`, a little below it.
    fn shadow(&mut self, r: Rect, radius: f64, share: f64) {
        // Rings laid over each other, the wider the fainter: darkest at the
        // edge, and no end to be seen.
        for (d, dark) in [
            (1.0, 15),
            (3.0, 11),
            (5.5, 8),
            (8.5, 5),
            (12.0, 3),
            (15.5, 2),
        ] {
            let at = Rect::new(r.x - d, r.y - d + 2.0, r.w + 2.0 * d, r.h + 2.0 * d);
            self.fill_rounded(at, radius + d, faded([0, 0, 0, dark], share));
        }
    }

    fn highlight(&mut self, l: &HighlightLayout, share: f64, area: &Rect) {
        if !l.bounds().intersects(area) {
            return;
        }
        let accent = faded(ACCENT, share);
        self.fill_rounded(l.ring, 8.0, faded(alpha(ACCENT, 26), share));
        self.stroke_rounded(l.ring, 8.0, accent, 3.0);
        let Some((b, label, from, to)) = &l.bubble else {
            return;
        };
        let mut pb = PathBuilder::new();
        pb.move_to(from.x as f32, from.y as f32);
        pb.line_to(to.x as f32, to.y as f32);
        let ang = (to.y - from.y).atan2(to.x - from.x);
        for d in [-0.5f64, 0.5] {
            pb.move_to(to.x as f32, to.y as f32);
            pb.line_to(
                (to.x - 8.0 * (ang + d).cos()) as f32,
                (to.y - 8.0 * (ang + d).sin()) as f32,
            );
        }
        if let Some(path) = pb.finish() {
            self.stroke(&path, accent, 2.5);
        }
        self.fill_rounded(*b, b.h / 2.0, accent);
        self.text_centered(label, *b, 13.0, true, faded(WHITE, share));
    }

    /// The card, a little lower while it comes. Its buttons come up as its
    /// dwell passes: until then they take no click.
    fn card(&mut self, c: &Card, area: &Rect) {
        if !c.moves().intersects(area) {
            return;
        }
        let share = c.look.share();
        let coming = c.look.to > 0.0;
        let down = if coming { 8.0 * (1.0 - share) } else { 0.0 };
        let lower = |r: Rect| Rect::new(r.x, r.y + down, r.w, r.h);
        let f = lower(c.frame);
        let see = |c: Rgba| faded(c, share);
        self.shadow(f, 20.0, share);
        self.fill_rounded(f, 20.0, see([28, 28, 32, 245]));
        self.stroke_rounded(f.outset(-0.5), 19.5, see([255, 255, 255, 40]), 1.0);
        let (x, mut y) = (f.x + EDGE, f.y + EDGE);
        for line in &c.title {
            self.text(line, x, y, 15.0, true, see(WHITE));
            y += LINE.0;
        }
        y += 6.0;
        for line in &c.detail {
            self.text(line, x, y, 12.0, false, see([255, 255, 255, 199]));
            y += LINE.1;
        }
        let up = share * if coming { 0.45 + 0.55 * c.armed } else { 1.0 };
        let (cancel, proceed) = (lower(c.cancel), lower(c.proceed));
        self.fill_rounded(cancel, 17.0, faded([255, 255, 255, 36], up));
        self.text_centered("Cancel", cancel, 13.0, true, faded(WHITE, up));
        self.fill_rounded(proceed, 17.0, faded(DANGER, up));
        self.text_centered("Continue", proceed, 13.0, true, faded(WHITE, up));
    }

    /// The pill at `r`: its old words leave upwards as the new ones come
    /// from below, cut softly where the pill ends for now.
    fn pill(&mut self, l: &PillLook, r: Rect) {
        let share = l.look.share();
        self.shadow(r, 16.0, share);
        self.fill_rounded(r, 16.0, faded([20, 20, 20, 235], share));
        let roll = l.roll.share();
        let new = mode_color(l.label.0);
        let dot = match &l.before {
            Some((mode, _)) => mixed(mode_color(*mode), new, roll),
            None => new,
        };
        let at = ((r.x + 19.0) as f32, (r.y + 16.0) as f32);
        if let Some(circle) = PathBuilder::from_circle(at.0, at.1, 5.0) {
            self.fill(&circle, faded(dot, share), FillRule::Winding);
        }
        let (x, y) = (r.x + 32.0, r.y + 8.0);
        self.until = r.max_x() - 4.0;
        if let Some((_, text)) = &l.before {
            let seen = share * (1.0 - 1.8 * roll).max(0.0);
            self.text(text, x, y - 9.0 * roll, 13.0, false, faded(WHITE, seen));
        }
        let seen = share * ((roll - 0.25) / 0.75).max(0.0);
        let below = 9.0 * (1.0 - roll);
        self.text(&l.label.1, x, y + below, 13.0, false, faded(WHITE, seen));
        self.until = f64::INFINITY;
    }

    fn cursor(&mut self, c: &Cursor, area: &Rect) {
        if !cursor_bounds(c.pos).intersects(area) {
            return;
        }
        let share = c.look.share();
        let arrow = |down: f64| {
            let mut pb = PathBuilder::new();
            for (i, (x, y)) in ARROW.iter().enumerate() {
                let (x, y) = ((c.pos.x + x) as f32, (c.pos.y + y + down) as f32);
                if i == 0 {
                    pb.move_to(x, y)
                } else {
                    pb.line_to(x, y)
                }
            }
            pb.close();
            pb.finish()
        };
        if let Some(shadow) = arrow(1.0) {
            self.fill(&shadow, faded([0, 0, 0, 89], share), FillRule::Winding);
        }
        if let Some(path) = arrow(0.0) {
            self.fill(&path, faded(ACCENT, share), FillRule::Winding);
            self.stroke(&path, faded(WHITE, share), 1.6);
        }
    }

    fn text_centered(&mut self, text: &str, r: Rect, size: f64, bold: bool, c: Rgba) {
        let w = self.font.width(text, size, bold);
        let top = r.y + (r.h - size * 1.2) / 2.0;
        self.text(text, r.center().x - w / 2.0, top, size, bold, c);
    }

    /// `text` with its line box's top-left at `(x, top)` (global points).
    fn text(&mut self, text: &str, x: f64, top: f64, size: f64, bold: bool, c: Rgba) {
        if c[3] == 0 {
            return;
        }
        let s = self.scale;
        let until = (self.until * s - self.origin.0) as f32;
        let soft = (8.0 * s) as f32;
        let font = self.font;
        let own = font.face(bold);
        let own = own.as_scaled(em(own, size * s));
        let line = f64::from(own.ascent() - own.descent());
        // Centre the face's own line in the 1.2em box.
        let baseline =
            (top * s - self.origin.1) + (size * 1.2 * s - line) / 2.0 + f64::from(own.ascent());
        let start = x * s - self.origin.0;
        let (w, h) = (self.pm.width() as i32, self.pm.height() as i32);
        font.set(text, size * s, bold, |l| {
            let at = ab_glyph::point((start + l.x) as f32, baseline as f32);
            if at.x >= until {
                return false;
            }
            let Some(o) = l.shape(at) else {
                return true;
            };
            let b = o.px_bounds();
            let data = self.pm.data_mut();
            o.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px < 0 || py < 0 || px >= w || py >= h {
                    return;
                }
                let inside = ((until - px as f32) / soft).clamp(0.0, 1.0);
                let a = f32::from(c[3]) / 255.0 * cov.clamp(0.0, 1.0) * inside;
                let i = (py as usize * w as usize + px as usize) * 4;
                for k in 0..3 {
                    data[i + k] =
                        (f32::from(c[k]) * a + f32::from(data[i + k]) * (1.0 - a)).round() as u8;
                }
                data[i + 3] = (255.0 * a + f32::from(data[i + 3]) * (1.0 - a)).round() as u8;
            });
            true
        });
    }
}

#[cfg(test)]
mod tests;
