//! Vector PDF export using the editor's glyph positions and A4 pagination.
use crate::partition::{self, Margins, PAGE_GAP, PAGE_HEIGHT, PAGE_WIDTH};
use eframe::egui;
use flate2::{Compression, write::ZlibEncoder};
use pdf_writer::{Content, Filter, Pdf, Rect, Ref};
use std::{
    io::{ErrorKind, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
use ttf_parser::{Face, OutlineBuilder};

pub struct Export {
    galley: Arc<egui::Galley>,
    fonts: egui::FontDefinitions,
    separators: Vec<bool>,
    repeats: Vec<partition::RepeatFrame>,
    margins: Margins,
    pixels_per_point: f32,
}

impl Export {
    pub fn new(
        ctx: &egui::Context,
        score: &partition::Partition,
        text: &str,
    ) -> Result<Self, String> {
        let galley = partition::paginate(ctx.fonts(|f| f.layout_job(score.layout(text))), score);
        if galley
            .rows
            .iter()
            .any(|row| row.rect.width() > score.margins().width())
        {
            return Err("Export PDF : certaines lignes dépassent la largeur A4. Réduisez leur taille ou ajoutez un retour à la ligne avant d’exporter.".into());
        }
        Ok(Self {
            separators: (0..galley.rows.len())
                .map(|i| score.is_separator(i))
                .collect(),
            repeats: score.repeat_frames(&galley),
            galley,
            margins: score.margins(),
            fonts: crate::theme::font_definitions(),
            pixels_per_point: ctx.pixels_per_point(),
        })
    }

    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        self.bytes_for_pages(0..partition::page_count(&self.galley))
    }

    fn bytes_for_pages(&self, pages: Range<usize>) -> Result<Vec<u8>, String> {
        let count = pages.len();
        let mut pdf = Pdf::new();
        pdf.catalog(Ref::new(1)).pages(Ref::new(2));
        pdf.pages(Ref::new(2))
            .kids((0..count).map(|i| Ref::new(3 + i as i32 * 2)))
            .count(count as i32);
        let mut fonts = Vec::new();
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let family = partition::styled_family(bold, italic);
            let faces = self.fonts.families[&family]
                .iter()
                .map(|name| {
                    let data = &self.fonts.font_data[name];
                    Face::parse(&data.font, data.index)
                        .map(|face| (face, data.tweak.scale))
                        .map_err(|e| format!("Export PDF : police illisible : {e:?}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            fonts.push((family, faces));
        }
        let left = Margins::points(self.margins.left);
        let top_margin = Margins::points(self.margins.top);
        let first = self
            .galley
            .rows
            .partition_point(|row| row_page(row) < pages.start);
        let mut rows = self.galley.rows.iter().enumerate().skip(first).peekable();
        for (local_page, page) in pages.enumerate() {
            let page_id = Ref::new(3 + local_page as i32 * 2);
            let content_id = Ref::new(4 + local_page as i32 * 2);
            pdf.page(page_id)
                .parent(Ref::new(2))
                .media_box(Rect::new(0.0, 0.0, PAGE_WIDTH, PAGE_HEIGHT))
                .contents(content_id)
                .resources();
            let top = page as f32 * (PAGE_HEIGHT + PAGE_GAP);
            let mut content = Content::new();
            content.set_fill_rgb(36.0 / 255.0, 45.0 / 255.0, 58.0 / 255.0);
            while let Some(&(index, row)) = rows.peek() {
                if row_page(row) != page {
                    break;
                }
                rows.next();
                if self.separators[index] {
                    content.rect(
                        left,
                        PAGE_HEIGHT - top_margin - (row.rect.center().y - top) - 0.5,
                        self.margins.width(),
                        1.0,
                    );
                    content.fill_nonzero();
                    continue;
                }
                for glyph in &row.glyphs {
                    if glyph.uv_rect.is_nothing() {
                        continue;
                    }
                    let font_id = &self.galley.job.sections[glyph.section_index as usize]
                        .format
                        .font_id;
                    let (_, faces) = fonts
                        .iter()
                        .find(|(family, _)| family == &font_id.family)
                        .ok_or("Export PDF : famille de police inconnue.")?;
                    let find = |ch| {
                        faces.iter().find_map(|(face, tweak)| {
                            face.glyph_index(ch).map(|id| (face, tweak, id))
                        })
                    };
                    let (face, tweak, id) = find(glyph.chr)
                        .or_else(|| find('◻'))
                        .or_else(|| find('?'))
                        .ok_or("Export PDF : caractère sans police disponible.")?;
                    let Some(bounds) = face.glyph_bounding_box(id) else {
                        continue;
                    };
                    let size = font_id.size;
                    let height = f32::from(face.ascender()) - f32::from(face.descender());
                    let pixel_scale = (size * self.pixels_per_point * tweak * height
                        / f32::from(face.units_per_em()))
                    .round()
                        / height;
                    let scale = pixel_scale / self.pixels_per_point;
                    // Match the atlas's rounded ink bounds, including fallback font offsets.
                    let x = left + glyph.pos.x + glyph.uv_rect.offset.x
                        - (f32::from(bounds.x_min) * pixel_scale).floor() / self.pixels_per_point;
                    let baseline = glyph.pos.y
                        + glyph.uv_rect.offset.y
                        + (f32::from(bounds.y_max) * pixel_scale).ceil() / self.pixels_per_point;
                    let y = PAGE_HEIGHT - top_margin - (baseline - top);
                    content
                        .save_state()
                        .transform([scale, 0.0, 0.0, scale, x, y]);
                    face.outline_glyph(
                        id,
                        &mut GlyphPath {
                            content: &mut content,
                            position: (0.0, 0.0),
                        },
                    );
                    content.fill_nonzero().restore_state();
                }
            }
            content.set_stroke_rgb(36.0 / 255.0, 45.0 / 255.0, 58.0 / 255.0);
            content.set_line_width(0.8);
            for frame in self.repeats.iter().filter(|frame| frame.page == page) {
                for [a, b] in frame.segments() {
                    content.move_to(left + a.x, PAGE_HEIGHT - top_margin - (a.y - top));
                    content.line_to(left + b.x, PAGE_HEIGHT - top_margin - (b.y - top));
                }
                content.stroke();
            }
            let mut compressed = ZlibEncoder::new(Vec::new(), Compression::default());
            compressed
                .write_all(&content.finish())
                .map_err(|e| e.to_string())?;
            let compressed = compressed.finish().map_err(|e| e.to_string())?;
            pdf.stream(content_id, &compressed)
                .filter(Filter::FlateDecode);
        }
        Ok(pdf.finish())
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = self.bytes()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        temp.write_all(&bytes).map_err(|e| e.to_string())?;
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        temp.persist(path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Export page ranges from the original pagination, without reflowing or
/// copying typography. Every song begins at a recognized page-start title.
struct Song {
    title: String,
    pages: Range<usize>,
}

pub struct MultiExport {
    export: Export,
    songs: Vec<Song>,
}

fn row_page(row: &egui::epaint::text::Row) -> usize {
    (row.rect.top() / (PAGE_HEIGHT + PAGE_GAP)).floor() as usize
}

impl MultiExport {
    pub fn new(
        ctx: &egui::Context,
        score: &partition::Partition,
        text: &str,
    ) -> Result<Self, String> {
        let export = Export::new(ctx, score, text)?;
        let mut starts = Vec::new();
        let mut previous_page = None;
        for (index, row) in export.galley.rows.iter().enumerate() {
            let page = row_page(row);
            if previous_page == Some(page) {
                continue;
            }
            previous_page = Some(page);
            if !score.is_centered_line(index) || score.is_separator(index) {
                continue;
            }
            let title = row.text();
            let title = title.trim();
            if !title.is_empty()
                && row
                    .glyphs
                    .iter()
                    .filter(|glyph| !glyph.chr.is_whitespace())
                    .all(|glyph| {
                        export.galley.job.sections[glyph.section_index as usize]
                            .format
                            .font_id
                            .size
                            == 20.0
                    })
            {
                starts.push((page, title.to_owned()));
            }
        }
        if starts.is_empty() {
            return Err("Aucun titre de morceau détecté : centrez la première ligne d'une page et donnez à son texte une taille de 20 pt.".into());
        }
        // Do not discard any pages preceding the first title.
        if starts[0].0 != 0 {
            starts.insert(0, (0, "Sans titre".into()));
        }
        let count = partition::page_count(&export.galley);
        let songs = starts
            .iter()
            .enumerate()
            .map(|(index, (start, title))| Song {
                title: title.clone(),
                pages: *start..starts.get(index + 1).map_or(count, |next| next.0),
            })
            .collect();
        Ok(Self { export, songs })
    }

    pub fn save(&self, directory: &Path) -> Result<Vec<PathBuf>, String> {
        let mut paths = Vec::new();
        for song in &self.songs {
            let result = self
                .export
                .bytes_for_pages(song.pages.clone())
                .and_then(|bytes| save_named_pdf(directory, &song.title, &bytes));
            match result {
                Ok(path) => paths.push(path),
                Err(error) => {
                    return Err(format!(
                        "Impossible d'exporter « {} » : {}. {} PDF déjà créé(s) dans le dossier choisi.",
                        song.title,
                        error,
                        paths.len()
                    ));
                }
            }
        }
        Ok(paths)
    }
}

/// Keep accents and ordinary punctuation, but prevent path traversal,
/// hidden names and characters rejected by common filesystems.
fn pdf_stem(title: &str) -> String {
    let name: String = title
        .chars()
        .map(|ch| {
            if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
                '-'
            } else {
                ch
            }
        })
        .collect();
    let name = name.trim_matches(|ch: char| ch.is_whitespace() || ch == '.');
    let mut end = name.len().min(200);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    let stem = name[..end].trim_end_matches(|ch: char| ch.is_whitespace() || ch == '.');
    if stem.is_empty() {
        "Sans titre".into()
    } else {
        stem.to_owned()
    }
}

fn save_named_pdf(directory: &Path, title: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let stem = pdf_stem(title);
    let mut temp = tempfile::NamedTempFile::new_in(directory).map_err(|e| e.to_string())?;
    temp.write_all(bytes).map_err(|e| e.to_string())?;
    temp.as_file().sync_all().map_err(|e| e.to_string())?;
    let mut number = 1;
    loop {
        let name = if number == 1 {
            format!("{stem}.pdf")
        } else {
            format!("{stem} ({number}).pdf")
        };
        let path = directory.join(name);
        match temp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
                temp = error.file;
                number += 1;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

struct GlyphPath<'a> {
    content: &'a mut Content,
    position: (f32, f32),
}

impl OutlineBuilder for GlyphPath<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.content.move_to(x, y);
        self.position = (x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.content.line_to(x, y);
        self.position = (x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (x0, y0) = self.position;
        self.content.cubic_to(
            x0 + (x1 - x0) * 2.0 / 3.0,
            y0 + (y1 - y0) * 2.0 / 3.0,
            x + (x1 - x) * 2.0 / 3.0,
            y + (y1 - y) * 2.0 / 3.0,
            x,
            y,
        );
        self.position = (x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.content.cubic_to(x1, y1, x2, y2, x, y);
        self.position = (x, y);
    }
    fn close(&mut self) {
        self.content.close_path();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_frame(test: impl FnOnce(&egui::Context)) {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut test = Some(test);
        let _ = ctx.run(Default::default(), |ctx| test.take().unwrap()(ctx));
    }

    #[test]
    fn exports_current_typography_and_pages_without_changing_the_score() {
        in_frame(|ctx| {
            let mut text = format!(
                "Été — accords ♯ ♭\nAm\tG\n{}",
                "Paroles et mélodie\n".repeat(90)
            );
            let mut score = partition::Partition::new(&text);
            score.resize(0.."Été — accords ♯ ♭".len(), 10.0, false);
            score.toggle_style(0.."Été".len(), false);
            score.toggle_style(0.."Été".len(), true);
            score.set_margins(
                Margins {
                    left: 20.0,
                    right: 10.0,
                    ..Default::default()
                },
                0..0,
            );
            score.toggle_center(0, 0..0);
            score.insert_separator(&mut text, 0, 0..0);
            score.set_repeat_count(0..text.len(), 12);
            let before = score.data();
            let export = Export::new(ctx, &score, &text).unwrap();
            assert!(partition::page_count(&export.galley) >= 2);
            assert!(export.galley.rows[0].rect.left() > 0.0);
            assert!(export.separators[1]);
            assert!(export.repeats.len() > 1);
            assert!(export.repeats[0].label);
            assert_eq!(export.repeats[0].count, 12);
            let bytes = export.bytes().unwrap();
            assert!(bytes.starts_with(b"%PDF-1.7"));
            assert!(bytes.ends_with(b"%%EOF"));
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("partition.pdf");
            export.save(&path).unwrap();
            assert_eq!(std::fs::read(path).unwrap(), bytes);
            assert_eq!(score.data(), before);
            assert!(
                export
                    .save(&directory.path().join("missing/partition.pdf"))
                    .is_err()
            );
        });
    }

    fn mark_title(score: &mut partition::Partition, text: &str, line: usize, size: f32) {
        let start = if line == 0 {
            0
        } else {
            text.match_indices('\n').nth(line - 1).unwrap().0 + 1
        };
        let end = start + text[start..].find('\n').unwrap_or(text.len() - start);
        score.resize(start..end, size - partition::DEFAULT_SIZE, false);
        score.toggle_center(start, start..start);
    }

    fn first_line_of_page(export: &Export, page: usize) -> usize {
        export
            .galley
            .rows
            .iter()
            .position(|row| row_page(row) == page)
            .unwrap()
    }

    #[test]
    fn multi_pdf_splits_only_at_centered_twenty_point_page_titles() {
        in_frame(|ctx| {
            let text = (0..220)
                .map(|line| format!("Morceau {line} — été\n"))
                .collect::<String>();
            let mut score = partition::Partition::new(&text);
            assert!(MultiExport::new(ctx, &score, &text).is_err());
            mark_title(&mut score, &text, 0, 20.0);
            mark_title(&mut score, &text, 2, 20.0); // Not the start of a page.
            let initial = Export::new(ctx, &score, &text).unwrap();
            let wrong_size = first_line_of_page(&initial, 1);
            mark_title(&mut score, &text, wrong_size, 19.0);
            let updated = Export::new(ctx, &score, &text).unwrap();
            let next_title = first_line_of_page(&updated, 2);
            mark_title(&mut score, &text, next_title, 20.0);
            let before = score.data();
            let multi = MultiExport::new(ctx, &score, &text).unwrap();
            let total = partition::page_count(&multi.export.galley);
            assert!(total > 2);
            assert_eq!(multi.songs.len(), 2);
            assert_eq!(multi.songs[0].title, "Morceau 0 — été");
            assert_eq!(multi.songs[0].pages, 0..2);
            assert_eq!(multi.songs[1].title, format!("Morceau {next_title} — été"));
            assert_eq!(multi.songs[1].pages, 2..total);

            let directory = tempfile::tempdir().unwrap();
            let files = multi.save(directory.path()).unwrap();
            assert_eq!(files.len(), 2);
            assert_eq!(files[0].file_name().unwrap(), "Morceau 0 — été.pdf");
            for (file, song) in files.iter().zip(&multi.songs) {
                let bytes = std::fs::read(file).unwrap();
                assert!(bytes.starts_with(b"%PDF-1.7"));
                let count = format!("/Count {}", song.pages.len());
                assert!(String::from_utf8_lossy(&bytes).contains(&count));
                assert_eq!(
                    bytes,
                    multi.export.bytes_for_pages(song.pages.clone()).unwrap()
                );
            }
            assert_eq!(score.data(), before);
        });
    }

    #[test]
    fn multi_pdf_preserves_untitled_intro_and_rejects_mixed_title_sizes() {
        in_frame(|ctx| {
            let text = "Café\n".repeat(150);
            let mut score = partition::Partition::new(&text);
            let initial = Export::new(ctx, &score, &text).unwrap();
            let line = first_line_of_page(&initial, 1);
            mark_title(&mut score, &text, line, 20.0);
            let multi = MultiExport::new(ctx, &score, &text).unwrap();
            assert_eq!(multi.songs.len(), 2);
            assert_eq!(multi.songs[0].title, "Sans titre");
            assert_eq!(multi.songs[0].pages, 0..1);
            assert_eq!(multi.songs[1].title, "Café");
            assert_eq!(multi.songs[1].pages.start, 1);
            let start = text.match_indices('\n').nth(line - 1).unwrap().0 + 1;
            score.resize(start..start + 1, -1.0, false);
            assert!(MultiExport::new(ctx, &score, &text).is_err());
        });
    }

    #[test]
    fn multi_pdf_names_are_safe_and_never_overwrite_existing_files() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("Été - Live.pdf");
        std::fs::write(&original, b"existing").unwrap();
        let second = save_named_pdf(directory.path(), "Été / Live", b"second").unwrap();
        let third = save_named_pdf(directory.path(), "Été / Live", b"third").unwrap();
        assert_eq!(second.file_name().unwrap(), "Été - Live (2).pdf");
        assert_eq!(third.file_name().unwrap(), "Été - Live (3).pdf");
        assert_eq!(std::fs::read(original).unwrap(), b"existing");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
        assert_eq!(std::fs::read(third).unwrap(), b"third");
        assert_eq!(pdf_stem("..."), "Sans titre");
        assert!(!pdf_stem("../A:B").contains('/'));
        let truncated = pdf_stem(&"é".repeat(200));
        assert_eq!(truncated.len(), 200);
        assert!(truncated.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn empty_score_has_one_page_and_overlong_lines_are_rejected() {
        in_frame(|ctx| {
            for text in ["", "\n\n", "été\n🦀\n\u{10ffff}"] {
                let score = partition::Partition::new(text);
                let export = Export::new(ctx, &score, text).unwrap();
                assert_eq!(partition::page_count(&export.galley), 1);
                assert!(!export.bytes().unwrap().is_empty());
            }
            let text = "W".repeat(200);
            let score = partition::Partition::new(&text);
            assert!(Export::new(ctx, &score, &text).is_err());
        });
    }
}
