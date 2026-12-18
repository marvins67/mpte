//! Per-character score typography and A4 geometry, independent of the plain-text buffer.
use eframe::egui::{self, Color32, FontId, Rect, Shape, Stroke, pos2, vec2};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    sync::Arc,
};

pub const DEFAULT_SIZE: f32 = 14.0;
pub const MIN_SIZE: f32 = 8.0;
pub const MAX_SIZE: f32 = 72.0;
// Typographic points: A4 is exactly 210 × 297 mm, with 15 mm margins.
pub const PAGE_WIDTH: f32 = 210.0 * 72.0 / 25.4;
pub const PAGE_HEIGHT: f32 = 297.0 * 72.0 / 25.4;
#[cfg(test)]
pub const MARGIN: f32 = 15.0 * 72.0 / 25.4;
pub const PAGE_GAP: f32 = 28.0;
#[cfg(test)]
pub const CONTENT_WIDTH: f32 = PAGE_WIDTH - 2.0 * MARGIN;
#[cfg(test)]
const CONTENT_HEIGHT: f32 = PAGE_HEIGHT - 2.0 * MARGIN;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Margins {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Default for Margins {
    fn default() -> Self {
        Self {
            top: 15.0,
            right: 15.0,
            bottom: 15.0,
            left: 15.0,
        }
    }
}

impl Margins {
    fn valid(self) -> bool {
        [self.top, self.right, self.bottom, self.left]
            .iter()
            .all(|v| (0.0..=70.0).contains(v))
    }

    pub fn points(mm: f32) -> f32 {
        mm * 72.0 / 25.4
    }

    pub fn width(self) -> f32 {
        PAGE_WIDTH - Self::points(self.left + self.right)
    }

    pub fn height(self) -> f32 {
        PAGE_HEIGHT - Self::points(self.top + self.bottom)
    }
}

pub fn styled_family(bold: bool, italic: bool) -> egui::FontFamily {
    match (bold, italic) {
        (false, false) => font_family(),
        (true, false) => egui::FontFamily::Name("Roboto Mono Bold".into()),
        (false, true) => egui::FontFamily::Name("Roboto Mono Italic".into()),
        (true, true) => egui::FontFamily::Name("Roboto Mono Bold Italic".into()),
    }
}

pub fn font_family() -> egui::FontFamily {
    egui::FontFamily::Name("Roboto Mono".into())
}

/// Read the primary caret, rather than the sorted start of a selection.
pub fn caret(ctx: &egui::Context, id: crate::Id, text: &str) -> usize {
    let index = egui::TextEdit::load_state(ctx, egui::Id::new(("text", id)))
        .and_then(|s| s.cursor.char_range())
        .map_or(0, |r| r.primary.index);
    text.char_indices()
        .nth(index)
        .map_or(text.len(), |(i, _)| i)
}

const SEPARATOR: &str = "─";
const HISTORY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug)]
struct GeometryCache {
    job: Arc<egui::text::LayoutJob>,
    pixels_per_point: f32,
    galley: Arc<egui::Galley>,
    overflow: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct LineStyle {
    centered: bool,
    separator: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    chars: usize,
    size: f32,
    #[serde(default)]
    bold: bool,
    #[serde(default)]
    italic: bool,
}

fn default_repeat_count() -> u8 {
    2
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RepeatBlock {
    start: usize,
    end: usize,
    #[serde(default = "default_repeat_count")]
    count: u8,
}

impl RepeatBlock {
    fn range(&self) -> Range<usize> {
        self.start..self.end
    }
}

/// The text fingerprint is deliberately the full source: stale metadata is never
/// applied to unrelated characters after a file was changed in another editor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Data {
    version: u8,
    text: String,
    active: bool,
    runs: Vec<Run>,
    #[serde(default)]
    margins: Margins,
    #[serde(default)]
    lines: Vec<LineStyle>,
    #[serde(default)]
    repeats: Vec<RepeatBlock>,
}

impl Data {
    pub fn retained_bytes(&self) -> usize {
        self.text.capacity()
            + self.runs.capacity() * std::mem::size_of::<Run>()
            + self.lines.capacity() * std::mem::size_of::<LineStyle>()
            + self.repeats.capacity() * std::mem::size_of::<RepeatBlock>()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Snapshot {
    text: String,
    sizes: Vec<f32>,
    styles: Vec<[bool; 2]>,
    margins: Margins,
    lines: Vec<LineStyle>,
    repeats: Vec<RepeatBlock>,
    selection: Range<usize>,
}

#[derive(Debug)]
pub struct Partition {
    pub active: bool,
    text: String,
    sizes: Vec<f32>,
    styles: Vec<[bool; 2]>,
    margins: Margins,
    lines: Vec<LineStyle>,
    repeats: Vec<RepeatBlock>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    revision: u64,
    layout_cache: RefCell<Option<Arc<egui::text::LayoutJob>>>,
    geometry_cache: RefCell<Option<GeometryCache>>,
}

impl Partition {
    pub fn new(text: &str) -> Self {
        Self {
            active: true,
            text: text.into(),
            sizes: vec![DEFAULT_SIZE; text.chars().count()],
            styles: vec![[false; 2]; text.chars().count()],
            margins: Margins::default(),
            lines: vec![LineStyle::default(); text.split('\n').count()],
            repeats: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 0,
            layout_cache: RefCell::new(None),
            geometry_cache: RefCell::new(None),
        }
    }

    pub fn from_data(mut data: Data, text: &str) -> Result<Self, String> {
        // Companions created before line formatting only contain font sizes.
        if data.lines.is_empty() {
            data.lines = vec![LineStyle::default(); text.split('\n').count()];
        }
        let valid = data.version == 1
            && data.margins.valid()
            && data.text == text
            && data.lines.len() == text.split('\n').count()
            && data.repeats.iter().all(|r| {
                r.start < r.end && r.end <= data.lines.len() && (2..=99).contains(&r.count)
            })
            && data
                .repeats
                .windows(2)
                .all(|pair| pair[0].end <= pair[1].start)
            && data
                .lines
                .iter()
                .zip(text.split('\n'))
                .all(|(style, line)| !style.separator || (line == SEPARATOR && !style.centered))
            && data.runs.iter().all(|run| {
                run.chars > 0 && run.size.is_finite() && (MIN_SIZE..=MAX_SIZE).contains(&run.size)
            })
            && data
                .runs
                .iter()
                .try_fold(0_usize, |n, r| n.checked_add(r.chars))
                == Some(text.chars().count());
        if !valid {
            return Err("Le fichier compagnon Partition est invalide ou ne correspond plus au texte. La mise en page n’a pas été chargée.".into());
        }
        Ok(Self {
            active: data.active,
            text: text.into(),
            sizes: data
                .runs
                .iter()
                .flat_map(|r| std::iter::repeat_n(r.size, r.chars))
                .collect(),
            styles: data
                .runs
                .iter()
                .flat_map(|r| std::iter::repeat_n([r.bold, r.italic], r.chars))
                .collect(),
            margins: data.margins,
            lines: data.lines,
            repeats: data.repeats,
            undo: Vec::new(),
            redo: Vec::new(),
            revision: 0,
            layout_cache: RefCell::new(None),
            geometry_cache: RefCell::new(None),
        })
    }

    pub fn data(&self) -> Data {
        let mut runs: Vec<Run> = Vec::new();
        for (&size, &[bold, italic]) in self.sizes.iter().zip(&self.styles) {
            if let Some(last) = runs
                .last_mut()
                .filter(|r| r.size == size && r.bold == bold && r.italic == italic)
            {
                last.chars += 1;
            } else {
                runs.push(Run {
                    chars: 1,
                    size,
                    bold,
                    italic,
                });
            }
        }
        Data {
            version: 1,
            text: self.text.clone(),
            active: self.active,
            runs,
            margins: self.margins,
            lines: self.lines.clone(),
            repeats: self.repeats.clone(),
        }
    }

    pub fn retained_bytes(&self) -> usize {
        self.text.capacity()
            + self.sizes.capacity() * std::mem::size_of::<f32>()
            + self.styles.capacity() * std::mem::size_of::<[bool; 2]>()
            + self.lines.capacity() * std::mem::size_of::<LineStyle>()
            + self.repeats.capacity() * std::mem::size_of::<RepeatBlock>()
            + self
                .undo
                .iter()
                .chain(&self.redo)
                .map(snapshot_bytes)
                .sum::<usize>()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_separator(&self, line: usize) -> bool {
        self.lines.get(line).is_some_and(|style| style.separator)
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        *self.layout_cache.get_mut() = None;
        *self.geometry_cache.get_mut() = None;
    }

    /// Compare saved typography without constructing a serialized copy of the document.
    pub fn matches_data(&self, data: &Data) -> bool {
        if data.version != 1
            || self.active != data.active
            || self.text != data.text
            || self.lines != data.lines
            || self.repeats != data.repeats
            || self.margins != data.margins
        {
            return false;
        }
        let mut offset: usize = 0;
        for run in &data.runs {
            let Some(end) = offset.checked_add(run.chars) else {
                return false;
            };
            if !self
                .sizes
                .get(offset..end)
                .is_some_and(|sizes| sizes.iter().all(|size| *size == run.size))
            {
                return false;
            }
            if !self
                .styles
                .get(offset..end)
                .is_some_and(|styles| styles.iter().all(|style| *style == [run.bold, run.italic]))
            {
                return false;
            }
            offset = end;
        }
        offset == self.sizes.len()
    }

    pub fn cached_layout(&self, text: &str) -> Arc<egui::text::LayoutJob> {
        if let Some(job) = self.layout_cache.borrow().as_ref() {
            return job.clone();
        }
        let job = Arc::new(self.layout(text));
        *self.layout_cache.borrow_mut() = Some(job.clone());
        job
    }

    fn cached_geometry(
        &self,
        ui: &egui::Ui,
        job: Arc<egui::text::LayoutJob>,
    ) -> (Arc<egui::Galley>, usize) {
        let pixels_per_point = ui.ctx().pixels_per_point();
        if let Some(cache) = self.geometry_cache.borrow().as_ref().filter(|cache| {
            cache.pixels_per_point == pixels_per_point
                && (Arc::ptr_eq(&cache.job, &job) || cache.job == job)
        }) {
            return (cache.galley.clone(), cache.overflow);
        }
        let galley = paginate(ui.fonts(|f| f.layout_job((*job).clone())), self);
        let overflow = galley
            .rows
            .iter()
            .filter(|row| row.rect.width() > self.margins.width())
            .count();
        *self.geometry_cache.borrow_mut() = Some(GeometryCache {
            job,
            pixels_per_point,
            galley: galley.clone(),
            overflow,
        });
        (galley, overflow)
    }

    fn snapshot(&self, selection: Range<usize>) -> Snapshot {
        Snapshot {
            text: self.text.clone(),
            sizes: self.sizes.clone(),
            styles: self.styles.clone(),
            margins: self.margins,
            lines: self.lines.clone(),
            repeats: self.repeats.clone(),
            selection,
        }
    }

    fn checkpoint(&mut self, selection: Range<usize>) {
        self.undo.push(self.snapshot(selection));
        self.redo.clear();
        trim_history(&mut self.undo);
        self.invalidate();
    }

    /// Carry sizes through arbitrary UTF-8 edits (typing, paste, search, formatter).
    /// Insertions inherit the replaced character, or the preceding character.
    pub fn sync(&mut self, text: &str, selection: Range<usize>) {
        if text == self.text {
            return;
        }
        self.checkpoint(selection);
        let prefix = self
            .text
            .chars()
            .zip(text.chars())
            .take_while(|(a, b)| a == b)
            .count();
        let old_len = self.sizes.len();
        let new_len = text.chars().count();
        let suffix = self
            .text
            .chars()
            .rev()
            .zip(text.chars().rev())
            .take((old_len - prefix).min(new_len - prefix))
            .take_while(|(a, b)| a == b)
            .count();
        let size = self
            .sizes
            .get(prefix)
            .or_else(|| prefix.checked_sub(1).and_then(|i| self.sizes.get(i)))
            .copied()
            .unwrap_or(DEFAULT_SIZE);
        let style = self
            .styles
            .get(prefix)
            .or_else(|| prefix.checked_sub(1).and_then(|i| self.styles.get(i)))
            .copied()
            .unwrap_or_default();
        self.styles.splice(
            prefix..old_len - suffix,
            std::iter::repeat_n(style, new_len - prefix - suffix),
        );
        self.sizes.splice(
            prefix..old_len - suffix,
            std::iter::repeat_n(size, new_len - prefix - suffix),
        );
        // Keep unchanged logical lines attached to their formatting. A split
        // keeps the first fragment's alignment; new following lines start left.
        let old_lines: Vec<_> = self.text.split('\n').collect();
        let new_lines: Vec<_> = text.split('\n').collect();
        let prefix = old_lines
            .iter()
            .zip(&new_lines)
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = old_lines
            .iter()
            .rev()
            .zip(new_lines.iter().rev())
            .take((old_lines.len() - prefix).min(new_lines.len() - prefix))
            .take_while(|(a, b)| a == b)
            .count();
        let inherited = if prefix < old_lines.len() - suffix {
            self.lines[prefix].clone()
        } else {
            LineStyle::default()
        };
        let added = new_lines.len() - prefix - suffix;
        remap_repeats(&mut self.repeats, prefix, old_lines.len() - suffix, added);
        self.lines.splice(
            prefix..old_lines.len() - suffix,
            (0..added).map(|i| {
                if i == 0 {
                    inherited.clone()
                } else {
                    LineStyle::default()
                }
            }),
        );
        for (style, line) in self.lines.iter_mut().zip(new_lines) {
            if line != SEPARATOR {
                style.separator = false;
            }
        }
        self.text = text.into();
    }

    fn line_at(&self, caret: usize) -> Option<usize> {
        Some(
            self.text
                .get(..caret)?
                .bytes()
                .filter(|b| *b == b'\n')
                .count(),
        )
    }

    // Selections expand to whole logical lines, excluding a final line
    // whose first character is immediately after the selection.
    fn repeat_target(&self, selection: Range<usize>) -> Option<Range<usize>> {
        let selected = self.text.get(selection.clone())?;
        let first = self.line_at(selection.start)?;
        if selection.is_empty() {
            return self
                .repeats
                .iter()
                .find(|r| r.range().contains(&first))
                .map(RepeatBlock::range);
        }
        let last = self.line_at(selection.end)? + usize::from(!selected.ends_with('\n'));
        let target = first..last;
        if self
            .repeats
            .iter()
            .any(|r| r.range() != target && r.start < target.end && target.start < r.end)
        {
            return None;
        }
        Some(target)
    }

    pub fn can_toggle_repeat(&self, selection: Range<usize>) -> bool {
        self.repeat_target(selection).is_some()
    }

    pub fn repeat_count(&self, selection: Range<usize>) -> Option<u8> {
        let target = self.repeat_target(selection)?;
        self.repeats
            .iter()
            .find(|r| r.range() == target)
            .map(|r| r.count)
    }

    pub fn is_repeat(&self, selection: Range<usize>) -> bool {
        self.repeat_count(selection).is_some()
    }

    pub fn set_repeat_count(&mut self, selection: Range<usize>, count: u8) {
        if !(2..=99).contains(&count) || self.repeat_count(selection.clone()) == Some(count) {
            return;
        }
        let Some(target) = self.repeat_target(selection.clone()) else {
            return;
        };
        self.checkpoint(selection);
        if let Some(block) = self.repeats.iter_mut().find(|r| r.range() == target) {
            block.count = count;
        } else {
            let index = self.repeats.partition_point(|r| r.start < target.start);
            self.repeats.insert(
                index,
                RepeatBlock {
                    start: target.start,
                    end: target.end,
                    count,
                },
            );
        }
    }

    pub fn toggle_repeat(&mut self, selection: Range<usize>) {
        let Some(target) = self.repeat_target(selection.clone()) else {
            return;
        };
        self.checkpoint(selection);
        if let Some(index) = self.repeats.iter().position(|r| r.range() == target) {
            self.repeats.remove(index);
        } else {
            let index = self.repeats.partition_point(|r| r.start < target.start);
            self.repeats.insert(
                index,
                RepeatBlock {
                    start: target.start,
                    end: target.end,
                    count: default_repeat_count(),
                },
            );
        }
    }

    pub fn repeat_frames(&self, galley: &egui::Galley) -> Vec<RepeatFrame> {
        let mut frames = Vec::new();
        let stride = PAGE_HEIGHT + PAGE_GAP;
        for block in &self.repeats {
            let end = block.end.min(galley.rows.len());
            let mut first = block.start;
            while first < end {
                let page = (galley.rows[first].rect.top() / stride).floor() as usize;
                let last = first
                    + galley.rows[first..end]
                        .partition_point(|row| (row.rect.top() / stride).floor() as usize == page);
                let top = galley.rows[first].rect.top();
                let bottom = galley.rows[last - 1].rect.bottom();
                frames.push(RepeatFrame {
                    page,
                    rect: Rect::from_min_max(pos2(0.0, top), pos2(self.margins.width(), bottom)),
                    label: first == block.start,
                    count: block.count,
                    label_y: top
                        .max(page as f32 * stride - Margins::points(self.margins.top) + 6.0),
                });
                first = last;
            }
        }
        frames
    }

    pub fn is_centered(&self, caret: usize) -> bool {
        self.line_at(caret)
            .is_some_and(|line| self.lines[line].centered)
    }

    pub fn toggle_center(&mut self, caret: usize, selection: Range<usize>) {
        if let Some(line) = self.line_at(caret) {
            if !self.lines[line].separator {
                self.checkpoint(selection);
                self.lines[line].centered = !self.lines[line].centered;
            }
        }
    }

    /// Insert after the current line, or on the current empty line. Leave a
    /// normal editable line below the rule, without replacing selected text.
    pub fn insert_separator(
        &mut self,
        text: &mut String,
        caret: usize,
        selection: Range<usize>,
    ) -> Option<Range<usize>> {
        let before = text.get(..caret)?;
        let after = text.get(caret..)?;
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        let end = caret + after.find('\n').unwrap_or(after.len());
        let prefix = if start == end { "" } else { "\n" };
        let suffix = if end == text.len() { "\n" } else { "" };
        text.insert_str(end, &format!("{prefix}{SEPARATOR}{suffix}"));
        self.sync(text, selection);
        let rule = end + prefix.len();
        let line = self.line_at(rule)?;
        self.lines[line] = LineStyle {
            centered: false,
            separator: true,
        };
        if !suffix.is_empty() {
            self.lines[line + 1] = LineStyle::default();
        }
        let next = rule + SEPARATOR.len() + 1;
        Some(next..next)
    }

    fn char_range(&self, range: Range<usize>) -> Option<Range<usize>> {
        if range.is_empty() || range.start > range.end {
            return None;
        }
        let start = self.text.get(..range.start)?.chars().count();
        let end = start + self.text.get(range)?.chars().count();
        Some(start..end)
    }

    pub fn resize(&mut self, range: Range<usize>, delta: f32, reset: bool) -> bool {
        let Some(chars) = self.char_range(range.clone()) else {
            return false;
        };
        let change = |size: f32| {
            if reset {
                DEFAULT_SIZE
            } else {
                (size + delta).clamp(MIN_SIZE, MAX_SIZE)
            }
        };
        if self.sizes[chars.clone()]
            .iter()
            .all(|&size| change(size) == size)
        {
            return false;
        }
        self.checkpoint(range);
        for size in &mut self.sizes[chars] {
            *size = change(*size);
        }
        true
    }

    pub fn margins(&self) -> Margins {
        self.margins
    }

    pub fn set_margins(&mut self, margins: Margins, selection: Range<usize>) {
        if margins.valid() && margins != self.margins {
            self.checkpoint(selection);
            self.margins = margins;
        }
    }

    pub fn has_style(&self, range: Range<usize>, italic: bool) -> bool {
        self.char_range(range).is_some_and(|chars| {
            self.styles[chars]
                .iter()
                .all(|style| style[usize::from(italic)])
        })
    }

    pub fn toggle_style(&mut self, range: Range<usize>, italic: bool) {
        let Some(chars) = self.char_range(range.clone()) else {
            return;
        };
        let value = !self.has_style(range.clone(), italic);
        self.checkpoint(range);
        for style in &mut self.styles[chars] {
            style[usize::from(italic)] = value;
        }
    }

    pub fn indent(&mut self, text: &mut String, selection: Range<usize>) -> Option<Range<usize>> {
        let offsets = crate::editor::indent_offsets(text, selection.clone())?;
        let offsets: Vec<_> = offsets
            .into_iter()
            .filter(|&offset| {
                self.line_at(offset)
                    .is_some_and(|line| !self.is_separator(line))
            })
            .collect();
        if offsets.is_empty() {
            return None;
        }
        self.checkpoint(selection.clone());
        for &offset in offsets.iter().rev() {
            let index = text[..offset].chars().count();
            let size = self.sizes.get(index).copied().unwrap_or(DEFAULT_SIZE);
            let style = self.styles.get(index).copied().unwrap_or_default();
            self.sizes.insert(index, size);
            self.styles.insert(index, style);
            text.insert(offset, '\t');
        }
        self.text.clone_from(text);
        let start = selection.start + offsets.iter().filter(|&&i| i <= selection.start).count();
        let end = selection.end + offsets.iter().filter(|&&i| i < selection.end).count();
        Some(start..end)
    }

    pub fn outdent(&mut self, text: &mut String, selection: Range<usize>) -> Option<Range<usize>> {
        let offsets = crate::editor::indent_offsets(text, selection.clone())?;
        let removals: Vec<_> = offsets
            .into_iter()
            .filter_map(|offset| {
                let tail = &text[offset..];
                let count = if tail.starts_with('\t') {
                    1
                } else {
                    tail.bytes().take(4).take_while(|&b| b == b' ').count()
                };
                (count > 0).then_some((offset, count))
            })
            .collect();
        if removals.is_empty() {
            return None;
        }
        self.checkpoint(selection.clone());
        for &(offset, count) in removals.iter().rev() {
            let index = text[..offset].chars().count();
            self.sizes.drain(index..index + count);
            self.styles.drain(index..index + count);
            text.replace_range(offset..offset + count, "");
        }
        self.text.clone_from(text);
        let shift = |point: usize| {
            point
                - removals
                    .iter()
                    .map(|&(offset, count)| point.saturating_sub(offset).min(count))
                    .sum::<usize>()
        };
        Some(shift(selection.start)..shift(selection.end))
    }

    pub fn selection_size(&self, range: Range<usize>) -> String {
        let Some(chars) = self.char_range(range) else {
            return "Sélectionnez du texte".into();
        };
        let slice = &self.sizes[chars];
        if slice.iter().all(|s| *s == slice[0]) {
            format!("{} pt", slice[0])
        } else {
            "Tailles mixtes".into()
        }
    }

    pub fn undo(
        &mut self,
        text: &mut String,
        selection: Range<usize>,
        redo: bool,
    ) -> Option<Range<usize>> {
        let next = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        }?;
        let current = self.snapshot(selection);
        if redo {
            self.undo.push(current);
            trim_history(&mut self.undo);
        } else {
            self.redo.push(current);
            trim_history(&mut self.redo);
        }
        self.text = next.text;
        self.sizes = next.sizes;
        self.styles = next.styles;
        self.margins = next.margins;
        self.lines = next.lines;
        self.repeats = next.repeats;
        text.clone_from(&self.text);
        self.invalidate();
        Some(next.selection)
    }

    pub fn layout(&self, text: &str) -> egui::text::LayoutJob {
        let mut job = egui::text::LayoutJob {
            text: text.into(),
            ..Default::default()
        };
        job.wrap.max_width = f32::INFINITY;
        let mut end = 0;
        let mut current = None;
        for (index, (byte, ch)) in text.char_indices().enumerate() {
            let size = self.sizes.get(index).copied().unwrap_or(DEFAULT_SIZE);
            let [bold, italic] = self.styles.get(index).copied().unwrap_or_default();
            let style = (size, bold, italic);
            if current != Some(style) {
                if let Some(last) = job.sections.last_mut() {
                    last.byte_range.end = byte;
                }
                job.sections.push(egui::text::LayoutSection {
                    leading_space: 0.0,
                    byte_range: byte..byte,
                    format: egui::TextFormat {
                        font_id: FontId::new(size, styled_family(bold, italic)),
                        color: Color32::from_rgb(36, 45, 58),
                        ..Default::default()
                    },
                });
                current = Some(style);
            }
            end = byte + ch.len_utf8();
        }
        if let Some(last) = job.sections.last_mut() {
            last.byte_range.end = end;
        }
        // An empty score still needs a Roboto Mono caret and a full A4 sheet.
        if job.sections.is_empty() {
            job.sections.push(egui::text::LayoutSection {
                leading_space: 0.0,
                byte_range: 0..0,
                format: egui::TextFormat {
                    font_id: FontId::new(DEFAULT_SIZE, font_family()),
                    ..Default::default()
                },
            });
        }
        job
    }
}

// Keep the most recent state even when a single document exceeds the budget.
fn trim_history(history: &mut Vec<Snapshot>) {
    let mut bytes: usize = history.iter().map(snapshot_bytes).sum();
    let mut drop_count = 0;
    while history.len() - drop_count > 1
        && (history.len() - drop_count > 64 || bytes > HISTORY_BYTES)
    {
        bytes -= snapshot_bytes(&history[drop_count]);
        drop_count += 1;
    }
    history.drain(..drop_count);
}
fn snapshot_bytes(snapshot: &Snapshot) -> usize {
    snapshot.text.capacity()
        + snapshot.sizes.capacity() * std::mem::size_of::<f32>()
        + snapshot.styles.capacity() * std::mem::size_of::<[bool; 2]>()
        + snapshot.lines.capacity() * std::mem::size_of::<LineStyle>()
        + snapshot.repeats.capacity() * std::mem::size_of::<RepeatBlock>()
}

// Track line blocks across the same changed interval used by line formatting.
// Insertions strictly inside a block extend it; at its boundaries they stay outside.
fn remap_repeats(repeats: &mut Vec<RepeatBlock>, start: usize, old_end: usize, added: usize) {
    let removed = old_end - start;
    if added == removed {
        return;
    }
    let new_end = start + added;
    let mut previous_end = 0;
    repeats.retain_mut(|r| {
        if removed == 0 {
            if r.start >= start {
                r.start += added;
                r.end += added;
            } else if r.end > start {
                r.end += added;
            }
        } else {
            let map = |i: usize| {
                if i <= start {
                    i
                } else if i >= old_end {
                    new_end + (i - old_end)
                } else {
                    start + (i - start).min(added)
                }
            };
            r.start = map(r.start);
            r.end = map(r.end);
        }
        r.start = r.start.max(previous_end);
        if r.start >= r.end {
            return false;
        }
        previous_end = r.end;
        true
    });
}

/// Shared vector geometry for the editor and the PDF; no source characters or
/// extra rows are inserted. A continuation page has its own closed frame.
#[derive(Clone, Debug)]
pub struct RepeatFrame {
    pub page: usize,
    pub rect: Rect,
    pub label: bool,
    pub count: u8,
    label_y: f32,
}

impl RepeatFrame {
    pub fn segments(&self) -> Vec<[egui::Pos2; 2]> {
        let r = self.rect;
        let mut lines = vec![
            [r.left_top(), r.left_bottom()],
            [r.left_bottom(), r.right_bottom()],
            [r.right_bottom(), r.right_top()],
        ];
        if !self.label {
            lines.push([r.left_top(), r.right_top()]);
            return lines;
        }
        // Break the upper rule around a small, vector-drawn multiplication
        // sign and numeral. Both renderers use exactly these same coordinates.
        let digits = self.count.to_string();
        let x = r.right() - 26.0 - 9.0 * (digits.len() - 1) as f32;
        lines.push([r.left_top(), pos2(x - 3.0, r.top())]);
        lines.push([pos2(r.right() - 7.0, r.top()), r.right_top()]);
        let y = self.label_y;
        lines.push([pos2(x, y - 3.0), pos2(x + 6.0, y + 3.0)]);
        lines.push([pos2(x + 6.0, y - 3.0), pos2(x, y + 3.0)]);
        for (index, digit) in digits.bytes().enumerate() {
            let dx = x + 9.0 + 9.0 * index as f32;
            for path in digit_paths(digit) {
                lines.extend(
                    path.windows(2)
                        .map(|p| [pos2(dx + p[0].0, y + p[0].1), pos2(dx + p[1].0, y + p[1].1)]),
                );
            }
        }
        lines
    }
}

// Compact single-stroke numerals, shared by screen and vector PDF output.
fn digit_paths(digit: u8) -> &'static [&'static [(f32, f32)]] {
    match digit {
        b'0' => &[&[
            (1., -4.),
            (5., -4.),
            (7., -2.),
            (7., 3.),
            (5., 5.),
            (1., 5.),
            (0., 3.),
            (0., -2.),
            (1., -4.),
        ]],
        b'1' => &[&[(1., -2.), (4., -5.), (4., 5.)], &[(1., 5.), (7., 5.)]],
        b'2' => &[&[
            (0., -2.),
            (1., -4.),
            (3., -5.),
            (5., -5.),
            (7., -3.),
            (7., -1.),
            (0., 5.),
            (7., 5.),
        ]],
        b'3' => &[&[
            (0., -4.),
            (2., -5.),
            (5., -5.),
            (7., -3.),
            (5., 0.),
            (3., 0.),
            (5., 0.),
            (7., 2.),
            (6., 4.),
            (4., 5.),
            (1., 5.),
            (0., 4.),
        ]],
        b'4' => &[&[(5., -5.), (0., 2.), (7., 2.)], &[(5., -5.), (5., 5.)]],
        b'5' => &[&[
            (7., -5.),
            (1., -5.),
            (0., 0.),
            (4., -1.),
            (7., 1.),
            (7., 3.),
            (5., 5.),
            (1., 5.),
            (0., 4.),
        ]],
        b'6' => &[&[
            (6., -5.),
            (3., -5.),
            (0., -2.),
            (0., 3.),
            (2., 5.),
            (5., 5.),
            (7., 3.),
            (7., 1.),
            (5., -1.),
            (2., -1.),
            (0., 1.),
        ]],
        b'7' => &[&[(0., -5.), (7., -5.), (2., 5.)]],
        b'8' => &[&[
            (3., 0.),
            (0., -2.),
            (1., -4.),
            (3., -5.),
            (5., -5.),
            (7., -3.),
            (6., -1.),
            (3., 0.),
            (0., 2.),
            (1., 4.),
            (3., 5.),
            (5., 5.),
            (7., 3.),
            (6., 1.),
            (3., 0.),
        ]],
        b'9' => &[&[
            (7., 0.),
            (5., 1.),
            (2., 1.),
            (0., -1.),
            (0., -3.),
            (2., -5.),
            (5., -5.),
            (7., -3.),
            (7., 2.),
            (4., 5.),
            (1., 5.),
        ]],
        _ => &[],
    }
}

/// Shift whole rows onto successive pages without inserting source characters.
/// TextEdit uses this same geometry for hit testing, selection, caret and IME.
pub fn paginate(galley: Arc<egui::Galley>, partition: &Partition) -> Arc<egui::Galley> {
    let content_width = partition.margins.width();
    let content_height = partition.margins.height();
    let mut result = (*galley).clone();
    let mut page = 0;
    let mut used = 0.0;
    result.mesh_bounds = Rect::NOTHING;
    result.rect.max.x = 0.0;
    for (index, row) in result.rows.iter_mut().enumerate() {
        let height = row.height();
        if used > 0.0 && used + height > content_height {
            page += 1;
            used = 0.0;
        }
        let top = page as f32 * (PAGE_HEIGHT + PAGE_GAP) + used;
        let style = partition.lines.get(index);
        let separator = style.is_some_and(|s| s.separator) && row.text() == SEPARATOR;
        if separator {
            row.rect.max.x = row.rect.min.x + content_width;
            row.glyphs[0].advance_width = content_width;
            row.visuals = Default::default();
            let rect = Rect::from_min_size(
                pos2(0.0, row.rect.center().y - 0.5),
                vec2(content_width, 1.0),
            );
            row.visuals.mesh.add_colored_rect(rect, crate::theme::TEXT);
            row.visuals.mesh_bounds = rect;
        }
        let x = if style.is_some_and(|s| s.centered) && !separator {
            ((content_width - row.rect.width()) / 2.0).max(0.0)
        } else {
            0.0
        };
        let shift = vec2(x, top - row.rect.top());
        row.rect = row.rect.translate(shift);
        for glyph in &mut row.glyphs {
            glyph.pos += shift;
        }
        row.visuals.mesh.translate(shift);
        row.visuals.mesh_bounds = row.visuals.mesh_bounds.translate(shift);
        result.mesh_bounds = result.mesh_bounds.union(row.visuals.mesh_bounds);
        result.rect.max.x = result.rect.max.x.max(row.rect.right());
        used += height;
    }
    result.rect.max.y = page as f32 * (PAGE_HEIGHT + PAGE_GAP) + used;
    result.num_vertices = result
        .rows
        .iter()
        .map(|r| r.visuals.mesh.vertices.len())
        .sum();
    result.num_indices = result
        .rows
        .iter()
        .map(|r| r.visuals.mesh.indices.len())
        .sum();
    Arc::new(result)
}

pub fn page_count(galley: &egui::Galley) -> usize {
    galley.rows.last().map_or(1, |row| {
        (row.rect.top() / (PAGE_HEIGHT + PAGE_GAP)).floor() as usize + 1
    })
}

const VIEW_PADDING: f32 = 20.0;
const PAGE_STRIDE: f32 = PAGE_HEIGHT + PAGE_GAP;

/// Screen placement only: the editable galley and PDF keep their original
/// vertical, document-order coordinates.
#[derive(Clone, Copy, Debug)]
struct PageGrid {
    pages: usize,
    columns: usize,
    slot_width: f32,
}

impl PageGrid {
    fn new(available_width: f32, pages: usize, slot_width: f32) -> Self {
        let columns = ((available_width - 2.0 * VIEW_PADDING + PAGE_GAP)
            / (slot_width + PAGE_GAP))
            .floor()
            .max(1.0) as usize;
        Self {
            pages,
            columns: columns.min(pages),
            slot_width,
        }
    }

    fn width(self) -> f32 {
        self.columns as f32 * (self.slot_width + PAGE_GAP) - PAGE_GAP
    }

    fn height(self) -> f32 {
        self.pages.div_ceil(self.columns) as f32 * PAGE_STRIDE - PAGE_GAP
    }

    fn origin(self, start: egui::Pos2, available_width: f32) -> egui::Pos2 {
        start
            + vec2(
                ((available_width - self.width() - 2.0 * VIEW_PADDING) / 2.0).max(0.0),
                0.0,
            )
    }

    fn page_offset(self, page: usize) -> egui::Vec2 {
        vec2(
            (page % self.columns) as f32 * (self.slot_width + PAGE_GAP),
            (page / self.columns) as f32 * PAGE_STRIDE,
        )
    }

    fn translation(self, page: usize) -> egui::Vec2 {
        self.page_offset(page) - vec2(0.0, page as f32 * PAGE_STRIDE)
    }

    fn page_at(self, relative: egui::Vec2) -> usize {
        let column = ((relative.x + PAGE_GAP / 2.0) / (self.slot_width + PAGE_GAP))
            .floor()
            .max(0.0) as usize;
        let row = ((relative.y + PAGE_GAP / 2.0) / PAGE_STRIDE)
            .floor()
            .max(0.0) as usize;
        let row = row.min(self.pages.div_ceil(self.columns) - 1);
        (row * self.columns + column.min(self.columns - 1)).min(self.pages - 1)
    }

    fn cursor_at(
        self,
        galley: &egui::Galley,
        page_origin: egui::Pos2,
        text_origin: egui::Pos2,
        pointer: egui::Pos2,
    ) -> egui::epaint::text::cursor::Cursor {
        let page = self.page_at(pointer - page_origin);
        let mut logical = pointer - text_origin - self.translation(page);
        // Clicking in a page's margins or empty bottom must not select text
        // on the next page (which is beside it, not directly below it).
        let rows = page_rows(galley, page);
        if let (Some(first), Some(last)) = (rows.first(), rows.last()) {
            if logical.y < first.rect.top() {
                logical.y = first.rect.top();
                logical.x = first.rect.left();
            } else if logical.y > last.rect.bottom() {
                logical.y = last.rect.bottom();
                logical.x = last.rect.right();
            }
        }
        galley.cursor_from_pos(logical)
    }
}

fn page_rows(galley: &egui::Galley, page: usize) -> &[egui::epaint::text::Row] {
    let rows = &galley.rows;
    let first = rows.partition_point(|row| row.rect.top() < page as f32 * PAGE_STRIDE);
    let last = rows.partition_point(|row| row.rect.top() < (page + 1) as f32 * PAGE_STRIDE);
    &rows[first..last]
}

fn logical_page(y: f32) -> usize {
    (y / PAGE_STRIDE).floor().max(0.0) as usize
}

pub fn show(
    ctx: &egui::Context,
    ui: &mut egui::Ui,
    id: crate::Id,
    doc: &mut crate::document::Document,
    job: Arc<egui::text::LayoutJob>,
    selection: &mut Range<usize>,
    jump: &mut Option<(crate::Id, Range<usize>)>,
) {
    let editor_id = egui::Id::new(("text", id));
    let previous_selection = selection.clone();
    let margins = doc.partition.as_ref().unwrap().margins();
    let content_width = margins.width();
    let requested = jump
        .take()
        .filter(|(did, r)| *did == id && doc.text.get(r.clone()).is_some());
    if let Some((_, range)) = &requested {
        let mut state = egui::TextEdit::load_state(ctx, editor_id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(doc.text[..range.start].chars().count()),
                egui::text::CCursor::new(doc.text[..range.end].chars().count()),
            )));
        state.store(ctx, editor_id);
    }
    egui::ScrollArea::both()
        .id_salt(("score", id))
        .auto_shrink([false, false])
        .drag_to_scroll(false)
        .show(ui, |ui| {
            let available_width = ui.available_width();
            let start = ui.next_widget_position() + vec2(VIEW_PADDING, VIEW_PADDING);
            let margin_offset = vec2(Margins::points(margins.left), Margins::points(margins.top));
            // Preserve the native TextEdit interaction in a narrow window.
            // In a wide window we draw a page grid and map its pointer to the
            // same logical TextEdit, which still processes keyboard and IME.
            let grid_view = PageGrid::new(available_width, 2, PAGE_WIDTH).columns > 1;
            let single_origin = PageGrid::new(available_width, 1, PAGE_WIDTH)
                .origin(start, available_width);
            let background = ui.painter().add(Shape::Noop);
            let overflow = Cell::new(0);
            let mut layouter = |ui: &egui::Ui, text: &str, _: f32| {
                let layout = if job.text == text {
                    job.clone()
                } else {
                    Arc::new(doc.partition.as_ref().unwrap().layout(text))
                };
                let (galley, count) = doc.partition.as_ref().unwrap().cached_geometry(ui, layout);
                overflow.set(count);
                galley
            };
            let before_cursor = egui::TextEdit::load_state(ctx, editor_id)
                .and_then(|state| state.cursor.char_range());
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_size(
                        single_origin + margin_offset,
                        vec2(content_width, ui.available_height()),
                    ))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            if grid_view {
                // Keep TextEdit enabled and focused, but suppress its vertical
                // painting, hit testing and automatic scrolling.
                child.set_clip_rect(Rect::NOTHING);
            }
            let mut output = egui::TextEdit::multiline(&mut doc.text)
                .id(editor_id)
                .font(FontId::new(DEFAULT_SIZE, font_family()))
                .code_editor()
                .frame(false)
                .margin(egui::Margin::ZERO)
                .desired_width(content_width)
                .desired_rows(1)
                .layouter(&mut layouter)
                .show(&mut child);
            if output.response.changed() {
                doc.partition
                    .as_mut()
                    .unwrap()
                    .sync(&doc.text, previous_selection.clone());
            }
            let pages = page_count(&output.galley);
            // Reserve enough space for overlong lines so neighboring pages
            // never cover their text. The horizontal scrollbar still works.
            let slot_width = if grid_view {
                PAGE_WIDTH.max(
                    margin_offset.x + output.galley.rect.right() + Margins::points(margins.right),
                )
            } else {
                PAGE_WIDTH
            };
            let grid = PageGrid::new(available_width, pages, slot_width);
            let page_origin = grid.origin(start, available_width);
            let text_origin = if grid_view {
                page_origin + margin_offset
            } else {
                output.galley_pos
            };
            let bounds = Rect::from_min_size(
                start,
                vec2(
                    (page_origin.x - start.x + grid.width())
                        .max(if grid_view {
                            0.0
                        } else {
                            output.response.rect.right() - start.x
                        })
                        + VIEW_PADDING,
                    grid.height() + VIEW_PADDING,
                ),
            );
            let clip = ui.clip_rect();
            let mut pointer_changed = false;
            if grid_view {
                let response = ui.interact(
                    bounds,
                    editor_id.with("page_grid"),
                    egui::Sense::click_and_drag() - egui::Sense::focusable_noninteractive(),
                );
                if response.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    ui.output_mut(|o| o.mutable_text_under_cursor = true);
                }
                if let Some(pointer) = ctx.pointer_interact_pos().filter(|_| {
                    response.hovered() || response.clicked() || ctx.is_being_dragged(response.id)
                }) {
                    let cursor = grid.cursor_at(&output.galley, page_origin, text_origin, pointer);
                    pointer_changed = output.state.cursor.pointer_interaction(
                        ui,
                        &response,
                        cursor,
                        &output.galley,
                        ctx.is_being_dragged(response.id),
                    );
                    if pointer_changed || response.clicked() {
                        ctx.memory_mut(|mem| mem.request_focus(editor_id));
                        output.state.clone().store(ctx, editor_id);
                    }
                }
                if let Some(range) = output
                    .state
                    .cursor
                    .range(&output.galley)
                    .filter(|_| ctx.memory(|mem| mem.has_focus(editor_id)))
                {
                    egui::text_selection::visuals::paint_text_selection(
                        &mut output.galley,
                        ui.visuals(),
                        &range,
                        None,
                    );
                }
            }
            let mut shapes = Vec::new();
            for page in 0..pages {
                let rect = Rect::from_min_size(
                    page_origin + grid.page_offset(page),
                    vec2(PAGE_WIDTH, PAGE_HEIGHT),
                );
                let slot = Rect::from_min_size(rect.min, vec2(grid.slot_width, PAGE_HEIGHT));
                if !slot.expand(3.0).intersects(clip) {
                    continue;
                }
                shapes.push(Shape::rect_filled(
                    rect.translate(vec2(3.0, 3.0)),
                    0.0,
                    Color32::from_gray(207),
                ));
                shapes.push(Shape::rect_filled(rect, 0.0, Color32::WHITE));
                shapes.push(Shape::rect_stroke(
                    rect,
                    0.0,
                    Stroke::new(1.0, crate::theme::INPUT_BORDER),
                    egui::StrokeKind::Inside,
                ));
                shapes.push(Shape::rect_stroke(
                    Rect::from_min_max(
                        rect.min + margin_offset,
                        rect.max
                            - vec2(
                                Margins::points(margins.right),
                                Margins::points(margins.bottom),
                            ),
                    ),
                    0.0,
                    Stroke::new(1.0, crate::theme::BORDER),
                    egui::StrokeKind::Inside,
                ));
                if grid_view {
                    // Clip each logical page to its own screen slot. The
                    // same galley preserves glyphs, styles and selections.
                    ui.painter()
                        .with_clip_rect(slot.expand(1.0))
                        .galley(
                            text_origin + grid.translation(page),
                            output.galley.clone(),
                            crate::theme::TEXT,
                        );
                }
                ui.painter().text(
                    pos2(rect.center().x, rect.bottom() - 18.0),
                    egui::Align2::CENTER_CENTER,
                    format!("{} / {}", page + 1, pages),
                    FontId::proportional(10.0),
                    crate::theme::MUTED,
                );
                let offset = text_origin.to_vec2() + grid.translation(page);
                for row in page_rows(&output.galley, page) {
                    if row.rect.width() > content_width {
                        let y = offset.y + row.rect.center().y;
                        if y >= clip.top() && y <= clip.bottom() {
                            let x = offset.x + content_width;
                            ui.painter().line_segment(
                                [
                                    pos2(x, y - row.height() / 2.0),
                                    pos2(x, y + row.height() / 2.0),
                                ],
                                Stroke::new(2.0, Color32::RED),
                            );
                        }
                    }
                }
            }
            ui.painter().set(background, Shape::Vec(shapes));
            for frame in doc
                .partition
                .as_ref()
                .unwrap()
                .repeat_frames(&output.galley)
            {
                let offset = text_origin.to_vec2() + grid.translation(frame.page);
                if !frame.rect.translate(offset).expand(6.0).intersects(clip) {
                    continue;
                }
                for [a, b] in frame.segments() {
                    ui.painter().line_segment(
                        [a + offset, b + offset],
                        Stroke::new(0.8, crate::theme::TEXT),
                    );
                }
            }
            ui.advance_cursor_after_rect(bounds);
            if output.response.changed() {
                ctx.request_repaint();
                doc.revision += 1;
            }
            let after_cursor = output.state.cursor.char_range();
            if let Some(range) = after_cursor {
                let byte = |c: usize| doc.byte_at_char(c);
                let a = byte(range.primary.index);
                let b = byte(range.secondary.index);
                *selection = a.min(b)..a.max(b);
            }
            let columns_id = editor_id.with("grid_columns");
            let previous_columns = ctx.data_mut(|data| {
                let previous = data.get_temp::<usize>(columns_id);
                data.insert_temp(columns_id, grid.columns);
                previous
            });
            let cursor_changed = before_cursor != after_cursor
                || output.response.changed()
                || pointer_changed;
            if let Some(range) = output
                .state
                .cursor
                .range(&output.galley)
                .filter(|_| ctx.memory(|mem| mem.has_focus(editor_id)))
            {
                let row_height =
                    ui.fonts(|f| f.row_height(&FontId::new(DEFAULT_SIZE, font_family())));
                let logical = egui::text_selection::text_cursor_state::cursor_rect(
                    &output.galley,
                    &range.primary,
                    row_height,
                );
                let page = output
                    .galley
                    .rows
                    .get(range.primary.rcursor.row)
                    .map_or(0, |row| logical_page(row.rect.top()));
                let cursor_rect =
                    logical.translate(text_origin.to_vec2() + grid.translation(page));
                if (grid_view && cursor_changed)
                    || previous_columns.is_some_and(|n| n != grid.columns)
                {
                    ui.scroll_to_rect(cursor_rect, None);
                }
                if grid_view && ui.input(|input| input.focused) && cursor_rect.intersects(clip) {
                    let now = ui.input(|input| input.time);
                    let blink_id = editor_id.with("grid_cursor_blink");
                    let last = ctx.data_mut(|data| {
                        let last = if cursor_changed {
                            now
                        } else {
                            data.get_temp::<f64>(blink_id).unwrap_or(now)
                        };
                        data.insert_temp(blink_id, last);
                        last
                    });
                    egui::text_selection::visuals::paint_text_cursor(
                        ui,
                        ui.painter(),
                        cursor_rect,
                        now - last,
                    );
                    let to_global = ctx
                        .layer_transform_to_global(ui.layer_id())
                        .unwrap_or_default();
                    ctx.output_mut(|o| {
                        o.ime = Some(egui::output::IMEOutput {
                            rect: to_global
                                * Rect::from_min_size(
                                    text_origin + grid.page_offset(page),
                                    vec2(content_width, margins.height()),
                                ),
                            cursor_rect: to_global * cursor_rect,
                        });
                    });
                }
            }
            if let Some((_, range)) = requested {
                let c = egui::text::CCursor::new(doc.text[..range.start].chars().count());
                let cursor = output.galley.from_ccursor(c);
                let rect = output.galley.pos_from_cursor(&cursor);
                let page = output
                    .galley
                    .rows
                    .get(cursor.rcursor.row)
                    .map_or(0, |row| logical_page(row.rect.top()));
                ui.scroll_to_rect(
                    rect.translate(text_origin.to_vec2() + grid.translation(page)),
                    Some(egui::Align::Center),
                );
            }
            doc.partition_pages = pages;
            doc.partition_overflow = overflow.get();
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_selection_edit_undo_and_legacy_data() {
        let mut text = "Intro\nété\nAm\nFin".to_string();
        let mut score = Partition::new(&text);
        score.toggle_repeat(6..15);
        assert_eq!(score.repeats.len(), 1);
        assert_eq!(score.repeats[0].range(), 1..3);
        assert!(score.is_repeat(8..8));
        assert!(!score.can_toggle_repeat(0..15));
        let saved = score.data();
        assert_eq!(
            Partition::from_data(saved.clone(), &text).unwrap().data(),
            saved
        );
        let mut old = serde_json::to_value(&saved).unwrap();
        old.as_object_mut().unwrap().remove("repeats");
        assert!(
            Partition::from_data(serde_json::from_value(old).unwrap(), &text)
                .unwrap()
                .repeats
                .is_empty()
        );
        score.sync("Titre\nIntro\nété\nAm\nFin", 0..0);
        assert_eq!(score.repeats.len(), 1);
        assert_eq!(score.repeats[0].range(), 2..4);
        score.sync("Titre\nIntro\nété\nC\nAm\nFin", 0..0);
        assert_eq!(score.repeats.len(), 1);
        assert_eq!(score.repeats[0].range(), 2..5);
        score.undo(&mut text, 0..0, false).unwrap();
        assert_eq!(score.repeats.len(), 1);
        assert_eq!(score.repeats[0].range(), 2..4);
        score.undo(&mut text, 0..0, false).unwrap();
        assert_eq!(score.data(), saved);
        score.toggle_repeat(8..8);
        assert!(score.repeats.is_empty());
        score.undo(&mut text, 8..8, false).unwrap();
        assert_eq!(score.data(), saved);
    }

    #[test]
    fn repeat_counts_and_outdent_preserve_metadata() {
        let mut text = "  été\n\tAm\n    G\nFin".to_string();
        let mut score = Partition::new(&text);
        let end = text.find("Fin").unwrap();
        score.toggle_repeat(0..end);
        assert_eq!(score.repeat_count(0..end), Some(2));
        score.set_repeat_count(2..2, 12);
        assert_eq!(score.repeat_count(0..end), Some(12));
        score.toggle_style(2..7, false);
        let saved = score.data();
        let range = score.outdent(&mut text, 0..end).unwrap();
        assert_eq!(text, "été\nAm\nG\nFin");
        assert_eq!(range, 0..text.find("Fin").unwrap());
        assert!(score.has_style(0..5, false));
        assert_eq!(score.repeat_count(range.clone()), Some(12));
        assert_eq!(
            Partition::from_data(score.data(), &text).unwrap().data(),
            score.data()
        );
        score.undo(&mut text, range, false).unwrap();
        assert_eq!(score.data(), saved);
        let mut legacy = serde_json::to_value(&saved).unwrap();
        legacy["repeats"][0]
            .as_object_mut()
            .unwrap()
            .remove("count");
        let restored =
            Partition::from_data(serde_json::from_value(legacy).unwrap(), &text).unwrap();
        assert_eq!(restored.repeat_count(0..end), Some(2));
    }

    #[test]
    fn repeat_frames_split_at_pages_without_moving_text() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            let text = "Am\n".repeat(150);
            let mut score = Partition::new(&text);
            let before = paginate(ctx.fonts(|f| f.layout_job(score.layout(&text))), &score);
            score.set_repeat_count(0..text.len(), 99);
            let after = paginate(ctx.fonts(|f| f.layout_job(score.layout(&text))), &score);
            assert_eq!(before.rect, after.rect);
            assert_eq!(before.job.text, after.job.text);
            let frames = score.repeat_frames(&after);
            assert!(frames.len() > 1);
            assert!(frames[0].label);
            assert_eq!(frames[0].count, 99);
            assert!(frames[1..].iter().all(|f| !f.label));
            for (page, frame) in frames.iter().enumerate() {
                assert_eq!(frame.page, page);
                assert_eq!(frame.rect.width(), score.margins().width());
                assert!(
                    frame.rect.bottom()
                        <= page as f32 * (PAGE_HEIGHT + PAGE_GAP) + score.margins().height() + 0.01
                );
                assert!(!frame.segments().is_empty());
            }
        });
    }

    #[test]
    fn styles_margins_and_indentation_roundtrip() {
        let mut text = "été\nAm".to_string();
        let mut score = Partition::new(&text);
        score.toggle_style(0..5, false);
        score.toggle_style(0..5, true);
        score.set_margins(
            Margins {
                left: 25.0,
                ..Default::default()
            },
            0..5,
        );
        let before = score.data();
        let end = text.len();
        let selected = score.indent(&mut text, 0..end).unwrap();
        assert_eq!(text, "\tété\n\tAm");
        assert!(score.has_style(1..6, false));
        assert!(score.has_style(1..6, true));
        let restored = Partition::from_data(score.data(), &text).unwrap();
        assert_eq!(restored.data(), score.data());
        score.undo(&mut text, selected, false).unwrap();
        assert_eq!(score.data(), before);
        assert_eq!(text, "été\nAm");
    }

    #[test]
    fn layout_and_pagination_are_reused_until_typography_text_or_scale_changes() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut score = Partition::new("été\nAm");
        let first = score.cached_layout("été\nAm");
        assert!(Arc::ptr_eq(&first, &score.cached_layout("été\nAm")));
        let mut original = None;
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (galley, _) = score.cached_geometry(ui, first.clone());
                assert!(Arc::ptr_eq(
                    &galley,
                    &score.cached_geometry(ui, first.clone()).0
                ));
                original = Some(galley);
            });
        });
        score.toggle_center(0, 0..0);
        let centered = score.cached_layout("été\nAm");
        assert!(!Arc::ptr_eq(&first, &centered));
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let galley = score.cached_geometry(ui, centered.clone()).0;
                assert!(!Arc::ptr_eq(original.as_ref().unwrap(), &galley));
                assert!(galley.rows[0].rect.left() > 0.0);
            });
        });
        score.resize(0..5, 2.0, false);
        assert!(!Arc::ptr_eq(&centered, &score.cached_layout("été\nAm")));
        score.sync("été\nDm", 0..0);
        assert_eq!(score.cached_layout("été\nDm").text, "été\nDm");
    }

    #[test]
    fn score_history_is_bounded_in_bytes_and_keeps_recent_undo_redo() {
        let mut text = "a".repeat(1024 * 1024);
        let mut score = Partition::new(&text);
        for _ in 0..12 {
            score.resize(0..1, 1.0, false);
        }
        assert!(score.undo.len() < 12);
        assert!(score.undo.iter().map(snapshot_bytes).sum::<usize>() <= HISTORY_BYTES);
        let previous = score.selection_size(0..1);
        score.undo(&mut text, 0..1, false).unwrap();
        assert_ne!(score.selection_size(0..1), previous);
        score.undo(&mut text, 0..1, true).unwrap();
        assert_eq!(score.selection_size(0..1), previous);
    }

    #[test]
    fn centering_tracks_unicode_lines_edits_splits_and_undo() {
        let mut text = "été\n🦀 Am\nfin".to_string();
        let mut score = Partition::new(&text);
        score.toggle_center(6, 0..text.len());
        assert!(!score.is_centered(0));
        assert!(score.is_centered(6));
        assert!(!score.is_centered(text.len()));
        score.sync("Intro\nété\n🦀 Am\nfin", 0..0);
        assert!(score.is_centered(12));
        score.sync("Intro\nété\n🦀\n Am\nfin", 12..12);
        assert!(score.is_centered(12));
        assert!(!score.is_centered(17));
        score.undo(&mut text, 0..0, false);
        assert_eq!(text, "Intro\nété\n🦀 Am\nfin");
        assert!(score.is_centered(12));
        score.undo(&mut text, 0..0, false);
        score.undo(&mut text, 0..0, false);
        assert!(!score.is_centered(6));
        score.undo(&mut text, 0..0, true);
        assert!(score.is_centered(6));
        score.toggle_center(6, 6..6);
        assert!(!score.is_centered(6));
        score.toggle_center(7, 0..0); // inside the crab's UTF-8 encoding
        assert!(!score.is_centered(6));
        let mut score = Partition::new("Titre");
        score.toggle_center(0, 0..0);
        score.sync("\nTitre", 0..0);
        assert!(!score.is_centered(0));
        assert!(score.is_centered(1));
        score.sync("\nTitre\n", 6..6);
        assert!(!score.is_centered(7));
    }

    #[test]
    fn separator_insertion_empty_middle_eof_and_undo_redo() {
        for (original, caret, expected) in [
            ("", 0, "─\n"),
            ("été", 2, "été\n─\n"),
            ("a\nb", 0, "a\n─\nb"),
            ("a\n\nb", 2, "a\n─\nb"),
            ("a\n", 2, "a\n─\n"),
        ] {
            let mut text = original.to_string();
            let mut score = Partition::new(&text);
            score.toggle_center(caret, caret..caret);
            let centered = score.data();
            let next = score
                .insert_separator(&mut text, caret, 0..original.len())
                .unwrap();
            assert_eq!(text, expected);
            assert!(text.is_char_boundary(next.start));
            assert!(!score.is_centered(next.start));
            let rule = text.find(SEPARATOR).unwrap();
            assert!(score.lines[score.line_at(rule).unwrap()].separator);
            let data = score.data();
            score.undo(&mut text, next.clone(), false);
            assert_eq!(text, original);
            assert_eq!(score.data(), centered);
            assert_eq!(score.undo(&mut text, 0..0, true), Some(next));
            assert_eq!(score.data(), data);
            // Editing a rule into ordinary text removes its graphical status.
            text.insert(rule, 'x');
            score.sync(&text, rule..rule);
            assert!(!score.lines[score.line_at(rule).unwrap()].separator);
        }
    }

    #[test]
    fn line_metadata_roundtrip_accepts_old_companions_and_rejects_invalid_rules() {
        let mut text = "Titre\nfin".to_string();
        let mut score = Partition::new(&text);
        score.toggle_center(0, 0..0);
        score.insert_separator(&mut text, 0, 0..0);
        let data = score.data();
        let restored = Partition::from_data(data.clone(), &text).unwrap();
        assert_eq!(restored.data(), data);
        let mut legacy = serde_json::to_value(&data).unwrap();
        legacy.as_object_mut().unwrap().remove("lines");
        let restored =
            Partition::from_data(serde_json::from_value(legacy).unwrap(), &text).unwrap();
        assert!(
            restored
                .lines
                .iter()
                .all(|line| *line == LineStyle::default())
        );
        let mut invalid = data.clone();
        invalid.lines[0].separator = true;
        assert!(Partition::from_data(invalid, &text).is_err());
        let mut invalid = data;
        invalid.lines.pop();
        assert!(Partition::from_data(invalid, &text).is_err());
    }

    #[test]
    fn centered_caret_and_full_width_rule_geometry_follow_page_margins() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            let mut text = "été 🦀\nfin".to_string();
            let mut score = Partition::new(&text);
            score.toggle_center(0, 0..0);
            score.insert_separator(&mut text, 0, 0..0);
            let galley = paginate(ctx.fonts(|f| f.layout_job(score.layout(&text))), &score);
            let first = &galley.rows[0];
            assert!((first.rect.center().x - CONTENT_WIDTH / 2.0).abs() < 0.01);
            assert!(first.rect.left() > 0.0);
            let caret = galley.pos_from_ccursor(egui::text::CCursor::new(0));
            assert_eq!(caret.left(), first.rect.left());
            assert_eq!(
                galley
                    .cursor_from_pos(caret.center().to_vec2())
                    .ccursor
                    .index,
                0
            );
            let rule = &galley.rows[1];
            assert_eq!(rule.rect.width(), CONTENT_WIDTH);
            assert_eq!(rule.visuals.mesh_bounds.width(), CONTENT_WIDTH);
            assert_eq!(rule.x_offset(1), CONTENT_WIDTH);
            assert_eq!(galley.rows[2].rect.left(), 0.0);
            assert_eq!(galley.end().ccursor.index, text.chars().count());
        });
    }

    #[test]
    fn unicode_selection_changes_only_selected_characters_and_survives_edits() {
        let mut score = Partition::new("été 🦀 accord");
        assert!(score.resize(6..10, 6.0, false)); // the crab is four bytes, one character
        assert_eq!(
            score.sizes,
            [14., 14., 14., 14., 20., 14., 14., 14., 14., 14., 14., 14.]
        );
        score.sync("été 🦀 gros accord", 0..0);
        assert_eq!(score.sizes[4], 20.0);
        assert_eq!(score.sizes.len(), "été 🦀 gros accord".chars().count());
        assert!(!score.resize(7..10, 1.0, false)); // invalid UTF-8 boundary
        assert!(!score.resize(0..0, 1.0, false));
        assert!(!score.resize(9..999, 1.0, false));
    }

    #[test]
    fn mixed_sizes_limits_typing_inheritance_and_undo_redo() {
        let mut score = Partition::new("ab");
        let mut text = "ab".to_string();
        score.resize(0..1, 100.0, false);
        assert_eq!(score.selection_size(0..2), "Tailles mixtes");
        text.insert(0, 'X');
        score.sync(&text, 0..1);
        assert_eq!(score.sizes, [72., 72., 14.]);
        score.undo(&mut text, 0..1, false);
        assert_eq!(text, "ab");
        assert_eq!(score.sizes, [72., 14.]);
        score.undo(&mut text, 0..1, false);
        assert_eq!(score.sizes, [14., 14.]);
        score.undo(&mut text, 0..1, true);
        assert_eq!(score.sizes, [72., 14.]);
        score.resize(0..2, -100.0, false);
        assert_eq!(score.sizes, [8., 8.]);
        score.resize(0..2, 0.0, true);
        assert_eq!(score.sizes, [14., 14.]);
    }

    #[test]
    fn data_roundtrip_rejects_stale_text_and_invalid_runs() {
        let mut score = Partition::new("Café\nAm");
        score.resize(0..5, 4., false);
        let data = score.data();
        assert_eq!(data.runs.len(), 2);
        let json = serde_json::to_string(&data).unwrap();
        let restored =
            Partition::from_data(serde_json::from_str(&json).unwrap(), "Café\nAm").unwrap();
        assert_eq!(restored.sizes, score.sizes);
        assert!(Partition::from_data(data.clone(), "Other").is_err());
        let mut invalid = data;
        invalid.runs[0].size = 0.;
        assert!(Partition::from_data(invalid, "Café\nAm").is_err());
    }

    #[test]
    fn page_grid_adapts_to_width_and_keeps_document_order() {
        let two = 2.0 * PAGE_WIDTH + PAGE_GAP + 2.0 * VIEW_PADDING;
        let three = 3.0 * PAGE_WIDTH + 2.0 * PAGE_GAP + 2.0 * VIEW_PADDING;
        assert_eq!(PageGrid::new(two - 1.0, 7, PAGE_WIDTH).columns, 1);
        assert_eq!(PageGrid::new(two + 1.0, 7, PAGE_WIDTH).columns, 2);
        let grid = PageGrid::new(three + 1.0, 7, PAGE_WIDTH);
        assert_eq!(grid.columns, 3);
        assert_eq!(grid.page_offset(0), vec2(0.0, 0.0));
        assert_eq!(grid.page_offset(1), vec2(PAGE_WIDTH + PAGE_GAP, 0.0));
        assert_eq!(grid.page_offset(3), vec2(0.0, PAGE_STRIDE));
        assert_eq!(grid.height(), 3.0 * PAGE_STRIDE - PAGE_GAP);
        assert_eq!(grid.page_at(grid.page_offset(4) + vec2(10.0, 10.0)), 4);
        assert_eq!(grid.page_at(grid.page_offset(8) + vec2(10.0, 10.0)), 6);
        assert_eq!(PageGrid::new(three + 1.0, 1, PAGE_WIDTH).columns, 1);
        assert_eq!(PageGrid::new(two + 1.0, 7, PAGE_WIDTH + 60.0).columns, 1);
    }

    #[test]
    fn page_grid_maps_cursors_to_the_original_document() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            let text = "Café 🦀 Am\n".repeat(250);
            let mut score = Partition::new(&text);
            score.toggle_center(0, 0..0);
            let galley = paginate(ctx.fonts(|f| f.layout_job(score.layout(&text))), &score);
            let pages = page_count(&galley);
            assert!(pages > 3);
            let grid = PageGrid::new(2000.0, pages, PAGE_WIDTH);
            assert_eq!(grid.columns, 3);
            let origin = pos2(20.0, 20.0);
            let text_origin = origin + vec2(MARGIN, MARGIN);
            for (index, row) in galley.rows.iter().enumerate() {
                let page = logical_page(row.rect.top());
                let cursor = galley.from_rcursor(egui::epaint::text::cursor::RCursor {
                    row: index,
                    column: 0,
                });
                let pos = pos2(row.rect.left(), row.rect.center().y);
                let pointer = pos + text_origin.to_vec2() + grid.translation(page);
                let mapped = grid.cursor_at(&galley, origin, text_origin, pointer);
                assert_eq!(mapped.ccursor.index, cursor.ccursor.index);
            }
            let pointer = origin + grid.page_offset(1) + vec2(MARGIN, PAGE_HEIGHT - 2.0);
            let cursor = grid.cursor_at(&galley, origin, text_origin, pointer);
            assert_eq!(logical_page(galley.rows[cursor.rcursor.row].rect.top()), 1);
            assert_eq!(galley.job.text, text);
            assert_eq!(page_count(&galley), pages);
        });
    }

    #[test]
    fn wide_score_accepts_edits_on_the_second_page() {
        fn frame(
            ctx: &egui::Context,
            doc: &mut crate::document::Document,
            selection: &mut Range<usize>,
            events: Vec<egui::Event>,
        ) {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1350.0, 950.0))),
                    events,
                    focused: true,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let job = doc.partition.as_ref().unwrap().cached_layout(&doc.text);
                        show(ctx, ui, 1, doc, job, selection, &mut None);
                    });
                },
            );
        }

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut doc = crate::document::Document::new();
        doc.text = "Am\n".repeat(160);
        doc.partition = Some(Partition::new(&doc.text));
        let mut selection = 0..0;
        frame(&ctx, &mut doc, &mut selection, vec![]);
        frame(&ctx, &mut doc, &mut selection, vec![]);
        let grid = PageGrid::new(1350.0, doc.partition_pages, PAGE_WIDTH);
        assert_eq!(grid.columns, 2);
        let editor_id = egui::Id::new(("text", 1_u64));
        let bounds = ctx.read_response(editor_id.with("page_grid")).unwrap().rect;
        let origin = pos2(bounds.right() - VIEW_PADDING - grid.width(), bounds.top());
        let target = origin + grid.page_offset(1) + vec2(MARGIN + 1.0, MARGIN + 6.0);
        frame(
            &ctx,
            &mut doc,
            &mut selection,
            vec![egui::Event::PointerMoved(target)],
        );
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut doc,
                &mut selection,
                vec![egui::Event::PointerButton {
                    pos: target,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        let offset = selection.start;
        assert!(offset > 0 && offset < doc.text.len() / 2);
        assert_eq!(offset, selection.end);
        assert!(ctx.memory(|mem| mem.has_focus(editor_id)));
        frame(
            &ctx,
            &mut doc,
            &mut selection,
            vec![egui::Event::Text("Z".to_string())],
        );
        assert_eq!(&doc.text[offset..offset + 1], "Z");
        assert_eq!(selection, offset + 1..offset + 1);
    }

    #[test]
    fn pagination_respects_margins_mixed_heights_and_preserves_cursor_offsets() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let _ = ctx.run(Default::default(), |ctx| {
            let text = "Café 🦀\n".repeat(100);
            let mut score = Partition::new(&text);
            score.resize(0..10, 30., false);
            let original = ctx.fonts(|f| f.layout_job(score.layout(&text)));
            let paged = paginate(original.clone(), &score);
            assert!(page_count(&paged) > 1);
            assert_eq!(paged.job.text, text);
            assert_eq!(paged.end().ccursor.index, text.chars().count());
            for (a, b) in original.rows.iter().zip(&paged.rows) {
                assert_eq!(a.glyphs.len(), b.glyphs.len());
                let offset = b.rect.top() % (PAGE_HEIGHT + PAGE_GAP);
                assert!(offset + b.height() <= CONTENT_HEIGHT + 0.01);
                let cursor = paged.cursor_from_pos(vec2(0., b.rect.center().y));
                assert_eq!(
                    paged.from_ccursor(cursor.ccursor).rcursor.row,
                    cursor.rcursor.row
                );
            }
            assert!((PAGE_WIDTH / PAGE_HEIGHT - 210. / 297.).abs() < 0.00001);
        });
    }
}
