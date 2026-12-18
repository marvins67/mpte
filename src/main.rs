mod chrome;
mod column;
mod document;
mod editor;
mod formatter;
mod outline;
mod partition;
mod partition_pdf;
mod search;
mod search_ui;
mod theme;

use document::Document;
use eframe::egui::{self, Color32, FontId, Key, Modifiers, RichText, ViewportCommand};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
};
use syntect::{
    easy::HighlightLines, highlighting::ThemeSet, parsing::SyntaxSet, util::LinesWithEndings,
};

type Id = u64;
#[derive(Debug, PartialEq)]
struct SyntaxKey {
    revision: u64,
    dark: bool,
    extension: String,
    font_size: f32,
}

#[derive(Default)]
struct EditorWindow {
    tabs: Vec<Id>,
    active: usize,
    closing: Option<Close>,
    search: search_ui::Panel,
    quick: search_ui::Quick,
    selection: std::ops::Range<usize>,
    jump: Option<(Id, std::ops::Range<usize>)>,
    title: String,
}
#[derive(Clone, Copy)]
enum Close {
    Tab(Id),
    Window,
    Quit,
}
enum Action {
    New,
    Open,
    Save(bool),
    Format,
    Detach,
    Select(usize),
    Close(Close),
    NewWindow,
    Find,
    QuickFind,
    Partition,
    PartitionSize(f32, bool),
    PartitionStyle(bool),
    PartitionMargins(partition::Margins),
    PartitionSeparator,
    PartitionCenter,
    PartitionRepeat,
    PartitionRepeatCount(u8),
    PartitionPdf,
    PartitionMultiPdf,
}
enum TaskResult {
    Format(FormatResult),
    Pdf(Result<(), String>),
}
struct FormatResult {
    id: Id,
    revision: u64,
    source: String,
    result: Result<String, String>,
    save: bool,
}
struct State {
    editor_font_size: f32,
    docs: BTreeMap<Id, Document>,
    windows: BTreeMap<Id, EditorWindow>,
    next: Id,
    error: Option<String>,
    syntax: SyntaxSet,
    themes: ThemeSet,
    quitting: bool,
    tx: mpsc::Sender<TaskResult>,
    rx: mpsc::Receiver<TaskResult>,
    busy: Vec<Id>,
    retired: Vec<Id>,
}

impl State {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let mut themes = ThemeSet::load_defaults();
        themes.themes.retain(|name, _| name == "base16-ocean.dark");
        themes.themes.insert("MPTE Light".into(), theme::syntax());
        let mut state = Self {
            editor_font_size: theme::EDITOR_FONT_SIZE,
            docs: BTreeMap::new(),
            windows: BTreeMap::new(),
            next: 1,
            error: None,
            syntax: SyntaxSet::load_defaults_newlines(),
            themes,
            quitting: false,
            tx,
            rx,
            busy: vec![],
            retired: vec![],
        };
        let mut window = EditorWindow::default();
        for path in std::env::args_os().skip(1) {
            state.open(&mut window, PathBuf::from(path));
        }
        if window.tabs.is_empty() {
            state.add(&mut window, Document::new());
        }
        state.windows.insert(0, window);
        state
    }
    fn id(&mut self) -> Id {
        let id = self.next;
        self.next += 1;
        id
    }
    fn add(&mut self, window: &mut EditorWindow, doc: Document) {
        let id = self.id();
        self.docs.insert(id, doc);
        window.tabs.push(id);
        window.active = window.tabs.len() - 1;
    }
    fn open(&mut self, window: &mut EditorWindow, path: PathBuf) {
        let path = path.canonicalize().unwrap_or(path);
        if let Some(id) = window
            .tabs
            .iter()
            .copied()
            .find(|id| self.docs[id].path.as_ref() == Some(&path))
        {
            self.remove_empty_untitled(window);
            window.active = window.tabs.iter().position(|tab| *tab == id).unwrap();
            return;
        }
        match Document::open(&path) {
            Ok(mut doc) => {
                if let Some(warning) = doc.partition_warning.take() {
                    self.error = Some(warning);
                }
                if let Some(index) = self.remove_empty_untitled(window) {
                    let id = self.id();
                    self.docs.insert(id, doc);
                    window.tabs.insert(index, id);
                    window.active = index;
                } else {
                    self.add(window, doc);
                }
            }
            Err(e) => self.error = Some(e),
        }
    }
    fn remove_empty_untitled(&mut self, window: &mut EditorWindow) -> Option<usize> {
        let id = *window.tabs.get(window.active)?;
        let doc = &self.docs[&id];
        if doc.path.is_some() || !doc.text.is_empty() || doc.dirty() {
            return None;
        }
        let index = window.active;
        window.tabs.remove(index);
        self.docs.remove(&id);
        self.retired.push(id);
        window.selection = 0..0;
        window.jump = None;
        Some(index)
    }
    fn save(&mut self, id: Id, save_as: bool) -> bool {
        let Some(path) = self.save_path(id, save_as) else {
            return false;
        };
        let doc = self.docs.get_mut(&id).unwrap();
        if doc.format_on_save {
            let extension = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("txt")
                .to_ascii_lowercase();
            match formatter::format(&doc.text, &extension) {
                Ok(text) => {
                    doc.text = text;
                    doc.revision += 1;
                }
                Err(e) => {
                    self.error = Some(e);
                    return false;
                }
            }
        }
        match doc.save(&path) {
            Ok(()) => true,
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }
    fn save_path(&self, id: Id, save_as: bool) -> Option<PathBuf> {
        let doc = &self.docs[&id];
        if save_as || doc.path.is_none() {
            let mut dialog = rfd::FileDialog::new().set_file_name(doc.title());
            if let Some(parent) = doc.path.as_ref().and_then(|p| p.parent()) {
                dialog = dialog.set_directory(parent);
            }
            dialog.save_file()
        } else {
            doc.path.clone()
        }
    }
    fn format(&mut self, id: Id, save: bool, ctx: &egui::Context) {
        if self.busy.contains(&id) {
            return;
        }
        let doc = &self.docs[&id];
        let (source, extension, revision) = (doc.text.clone(), doc.extension(), doc.revision);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.busy.push(id);
        let viewport = ctx.viewport_id();
        std::thread::spawn(move || {
            let result = formatter::format(&source, &extension);
            let _ = tx.send(TaskResult::Format(FormatResult {
                id,
                revision,
                source,
                result,
                save,
            }));
            ctx.request_repaint_of(viewport);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }
    fn repaint_windows(&self, ctx: &egui::Context) {
        ctx.request_repaint();
        for id in self.windows.keys() {
            ctx.request_repaint_of(if *id == 0 {
                egui::ViewportId::ROOT
            } else {
                egui::ViewportId::from_hash_of(*id)
            });
        }
    }
    fn receive(&mut self) -> bool {
        let mut received = false;
        while let Ok(message) = self.rx.try_recv() {
            received = true;
            let message = match message {
                TaskResult::Format(message) => message,
                TaskResult::Pdf(result) => {
                    if let Err(error) = result {
                        self.error = Some(format!("Export PDF : {error}"));
                    }
                    continue;
                }
            };
            self.busy.retain(|id| *id != message.id);
            let Some(doc) = self.docs.get_mut(&message.id) else {
                continue;
            };
            if doc.revision != message.revision || doc.text != message.source {
                self.error = Some("Le texte a changé pendant le formatage. Relancez le formatage ou l’enregistrement.".into());
                continue;
            }
            match message.result {
                Ok(text) => {
                    doc.text = text;
                    doc.revision += 1;
                    if message.save {
                        if let Some(path) = doc.path.clone() {
                            if let Err(error) = doc.save(&path) {
                                self.error = Some(error);
                            }
                        }
                    }
                }
                Err(error) => self.error = Some(error),
            }
        }
        received
    }

    fn export_partition(&mut self, id: Id, ctx: &egui::Context) {
        let doc = &self.docs[&id];
        let Some(score) = doc.partition.as_ref().filter(|p| p.active) else {
            return;
        };
        let export = match partition_pdf::Export::new(ctx, score, &doc.text) {
            Ok(export) => export,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let name = std::path::Path::new(&doc.title()).with_extension("pdf");
        let mut dialog = rfd::FileDialog::new()
            .set_title("Exporter la partition en PDF")
            .add_filter("Document PDF", &["pdf"])
            .set_file_name(name.to_string_lossy());
        if let Some(parent) = doc.path.as_ref().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(parent);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
        {
            self.error = Some("Choisissez un nom de fichier se terminant par .pdf.".into());
            return;
        }
        // Never replace a source file currently open in the editor, including aliases.
        if let Ok(target) = path.canonicalize() {
            if self
                .docs
                .values()
                .filter_map(|doc| doc.path.as_ref())
                .any(|source| source.canonicalize().is_ok_and(|source| source == target))
            {
                self.error = Some(
                    "Choisissez un autre nom pour ne pas remplacer un document ouvert.".into(),
                );
                return;
            }
        }
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let viewport = ctx.viewport_id();
        std::thread::spawn(move || {
            let result = (|| {
                export.save(&path)?;
                #[cfg(target_os = "macos")]
                {
                    let status = std::process::Command::new("open")
                        .arg(&path)
                        .status()
                        .map_err(|e| {
                            format!("Le PDF est enregistré, mais son ouverture a échoué : {e}")
                        })?;
                    if !status.success() {
                        return Err("Le PDF est enregistré, mais son ouverture automatique a échoué. Ouvrez-le depuis le Finder.".into());
                    }
                }
                Ok(())
            })();
            let _ = tx.send(TaskResult::Pdf(result));
            ctx.request_repaint_of(viewport);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }

    fn export_partition_multi(&mut self, id: Id, ctx: &egui::Context) {
        let doc = &self.docs[&id];
        let Some(score) = doc.partition.as_ref().filter(|p| p.active) else {
            return;
        };
        let export = match partition_pdf::MultiExport::new(ctx, score, &doc.text) {
            Ok(export) => export,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let mut dialog = rfd::FileDialog::new().set_title("Choisir le dossier des PDF par morceau");
        if let Some(parent) = doc.path.as_ref().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(parent);
        }
        let Some(directory) = dialog.pick_folder() else {
            return;
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let viewport = ctx.viewport_id();
        std::thread::spawn(move || {
            let result = (|| {
                let paths = export.save(&directory)?;
                #[cfg(target_os = "macos")]
                {
                    let status = std::process::Command::new("open")
                        .arg(&directory)
                        .status()
                        .map_err(|e| {
                            format!("Les {} PDF sont enregistrés, mais le dossier n'a pas pu être ouvert : {e}", paths.len())
                        })?;
                    if !status.success() {
                        return Err(format!(
                            "Les {} PDF sont enregistrés. Ouvrez le dossier depuis le Finder.",
                            paths.len()
                        ));
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = paths;
                Ok(())
            })();
            let _ = tx.send(TaskResult::Pdf(result));
            ctx.request_repaint_of(viewport);
            ctx.request_repaint_of(egui::ViewportId::ROOT);
        });
    }
}

fn layout(state: &State, text: &str, extension: &str, dark: bool) -> egui::text::LayoutJob {
    if text.is_empty() || text.len() > 2 * 1024 * 1024 {
        return egui::text::LayoutJob::simple(
            text.to_owned(),
            FontId::monospace(state.editor_font_size),
            if dark { Color32::WHITE } else { Color32::BLACK },
            f32::INFINITY,
        );
    }
    let mut job = egui::text::LayoutJob::default();
    let font = FontId::monospace(state.editor_font_size);
    let syntax = state
        .syntax
        .find_syntax_by_extension(extension)
        .unwrap_or_else(|| state.syntax.find_syntax_plain_text());
    let theme = &state.themes.themes[if dark {
        "base16-ocean.dark"
    } else {
        "MPTE Light"
    }];
    let mut highlighter = HighlightLines::new(syntax, theme);
    for line in LinesWithEndings::from(text) {
        match highlighter.highlight_line(line, &state.syntax) {
            Ok(ranges) => {
                for (style, segment) in ranges {
                    job.append(
                        segment,
                        0.0,
                        egui::TextFormat {
                            font_id: font.clone(),
                            color: Color32::from_rgb(
                                style.foreground.r,
                                style.foreground.g,
                                style.foreground.b,
                            ),
                            ..Default::default()
                        },
                    );
                }
            }
            Err(_) => job.append(
                line,
                0.0,
                egui::TextFormat {
                    font_id: font.clone(),
                    color: if dark { Color32::WHITE } else { Color32::BLACK },
                    ..Default::default()
                },
            ),
        }
    }
    job
}

fn search_highlight(job: &mut egui::text::LayoutJob, range: &std::ops::Range<usize>) {
    if range.is_empty() {
        return;
    }
    let mut sections = Vec::new();
    for section in &job.sections {
        let a = section.byte_range.start;
        let b = section.byte_range.end;
        let lo = a.max(range.start);
        let hi = b.min(range.end);
        if lo >= hi {
            sections.push(section.clone());
            continue;
        }
        if a < lo {
            let mut s = section.clone();
            s.byte_range = a..lo;
            sections.push(s);
        }
        let mut s = section.clone();
        s.byte_range = lo..hi;
        s.format.background = Color32::from_rgb(255, 223, 100);
        sections.push(s);
        if hi < b {
            let mut s = section.clone();
            s.byte_range = hi..b;
            sections.push(s);
        }
    }
    job.sections = sections;
}

fn draw(ctx: &egui::Context, state: &mut State, window_id: Id) {
    if state.quitting {
        return;
    }
    if state.receive() {
        state.repaint_windows(ctx);
    }
    let Some(mut window) = state.windows.remove(&window_id) else {
        return;
    };
    let mut actions = Vec::new();
    let active = window.tabs.get(window.active).copied();
    if ctx.input(|i| i.viewport().close_requested()) {
        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        actions.push(Action::Close(if window_id == 0 {
            Close::Quit
        } else {
            Close::Window
        }));
    }
    let previous_font_size = state.editor_font_size;
    if let Some(doc) = active.and_then(|id| state.docs.get_mut(&id)) {
        if let Some(partition) = &mut doc.partition {
            partition.sync(&doc.text, window.selection.clone());
        }
    }
    let partition_active = active.is_some_and(|id| state.docs[&id].partition_active());
    ctx.input_mut(|i| {
        use egui::gui_zoom::kb_shortcuts::{ZOOM_IN, ZOOM_IN_SECONDARY, ZOOM_OUT, ZOOM_RESET};

        if i.consume_shortcut(&ZOOM_IN) || i.consume_shortcut(&ZOOM_IN_SECONDARY) {
            if partition_active {
                actions.push(Action::PartitionSize(1.0, false));
            } else {
                state.editor_font_size =
                    (state.editor_font_size + 1.0).min(theme::MAX_EDITOR_FONT_SIZE);
            }
        }
        if i.consume_shortcut(&ZOOM_OUT) {
            if partition_active {
                actions.push(Action::PartitionSize(-1.0, false));
            } else {
                state.editor_font_size =
                    (state.editor_font_size - 1.0).max(theme::MIN_EDITOR_FONT_SIZE);
            }
        }
        if i.consume_shortcut(&ZOOM_RESET) {
            if partition_active {
                actions.push(Action::PartitionSize(0.0, true));
            } else {
                state.editor_font_size = theme::EDITOR_FONT_SIZE;
            }
        }
        for (modifiers, key, action) in [
            (
                Modifiers::COMMAND | Modifiers::SHIFT,
                Key::S,
                Action::Save(true),
            ),
            (
                Modifiers::COMMAND | Modifiers::SHIFT,
                Key::N,
                Action::NewWindow,
            ),
            (
                Modifiers::COMMAND | Modifiers::SHIFT,
                Key::F,
                Action::Format,
            ),
            (Modifiers::COMMAND, Key::N, Action::New),
            (Modifiers::COMMAND, Key::O, Action::Open),
            (Modifiers::COMMAND, Key::S, Action::Save(false)),
            (Modifiers::COMMAND, Key::F, Action::Find),
        ] {
            if i.consume_key(modifiers, key) {
                actions.push(action);
            }
        }
        if i.consume_key(Modifiers::COMMAND, Key::W) {
            if let Some(id) = active {
                actions.push(Action::Close(Close::Tab(id)));
            }
        }
        if i.consume_key(Modifiers::COMMAND, Key::Q) {
            actions.push(Action::Close(Close::Quit));
        }
    });
    if let Some(id) = active.filter(|_| partition_active) {
        let editor_id = egui::Id::new(("text", id));
        if ctx.memory(|m| m.has_focus(editor_id)) {
            ctx.input_mut(|i| {
                if i.consume_key(Modifiers::COMMAND, Key::B) {
                    actions.push(Action::PartitionStyle(false));
                }
                if i.consume_key(Modifiers::COMMAND, Key::I) {
                    actions.push(Action::PartitionStyle(true));
                }
            });
            let indent = if window.selection.is_empty() {
                None
            } else {
                ctx.input_mut(|i| {
                    if i.consume_key(Modifiers::SHIFT, Key::Tab) {
                        Some(false)
                    } else if i.consume_key(Modifiers::NONE, Key::Tab) {
                        Some(true)
                    } else {
                        None
                    }
                })
            };
            if let Some(forward) = indent {
                let doc = state.docs.get_mut(&id).unwrap();
                let partition = doc.partition.as_mut().unwrap();
                let range = if forward {
                    partition.indent(&mut doc.text, window.selection.clone())
                } else {
                    partition.outdent(&mut doc.text, window.selection.clone())
                };
                if let Some(range) = range {
                    window.selection = range.clone();
                    window.jump = Some((id, range));
                    doc.revision += 1;
                }
            }
            let undo = ctx.input_mut(|i| {
                if i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                    || i.consume_key(Modifiers::COMMAND, Key::Y)
                {
                    Some(true)
                } else if i.consume_key(Modifiers::COMMAND, Key::Z) {
                    Some(false)
                } else {
                    None
                }
            });
            if let Some(redo) = undo {
                let doc = state.docs.get_mut(&id).unwrap();
                if let Some(range) = doc.partition.as_mut().unwrap().undo(
                    &mut doc.text,
                    window.selection.clone(),
                    redo,
                ) {
                    window.jump = Some((id, range));
                    doc.revision += 1;
                }
            }
        }
    }
    if state.editor_font_size != previous_font_size {
        ctx.request_repaint();
        ctx.request_repaint_of(egui::ViewportId::ROOT);
        for id in state.windows.keys().filter(|&&id| id != 0) {
            ctx.request_repaint_of(egui::ViewportId::from_hash_of(id));
        }
    }
    chrome::toolbar(ctx, state, &window, &mut actions);
    chrome::partition_controls(ctx, state, &window, &mut actions);
    search_ui::quick_bar(ctx, state, &mut window, window_id, &mut actions);
    chrome::status(ctx, state, &window);
    if let Some(id) = active {
        let doc = &state.docs[&id];
        let title = format!(
            "{}{} — MPTE",
            doc.title(),
            if doc.display_dirty() { " •" } else { "" }
        );
        // Sending any viewport command requests another repaint, even an identical title.
        if window.title != title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            window.title = title;
        }
        let revision = doc.revision;
        let mut job = if let Some(partition) = doc.partition.as_ref().filter(|p| p.active) {
            partition.cached_layout(&doc.text)
        } else {
            let key = SyntaxKey {
                revision,
                dark: ctx.style().visuals.dark_mode,
                extension: doc.extension(),
                font_size: state.editor_font_size,
            };
            if let Some((_, job)) = doc
                .syntax_cache
                .as_ref()
                .filter(|(cached, _)| *cached == key)
            {
                job.clone()
            } else {
                let job = Arc::new(layout(state, &doc.text, &key.extension, key.dark));
                state.docs.get_mut(&id).unwrap().syntax_cache = Some((key, job.clone()));
                job
            }
        };
        window.quick.highlight(id, revision, &mut job);
        {
            if let Some((did, rev, range)) = &window.search.highlight {
                if *did == id && *rev == revision {
                    search_highlight(Arc::make_mut(&mut job), range);
                }
            }
        }
        let doc = state.docs.get_mut(&id).unwrap();
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(if partition_active {
                theme::BACKGROUND
            } else {
                Color32::WHITE
            }))
            .show(ctx, |ui| {
                let show_editor = if partition_active {
                    partition::show
                } else {
                    editor::show
                };
                show_editor(
                    ctx,
                    ui,
                    id,
                    doc,
                    job,
                    &mut window.selection,
                    &mut window.jump,
                );
            });
    } else {
        if window.title != "MPTE" {
            window.title = "MPTE".into();
            ctx.send_viewport_cmd(ViewportCommand::Title(window.title.clone()));
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Ouvrez un fichier ou créez un nouvel onglet.").size(18.0));
            });
        });
    }
    let dropped: Vec<_> = ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .filter_map(|f| f.path.clone())
            .collect()
    });
    if !dropped.is_empty() {
        ctx.request_repaint();
    }
    for path in dropped {
        state.open(&mut window, path);
    }
    if !actions.is_empty() {
        ctx.request_repaint();
        ctx.request_repaint_of(egui::ViewportId::ROOT);
    }
    for action in actions {
        let active = window.tabs.get(window.active).copied();
        match action {
            Action::New => state.add(&mut window, Document::new()),
            Action::Partition => {
                if let Some(id) = active {
                    state.docs.get_mut(&id).unwrap().toggle_partition();
                    ctx.memory_mut(|m| m.request_focus(egui::Id::new(("text", id))));
                }
            }
            Action::PartitionPdf => {
                if let Some(id) = active {
                    state.export_partition(id, ctx);
                }
            }
            Action::PartitionMultiPdf => {
                if let Some(id) = active {
                    state.export_partition_multi(id, ctx);
                }
            }
            Action::PartitionSize(delta, reset) => {
                if let Some(id) = active {
                    let doc = state.docs.get_mut(&id).unwrap();
                    if let Some(partition) = doc.partition.as_mut().filter(|p| p.active) {
                        partition.sync(&doc.text, window.selection.clone());
                        partition.resize(window.selection.clone(), delta, reset);
                        ctx.memory_mut(|m| m.request_focus(egui::Id::new(("text", id))));
                    }
                }
            }
            Action::PartitionStyle(italic) => {
                if let Some(id) = active {
                    let doc = state.docs.get_mut(&id).unwrap();
                    if let Some(partition) = doc.partition.as_mut().filter(|p| p.active) {
                        partition.sync(&doc.text, window.selection.clone());
                        partition.toggle_style(window.selection.clone(), italic);
                        ctx.memory_mut(|m| m.request_focus(egui::Id::new(("text", id))));
                    }
                }
            }
            Action::PartitionMargins(margins) => {
                if let Some(id) = active {
                    let doc = state.docs.get_mut(&id).unwrap();
                    if let Some(partition) = doc.partition.as_mut().filter(|p| p.active) {
                        partition.set_margins(margins, window.selection.clone());
                    }
                }
            }
            Action::PartitionRepeat | Action::PartitionRepeatCount(_) => {
                if let Some(id) = active {
                    let doc = state.docs.get_mut(&id).unwrap();
                    if let Some(partition) = doc.partition.as_mut().filter(|p| p.active) {
                        partition.sync(&doc.text, window.selection.clone());
                        if let Action::PartitionRepeatCount(count) = action {
                            partition.set_repeat_count(window.selection.clone(), count);
                        } else {
                            partition.toggle_repeat(window.selection.clone());
                            ctx.memory_mut(|m| m.request_focus(egui::Id::new(("text", id))));
                        }
                    }
                }
            }
            Action::PartitionSeparator | Action::PartitionCenter => {
                if let Some(id) = active {
                    let doc = state.docs.get_mut(&id).unwrap();
                    let caret = partition::caret(ctx, id, &doc.text);
                    if let Some(partition) = doc.partition.as_mut().filter(|p| p.active) {
                        partition.sync(&doc.text, window.selection.clone());
                        if matches!(action, Action::PartitionSeparator) {
                            if let Some(range) = partition.insert_separator(
                                &mut doc.text,
                                caret,
                                window.selection.clone(),
                            ) {
                                window.selection = range.clone();
                                window.jump = Some((id, range));
                                doc.revision += 1;
                            }
                        } else {
                            partition.toggle_center(caret, window.selection.clone());
                        }
                        ctx.memory_mut(|m| m.request_focus(egui::Id::new(("text", id))));
                    }
                }
            }
            Action::Open => {
                if let Some(paths) = rfd::FileDialog::new().pick_files() {
                    for path in paths {
                        state.open(&mut window, path);
                    }
                }
            }
            Action::Save(save_as) => {
                if let Some(id) = active {
                    if state.docs[&id].format_on_save && !save_as && state.docs[&id].path.is_some()
                    {
                        state.format(id, true, ctx);
                    } else {
                        state.save(id, save_as);
                    }
                }
            }
            Action::Format => {
                if let Some(id) = active {
                    state.format(id, false, ctx);
                }
            }
            Action::QuickFind => {
                let selected =
                    active.and_then(|id| state.docs[&id].text.get(window.selection.clone()));
                window.quick.show(selected);
            }
            Action::Find => {
                window.search.show_find(active, state, &window.selection);
            }
            Action::Select(index) => window.active = index,
            Action::Detach => {
                if let Some(id) = active {
                    window.tabs.remove(window.active);
                    window.active = window.active.saturating_sub(1);
                    let wid = state.id();
                    state.windows.insert(
                        wid,
                        EditorWindow {
                            tabs: vec![id],
                            ..Default::default()
                        },
                    );
                }
            }
            Action::NewWindow => {
                let wid = state.id();
                let mut w = EditorWindow::default();
                state.add(&mut w, Document::new());
                state.windows.insert(wid, w);
            }
            Action::Close(close) => window.closing = Some(close),
        }
    }
    search_ui::draw(ctx, state, &mut window, window_id);
    let mut remove_window = false;
    if let Some(close) = window.closing {
        let ids: Vec<Id> = match close {
            Close::Tab(id) => vec![id],
            Close::Window => window.tabs.clone(),
            Close::Quit => state.docs.keys().copied().collect(),
        };
        let dirty: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| state.docs.get(id).is_some_and(Document::dirty))
            .collect();
        let mut proceed = dirty.is_empty();
        if !proceed {
            egui::Window::new("Modifications non enregistrées")
                .title_bar(false)
                .frame(theme::dialog_frame())
                .default_width(560.0)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    if theme::dialog_header(ui, theme::Icon::File, "Modifications non enregistrées")
                    {
                        window.closing = None;
                    }
                    ui.label("Enregistrer les documents modifiés avant de fermer ?");
                    for id in &dirty {
                        ui.label(state.docs[id].title());
                    }
                    ui.horizontal(|ui| {
                        if theme::primary_button(ui, "Enregistrer et fermer").clicked() {
                            proceed = dirty.iter().all(|id| state.save(*id, false));
                        }
                        if ui.button("Ne pas enregistrer").clicked() {
                            proceed = true;
                        }
                        if ui.button("Annuler").clicked() {
                            window.closing = None;
                        }
                    });
                });
        }
        if proceed {
            if !matches!(close, Close::Quit) {
                for id in &ids {
                    state.docs.remove(id);
                    state.retired.push(*id);
                }
            }
            match close {
                Close::Tab(id) => {
                    window.tabs.retain(|i| *i != id);
                    window.active = window.active.min(window.tabs.len().saturating_sub(1));
                }
                Close::Window => {
                    remove_window = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                Close::Quit => {
                    state.quitting = true;
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Close);
                }
            }
            window.closing = None;
        }
    }
    if let Some(error) = state.error.clone() {
        egui::Window::new("MPTE — erreur")
            .id(egui::Id::new(("error-dialog", window_id)))
            .title_bar(false)
            .frame(theme::dialog_frame())
            .default_width(500.0)
            .max_width((ctx.screen_rect().width() - 24.0).max(300.0))
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                if theme::dialog_header(ui, theme::Icon::File, "Une erreur est survenue") {
                    state.error = None;
                }
                egui::Frame::NONE
                    .fill(theme::BACKGROUND)
                    .corner_radius(8)
                    .inner_margin(12)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(220.0)
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(error).wrap());
                            });
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::primary_button(ui, "OK").clicked() {
                            state.error = None;
                        }
                    });
                });
            });
    }
    if !remove_window {
        state.windows.insert(window_id, window);
    }
    for id in state.retired.drain(..) {
        ctx.data_mut(|data| {
            data.remove::<egui::text_edit::TextEditState>(egui::Id::new(("text", id)))
        });
    }
}

const FONT_SIZE_PREFERENCE: &str = "editor_font_size";

struct App {
    state: Arc<Mutex<State>>,
}

impl App {
    fn new(ctx: &egui::Context, storage: Option<&dyn eframe::Storage>) -> Self {
        theme::install(ctx);
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        ctx.set_zoom_factor(1.0);
        let mut state = State::new();
        if let Some(font_size) = storage
            .and_then(|storage| storage.get_string(FONT_SIZE_PREFERENCE))
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|size| {
                (theme::MIN_EDITOR_FONT_SIZE..=theme::MAX_EDITOR_FONT_SIZE).contains(size)
            })
            .or_else(|| {
                storage
                    .and_then(|storage| storage.get_string("zoom_factor"))
                    .and_then(|value| value.parse::<f32>().ok())
                    .filter(|zoom| (0.2..=5.0).contains(zoom))
                    .map(|zoom| {
                        (theme::EDITOR_FONT_SIZE * zoom)
                            .clamp(theme::MIN_EDITOR_FONT_SIZE, theme::MAX_EDITOR_FONT_SIZE)
                    })
            })
        {
            state.editor_font_size = font_size;
        }
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }
}

impl eframe::App for App {
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(
            FONT_SIZE_PREFERENCE,
            self.state.lock().unwrap().editor_font_size.to_string(),
        );
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BACKGROUND.to_normalized_gamma_f32()
    }
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let windows = {
            let mut state = self.state.lock().unwrap();
            draw(ctx, &mut state, 0);
            state
                .windows
                .iter()
                .filter(|(id, _)| **id != 0)
                .map(|(id, window)| (*id, window.title.clone()))
                .collect::<Vec<_>>()
        };
        for (id, title) in windows {
            let state = self.state.clone();
            ctx.show_viewport_deferred(
                egui::ViewportId::from_hash_of(id),
                egui::ViewportBuilder::default()
                    .with_title(title)
                    .with_inner_size([1000.0, 720.0])
                    .with_min_inner_size([540.0, 360.0]),
                move |ctx, _| {
                    let mut state = state.lock().unwrap();
                    draw(ctx, &mut state, id);
                },
            );
        }
    }
}

fn main() -> eframe::Result {
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1100.0, 760.0])
        .with_min_inner_size([540.0, 360.0]);
    // Keep the bundle's Dock icon instead of eframe's default runtime icon.
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_icon(egui::IconData::default());

    eframe::run_native(
        "MPTE",
        eframe::NativeOptions {
            viewport,
            persist_window: false,
            ..Default::default()
        },
        Box::new(|cc| Ok(Box::new(App::new(&cc.egui_ctx, cc.storage)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::Storage as _;

    fn idle_frame(
        ctx: &egui::Context,
        state: &mut State,
        window: Id,
        time: f64,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                focused: false,
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 760.0),
                )),
                ..Default::default()
            },
            |ctx| draw(ctx, state, window),
        )
    }

    #[test]
    fn idle_windows_stop_requesting_immediate_repaints_and_update_titles_on_changes() {
        for score in [false, true] {
            let ctx = egui::Context::default();
            theme::install(&ctx);
            let mut state = State::new();
            let id = state.windows[&0].tabs[0];
            if score {
                state.docs.get_mut(&id).unwrap().toggle_partition();
            }
            let dir = tempfile::tempdir().unwrap();
            state
                .docs
                .get_mut(&id)
                .unwrap()
                .save(&dir.path().join("test.txt"))
                .unwrap();
            for frame in 0..10 {
                let _ = idle_frame(&ctx, &mut state, 0, frame as f64);
            }
            let output = idle_frame(&ctx, &mut state, 0, 11.0);
            let viewport = &output.viewport_output[&egui::ViewportId::ROOT];
            assert!(viewport.repaint_delay > std::time::Duration::ZERO);
            assert!(
                !viewport
                    .commands
                    .iter()
                    .any(|command| matches!(command, ViewportCommand::Title(_)))
            );
            let doc = state.docs.get_mut(&id).unwrap();
            doc.text.push_str("nouveau");
            doc.revision += 1;
            let output = idle_frame(&ctx, &mut state, 0, 12.0);
            assert!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .iter()
                    .any(|command| {
                        matches!(command, ViewportCommand::Title(title) if title.contains('•'))
                    })
            );
        }
    }

    #[test]
    fn detached_windows_reuse_titles_and_closed_documents_release_layout_and_undo() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut state = State::new();
        let mut window = EditorWindow::default();
        state.add(&mut window, Document::new());
        let id = window.tabs[0];
        state.windows.insert(42, window);
        for frame in 0..10 {
            let _ = idle_frame(&ctx, &mut state, 42, frame as f64);
        }
        let output = idle_frame(&ctx, &mut state, 42, 11.0);
        assert!(
            !output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Title(_)))
        );
        let syntax = Arc::downgrade(&state.docs[&id].syntax_cache.as_ref().unwrap().1);
        editor::record_undo(&ctx, id, "ancien texte");
        assert!(egui::TextEdit::load_state(&ctx, egui::Id::new(("text", id))).is_some());
        state.windows.get_mut(&42).unwrap().closing = Some(Close::Tab(id));
        let _ = idle_frame(&ctx, &mut state, 42, 12.0);
        assert!(!state.docs.contains_key(&id));
        assert!(syntax.upgrade().is_none());
        assert!(egui::TextEdit::load_state(&ctx, egui::Id::new(("text", id))).is_none());
        assert_eq!(state.windows[&42].title, "Sans titre — MPTE");
        let _ = idle_frame(&ctx, &mut state, 42, 13.0);
        assert_eq!(state.windows[&42].title, "MPTE");
    }

    #[derive(Default)]
    struct TestStorage(BTreeMap<String, String>);

    impl eframe::Storage for TestStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.into(), value);
        }

        fn flush(&mut self) {}
    }

    fn font_size_shortcut(app: &App, ctx: &egui::Context, key: Key) -> egui::FullOutput {
        let input = egui::RawInput {
            modifiers: Modifiers::COMMAND,
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| draw(ctx, &mut app.state.lock().unwrap(), 0));
        ctx.run(egui::RawInput::default(), |ctx| {
            draw(ctx, &mut app.state.lock().unwrap(), 0)
        })
    }

    fn score_frame(
        app: &App,
        ctx: &egui::Context,
        width: f32,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 760.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| draw(ctx, &mut app.state.lock().unwrap(), 0),
        )
    }

    fn caption_position(output: &egui::FullOutput, caption: &str) -> egui::Pos2 {
        output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.job.text == caption => {
                    Some(t.pos + t.galley.size() / 2.0)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing caption: {caption}"))
    }

    fn score_click(app: &App, ctx: &egui::Context, pos: egui::Pos2) -> egui::FullOutput {
        let _ = score_frame(app, ctx, 1100.0, vec![egui::Event::PointerMoved(pos)]);
        let _ = score_frame(
            app,
            ctx,
            1100.0,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        let _ = score_frame(
            app,
            ctx,
            1100.0,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        );
        score_frame(app, ctx, 1100.0, vec![])
    }

    #[test]
    fn score_line_buttons_use_primary_caret_restore_focus_and_undo() {
        let ctx = egui::Context::default();
        let app = App::new(&ctx, None);
        let text = "été\n🦀 Am\nfin";
        let id = {
            let mut state = app.state.lock().unwrap();
            state.error = None;
            let id = state.windows[&0].tabs[0];
            let doc = state.docs.get_mut(&id).unwrap();
            doc.text = text.into();
            doc.toggle_partition();
            id
        };
        let editor_id = egui::Id::new(("text", id));
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let mut edit = egui::TextEdit::load_state(&ctx, editor_id).unwrap();
        edit.cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(6),
            )));
        edit.store(&ctx, editor_id);
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let output = score_frame(&app, &ctx, 1100., vec![]);
        let output = score_click(&app, &ctx, caption_position(&output, "Centrer"));
        {
            let state = app.state.lock().unwrap();
            let doc = &state.docs[&id];
            let score = doc.partition.as_ref().unwrap();
            assert!(!score.is_centered(0));
            assert!(score.is_centered(6));
            assert!(!score.is_centered(text.len()));
            assert_eq!(doc.text, text);
        }
        assert!(ctx.memory(|m| m.has_focus(editor_id)));
        let output = score_click(&app, &ctx, caption_position(&output, "Centrer"));
        assert!(
            !app.state.lock().unwrap().docs[&id]
                .partition
                .as_ref()
                .unwrap()
                .is_centered(6)
        );
        let output = score_click(&app, &ctx, caption_position(&output, "Séparation"));
        {
            let state = app.state.lock().unwrap();
            assert_eq!(state.docs[&id].text, "été\n🦀 Am\n─\nfin");
            assert_eq!(
                partition::caret(&ctx, id, &state.docs[&id].text),
                "été\n🦀 Am\n─\n".len()
            );
        }
        assert!(ctx.memory(|m| m.has_focus(editor_id)));
        // The rule is an actual full-width row in the TextEdit geometry.
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text.contains('─') && t.galley.rows[2].rect.width() == partition::CONTENT_WIDTH)));
        let _ = score_frame(
            &app,
            &ctx,
            1100.,
            vec![egui::Event::Key {
                key: Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            }],
        );
        assert_eq!(app.state.lock().unwrap().docs[&id].text, text);
        // The wrapped panel needs a frame to settle after a viewport resize.
        let _ = score_frame(&app, &ctx, 540., vec![]);
        let narrow = score_frame(&app, &ctx, 540., vec![]);
        for caption in ["Centrer", "Séparation"] {
            let pos = caption_position(&narrow, caption);
            assert!(pos.x > 0.0 && pos.x < 540.0);
            assert!(pos.y < 250.0);
        }
        // Reverse the selection: the active caret is now on the first line.
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let mut edit = egui::TextEdit::load_state(&ctx, editor_id).unwrap();
        edit.cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(6),
                egui::text::CCursor::new(0),
            )));
        edit.store(&ctx, editor_id);
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let output = score_frame(&app, &ctx, 1100., vec![]);
        let _ = score_click(&app, &ctx, caption_position(&output, "Centrer"));
        let state = app.state.lock().unwrap();
        let score = state.docs[&id].partition.as_ref().unwrap();
        assert!(score.is_centered(0));
        assert!(!score.is_centered(6));
    }

    #[test]
    fn score_button_selection_typography_focus_undo_and_narrow_layout() {
        let ctx = egui::Context::default();
        let app = App::new(&ctx, None);
        let text = format!(
            "Café 🦀 accords\n{}\n{}",
            "Am ".repeat(40),
            "G\n".repeat(80)
        );
        let id = {
            let mut state = app.state.lock().unwrap();
            // The Rust test runner passes arguments that State::new treats as paths.
            state.error = None;
            let id = state.windows[&0].tabs[0];
            state.docs.get_mut(&id).unwrap().text = text.clone();
            id
        };
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let normal = score_frame(&app, &ctx, 1100., vec![]);
        let output = score_click(&app, &ctx, caption_position(&normal, "Partition"));
        assert!(app.state.lock().unwrap().docs[&id].partition_active());
        assert!(ctx.memory(|m| m.has_focus(egui::Id::new(("text", id)))));
        {
            let state = app.state.lock().unwrap();
            assert!(state.docs[&id].partition_pages >= 2);
            assert_eq!(state.docs[&id].partition_overflow, 1);
        }
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.job.text == text && t.galley.job.sections.iter().all(|s| s.format.font_id.family == partition::font_family()))));
        // A Unicode selection in the actual TextEdit state, followed by a toolbar click.
        let editor_id = egui::Id::new(("text", id));
        let mut edit = egui::TextEdit::load_state(&ctx, editor_id).unwrap();
        edit.cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(4),
            )));
        edit.store(&ctx, editor_id);
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let output = score_frame(&app, &ctx, 1100., vec![]);
        let _ = score_click(&app, &ctx, caption_position(&output, "A+"));
        {
            let state = app.state.lock().unwrap();
            assert_eq!(
                state.docs[&id]
                    .partition
                    .as_ref()
                    .unwrap()
                    .selection_size(0..5),
                "15 pt"
            );
            assert_eq!(
                state.docs[&id]
                    .partition
                    .as_ref()
                    .unwrap()
                    .selection_size(5..text.len()),
                "14 pt"
            );
            assert_eq!(state.editor_font_size, theme::EDITOR_FONT_SIZE);
            assert_eq!(state.docs[&id].text, text);
        }
        assert!(ctx.memory(|m| m.has_focus(editor_id)));
        let _ = font_size_shortcut(&app, &ctx, Key::Plus);
        assert_eq!(
            app.state.lock().unwrap().docs[&id]
                .partition
                .as_ref()
                .unwrap()
                .selection_size(0..5),
            "16 pt"
        );
        let _ = score_frame(
            &app,
            &ctx,
            1100.,
            vec![egui::Event::Key {
                key: Key::Z,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            }],
        );
        assert_eq!(
            app.state.lock().unwrap().docs[&id]
                .partition
                .as_ref()
                .unwrap()
                .selection_size(0..5),
            "15 pt"
        );
        for _ in 0..3 {
            let _ = score_frame(&app, &ctx, 540., vec![]);
        }
        let narrow = score_frame(&app, &ctx, 540., vec![]);
        assert!(narrow.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "A+" && s.clip_rect.right() <= 540.)));
        assert!(narrow.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "Exporter PDF…" && s.clip_rect.contains_rect(egui::Rect::from_min_size(t.pos, t.galley.size())))));
        assert!(narrow.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "Exporter multi-PDF…" && s.clip_rect.contains_rect(egui::Rect::from_min_size(t.pos, t.galley.size())))));
        assert_eq!(ctx.zoom_factor(), 1.0);
        let _ = score_frame(&app, &ctx, 1100., vec![]);
        let output = score_frame(&app, &ctx, 1100., vec![]);
        let _ = score_click(&app, &ctx, caption_position(&output, "Partition"));
        assert!(!app.state.lock().unwrap().docs[&id].partition_active());
        let _ = font_size_shortcut(&app, &ctx, Key::Plus);
        assert_eq!(
            app.state.lock().unwrap().editor_font_size,
            theme::EDITOR_FONT_SIZE + 1.0
        );
    }

    #[test]
    fn font_size_shortcuts_are_saved_without_zooming_or_restoring_documents() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, None);
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("document.txt");
        std::fs::write(&path, "Document ouvert avant de quitter").unwrap();
        {
            let mut state = app.state.lock().unwrap();
            let mut window = state.windows.remove(&0).unwrap();
            state.open(&mut window, path);
            assert!(state.docs[&window.tabs[window.active]].path.is_some());
            state.windows.insert(0, window);
        }

        let body_font = ctx.style().text_styles[&egui::TextStyle::Body].clone();
        let _ = font_size_shortcut(&app, &ctx, Key::Plus);
        let _ = font_size_shortcut(&app, &ctx, Key::Plus);
        let output = font_size_shortcut(&app, &ctx, Key::Minus);
        assert_eq!(ctx.zoom_factor(), 1.0);
        assert_eq!(ctx.style().text_styles[&egui::TextStyle::Body], body_font);
        assert_eq!(app.state.lock().unwrap().editor_font_size, 15.0);
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.job.text == "Document ouvert avant de quitter"
                    && text.galley.job.sections.iter().all(|section| section.format.font_id.size == 15.0))
        }));

        let mut storage = TestStorage::default();
        eframe::App::save(&mut app, &mut storage);
        assert_eq!(storage.0.len(), 1);
        assert_eq!(
            storage.get_string(FONT_SIZE_PREFERENCE).as_deref(),
            Some("15")
        );
        assert!(!eframe::App::persist_egui_memory(&app));

        let restored_ctx = egui::Context::default();
        let mut restored = App::new(&restored_ctx, Some(&storage));
        let _ = restored_ctx.run(egui::RawInput::default(), |_| {});
        assert_eq!(restored_ctx.zoom_factor(), 1.0);
        assert_eq!(restored.state.lock().unwrap().editor_font_size, 15.0);
        {
            let state = restored.state.lock().unwrap();
            assert_eq!(state.docs.len(), 1);
            let doc = state.docs.values().next().unwrap();
            assert!(doc.path.is_none());
            assert!(doc.text.is_empty());
        }

        let _ = font_size_shortcut(&restored, &restored_ctx, Key::Num0);
        eframe::App::save(&mut restored, &mut storage);
        let reset_ctx = egui::Context::default();
        let reset = App::new(&reset_ctx, Some(&storage));
        assert_eq!(
            reset.state.lock().unwrap().editor_font_size,
            theme::EDITOR_FONT_SIZE
        );
    }

    #[test]
    fn invalid_font_size_preferences_use_the_default() {
        for value in ["", "invalide", "NaN", "inf", "-1", "0", "7.9", "72.1"] {
            let storage = TestStorage(BTreeMap::from([(
                FONT_SIZE_PREFERENCE.into(),
                value.into(),
            )]));
            let ctx = egui::Context::default();
            let app = App::new(&ctx, Some(&storage));
            assert_eq!(
                app.state.lock().unwrap().editor_font_size,
                theme::EDITOR_FONT_SIZE,
                "{value}"
            );
        }
    }

    #[test]
    fn legacy_zoom_is_converted_to_font_size_and_new_preferences_take_precedence() {
        let mut storage = TestStorage(BTreeMap::from([("zoom_factor".into(), "1.5".into())]));
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Some(&storage));
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        assert_eq!(ctx.zoom_factor(), 1.0);
        assert_eq!(app.state.lock().unwrap().editor_font_size, 21.0);
        eframe::App::save(&mut app, &mut storage);
        storage.set_string("zoom_factor", "2".into());
        let restored = App::new(&egui::Context::default(), Some(&storage));
        assert_eq!(restored.state.lock().unwrap().editor_font_size, 21.0);
    }

    #[test]
    fn font_size_shortcuts_respect_limits_and_accept_equals() {
        let ctx = egui::Context::default();
        let app = App::new(&ctx, None);
        app.state.lock().unwrap().editor_font_size = theme::MAX_EDITOR_FONT_SIZE;
        let _ = font_size_shortcut(&app, &ctx, Key::Equals);
        assert_eq!(
            app.state.lock().unwrap().editor_font_size,
            theme::MAX_EDITOR_FONT_SIZE
        );
        app.state.lock().unwrap().editor_font_size = theme::MIN_EDITOR_FONT_SIZE;
        let _ = font_size_shortcut(&app, &ctx, Key::Minus);
        assert_eq!(
            app.state.lock().unwrap().editor_font_size,
            theme::MIN_EDITOR_FONT_SIZE
        );
        let _ = font_size_shortcut(&app, &ctx, Key::Equals);
        assert_eq!(
            app.state.lock().unwrap().editor_font_size,
            theme::MIN_EDITOR_FONT_SIZE + 1.0
        );
        assert_eq!(ctx.zoom_factor(), 1.0);
    }

    fn render(state: &mut State) {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 760.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| draw(ctx, state, 0));
    }
    #[test]
    fn dirty_tab_close_waits_for_confirmation() {
        let mut state = State::new();
        let id = state.windows[&0].tabs[0];
        state.docs.get_mut(&id).unwrap().text = "À conserver".into();
        state.windows.get_mut(&0).unwrap().closing = Some(Close::Tab(id));
        render(&mut state);
        assert!(state.docs.contains_key(&id));
        assert!(state.windows[&0].closing.is_some());
    }
    #[test]
    fn clean_tab_closes_and_empty_window_renders() {
        let mut state = State::new();
        let id = state.windows[&0].tabs[0];
        state.windows.get_mut(&0).unwrap().closing = Some(Close::Tab(id));
        render(&mut state);
        assert!(!state.docs.contains_key(&id));
        render(&mut state);
    }
    #[test]
    fn stale_formatter_result_never_overwrites_edits() {
        let mut state = State::new();
        let id = state.windows[&0].tabs[0];
        state.docs.get_mut(&id).unwrap().text = "Nouvelle saisie".into();
        state
            .tx
            .send(TaskResult::Format(FormatResult {
                id,
                revision: 0,
                source: "Ancienne saisie".into(),
                result: Ok("Résultat périmé".into()),
                save: true,
            }))
            .unwrap();
        state.receive();
        assert_eq!(state.docs[&id].text, "Nouvelle saisie");
        assert!(state.error.is_some());
    }
    #[test]
    fn syntax_layout_preserves_every_character() {
        let mut state = State::new();
        state.editor_font_size = 24.0;
        for (ext, text) in [
            ("json", "{\"été\":1}\n"),
            ("xml", "<p>été</p>\n"),
            ("html", "<b>été</b>\n"),
            ("java", "class A { int n = 1; }\n"),
        ] {
            let job = layout(&state, text, ext, false);
            assert_eq!(job.text, text);
            assert!(job.sections.len() > 1, "Coloration manquante pour {ext}");
            assert!(
                job.sections
                    .iter()
                    .all(|section| section.format.font_id.size == 24.0)
            );
        }
        for text in [String::new(), "texte".repeat(500_000)] {
            let job = layout(&state, &text, "txt", false);
            assert_eq!(job.text, text);
            assert!(!job.sections.is_empty());
            assert!(
                job.sections
                    .iter()
                    .all(|section| section.format.font_id.size == 24.0)
            );
        }
    }
    #[test]
    fn shifted_new_shortcut_creates_window_instead_of_tab() {
        let mut state = State::new();
        let before = state.windows[&0].tabs.len();
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::N,
                physical_key: Some(Key::N),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND | Modifiers::SHIFT,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| draw(ctx, &mut state, 0));
        assert_eq!(state.windows.len(), 2);
        assert_eq!(state.windows[&0].tabs.len(), before);
    }
    #[test]
    fn command_f_opens_search_without_modifying_document() {
        let mut state = State::new();
        let id = state.windows[&0].tabs[0];
        let before = state.docs[&id].text.clone();
        let ctx = egui::Context::default();
        let _ = ctx.run(
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: Key::F,
                    physical_key: Some(Key::F),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::COMMAND,
                }],
                ..Default::default()
            },
            |ctx| draw(ctx, &mut state, 0),
        );
        assert!(state.windows[&0].search.open);
        assert_eq!(state.docs[&id].text, before);
    }
    #[test]
    fn opening_file_replaces_active_empty_untitled_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "contenu").unwrap();
        let mut state = State::new();
        let mut window = state.windows.remove(&0).unwrap();
        let placeholder = window.tabs[0];
        state.add(&mut window, Document::new());
        let other = window.tabs[1];
        window.active = 0;
        state.open(&mut window, path);
        assert_eq!(window.tabs.len(), 2);
        assert_eq!(window.active, 0);
        assert!(!state.docs.contains_key(&placeholder));
        assert_eq!(window.tabs[1], other);
        assert_eq!(state.docs[&window.tabs[0]].text, "contenu");
    }
    #[test]
    fn failed_open_and_nonempty_or_saved_documents_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "contenu").unwrap();
        let mut state = State::new();
        let mut window = state.windows.remove(&0).unwrap();
        let placeholder = window.tabs[0];
        state.open(&mut window, dir.path().join("missing.txt"));
        assert_eq!(window.tabs, vec![placeholder]);
        assert!(state.docs.contains_key(&placeholder));
        state.docs.get_mut(&placeholder).unwrap().text = " ".into();
        state.open(&mut window, path.clone());
        assert_eq!(window.tabs.len(), 2);
        assert_eq!(state.docs[&placeholder].text, " ");
        let saved = window.tabs[1];
        state.docs.get_mut(&saved).unwrap().text.clear();
        let another = dir.path().join("another.txt");
        std::fs::write(&another, "autre").unwrap();
        state.open(&mut window, another);
        assert_eq!(window.tabs.len(), 3);
        assert!(state.docs.contains_key(&saved));
    }
    #[test]
    fn reopening_existing_file_removes_active_empty_untitled_without_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        std::fs::write(&path, "contenu").unwrap();
        let mut state = State::new();
        let mut window = state.windows.remove(&0).unwrap();
        state.open(&mut window, path.clone());
        let file = window.tabs[0];
        state.add(&mut window, Document::new());
        let placeholder = window.tabs[1];
        state.open(&mut window, path);
        assert_eq!(window.tabs, vec![file]);
        assert_eq!(window.active, 0);
        assert!(!state.docs.contains_key(&placeholder));
    }
}
