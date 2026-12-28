//! Text layout: shaping into graphemes, line breaking, truncation, alignment,
//! and the mapping between positions and byte offsets.
//!
//! All positions are pixels relative to the top left corner of the layout.
//! Text positions are byte offsets into the text (the runs joined together),
//! always on a grapheme boundary.

use alloc::vec::Vec;
use core::ops::Range;

use crate::fontset::{Family, FontSet, GlyphSource, LineMetrics, Weight, clamp_size};
use crate::unicode::{ZWJ, is_cjk, is_extend, is_invisible};

/// Widths are compared with this much slack, so that text measured with a
/// layout still fits into its own width.
const SLACK: f32 = 0.01;

/// Letter spacing and tab widths are kept to sensible sizes.
const MAX_SPACING: f32 = 1000.0;

/// Appearance of a piece of text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// Sans or mono.
    pub family: Family,
    /// Stroke weight.
    pub weight: Weight,
    /// Size of the em square in pixels.
    pub size: f32,
    /// Colour as 0xAARRGGBB with premultiplied alpha.
    pub color: u32,
    /// Extra pixels between graphemes, may be negative.
    pub letter_spacing: f32,
    /// Draw a line below the text.
    pub underline: bool,
    /// Draw a line through the text.
    pub strikethrough: bool,
}

impl Default for TextStyle {
    fn default() -> TextStyle {
        TextStyle::new(13.0)
    }
}

impl TextStyle {
    /// Regular black Plex Sans at the given size.
    pub fn new(size: f32) -> TextStyle {
        TextStyle {
            family: Family::Sans,
            weight: Weight::REGULAR,
            size,
            color: 0xFF00_0000,
            letter_spacing: 0.0,
            underline: false,
            strikethrough: false,
        }
    }

    /// The same style in the monospaced family.
    pub fn mono(mut self) -> TextStyle {
        self.family = Family::Mono;
        self
    }

    /// The same style with another weight.
    pub fn weight(mut self, weight: Weight) -> TextStyle {
        self.weight = weight;
        self
    }

    /// The same style with another colour.
    pub fn color(mut self, color: u32) -> TextStyle {
        self.color = color;
        self
    }
}

/// A piece of text with one style.
#[derive(Clone, Copy, Debug)]
pub struct Run<'a> {
    /// The text. It may contain newlines and tabs.
    pub text: &'a str,
    /// How it looks.
    pub style: TextStyle,
}

/// What happens to lines wider than the maximum width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wrap {
    /// Lines break only at newlines.
    #[default]
    None,
    /// Break between words, and inside a word that is too long by itself.
    Word,
}

/// How text that does not fit is shortened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ellipsis {
    /// Not at all. The caller clips.
    #[default]
    None,
    /// Keep the beginning.
    End,
    /// Keep the beginning and the end, for paths and file names. Applies to
    /// unwrapped lines. Lines dropped by `max_lines` are always marked at the
    /// end.
    Middle,
}

/// Horizontal placement of lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    /// Against the left edge.
    #[default]
    Left,
    /// Centred in the maximum width, or in the widest line.
    Center,
    /// Against the right edge of the maximum width, or of the widest line.
    Right,
}

/// Settings for one layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutOptions {
    /// Width available, in pixels.
    pub max_width: Option<f32>,
    /// Line wrapping.
    pub wrap: Wrap,
    /// Truncation.
    pub ellipsis: Ellipsis,
    /// Alignment.
    pub align: Align,
    /// Distance between baselines in pixels. The font decides when absent.
    pub line_height: Option<f32>,
    /// Distance between tab stops in pixels. Four digits wide when absent.
    pub tab_width: Option<f32>,
    /// Keep at most this many lines.
    pub max_lines: Option<usize>,
    /// Apply pair kerning.
    pub kerning: bool,
}

impl Default for LayoutOptions {
    fn default() -> LayoutOptions {
        LayoutOptions {
            max_width: None,
            wrap: Wrap::None,
            ellipsis: Ellipsis::None,
            align: Align::Left,
            line_height: None,
            tab_width: None,
            max_lines: None,
            kerning: true,
        }
    }
}

/// A glyph ready to draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedGlyph {
    /// What to draw.
    pub source: GlyphSource,
    /// Origin, not rounded.
    pub x: f32,
    /// Baseline row of this glyph.
    pub y: i32,
    /// Size in pixels.
    pub size: f32,
    /// Colour of its run.
    pub color: u32,
}

/// A filled rectangle: underline or strike through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoration {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Colour of its run.
    pub color: u32,
}

/// One line of a layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// First byte of the text on this line.
    pub start: usize,
    /// One past the last byte, including a newline that ends the line.
    pub end: usize,
    /// Left edge after alignment.
    pub x: f32,
    /// Width without trailing white space.
    pub width: f32,
    /// Top row.
    pub top: i32,
    /// Height in rows.
    pub height: i32,
    /// Baseline row.
    pub baseline: i32,
    stops: Range<usize>,
}

/// A place where the text cursor can stand.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stop {
    index: usize,
    x: f32,
}

/// Where to draw the text cursor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Caret {
    /// Byte offset of the position.
    pub index: usize,
    /// Horizontal position.
    pub x: f32,
    /// Top of the line.
    pub top: i32,
    /// Height of the line.
    pub height: i32,
    /// Number of the line, from 0.
    pub line: usize,
}

/// Result of laying out text. It owns everything it needs, so it can be kept
/// and drawn again until the text, style or width changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    glyphs: Vec<PlacedGlyph>,
    lines: Vec<Line>,
    stops: Vec<Stop>,
    decorations: Vec<Decoration>,
    width: f32,
    height: i32,
    truncated: bool,
}

impl Layout {
    /// Glyphs in text order.
    pub fn glyphs(&self) -> &[PlacedGlyph] {
        &self.glyphs
    }

    /// Lines from top to bottom. There is always at least one.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Underlines and strike through lines.
    pub fn decorations(&self) -> &[Decoration] {
        &self.decorations
    }

    /// Width of the widest line, without alignment.
    pub fn width(&self) -> f32 {
        self.width
    }

    /// Total height of all lines.
    pub fn height(&self) -> i32 {
        self.height
    }

    /// Baseline of the first line.
    pub fn baseline(&self) -> i32 {
        self.lines.first().map_or(0, |l| l.baseline)
    }

    /// Whether text was left out because it did not fit.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// The cursor position for a byte offset. An offset inside a grapheme
    /// gives the start of that grapheme, one inside an ellipsis gives the
    /// ellipsis.
    pub fn caret(&self, index: usize) -> Caret {
        let line = self
            .lines
            .partition_point(|l| l.start <= index)
            .saturating_sub(1);
        self.caret_on(line, index)
    }

    fn caret_on(&self, number: usize, index: usize) -> Caret {
        let Some(line) = self.lines.get(number) else {
            return Caret {
                index: 0,
                x: 0.0,
                top: 0,
                height: 0,
                line: 0,
            };
        };
        let stops = &self.stops[line.stops.clone()];
        let at = stops.partition_point(|s| s.index <= index);
        let stop = stops.get(at.saturating_sub(1)).copied().unwrap_or(Stop {
            index: line.start,
            x: line.x,
        });
        Caret {
            index: stop.index,
            x: stop.x,
            top: line.top,
            height: line.height,
            line: number,
        }
    }

    /// The byte offset of the cursor position nearest to a point.
    pub fn hit_test(&self, x: f32, y: i32) -> usize {
        let number = self
            .lines
            .partition_point(|l| l.top.saturating_add(l.height) <= y)
            .min(self.lines.len().saturating_sub(1));
        let Some(line) = self.lines.get(number) else {
            return 0;
        };
        let stops = &self.stops[line.stops.clone()];
        // Far outside the line all distances would look alike to a float.
        let (low, high) = stops
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), s| {
                (low.min(s.x), high.max(s.x))
            });
        let x = if low <= high { x.clamp(low, high) } else { x };
        let mut best = (f32::INFINITY, line.start);
        for stop in stops {
            let distance = (stop.x - x).abs();
            if distance < best.0 {
                best = (distance, stop.index);
            }
        }
        best.1
    }

    /// Rectangles that highlight the bytes from `start` to `end`, one per line
    /// as `(x, y, width, height)`.
    pub fn selection(&self, range: Range<usize>) -> Vec<(i32, i32, u32, u32)> {
        let mut out = Vec::new();
        for (number, line) in self.lines.iter().enumerate() {
            if range.is_empty() || range.end <= line.start || range.start >= line.end {
                continue;
            }
            let left = self.caret_on(number, range.start.max(line.start)).x;
            let stops = &self.stops[line.stops.clone()];
            let last = stops.last().map_or(line.x, |s| s.x);
            let right = if range.end >= line.end {
                // Show that the line break is part of the selection.
                let newline = stops.last().is_some_and(|s| s.index < line.end);
                last + if newline {
                    line.height as f32 * 0.25
                } else {
                    0.0
                }
            } else {
                self.caret_on(number, range.end).x
            };
            let (left, right) = (round(left), round(right));
            if right > left {
                out.push((
                    left,
                    line.top,
                    right.saturating_sub(left) as u32,
                    line.height.max(0) as u32,
                ));
            }
        }
        out
    }
}

fn round(v: f32) -> i32 {
    libm::floorf(v + 0.5) as i32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    /// Breaking white space.
    Space,
    Tab,
    Newline,
}

/// One grapheme.
#[derive(Clone, Debug)]
struct Cluster {
    start: usize,
    end: usize,
    glyphs: Range<usize>,
    advance: f32,
    /// Added between this cluster and the one that follows it in the text.
    kern: f32,
    style: usize,
    /// First visible glyph, used for kerning and marks.
    base: Option<GlyphSource>,
    kind: Kind,
    break_after: bool,
}

impl Cluster {
    fn is_space(&self) -> bool {
        matches!(self.kind, Kind::Space | Kind::Tab)
    }
}

#[derive(Clone, Copy, Debug)]
struct Shaped {
    source: GlyphSource,
    dx: f32,
    dy: i32,
}

struct Shaper<'a> {
    fonts: &'a FontSet,
    styles: Vec<TextStyle>,
    clusters: Vec<Cluster>,
    glyphs: Vec<Shaped>,
}

impl Shaper<'_> {
    fn shape(&mut self, runs: &[Run], kerning: bool) {
        let mut offset = 0;
        let mut previous = None;
        for run in runs {
            let mut style = run.style;
            style.size = clamp_size(style.size);
            style.letter_spacing = if style.letter_spacing.is_finite() {
                style.letter_spacing.clamp(-MAX_SPACING, MAX_SPACING)
            } else {
                0.0
            };
            self.styles.push(style);
            let style_index = self.styles.len() - 1;
            for (i, c) in run.text.char_indices() {
                let at = offset + i;
                let end = at + c.len_utf8();
                let joined = previous == Some(ZWJ);
                // CR LF is one line break.
                if c == '\n'
                    && previous == Some('\r')
                    && let Some(last) = self.clusters.last_mut()
                {
                    (last.kind, last.end) = (Kind::Newline, end);
                } else if (is_extend(c) || joined)
                    && !c.is_control()
                    && self
                        .clusters
                        .last()
                        .is_some_and(|l| l.kind != Kind::Newline)
                {
                    self.extend(c, end);
                } else {
                    self.start_cluster(c, at, end, style_index, kerning);
                }
                previous = Some(c);
            }
            offset += run.text.len();
        }
    }

    fn start_cluster(&mut self, c: char, start: usize, end: usize, style: usize, kerning: bool) {
        let TextStyle {
            family,
            weight,
            size,
            ..
        } = self.styles[style];
        let kind = match c {
            '\n' => Kind::Newline,
            '\t' => Kind::Tab,
            ' ' | '\u{1680}' | '\u{2000}'..='\u{2006}' | '\u{2008}'..='\u{200A}' | '\u{3000}' => {
                Kind::Space
            }
            '\u{200B}' => Kind::Space,
            _ => Kind::Text,
        };
        let first = self.glyphs.len();
        let mut advance = 0.0;
        let mut base = None;
        if !matches!(kind, Kind::Newline | Kind::Tab) && !is_invisible(c) {
            let mut source = self.fonts.resolve(c, family, weight);
            if source == GlyphSource::Missing && c.is_whitespace() {
                // A space the fonts lack must not show as a box.
                source = self.fonts.resolve(' ', family, weight);
            }
            advance = self.fonts.advance(source, size);
            base = Some(source);
            self.glyphs.push(Shaped {
                source,
                dx: 0.0,
                dy: 0,
            });
        }
        if kerning
            && let Some(right) = base
            && let Some(last) = self.clusters.last_mut()
            && let Some(left) = last.base
            && self.styles[last.style].size == size
        {
            last.kern = self.fonts.kerning(left, right, size);
        }
        // Breaking rules. A space may always be followed by a break, a hyphen
        // or slash when something other than a space precedes it.
        if is_cjk(c)
            && let Some(last) = self.clusters.last_mut()
        {
            last.break_after = true;
        }
        let after_word = self.clusters.last().is_some_and(|l| !l.is_space());
        let break_after = matches!(kind, Kind::Space | Kind::Tab)
            || is_cjk(c)
            || (matches!(c, '-' | '/' | '\u{2010}' | '\u{2013}' | '\u{2014}') && after_word);
        self.clusters.push(Cluster {
            start,
            end,
            glyphs: first..self.glyphs.len(),
            advance,
            kern: 0.0,
            style,
            base,
            kind,
            break_after,
        });
    }

    /// Add a combining mark or joined character to the last cluster.
    fn extend(&mut self, c: char, end: usize) {
        let Some(cluster) = self.clusters.last_mut() else {
            return;
        };
        cluster.end = end;
        if is_invisible(c) {
            return;
        }
        let TextStyle {
            family,
            weight,
            size,
            ..
        } = self.styles[cluster.style];
        // Take the mark from the font of the base where possible.
        let base = cluster.base.and_then(|source| match source {
            GlyphSource::Glyph { font, glyph } => Some((font, glyph, self.fonts.font(font)?)),
            _ => None,
        });
        let same = base.and_then(|(font, _, f)| {
            let glyph = f.glyph_index(c);
            (glyph != 0).then_some(GlyphSource::Glyph { font, glyph })
        });
        let source = same.unwrap_or_else(|| self.fonts.resolve(c, family, weight));

        let shaped = if !is_extend(c) {
            // A character glued on with a joiner keeps its own width.
            let dx = cluster.advance;
            cluster.advance += self.fonts.advance(source, size);
            Shaped { source, dx, dy: 0 }
        } else {
            let GlyphSource::Glyph { font, glyph } = source else {
                return;
            };
            let Some(f) = self.fonts.font(font) else {
                return;
            };
            let scale = size / f32::from(f.metrics().units_per_em);
            let anchored = base
                .filter(|b| b.0 == font)
                .and_then(|(_, base_glyph, _)| f.mark_offset(base_glyph, glyph));
            let (dx, dy) = match anchored {
                Some((x, y)) => (x as f32 * scale, -round(y as f32 * scale)),
                None => {
                    // No anchors: centre the ink of the mark over the base.
                    let centre = f
                        .glyph_bounds(glyph)
                        .map_or(0.0, |b| (f32::from(b[0]) + f32::from(b[2])) * 0.5);
                    (cluster.advance * 0.5 - centre * scale, 0)
                }
            };
            Shaped { source, dx, dy }
        };
        self.glyphs.push(shaped);
        cluster.glyphs.end = self.glyphs.len();
    }
}

/// Clusters belonging to one line.
struct LineSpan {
    clusters: Range<usize>,
    start: usize,
    end: usize,
    /// Ends with a newline or at the end of the text.
    hard: bool,
}

#[derive(Clone, Copy)]
enum Item {
    Cluster(usize),
    Ellipsis {
        start: usize,
        style: usize,
        source: GlyphSource,
        repeat: u32,
        advance: f32,
    },
}

/// Lay out runs of text as one paragraph.
pub fn layout(fonts: &FontSet, runs: &[Run], options: &LayoutOptions) -> Layout {
    let mut shaper = Shaper {
        fonts,
        styles: Vec::new(),
        clusters: Vec::new(),
        glyphs: Vec::new(),
    };
    shaper.shape(runs, options.kerning);
    let length = runs.iter().map(|r| r.text.len()).sum();
    if shaper.styles.is_empty() {
        shaper.styles.push(TextStyle::default());
    }
    let max_width = options
        .max_width
        .filter(|w| !w.is_nan())
        .map(|w| w.max(0.0));
    let tab = options
        .tab_width
        .filter(|t| t.is_finite() && *t >= 1.0)
        .unwrap_or_else(|| {
            let style = shaper.styles[0];
            let zero = fonts.resolve('0', style.family, style.weight);
            (fonts.advance(zero, style.size) * 4.0).max(1.0)
        })
        .min(MAX_SPACING * 8.0);
    let context = Context {
        shaper,
        max_width,
        tab,
    };
    context.build(options, length)
}

/// Lay out text with a single style.
pub fn layout_text(
    fonts: &FontSet,
    text: &str,
    style: TextStyle,
    options: &LayoutOptions,
) -> Layout {
    layout(fonts, &[Run { text, style }], options)
}

/// Width in pixels of the widest line of a text.
pub fn measure(fonts: &FontSet, text: &str, style: TextStyle) -> f32 {
    layout_text(fonts, text, style, &LayoutOptions::default()).width
}

struct Context<'a> {
    shaper: Shaper<'a>,
    max_width: Option<f32>,
    tab: f32,
}

impl Context<'_> {
    /// Advance of a cluster that starts at `x` on its line.
    fn advance(&self, cluster: &Cluster, x: f32) -> f32 {
        if cluster.kind != Kind::Tab {
            return cluster.advance;
        }
        // The next stop, at least a pixel away.
        (libm::floorf((x + 1.0) / self.tab) + 1.0) * self.tab - x
    }

    fn spacing(&self, style: usize) -> f32 {
        self.shaper.styles[style].letter_spacing
    }

    fn break_lines(&self, wrap: Wrap, length: usize) -> Vec<LineSpan> {
        let clusters = &self.shaper.clusters;
        let limit = self
            .max_width
            .filter(|_| wrap == Wrap::Word)
            .unwrap_or(f32::INFINITY);
        let mut lines = Vec::new();
        let mut i = 0;
        loop {
            let start = clusters.get(i).map_or(length, |c| c.start);
            let mut x = 0.0;
            let mut j = i;
            let mut opportunity = None;
            let mut overflow = false;
            while let Some(c) = clusters.get(j) {
                if c.kind == Kind::Newline {
                    break;
                }
                let right = x + self.advance(c, x);
                // White space hangs past the edge instead of wrapping.
                if j > i && !c.is_space() && right > limit + SLACK {
                    overflow = true;
                    break;
                }
                x = right + c.kern + self.spacing(c.style);
                j += 1;
                if c.break_after {
                    opportunity = Some(j);
                }
            }
            if overflow {
                // Without a break opportunity the word itself is split.
                let end = opportunity.unwrap_or(j);
                lines.push(LineSpan {
                    clusters: i..end,
                    start,
                    end: clusters[end - 1].end,
                    hard: false,
                });
                i = end;
            } else if let Some(newline) = clusters.get(j) {
                lines.push(LineSpan {
                    clusters: i..j,
                    start,
                    end: newline.end,
                    hard: true,
                });
                i = j + 1;
            } else {
                lines.push(LineSpan {
                    clusters: i..j,
                    start,
                    end: length,
                    hard: true,
                });
                return lines;
            }
        }
    }

    /// Width of the items of a line, without trailing white space.
    fn width(&self, clusters: Range<usize>) -> f32 {
        let mut x = 0.0;
        let mut width = 0.0;
        let mut spacing = 0.0;
        for c in &self.shaper.clusters[clusters] {
            x += spacing;
            x += self.advance(c, x);
            if !c.is_space() {
                width = x;
            }
            spacing = c.kern + self.spacing(c.style);
        }
        width
    }

    /// The ellipsis in the style of a cluster.
    fn ellipsis(&self, style: usize, start: usize) -> Item {
        let fonts = self.shaper.fonts;
        let TextStyle {
            family,
            weight,
            size,
            ..
        } = self.shaper.styles[style];
        let mut source = fonts.resolve('\u{2026}', family, weight);
        let mut repeat = 1;
        if source == GlyphSource::Missing {
            (source, repeat) = (fonts.resolve('.', family, weight), 3);
        }
        Item::Ellipsis {
            start,
            style,
            source,
            repeat,
            advance: fonts.advance(source, size) * repeat as f32,
        }
    }

    /// Shorten a line, keeping its beginning. `end` is where its text ends.
    fn truncate_end(&self, clusters: Range<usize>, start: usize, end: usize) -> Vec<Item> {
        let limit = self.max_width.unwrap_or(f32::INFINITY) + SLACK;
        let all = &self.shaper.clusters;
        let fallback_style = all
            .get(clusters.start)
            .map_or(self.shaper.styles.len() - 1, |c| c.style);
        let fits = |x: f32, style: usize, start: usize| {
            let item = self.ellipsis(style, start);
            let Item::Ellipsis { advance, .. } = item else {
                return false;
            };
            x + advance <= limit
        };

        // The longest prefix after which the ellipsis still fits.
        let mut best = None;
        let first_start = all.get(clusters.start).map_or(start, |c| c.start);
        if fits(0.0, fallback_style, first_start) {
            best = Some(clusters.start);
        }
        let mut x = 0.0;
        for k in clusters.clone() {
            let c = &all[k];
            x += self.advance(c, x);
            if x > limit {
                break;
            }
            let after = x + self.spacing(c.style);
            let next = all.get(k + 1).filter(|_| k + 1 < clusters.end);
            if !c.is_space() && fits(after, c.style, next.map_or(end, |n| n.start)) {
                best = Some(k + 1);
            }
            x = after + c.kern;
        }

        let Some(keep) = best else {
            return Vec::new();
        };
        let style = if keep > clusters.start {
            all[keep - 1].style
        } else {
            fallback_style
        };
        let cut = if keep < clusters.end {
            all[keep].start
        } else {
            end
        };
        let mut items: Vec<Item> = (clusters.start..keep).map(Item::Cluster).collect();
        items.push(self.ellipsis(style, cut));
        items
    }

    /// Shorten a line by removing its middle.
    fn truncate_middle(&self, clusters: Range<usize>, start: usize, end: usize) -> Vec<Item> {
        let limit = self.max_width.unwrap_or(f32::INFINITY) + SLACK;
        let all = &self.shaper.clusters;
        let style = all
            .get(clusters.start)
            .map_or(self.shaper.styles.len() - 1, |c| c.style);
        let Item::Ellipsis {
            advance: ellipsis, ..
        } = self.ellipsis(style, start)
        else {
            return Vec::new();
        };
        if ellipsis > limit {
            return Vec::new();
        }

        let (mut head, mut tail) = (clusters.start, clusters.end);
        let (mut head_width, mut tail_width) = (0.0, 0.0);
        while head < tail {
            // What the next cluster on each side would add.
            let h = {
                let c = &all[head];
                let kern = if head > clusters.start {
                    all[head - 1].kern
                } else {
                    0.0
                };
                self.advance(c, head_width) + kern + self.spacing(c.style)
            };
            let t = {
                let c = &all[tail - 1];
                let kern = if tail < clusters.end { c.kern } else { 0.0 };
                // A tab's width is not known from the end, so allow the most.
                let advance = if c.kind == Kind::Tab {
                    self.tab + 1.0
                } else {
                    c.advance
                };
                advance + kern + self.spacing(c.style)
            };
            let used = head_width + tail_width + ellipsis;
            let take_head = used + h <= limit;
            let take_tail = used + t <= limit;
            if take_head && (head_width <= tail_width || !take_tail) {
                head_width += h;
                head += 1;
            } else if take_tail {
                tail_width += t;
                tail -= 1;
            } else {
                break;
            }
        }
        while head > clusters.start && all[head - 1].is_space() {
            head -= 1;
        }
        while tail < clusters.end && all[tail].is_space() {
            tail += 1;
        }
        let cut = if head < clusters.end {
            all[head].start
        } else {
            end
        };
        let ellipsis_style = if head > clusters.start {
            all[head - 1].style
        } else {
            style
        };
        let mut items: Vec<Item> = (clusters.start..head).map(Item::Cluster).collect();
        items.push(self.ellipsis(ellipsis_style, cut));
        items.extend((tail..clusters.end).map(Item::Cluster));
        items
    }

    fn build(&self, options: &LayoutOptions, length: usize) -> Layout {
        let mut lines = self.break_lines(options.wrap, length);
        let mut dropped = false;
        if let Some(max) = options.max_lines.map(|m| m.max(1))
            && lines.len() > max
        {
            // A final newline or trailing blanks are no loss worth marking.
            dropped = lines[max..]
                .iter()
                .flat_map(|l| &self.shaper.clusters[l.clusters.clone()])
                .any(|c| !c.is_space());
            lines.truncate(max);
        }

        let mut out = Layout {
            truncated: dropped,
            ..Layout::default()
        };
        // First pass: decide what each line shows and how wide it is.
        let count = lines.len();
        let mut contents = Vec::with_capacity(count);
        for (number, line) in lines.iter().enumerate() {
            let clusters = line.clusters.clone();
            // Where the visible text of the line ends.
            let text_end = clusters
                .clone()
                .next_back()
                .map_or(line.start, |k| self.shaper.clusters[k].end);
            let too_wide = self
                .max_width
                .is_some_and(|w| self.width(clusters.clone()) > w + SLACK);
            let marked = dropped && number + 1 == count;
            let items = if options.ellipsis == Ellipsis::None || !(too_wide || marked) {
                clusters.map(Item::Cluster).collect()
            } else {
                out.truncated = true;
                if marked {
                    // Everything after this line is gone too.
                    self.truncate_end(clusters, line.start, text_end)
                } else if options.ellipsis == Ellipsis::Middle && options.wrap == Wrap::None {
                    self.truncate_middle(clusters, line.start, text_end)
                } else {
                    self.truncate_end(clusters, line.start, text_end)
                }
            };
            let width = self.items_width(&items);
            out.width = out.width.max(width);
            contents.push((items, width));
        }

        // Second pass: place everything.
        let container = self
            .max_width
            .filter(|w| w.is_finite())
            .unwrap_or(out.width);
        let metrics: Vec<LineMetrics> = self
            .shaper
            .styles
            .iter()
            .map(|s| self.shaper.fonts.line_metrics(s.family, s.weight, s.size))
            .collect();
        let line_height = options
            .line_height
            .filter(|h| h.is_finite())
            .map(|h| round(h.clamp(0.0, 4096.0)));
        let mut top = 0i32;
        for (number, (line, (items, width))) in lines.iter().zip(contents).enumerate() {
            let spare = (container - width).max(0.0);
            let x = match options.align {
                Align::Left => 0.0,
                Align::Center => libm::floorf(spare * 0.5),
                Align::Right => libm::floorf(spare),
            };

            // Height from the styles that appear on the line.
            let mut styles = items
                .iter()
                .map(|item| match *item {
                    Item::Cluster(k) => self.shaper.clusters[k].style,
                    Item::Ellipsis { style, .. } => style,
                })
                .peekable();
            let empty_style = self
                .shaper
                .clusters
                .get(line.clusters.start)
                .map_or(metrics.len() - 1, |c| c.style);
            let fallback = styles.peek().is_none().then_some(empty_style);
            let (mut ascent, mut descent, mut natural) = (0, 0, 0);
            for style in styles.chain(fallback) {
                let m = metrics[style];
                ascent = ascent.max(m.ascent);
                descent = descent.max(m.descent);
                natural = natural.max(m.line_height);
            }
            let height = line_height.unwrap_or(natural);
            let baseline = top.saturating_add((height - ascent - descent).div_euclid(2) + ascent);

            let first_stop = out.stops.len();
            let is_last = number + 1 == count;
            self.place(&mut out, &items, line, x, baseline, &metrics, is_last);
            out.lines.push(Line {
                start: line.start,
                end: line.end,
                x,
                width,
                top,
                height,
                baseline,
                stops: first_stop..out.stops.len(),
            });
            top = top.saturating_add(height);
        }
        out.height = top;
        out
    }

    fn items_width(&self, items: &[Item]) -> f32 {
        let (mut x, mut width) = (0.0, 0.0);
        let mut previous: Option<Item> = None;
        for &item in items {
            x += self.gap(previous, item);
            let (advance, space) = match item {
                Item::Cluster(k) => {
                    let c = &self.shaper.clusters[k];
                    (self.advance(c, x), c.is_space())
                }
                Item::Ellipsis { advance, .. } => (advance, false),
            };
            x += advance;
            if !space {
                width = x;
            }
            previous = Some(item);
        }
        width
    }

    /// Space between two neighbouring items: letter spacing, and kerning when
    /// they are also neighbours in the text.
    fn gap(&self, previous: Option<Item>, next: Item) -> f32 {
        match previous {
            None => 0.0,
            Some(Item::Ellipsis { style, .. }) => self.spacing(style),
            Some(Item::Cluster(k)) => {
                let c = &self.shaper.clusters[k];
                let adjacent = matches!(next, Item::Cluster(n) if n == k + 1);
                self.spacing(c.style) + if adjacent { c.kern } else { 0.0 }
            }
        }
    }

    /// Emit glyphs, cursor stops and decorations of one line.
    #[allow(clippy::too_many_arguments)]
    fn place(
        &self,
        out: &mut Layout,
        items: &[Item],
        line: &LineSpan,
        offset: f32,
        baseline: i32,
        metrics: &[LineMetrics],
        is_last: bool,
    ) {
        let mut x = 0.0;
        let mut previous = None;
        // A stretch of one style that needs a line under or through it.
        let mut stretch: Option<(usize, f32, f32)> = None;
        let mut shortened = false;
        for &item in items {
            x += self.gap(previous, item);
            let left = x;
            let style = match item {
                Item::Cluster(k) => {
                    let c = &self.shaper.clusters[k];
                    let style = self.shaper.styles[c.style];
                    out.stops.push(Stop {
                        index: c.start,
                        x: offset + left,
                    });
                    for g in &self.shaper.glyphs[c.glyphs.clone()] {
                        out.glyphs.push(PlacedGlyph {
                            source: g.source,
                            x: offset + left + g.dx,
                            y: baseline.saturating_add(g.dy),
                            size: style.size,
                            color: style.color,
                        });
                    }
                    x += self.advance(c, x);
                    c.style
                }
                Item::Ellipsis {
                    start,
                    style,
                    source,
                    repeat,
                    advance,
                } => {
                    shortened = true;
                    out.stops.push(Stop {
                        index: start,
                        x: offset + left,
                    });
                    let s = self.shaper.styles[style];
                    for n in 0..repeat {
                        out.glyphs.push(PlacedGlyph {
                            source,
                            x: offset + left + advance / repeat as f32 * n as f32,
                            y: baseline,
                            size: s.size,
                            color: s.color,
                        });
                    }
                    x += advance;
                    style
                }
            };
            match &mut stretch {
                Some((s, _, right)) if *s == style => *right = x,
                _ => {
                    if let Some(done) = stretch.replace((style, left, x)) {
                        self.decorate(out, done, offset, baseline, metrics);
                    }
                }
            }
            previous = Some(item);
        }
        if let Some(done) = stretch {
            self.decorate(out, done, offset, baseline, metrics);
        }

        // The stop behind the last character. A wrapped line that ends in a
        // space has none, because that offset is the start of the next line.
        let trailing_space = matches!(
            previous,
            Some(Item::Cluster(k)) if self.shaper.clusters[k].is_space()
        );
        if items.is_empty() {
            out.stops.push(Stop {
                index: line.start,
                x: offset,
            });
        } else if line.hard || is_last || shortened || !trailing_space {
            let index = match previous {
                Some(Item::Cluster(k)) => self.shaper.clusters[k].end,
                _ => line
                    .clusters
                    .clone()
                    .next_back()
                    .map_or(line.start, |k| self.shaper.clusters[k].end),
            };
            out.stops.push(Stop {
                index,
                x: offset + x,
            });
        }
    }

    fn decorate(
        &self,
        out: &mut Layout,
        (style, left, right): (usize, f32, f32),
        offset: f32,
        baseline: i32,
        metrics: &[LineMetrics],
    ) {
        let s = self.shaper.styles[style];
        let m = metrics[style];
        let x = round(offset + left);
        let width = round(offset + right).saturating_sub(x).max(0) as u32;
        if width == 0 {
            return;
        }
        let mut push = |y: i32, height: i32| {
            out.decorations.push(Decoration {
                x,
                y,
                width,
                height: height as u32,
                color: s.color,
            });
        };
        if s.underline {
            push(
                baseline.saturating_add(m.underline_offset),
                m.underline_thickness,
            );
        }
        if s.strikethrough {
            push(
                baseline.saturating_sub(m.strikeout_offset),
                m.strikeout_thickness,
            );
        }
    }
}
