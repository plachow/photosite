//! PhotoSite.
//!
//! This crate is the only one that knows about egui and about the GPU.
//! Everything else — the catalogue, paths, settings, themes, tasks, commands
//! — lives in the core and can be tested without a window.
//!
//! There are no constants here affecting looks or behaviour. It all comes
//! from [`Settings`], because what is hard-wired cannot be configured — and
//! what cannot be configured gets rewritten sooner or later.

// No console. An installed application that opens a black rectangle beside
// its own window looks broken; `startup::first` lends the process the
// terminal's console back when it was started from one.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod batch;
mod clipboard;
mod compare;
mod describe;
mod dialog;
mod docks;
mod drag;
mod editor;
mod files;
mod filter;
mod grid;
mod icon;
mod info;
mod instance;
mod list;
mod menu;
mod menubar;
mod paste_key;
mod people;
mod picker;
mod settings;
mod shell;
mod startup;
mod status;
mod theme;
mod updates;

use anyhow::Result;
use eframe::egui;
use photosite_core::catalog::NewPhoto;
use photosite_core::commands::{Bindings, Group, Scope, Shortcut};
use photosite_core::compare::Compare;
use photosite_core::domain::{ColorLabel, Flag, Photo, PhotoId, Sort, SortField};
use photosite_core::filter::{Facets, Filter};
use photosite_core::history::History;
use photosite_core::settings::{
    Gallery, Settings, TILE_STEPS, nearest_tile_step, next_tile_step, tile_size_limits,
};
use photosite_core::transfer::Mode;
use photosite_core::{
    Catalog, FileIdentity, Paths, commands, diagnostics, docks as layout, i18n, jobs, t,
    theme as palettes,
};
use photosite_image as img;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// What is wanted from an image. The order is also the priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Want {
    /// The EXIF thumbnail: blurry, but immediate.
    Quick,
    Thumb,
    Preview,
    /// For the comparison, where somebody looks at a hundred per cent to
    /// decide which frame is the sharp one. Only ever asked for the two to
    /// four photographs being compared, which is what makes it affordable.
    Close,
    /// A photograph the People window is cutting face chips out of. One
    /// decode serves every face on it, however many that is.
    Face,
}

pub type Key = (PathBuf, Want);

/// Something only the system can show, asked for from the tile's menu.
///
/// Both are modal: they run a message loop of their own and nothing is
/// drawn until they close. So they wait until the menu that asked for them
/// has gone from the screen, or it stays painted behind them.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShellAsk {
    /// The menu Explorer would show for these.
    Menu(Vec<PathBuf>),
    /// The system's dialog for choosing a program to open this with.
    ChooseApp(PathBuf),
}

/// What somebody answered when a pasted picture was about to close unsaved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closing {
    /// Save it first, then close it.
    Save,
    /// Close it and let the picture go.
    Discard,
    /// Leave it open, and the window with it.
    Cancel,
}

/// A copy or a move running on a thread of its own, and what to do once it
/// is over.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Transferring {
    task: u64,
    mode: Mode,
    into: PathBuf,
    /// Remember the folder for the dialog and the menu. Not after a paste:
    /// the folder pasted into is the one already open.
    remember: bool,
    /// A paste of something cut: once it has arrived, the cut is spent.
    spends_cut: bool,
}

/// A finished image waiting to be uploaded to the GPU.
pub struct Pixels {
    pub size: [usize; 2],
    pub rgb: Vec<u8>,
}

impl std::fmt::Debug for Pixels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pixels").field("size", &self.size).finish()
    }
}

fn main() -> Result<()> {
    startup::first();

    let mut args = std::env::args().skip(1);
    let mut data: Option<PathBuf> = None;
    let mut verbose = false;
    let mut selftest = false;
    let mut language: Option<String> = None;
    let mut shot: Option<PathBuf> = None;
    let mut reset = false;
    let mut open_settings = false;
    let mut open_filter = false;
    let mut open_people = false;
    let mut open_batch = false;
    let mut open_describe = false;
    let mut open_editor = false;
    let mut compare = 0usize;
    let mut search: Option<String> = None;
    let mut folder: Option<PathBuf> = None;
    let mut on: Option<std::ffi::OsString> = None;
    // The photograph or folder named on the command line, as it was named:
    // what a second start hands to the first.
    let mut given: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data" => data = args.next().map(PathBuf::from),
            "--verbose" | "-v" => verbose = true,
            "--selftest" => selftest = true,
            "--lang" => language = args.next(),
            "--shot" => shot = args.next().map(PathBuf::from),
            "--reset-settings" => reset = true,
            "--open-settings" => open_settings = true,
            "--open-filter" => open_filter = true,
            // The same reason as `--open-filter`: a window that normally
            // needs a key can be opened from a command line, which is what
            // makes it possible to look at one without a hand on the
            // keyboard.
            "--open-people" => open_people = true,
            "--open-batch" => open_batch = true,
            "--open-describe" => open_describe = true,
            "--open-editor" => open_editor = true,
            // Opens straight into a comparison of the first few. Like
            // `--open-filter`, it exists so that a view which normally needs
            // a selection and a key can be seen from a command line.
            "--compare" => compare = args.next().and_then(|n| n.parse().ok()).unwrap_or(2),
            // Start already narrowed. The filter is not saved between
            // runs on purpose, so this is the only way to open on one.
            "--search" => search = args.next(),
            // A folder opens the gallery on it. A photograph opens the
            // folder it is in, standing on that photograph, and the
            // photograph itself in a tab — which is what "open with" from a
            // file manager means: look at this one.
            other => {
                let path = PathBuf::from(other);
                given = Some(path.clone());
                if path.is_file() {
                    on = path.file_name().map(|name| name.to_os_string());
                    folder = path.parent().map(Path::to_path_buf);
                } else {
                    folder = Some(path);
                }
            }
        }
    }

    let paths = Paths::resolve(data.as_deref())?;
    paths.ensure()?;

    // One PhotoSite per catalogue. Asked before the log is opened and the
    // settings are read, because a start that is only passing a photograph
    // on must not write to either. See [`instance`].
    let claimed = instance::claim(&paths.data);
    if let Ok(instance::Claim::Taken) = claimed {
        instance::hand_over(&paths.data, given.as_deref())?;
        return Ok(());
    }

    // On this thread, which is the one the window will run on.
    paste_key::listen();
    let _logging = diagnostics::start(&paths, verbose);
    diagnostics::install_panic_hook(&paths);
    tracing::info!(verze = photosite_core::VERSION, "start");
    let instance = match claimed {
        Ok(instance::Claim::First(instance)) => Some(instance),
        Ok(instance::Claim::Taken) => None,
        // A catalogue on a drive that will not lock files: run all the
        // same. Two windows over it are a risk; no window at all is a
        // certainty.
        Err(error) => {
            tracing::warn!(%error, "the catalogue cannot be locked; a second start would open beside this one");
            None
        }
    };

    let mut settings = Settings::load(&paths);
    if reset {
        settings.reset_all();
        settings.save(&paths)?;
        tracing::info!("settings returned to their defaults");
    }

    i18n::set_language(&i18n::negotiate(
        language.as_deref().or(Some(&settings.appearance.language)),
    ));
    // So that a finishing time reads as the clock on the wall and not as
    // UTC. Asked once: a run that crosses a daylight-saving change gets its
    // finishing time an hour out, which is a smaller wrong than asking the
    // operating system about time zones on every frame.
    photosite_core::time::set_local_offset(i64::from(
        chrono::Local::now().offset().local_minus_utc(),
    ));

    // Not `with_maximized`, deliberately. eframe keeps the window hidden
    // until the first frame is painted, so that nothing blank is shown; but
    // on Windows, winit maximizes with `ShowWindow(SW_MAXIMIZE)`, which
    // shows the window whatever the hidden flag says. A maximized start
    // therefore flashed an empty window for as long as it took to get to
    // the first frame. The window is created at its remembered size instead
    // and asked to maximize from the first frame, see [`App::start`].
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([settings.window.width as f32, settings.window.height as f32])
        .with_min_inner_size([900.0, 600.0])
        .with_title("PhotoSite")
        .with_icon(icon::data());
    if let (Some(x), Some(y)) = (settings.window.x, settings.window.y) {
        viewport = viewport.with_position([x as f32, y as f32]);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "PhotoSite",
        options,
        Box::new(move |cc| {
            icon::adopt(cc);
            let mut app = App::new(paths, settings);
            app.arrivals = instance
                .as_ref()
                .map(|instance| instance.listen(cc.egui_ctx.clone()));
            app.instance = instance;
            app.selftest = selftest;
            app.shot = shot;
            app.show_settings = open_settings;
            app.show_filter = open_filter;
            app.people.open = open_people;
            app.people.stale = open_people;
            if open_batch {
                batch::open(&mut app);
            }

            if open_describe {
                describe::open(&mut app);
            }
            // The filter first: narrowing the gallery rebuilds the
            // selection, so choosing tiles before it means choosing tiles
            // that are about to be let go of.
            if let Some(search) = search {
                app.set_filter(photosite_core::filter::Filter {
                    search,
                    ..Default::default()
                });
            }

            // The folder is not opened here. Walking it and writing it to
            // the catalogue takes the better part of a second on a big one,
            // and this closure runs before anything has been painted: the
            // window would stand empty for all of it. It waits for the
            // first frame instead, see [`App::start`].
            let folder = folder
                .or_else(|| app.settings.gallery.last_folder.as_ref().map(PathBuf::from))
                .filter(|folder| folder.is_dir());
            app.startup = Some(Startup {
                folder,
                on,
                compare,
                open_editor,
                maximize: app.settings.window.maximized,
            });
            app.dress(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow::anyhow!("the window could not be opened: {error}"))
}

/// What the folder dialog is being asked for. The dialog is the same one;
/// only what becomes of the answer differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wanted {
    ToOpen,
    ToCopyInto,
    ToMoveInto,
    /// Where a batch conversion puts its output.
    ToConvertInto,
    /// Where the pasted picture with this number is saved.
    ToSaveAs(usize),
}

/// A node of the folder tree. Children are loaded only on expansion.
pub struct Node {
    pub path: PathBuf,
    pub name: String,
    pub expanded: bool,
    pub children: Option<Vec<Node>>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node").field("path", &self.path).finish()
    }
}

impl Node {
    fn new(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        Self {
            path,
            name,
            expanded: false,
            children: None,
        }
    }

    pub fn load_children(&mut self) {
        if self.children.is_some() {
            return;
        }

        let mut found: Vec<Node> = std::fs::read_dir(&self.path)
            .into_iter()
            .flatten()
            .flatten()
            .filter(is_listed_folder)
            .map(|entry| Node::new(entry.path()))
            .collect();
        found.sort_by_key(|a| a.name.to_lowercase());
        self.children = Some(found);
    }

    /// Whether the tree offers to unfold it: when its folders are known,
    /// whether there are any; when they are not, unless a look inside has
    /// found none. Until somebody has looked it is offered — most folders do
    /// have folders in them, and a plus that disappears is better than one
    /// that appears late under the pointer.
    pub fn expandable(&self, known: &HashMap<PathBuf, bool>) -> bool {
        match &self.children {
            Some(children) => !children.is_empty(),
            None => known.get(&self.path) != Some(&false),
        }
    }
}

/// A folder the tree shows. Not the system's own `$Recycle.Bin` and the like,
/// which are folders nobody keeps photographs in.
fn is_listed_folder(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|kind| kind.is_dir())
        && !entry.file_name().to_string_lossy().starts_with('$')
}

/// Whether a folder has a folder the tree would show in it. Stops at the
/// first one: a folder of ten thousand photographs and one subfolder is
/// answered as soon as the subfolder turns up. A folder that cannot be read
/// has nothing to show, which is what unfolding it would say too.
pub fn has_subfolder(path: &Path) -> bool {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| is_listed_folder(&entry))
}

pub struct App {
    paths: Paths,
    pub settings: Settings,
    bindings: Bindings,
    tasks: jobs::Tasks,
    /// Whether a newer release is on its way. See [`updates`].
    updates: updates::Updates,
    images: jobs::Wishlist<Key, Pixels>,
    /// Which of the folders on screen in the tree have folders in them,
    /// found out alongside: on a network drive every look inside is a round
    /// trip, and drawing the tree must not wait for them.
    pub probing: jobs::Wishlist<PathBuf, bool>,
    /// What the looks inside found, by folder.
    pub subfolders: HashMap<PathBuf, bool>,

    /// The catalogue.
    ///
    /// `None` when it could not be opened. The application still browses —
    /// it simply cannot remember anything, and the log says so rather than a
    /// rating vanishing without a word.
    catalog: Option<Catalog>,

    pub roots: Vec<Node>,
    pub folder: Option<PathBuf>,
    /// Where somebody has been, so back and forward mean something.
    history: History,
    /// A name being typed, when one is.
    pub asking: Option<files::Asking>,
    /// Kept alive so it keeps watching; dropping it stops the watch.
    watcher: Option<notify::RecommendedWatcher>,
    /// Set by the watcher when something in the folder changed. Read on the
    /// UI thread, which is the only place that may touch the rest.
    disturbed: Arc<std::sync::atomic::AtomicBool>,
    /// When the last disturbance was noticed. A folder being written to by
    /// something else produces a burst of these, and rereading on each one
    /// would be a rescan a millisecond.
    disturbed_at: Option<std::time::Instant>,
    /// The folder as the catalogue holds it, in the chosen order —
    /// everything, whether the filter lets it through or not.
    ///
    /// Kept apart from what is shown so that typing in the search box costs
    /// one pass over memory instead of one query. Over a hundred thousand
    /// photographs the difference is the box being usable or not.
    pub all: Vec<Photo>,
    /// Which of them get through, as positions into [`App::all`]. The grid,
    /// the preview and the selection all work in these, so a filtered folder
    /// behaves in every way like a folder.
    pub visible: Vec<usize>,
    pub filter: Filter,
    /// What this folder actually holds, so the panel offers nothing that
    /// would come back empty.
    pub facets: Facets,
    pub show_filter: bool,
    /// The two ends of the date range, as typed. Held as text so a
    /// half-written date does not keep clearing itself while somebody is
    /// still typing it.
    pub filter_from: String,
    pub filter_to: String,
    /// The calendar under one of those two, while one is open.
    pub filter_calendar: Option<filter::Calendar>,
    /// The tile the preview and the details follow, and the one the keys
    /// move from. Always one of [`App::selection`] when there is one.
    pub selected: Option<usize>,
    /// The tile a Shift-click or a Shift-arrow measures its range from: the
    /// last one clicked or stepped to without Shift. Explorer's anchor,
    /// which stays put while Shift is held, so that a range can be widened
    /// and narrowed from one end.
    pub anchor: Option<usize>,
    /// How the gallery was last laid out: tiles across, and rows that fit
    /// in the viewport. Set by the grid and the list every frame, read by
    /// the keys, which have no other way of knowing what "up" means.
    pub grid_cols: usize,
    pub grid_page_rows: usize,
    /// Every tile the next rating lands on.
    ///
    /// Positions and not paths, because the grid works in positions and the
    /// set is rebuilt whenever the order changes — see [`App::relist`].
    pub selection: BTreeSet<usize>,
    /// Two to four photographs side by side, while somebody is looking at
    /// them. It is drawn in place of the docks, not over them: a comparison
    /// wants the whole window, which is the reason for opening one.
    pub compare: Option<Compare>,
    /// The background pass reading this folder's headers, while one runs.
    indexing: Option<u64>,
    /// The background pass writing what somebody said into the files.
    writing: Option<u64>,
    /// When the last drain finished. The watcher reports our own writes a
    /// moment after they are made, and a report arriving once the drain
    /// is over would otherwise pass for somebody else's.
    wrote_at: Option<std::time::Instant>,

    textures: HashMap<Key, egui::TextureHandle>,
    order: Vec<Key>,
    pub wanted_quick: Vec<PathBuf>,
    pub wanted_sharp: Vec<PathBuf>,
    pub wanted_preview: Vec<PathBuf>,
    pub wanted_close: Vec<PathBuf>,
    /// The photographs the People window wants to cut face chips out of.
    pub wanted_faces: Vec<PathBuf>,
    pub blank: usize,
    pub unsharp: usize,
    /// How many textures the grid currently wishes to keep. The cache
    /// ceiling must not fall below this number, or something is evicted every
    /// frame and decoded again at once.
    pub needed: usize,

    /// The theme currently being drawn. Recomputed when the settings change
    /// or when the system switches between light and dark mode.
    theme: &'static palettes::Theme,
    status: String,
    show_diagnostics: bool,
    /// Whether the window is filling the screen. Held rather than asked for,
    /// because the toolkit reports it a frame late and a toggle read from a
    /// stale answer flickers.
    fullscreen: bool,
    show_settings: bool,
    /// Where somebody is in the settings window.
    settings_view: settings::View,
    /// The dock layout, read from the settings. Written back as soon as
    /// somebody moves a splitter.
    pub layout: layout::Layout,
    /// Which panes are hidden.
    pub hidden: Vec<String>,
    /// The People window: who is known, who is waiting to be named, and the
    /// sweep that finds them.
    pub people: people::People,
    /// The batch window: the settings, and what they would do.
    pub batch: batch::Batch,
    /// The describe window.
    pub describe: describe::Describe,
    /// The offline gazetteer, when there is one. Loaded once at start —
    /// it is tens of megabytes of text and reading it per photograph would
    /// be most of a describe run.
    pub places: Option<Arc<photosite_core::Gazetteer>>,
    /// The faces of the photograph in the preview, and whose they are.
    /// Read when the preview changes rather than when it is drawn.
    pub preview_faces_of: Option<PhotoId>,
    pub preview_faces: Vec<photosite_core::people::Face>,
    /// Which photograph the prepared detail rows belong to.
    pub info_of: Option<PathBuf>,
    pub info_rows: Vec<(String, String)>,
    /// The text fields of the details pane, and whose they are.
    ///
    /// They are held rather than read from the row every frame, because a
    /// field has to keep what is being typed into it — and because writing
    /// to the catalogue on every keystroke is a transaction per character.
    /// The write happens when the field is left.
    pub edit_of: Option<PathBuf>,
    pub edit_title: String,
    pub edit_description: String,
    pub edit_keywords: String,
    pub edit_place: String,
    /// A name being typed to say somebody is on the photograph.
    pub edit_person: String,
    /// The folder dialog, at most one — and what it is being asked for. The
    /// same dialog serves opening a folder and choosing where files go; only
    /// what happens to the answer differs.
    folder_dialog: Option<(picker::Picker, Wanted)>,
    /// What was last copied here, and whether it was a cut.
    clipboard: clipboard::Held,
    /// The photographs the writer has just turned. Their pictures are
    /// thrown away when they arrive here and drawn again the right way up:
    /// until the file is written, a fresh decode would come out the old way.
    turned: (
        crossbeam_channel::Sender<PathBuf>,
        crossbeam_channel::Receiver<PathBuf>,
    ),
    /// The programs that open the kind of file the menu is about, and which
    /// kind that is. Asked for once per menu, never once per frame.
    pub open_with: Option<(String, Vec<shell::Handler>)>,
    /// Something of the system's to show, and how many frames are still to
    /// be drawn first. See [`App::shell_when_clear`].
    shell_waiting: Option<(ShellAsk, u8)>,
    /// Photographs were just dragged out of the window, and the button that
    /// let them go was let go inside the system's loop, where the toolkit
    /// never saw it. Given back at the start of the next frame.
    pub let_go: bool,
    /// The Copy to or Move to dialog, while it is open.
    pub sending: Option<files::Sending>,
    /// The copy or move under way, if one is. One at a time: two moves out
    /// of the same folder at once would plan against a folder the other one
    /// is emptying.
    transferring: Option<Transferring>,
    /// How many pictures have been pasted, so that each is named apart.
    pasted_count: usize,
    /// A pasted picture somebody is closing unsaved, while the question is
    /// on the screen.
    closing: Option<usize>,
    /// Close this pasted picture once it is saved: saving it was the answer
    /// to closing it.
    close_after_save: Option<usize>,
    /// The window was asked to close and is waiting for the unsaved
    /// pictures to be dealt with first.
    quitting: bool,
    /// A picture being written into a file: the task, which picture, where.
    saving: Option<(u64, usize, PathBuf)>,
    /// The menu bar: which menu is open, and whether the keyboard has it.
    pub bar: menubar::Bar,
    /// The folder the tree on the left should scroll to. Set on opening, and
    /// taken by the tree straight away.
    pub scroll_tree_to: Option<PathBuf>,
    /// The tile the grid should scroll to, as a position. Set on coming
    /// back from the editor, and taken by the grid straight away.
    pub scroll_grid_to: Option<usize>,
    /// The strip of tabs: the manager, then every photograph opened on its
    /// own. See [`editor::Tabs`].
    pub tabs: editor::Tabs,

    /// How the decoding threads can ask for a repaint. Without it the UI
    /// would have to check regularly whether anything had arrived, which
    /// means waking over and over even when nothing is happening.
    waker: Arc<OnceLock<egui::Context>>,

    pub selftest: bool,
    pub shot: Option<PathBuf>,
    /// What is still to be done once the window is on the screen. Taken by
    /// [`App::start`] and `None` from then on.
    startup: Option<Startup>,
    frames: u32,
    started: std::time::Instant,
    /// The hold on the catalogue that keeps a second PhotoSite from opening
    /// over it, for as long as this one runs. See [`instance`].
    instance: Option<instance::Instance>,
    /// What later starts handed over: a photograph or a folder to open, or
    /// nothing, which is a request to come to the front.
    arrivals: Option<crossbeam_channel::Receiver<Option<PathBuf>>>,
}

/// The part of starting up that waits for the window: the folder to open
/// and what to do in it, and whether the window should fill the screen.
///
/// The window is shown once the first frame has been painted. Everything
/// here is deliberately kept out of that frame, so that what is shown first
/// is the manager, not a blank window standing in for it.
#[derive(Debug, Default)]
pub struct Startup {
    /// The folder to open: from the command line, or the one open last time.
    pub folder: Option<PathBuf>,
    /// A photograph in it to stand on and open in the editor, when the
    /// application was handed a file rather than a folder.
    pub on: Option<std::ffi::OsString>,
    /// How many of the first photographs to open in a comparison; none
    /// when zero.
    pub compare: usize,
    /// Whether to open the editor on the chosen photograph, or the first.
    pub open_editor: bool,
    /// Whether the window was maximized when it was last closed.
    pub maximize: bool,
}

/// What opening `path` means, as a start would read it: a photograph is its
/// folder, stood on; a folder is itself; anything else is nothing to open.
fn arriving(path: &Path) -> Startup {
    if path.is_file() {
        Startup {
            folder: path.parent().map(Path::to_path_buf),
            on: path.file_name().map(std::ffi::OsStr::to_os_string),
            ..Default::default()
        }
    } else {
        Startup {
            folder: path.is_dir().then(|| path.to_path_buf()),
            ..Default::default()
        }
    }
}

// TextureHandle does not implement Debug, so we write our own — and write it
// to print what is actually interesting while debugging.
impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("folder", &self.folder)
            .field("photos", &self.all.len())
            .field("visible", &self.visible.len())
            .field("textures", &self.textures.len())
            .field("blank", &self.blank)
            .finish()
    }
}

impl App {
    fn new(paths: Paths, settings: Settings) -> Self {
        let threads = match settings.loading.worker_threads {
            0 => jobs::worker_count(),
            count => count.clamp(1, 128) as usize,
        };
        let thumb = settings.loading.thumb_size.clamp(32, 4096) as u32;
        let preview = settings.loading.preview_size.clamp(64, 16384) as u32;
        let close = settings.loading.compare_size.clamp(64, 16384) as u32;
        let faces = settings.faces.crop_size.clamp(160, 4096) as u32;
        let embedded = settings.loading.use_embedded_thumbnails;
        // Only the tiles are kept. A preview is a megabyte and is wanted for
        // one photograph at a time; keeping those would be a library's worth
        // of disk for something that is decoded in the time it takes to
        // click.
        let tiles = settings
            .loading
            .cache_thumbnails
            .then(|| img::Cache::new(paths.thumbnails()));
        let waker: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
        let wake = waker.clone();

        let images = jobs::Wishlist::new(threads, move |key: &Key| {
            let (path, want) = key;
            let outcome = match want {
                Want::Quick if !embedded => Ok(None),
                Want::Quick => img::quick(path).map(|found| found.map(into_pixels)),
                Want::Thumb => match &tiles {
                    Some(cache) => cache.thumb(path, thumb).map(|rgb| Some(into_pixels(rgb))),
                    None => img::sized(path, thumb).map(|rgb| Some(into_pixels(rgb))),
                },
                Want::Preview => img::sized(path, preview).map(|rgb| Some(into_pixels(rgb))),
                Want::Close => img::sized(path, close).map(|rgb| Some(into_pixels(rgb))),
                Want::Face => img::sized(path, faces).map(|rgb| Some(into_pixels(rgb))),
            };

            let outcome = match outcome {
                Ok(pixels) => pixels,
                Err(error) => {
                    // In a library of tens of thousands, an unreadable file
                    // is ordinary. A silent one is not.
                    tracing::warn!(path = %path.display(), ?want, error = %format!("{error:#}"), "the image cannot be loaded");
                    None
                }
            };

            // Wake the UI so it collects the result. Otherwise it would have
            // to keep looking, and that costs processor even at rest.
            if let Some(ctx) = wake.get() {
                ctx.request_repaint();
            }

            outcome
        });

        // A handful of threads, so that one folder on a drive that has gone
        // away and takes half a minute to say so does not hold up the rest.
        let wake = waker.clone();
        let probing = jobs::Wishlist::new(4, move |folder: &PathBuf| {
            let answer = has_subfolder(folder);
            if let Some(ctx) = wake.get() {
                ctx.request_repaint();
            }
            Some(answer)
        });

        // A catalogue that will not open must not take the application with
        // it: browsing still works, only nothing is remembered.
        let catalog = match Catalog::open(&paths.catalog()) {
            Ok(catalog) => Some(catalog),
            Err(error) => {
                tracing::error!(
                    error = %format!("{error:#}"),
                    "the catalogue could not be opened; nothing will be remembered"
                );
                None
            }
        };

        let paths_for_places = paths.places();
        let theme = palettes::resolve(&settings.appearance, None);
        let settings_layout = settings.window.layout.clone();
        let settings_hidden = settings.window.docks_hidden.clone();
        // Asked before the settings move into the application, and off
        // this thread. Not installed — every `cargo run` — is answered in a
        // line of the log and nothing else.
        let updates = updates::Updates::start(&settings, waker.clone());
        Self {
            paths,
            settings,
            bindings: Bindings::defaults(),
            tasks: jobs::Tasks::new(),
            updates,
            images,
            probing,
            subfolders: HashMap::new(),
            catalog,
            roots: roots(),
            folder: None,
            history: History::new(),
            asking: None,
            watcher: None,
            disturbed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            disturbed_at: None,
            all: Vec::new(),
            visible: Vec::new(),
            filter: Filter::default(),
            facets: Facets::default(),
            show_filter: false,
            writing: None,
            wrote_at: None,
            filter_from: String::new(),
            filter_to: String::new(),
            filter_calendar: None,
            selected: None,
            anchor: None,
            grid_cols: 1,
            grid_page_rows: 1,
            selection: BTreeSet::new(),
            indexing: None,
            textures: HashMap::new(),
            order: Vec::new(),
            wanted_quick: Vec::new(),
            wanted_sharp: Vec::new(),
            wanted_preview: Vec::new(),
            wanted_close: Vec::new(),
            wanted_faces: Vec::new(),
            people: people::People::default(),
            batch: batch::Batch::default(),
            describe: describe::Describe::default(),
            places: match photosite_core::Gazetteer::load(&paths_for_places) {
                Ok(places) => places.map(Arc::new),
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        "the gazetteer could not be read; describing will name no places"
                    );
                    None
                }
            },
            preview_faces_of: None,
            preview_faces: Vec::new(),
            compare: None,
            blank: 0,
            unsharp: 0,
            needed: 0,
            theme,
            waker,
            status: i18n::t("gallery-pick-folder"),
            show_diagnostics: false,
            fullscreen: false,
            show_settings: false,
            settings_view: settings::View::default(),
            layout: layout::parse_or_default(&settings_layout),
            hidden: layout::hidden(&settings_hidden),
            info_of: None,
            info_rows: Vec::new(),
            edit_of: None,
            edit_title: String::new(),
            edit_description: String::new(),
            edit_keywords: String::new(),
            edit_place: String::new(),
            edit_person: String::new(),
            folder_dialog: None,
            clipboard: clipboard::Held::default(),
            turned: crossbeam_channel::unbounded(),
            open_with: None,
            shell_waiting: None,
            let_go: false,
            sending: None,
            transferring: None,
            pasted_count: 0,
            closing: None,
            close_after_save: None,
            quitting: false,
            saving: None,
            bar: menubar::Bar::default(),
            scroll_tree_to: None,
            scroll_grid_to: None,
            tabs: editor::Tabs::default(),
            selftest: false,
            shot: None,
            startup: None,
            frames: 0,
            started: std::time::Instant::now(),
            instance: None,
            arrivals: None,
        }
    }

    /// Does what was put off until the window was on the screen: opens the
    /// folder and stands, compares or edits in it as asked.
    ///
    /// Called from the frame after the window has been shown and, when it
    /// was asked to fill the screen, has done so — a folder of thousands
    /// takes the better part of a second to open, and a window that grows
    /// while nothing is painted is a window with a blank corner.
    pub fn start(&mut self, startup: Startup) {
        if let Some(folder) = startup.folder {
            self.open(folder);
        }

        if let Some(name) = startup.on
            && let Some(at) = (0..self.count())
                .find(|at| self.photo(*at).and_then(|photo| photo.path.file_name()) == Some(&name))
        {
            self.select_only(at);
            // Handed a photograph, not a folder: it goes straight into the
            // editor, with the manager standing on it behind.
            self.edit(at);
        }

        if startup.compare > 0 {
            for at in 0..startup.compare.min(self.count()) {
                self.select_also(at);
            }

            self.run_for_shot("photo.compare");
        }

        if startup.open_editor {
            if self.selected.is_none() && self.count() > 0 {
                self.select_only(0);
            }

            self.run_for_shot("photo.edit");
        }
    }

    /// The first frames: asks the window to fill the screen when it did
    /// last time, and once it has, runs [`Self::start`]. Nothing to do
    /// after that.
    ///
    /// The first frame is painted into a hidden window and only then is
    /// the window shown, so the maximize is asked for there and takes
    /// effect as the window appears. Opening the folder waits one more
    /// frame, for the window to have its final size — with a ceiling on the
    /// wait, in case the answer never comes.
    fn first_frames(&mut self, ctx: &egui::Context) {
        let Some(startup) = self.startup.as_ref() else {
            return;
        };

        if self.frames == 0 {
            if startup.maximize {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }

            ctx.request_repaint();
            return;
        }

        let settled = !startup.maximize
            || self.frames >= 5
            || ctx.input(|input| input.viewport().maximized == Some(true));
        if !settled {
            ctx.request_repaint();
            return;
        }

        if let Some(startup) = self.startup.take() {
            self.start(startup);
        }
    }

    /// Answers a later start of PhotoSite over this catalogue: comes to the
    /// front, and opens what it was handed the way a start would have —
    /// a folder as the gallery, a photograph in its folder and in a tab.
    fn collect_arrivals(&mut self, ctx: &egui::Context) {
        let Some(arrivals) = &self.arrivals else {
            return;
        };
        let arrived: Vec<Option<PathBuf>> = arrivals.try_iter().collect();
        if arrived.is_empty() {
            return;
        }

        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        for path in arrived.into_iter().flatten() {
            tracing::info!(path = %path.display(), "handed over by a second start");
            let handed = arriving(&path);
            match self.startup.as_mut() {
                // Still on the way up: what was handed over takes the place
                // of what this start was going to open.
                Some(startup) => {
                    startup.folder = handed.folder;
                    startup.on = handed.on;
                }
                None => self.start(handed),
            }
        }
    }

    /// Recomputes the theme and runs it through egui. Called at startup and
    /// after every change that concerns the look.
    fn dress(&mut self, ctx: &egui::Context) {
        // The decoding threads need the context so they can ask for a
        // repaint.
        let _ = self.waker.set(ctx.clone());
        let system_dark = ctx.system_theme().map(|theme| theme == egui::Theme::Dark);
        self.theme = palettes::resolve(&self.settings.appearance, system_dark);
        theme::apply(
            ctx,
            &self.theme.palette,
            self.theme.dark,
            self.settings.appearance.ui_scale as f32,
        );
    }

    pub fn palette(&self) -> &'static palettes::Palette {
        &self.theme.palette
    }

    pub fn gallery(&self) -> &Gallery {
        &self.settings.gallery
    }

    pub fn open(&mut self, folder: PathBuf) {
        let started = std::time::Instant::now();
        let count = self.read_folder(&folder);
        self.folder = Some(folder.clone());
        self.selected = None;
        self.selection.clear();
        // A comparison is of photographs in front of us. Somewhere else is
        // somewhere else, and a comparison that outlived the folder it came
        // from would rate rows that are no longer on screen.
        self.compare = None;
        self.relist();
        self.start_indexing();
        // Anything left unwritten from last time goes now.
        self.start_writing();

        self.history.went(folder.clone());
        self.watch(&folder);
        self.status = t!(
            "gallery-count",
            count = count as i64,
            ms = started.elapsed().as_secs_f64() * 1000.0
        );
        tracing::info!(folder = %folder.display(), count, "folder opened");
        self.settings.gallery.last_folder = Some(folder.to_string_lossy().into_owned());

        // The tree on the left follows the gallery, however somebody got to
        // the folder. Without this, seven thousand photographs glow in the
        // grid while the tree still shows collapsed roots — the highlighted
        // folder is somewhere inside and cannot be seen.
        let mut roots = std::mem::take(&mut self.roots);
        reveal(&mut roots, &folder);
        self.roots = roots;
        self.scroll_tree_to = Some(folder);
    }

    /// Goes to a folder remembered rather than picked from the disk — from
    /// the history or the favourites — which may have gone since.
    fn go(&mut self, folder: Option<PathBuf>) {
        let Some(folder) = folder else {
            return;
        };

        if folder.is_dir() {
            self.open(folder);
        } else {
            // A folder that has been renamed or unplugged since. Saying so
            // beats opening nothing and leaving somebody wondering.
            self.status = t!("error-not-a-folder", path = folder.display().to_string());
        }
    }

    /// Puts a folder among the favourites or takes it off, and writes that
    /// down at once rather than when the window closes: a favourite is made
    /// on purpose, and one lost to a crash would have to be made again.
    pub fn toggle_favourite(&mut self, folder: &Path) {
        self.settings.gallery.toggle_favourite(folder);
        self.save_settings();
    }

    /// Takes a folder off the favourites, the ✕ beside it. The folder on
    /// the disk is not touched.
    pub fn forget_favourite(&mut self, folder: &str) {
        self.settings.gallery.forget_favourite(folder);
        self.save_settings();
    }

    fn save_settings(&self) {
        if let Err(error) = self.settings.save(&self.paths) {
            tracing::error!(error = %format!("{error:#}"), "the settings could not be saved");
        }
    }

    /// Watches the open folder, so that what another program does to it
    /// shows here.
    ///
    /// One folder at a time: the old watcher is dropped, which is what stops
    /// it. Watching every folder ever visited would hold handles on drives
    /// somebody has finished with.
    fn watch(&mut self, folder: &Path) {
        use notify::Watcher as _;

        self.watcher = None;
        let disturbed = self.disturbed.clone();
        let waker = self.waker.clone();
        let mut watcher = match notify::recommended_watcher(move |outcome| match outcome {
            Ok(_) => {
                disturbed.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(ctx) = waker.get() {
                    ctx.request_repaint();
                }
            }
            Err(error) => tracing::warn!(%error, "the folder watch reported an error"),
        }) {
            Ok(watcher) => watcher,
            Err(error) => {
                // Not being able to watch is a smaller thing than not being
                // able to browse; F5 still works.
                tracing::warn!(%error, "the folder cannot be watched");
                return;
            }
        };

        let depth = if self.settings.gallery.recursive {
            notify::RecursiveMode::Recursive
        } else {
            notify::RecursiveMode::NonRecursive
        };
        match watcher.watch(folder, depth) {
            Ok(()) => self.watcher = Some(watcher),
            Err(error) => tracing::warn!(folder = %folder.display(), %error, "cannot watch"),
        }
    }

    /// Rereads the folder once whatever was happening to it has stopped.
    fn collect_disturbance(&mut self) {
        if self
            .disturbed
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            self.disturbed_at = Some(std::time::Instant::now());
        }

        let Some(since) = self.disturbed_at else {
            return;
        };

        // Our own writing disturbs the folder, and rereading on the back of
        // it would mean a rescan for every star anybody presses. A copy or a
        // move of our own is read again when it finishes, once. The last
        // few reports of a drain arrive after the drain has finished, so
        // a moment after it counts as during it.
        let just_wrote = self
            .wrote_at
            .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(3));
        if self.writing.is_some() || self.transferring.is_some() || just_wrote {
            self.disturbed_at = None;
            return;
        }

        if since.elapsed() < std::time::Duration::from_millis(600) {
            return;
        }

        self.disturbed_at = None;
        self.refresh();
    }

    /// Reads the open folder again because something else changed it.
    ///
    /// Not [`Self::open`]: that is somebody going somewhere, and it starts
    /// afresh — nothing selected, the history told, the tree moved. This is
    /// the same folder with a file more or a file changed, and whoever was
    /// in the middle of something stays in the middle of it: the selection
    /// follows the photographs by path, as it does through a filter. A
    /// folder on OneDrive is touched for a long while after a thousand
    /// names were written into it, and losing the selection every few
    /// seconds for the duration made the gallery unusable.
    fn refresh(&mut self) {
        let Some(folder) = self.folder.clone() else {
            return;
        };

        tracing::debug!(folder = %folder.display(), "the folder changed underneath us");
        self.read_folder(&folder);
        self.relist();
        self.start_indexing();
        self.start_writing();
    }

    /// Brings the catalogue into line with what is in the folder on the disk,
    /// and answers how many photographs that is.
    ///
    /// A row for every file before a single one is opened. It costs one
    /// transaction, and it is what makes the folder ratable from the first
    /// frame — a rating needs somewhere to go, and waiting for seven thousand
    /// headers to be read first is not somewhere. And the rows of files that
    /// were deleted outside the application go, so that they stop standing
    /// in the gallery as empty tiles — but only on the word of a walk that
    /// saw the whole folder.
    fn read_folder(&mut self, folder: &Path) -> usize {
        let recursive = self.settings.gallery.recursive;
        let (files, complete) = walk(folder, recursive);
        let Some(catalog) = self.catalog.as_mut() else {
            return files.len();
        };

        if let Err(error) = catalog.upsert_identities(&files) {
            tracing::error!(
                error = %format!("{error:#}"),
                "the folder could not be written to the catalogue"
            );
        }

        if !complete {
            tracing::warn!(
                folder = %folder.display(),
                "the folder could not be read in full; nothing is forgotten from it"
            );
        } else {
            match catalog.forget_missing(folder, recursive, &files) {
                Ok(gone) if !gone.is_empty() => tracing::info!(
                    folder = %folder.display(),
                    count = gone.len(),
                    "photographs deleted outside the application are forgotten"
                ),
                Ok(_) => {}
                Err(error) => tracing::error!(
                    error = %format!("{error:#}"),
                    "the photographs deleted outside could not be forgotten"
                ),
            }
        }

        files.len()
    }

    /// The photographs the file operations act on.
    fn chosen_paths(&self) -> Vec<PathBuf> {
        self.selection
            .iter()
            .filter_map(|at| self.photo(*at))
            .map(|photo| photo.path.clone())
            .collect()
    }

    /// What copying acts on: the photograph in front of the editor, when a
    /// photograph is — whether the gallery holds it or not, since a file is
    /// copied by its path — and otherwise the selection. A pasted picture
    /// has no file to copy.
    fn in_front_paths(&self) -> Vec<PathBuf> {
        if self.tabs.manager_is_active() {
            return self.chosen_paths();
        }

        self.tabs
            .active_editor()
            .filter(|editor| editor.pasted.is_none())
            .map(|editor| editor.path.clone())
            .into_iter()
            .collect()
    }

    /// Runs a file operation and says what came of it, whichever way it went.
    fn did<T>(&mut self, outcome: anyhow::Result<T>, said: impl FnOnce(T) -> String) {
        match outcome {
            Ok(value) => self.status = said(value),
            Err(error) => {
                let error = format!("{error:#}");
                tracing::error!(%error, "the file operation failed");
                self.status = error;
            }
        }
    }

    /// How the gallery is ordered right now.
    fn sort(&self) -> Sort {
        Sort::new(
            SortField::from_id(&self.settings.gallery.sort_field),
            self.settings.gallery.sort_descending,
        )
    }

    /// Takes the folder from the catalogue and puts it in the chosen order.
    ///
    /// Called on opening, when the order changes, and when the background
    /// pass has learned something. **The selection follows the photographs
    /// and not the positions** — reordering a folder with something selected
    /// would otherwise leave the next rating landing on whatever slid into
    /// that slot, which is the kind of mistake nobody notices until later.
    pub(crate) fn relist(&mut self) {
        let Some(folder) = self.folder.clone() else {
            self.all.clear();
            self.visible.clear();
            self.facets = Facets::default();
            return;
        };

        let kept = self.hold();
        let mut photos = match self.catalog.as_ref() {
            Some(catalog) => catalog
                .in_folder(&folder, self.settings.gallery.recursive)
                .unwrap_or_else(|error| {
                    tracing::error!(
                        error = %format!("{error:#}"),
                        "the folder could not be read from the catalogue"
                    );
                    Vec::new()
                }),
            None => Vec::new(),
        };
        self.sort().apply(&mut photos);

        // What the panel may offer comes from the whole folder, not from
        // what is showing. Otherwise choosing a camera would take every
        // other camera out of the list and there would be no way back.
        self.facets = Facets::of(&photos);
        self.all = photos;
        self.narrow(kept);
    }

    /// Works out what gets through the filter, without touching the disk.
    ///
    /// This is what runs on every keystroke in the search box: one pass over
    /// memory rather than one query. Over a hundred thousand photographs
    /// that is the difference between a search box and a stutter.
    fn refilter(&mut self) {
        let kept = self.hold();
        self.narrow(kept);
    }

    /// The paths currently selected, so they can be found again afterwards.
    fn hold(&self) -> (HashSet<PathBuf>, Option<PathBuf>) {
        let held = self
            .selection
            .iter()
            .filter_map(|at| self.photo(*at))
            .map(|photo| photo.path.clone())
            .collect();
        let current = self.photo_at_cursor().map(|photo| photo.path.clone());
        (held, current)
    }

    /// Rebuilds what is shown and puts the selection back on the same
    /// photographs — by path, never by position. A filter that moved the
    /// selection onto whatever slid into the gap would be worse than no
    /// filter.
    fn narrow(&mut self, (held, current): (HashSet<PathBuf>, Option<PathBuf>)) {
        self.visible = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, photo)| self.filter.keeps(photo))
            .map(|(at, _)| at)
            .collect();

        self.selection = self
            .visible
            .iter()
            .enumerate()
            .filter(|(_, at)| held.contains(&self.all[**at].path))
            .map(|(position, _)| position)
            .collect();
        self.selected = current
            .and_then(|path| {
                self.visible
                    .iter()
                    .position(|at| self.all[*at].path == path)
            })
            .or_else(|| self.selection.iter().next().copied());
        // The anchor is a position, and the positions have just moved. The
        // tile under the cursor is the one place a range can still honestly
        // be measured from.
        self.anchor = self.selected;
    }

    /// How many photographs are showing.
    pub fn count(&self) -> usize {
        self.visible.len()
    }

    /// How many the folder holds, filter or no filter.
    pub fn total(&self) -> usize {
        self.all.len()
    }

    /// The photograph at a position in the gallery.
    pub fn photo(&self, at: usize) -> Option<&Photo> {
        self.all.get(*self.visible.get(at)?)
    }

    fn photo_mut(&mut self, at: usize) -> Option<&mut Photo> {
        let at = *self.visible.get(at)?;
        self.all.get_mut(at)
    }

    /// A photograph by its path, wherever the filter has left it.
    ///
    /// The whole folder and not the visible part of it: the comparison holds
    /// paths and has to go on knowing how large a photograph is even after
    /// the filter has hidden its tile.
    pub fn photo_named(&self, path: &Path) -> Option<&Photo> {
        self.all.iter().find(|photo| photo.path == path)
    }

    /// The one the preview and the details follow.
    pub fn photo_at_cursor(&self) -> Option<&Photo> {
        self.photo(self.selected?)
    }

    /// Replaces the filter and reworks what is shown, but only when it
    /// really changed — the search box hands one back every frame.
    ///
    /// The gallery follows the photograph under the cursor. A search is how
    /// one photograph of a series is found, and clearing it is how the rest
    /// of the series is found: they were taken next to it. Left where it was
    /// scrolled to, the grid showed the top of five thousand photographs and
    /// the one just found was somewhere among them.
    fn set_filter(&mut self, filter: Filter) {
        if filter != self.filter {
            self.filter = filter;
            self.refilter();
            self.scroll_grid_to = self.selected;
        }
    }

    /// Reads the headers of whatever this folder has not given up yet, on a
    /// thread of its own.
    ///
    /// It must not happen on the way to the first frame. Seven thousand file
    /// opens is a third of a second on a warm disk and many seconds on a
    /// network share, and Windows calls a window that quiet unresponsive.
    fn start_indexing(&mut self) {
        if self.indexing.is_some() {
            return;
        }

        let (Some(folder), Some(catalog)) = (self.folder.clone(), self.catalog.as_ref()) else {
            return;
        };

        let waiting = match catalog.unindexed(&folder, self.settings.gallery.recursive) {
            Ok(waiting) => waiting,
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "cannot tell what is left to read");
                return;
            }
        };
        if waiting.is_empty() {
            return;
        }

        // The task opens its own connection. A catalogue in WAL mode takes
        // more than one, and handing this one across would lock the UI out
        // of it for the whole pass.
        let path = self.paths.catalog();
        let total = waiting.len() as u64;
        let waker = self.waker.clone();
        let title = t!("task-reading-folder");
        let message = t!("task-reading-headers");
        self.indexing = Some(self.tasks.spawn(title, move |cancel, progress| {
            let mut catalog = Catalog::open(&path)?;
            let mut done = 0u64;
            for chunk in waiting.chunks(500) {
                if cancel.cancelled() {
                    break;
                }

                let read: Vec<(NewPhoto, photosite_meta::xmp::Xmp)> = chunk
                    .iter()
                    .filter_map(|path| photosite_meta::scan(path))
                    .collect();
                let batch: Vec<NewPhoto> = read.iter().map(|(photo, _)| photo.clone()).collect();
                // Only into the rows still there: a photograph renamed or
                // deleted since the list was taken has left it behind.
                catalog.fill_in_many(&batch)?;

                // A library that has been used before arrives with ratings
                // and titles already in the files. Taking them is what makes
                // an old library look like itself the first time it is
                // opened here — and `seed` never overwrites anything already
                // said in the catalogue.
                for (photo, said) in &read {
                    if said.is_empty() {
                        continue;
                    }

                    if let Some(id) = catalog.id_of(&photo.path)?
                        && catalog.seed(id, &said.as_organisation())?
                    {
                        tracing::debug!(path = %photo.path.display(), "took what the file said");
                    }
                }
                done += chunk.len() as u64;
                progress.report(done, Some(total), message.clone());

                // Show the dates as they arrive rather than at the end. Over
                // a large folder that is the difference between a gallery
                // filling in and one that sits still and then jumps.
                if let Some(ctx) = waker.get() {
                    ctx.request_repaint();
                }
            }

            Ok(())
        }));
    }

    /// Reads the folder again after something happened to it on disk.
    /// Reads the open folder again, keeping whatever was just said about
    /// what happened.
    ///
    /// Opening a folder reports how many photographs it holds and how long
    /// it took, which is right when somebody opened it and wrong when they
    /// deleted something: "3 photographs in 2 ms" is not an answer to "did
    /// that delete work?". So the message survives the reload.
    fn reopen(&mut self) {
        let Some(folder) = self.folder.clone() else {
            return;
        };

        let said = std::mem::take(&mut self.status);
        self.open(folder);
        if !said.is_empty() {
            self.status = said;
        }
    }

    /// Notices that the background pass has finished and takes the rows
    /// again. Polled every frame, which costs one lock and nothing else.
    /// Notices that a face sweep has finished, and takes what it found.
    ///
    /// The summary is the task's own last message rather than something
    /// passed back another way: a task already has somewhere to say how it
    /// went, and a second channel for the same thing is a second thing to
    /// keep in step.
    fn collect_faces(&mut self) {
        let Some(id) = self.people.scanning else {
            return;
        };

        let Some(task) = self
            .tasks
            .snapshot()
            .into_iter()
            .find(|task| task.id == id && task.finished)
        else {
            return;
        };

        self.people.scanning = None;
        self.people.summary = match &task.error {
            Some(error) => error.clone(),
            None => task.message.clone(),
        };
        self.people.stale = true;
        // Who is on which photograph has changed, so the badges, the
        // details and the filter all need reading again.
        self.preview_faces_of = None;
        self.relist();
        self.start_writing();
        self.tasks.forget_finished();
    }

    fn collect_indexing(&mut self) {
        let Some(id) = self.indexing else {
            return;
        };

        let finished = self
            .tasks
            .snapshot()
            .into_iter()
            .any(|task| task.id == id && task.finished);
        if finished {
            self.indexing = None;
            self.relist();
            self.tasks.forget_finished();
        }
    }

    /// Asks for a folder with the native dialog.
    fn ask_for_folder(&mut self, ctx: &egui::Context, wanted: Wanted) {
        if self.folder_dialog.is_some() {
            return;
        }

        // A destination dialog opens where the last one went, not where the
        // gallery is: sorting into piles means going back to the same place.
        // Better still, where the Copy to dialog says it is about to go.
        let start = match wanted {
            Wanted::ToOpen => picker::start_dir(
                self.folder.as_deref(),
                self.settings.gallery.last_folder.as_deref(),
            ),
            Wanted::ToCopyInto | Wanted::ToMoveInto => {
                let mode = if wanted == Wanted::ToCopyInto {
                    Mode::Copy
                } else {
                    Mode::Move
                };
                let typed = self
                    .sending
                    .as_ref()
                    .map(|sending| sending.folder.trim().to_owned())
                    .filter(|typed| !typed.is_empty());
                let wanted_dir = typed.or_else(|| {
                    self.settings
                        .gallery
                        .destination_for(mode)
                        .map(str::to_owned)
                });
                picker::start_dir(wanted_dir.as_deref().map(Path::new), None)
                    .or_else(|| picker::start_dir(self.folder.as_deref(), None))
            }
            Wanted::ToConvertInto => picker::start_dir(
                self.folder.as_deref(),
                self.settings.gallery.last_destination.as_deref().or(self
                    .settings
                    .gallery
                    .last_folder
                    .as_deref()),
            ),
            Wanted::ToSaveAs(_) => None,
        };
        let title = match wanted {
            Wanted::ToOpen => t!("dialog-pick-folder"),
            Wanted::ToCopyInto => t!("copy-into"),
            Wanted::ToMoveInto => t!("move-into"),
            Wanted::ToConvertInto => t!("batch-into"),
            Wanted::ToSaveAs(_) => t!("save-as-title"),
        };
        self.folder_dialog = Some((picker::ask(ctx, title, start), wanted));
    }

    /// Collects whatever the dialog returned. A cancelled dialog is reported
    /// nowhere — closing it is an answer like any other, not a failure.
    fn take_picked_folder(&mut self) {
        let Some((dialog, wanted)) = &self.folder_dialog else {
            return;
        };

        let wanted = *wanted;
        match dialog.answer() {
            picker::Answer::Waiting => {}
            picker::Answer::Cancelled => {
                self.folder_dialog = None;
                // Not saving is not closing either: whatever was waiting on
                // the save waits no longer.
                if let Wanted::ToSaveAs(_) = wanted {
                    self.close_after_save = None;
                    self.quitting = false;
                }
            }
            picker::Answer::Picked(folder) => {
                self.folder_dialog = None;
                match wanted {
                    Wanted::ToOpen => self.open(folder),
                    Wanted::ToCopyInto | Wanted::ToMoveInto => match self.sending.as_mut() {
                        // Into the dialog that asked, which then waits for
                        // Enter like any other folder in it.
                        Some(sending) => {
                            sending.folder = folder.display().to_string();
                            sending.problem = None;
                        }
                        None => {
                            let mode = if wanted == Wanted::ToCopyInto {
                                Mode::Copy
                            } else {
                                Mode::Move
                            };
                            self.send_to(&folder, mode);
                        }
                    },
                    Wanted::ToConvertInto => {
                        self.batch.preset.into = Some(folder.to_string_lossy().into_owned());
                        self.batch.preset.beside_source = false;
                        self.batch.stale = true;
                    }
                    Wanted::ToSaveAs(number) => self.save_pasted(number, folder),
                }
            }
        }
    }

    /// Copies or moves what is chosen into a folder, and remembers it as the
    /// place the dialog offers next time.
    fn send_to(&mut self, folder: &Path, mode: Mode) {
        let chosen = self.in_front_paths();
        if chosen.is_empty() {
            self.status = t!("files-nothing-selected");
            return;
        }

        self.start_transfer(chosen, folder.to_path_buf(), mode, true, false);
    }

    /// Opens the Copy to or Move to dialog on the folder the last one of the
    /// same kind went to, so that sorting a card into piles is the key and
    /// then Enter.
    fn ask_where(&mut self, mode: Mode) {
        if self.in_front_paths().is_empty() {
            self.status = t!("files-nothing-selected");
            return;
        }

        let folder = self
            .settings
            .gallery
            .destination_for(mode)
            .unwrap_or_default()
            .to_owned();
        self.sending = Some(files::Sending {
            mode,
            folder,
            problem: None,
        });
    }

    /// Starts a copy or a move on a thread of its own. The status bar shows
    /// how far it has got, and [`App::collect_transfer`] says how it ended.
    fn start_transfer(
        &mut self,
        files: Vec<PathBuf>,
        into: PathBuf,
        mode: Mode,
        remember: bool,
        spends_cut: bool,
    ) {
        if self.transferring.is_some() {
            self.status = t!("files-busy");
            return;
        }

        let title = match mode {
            Mode::Copy => t!("task-copying"),
            Mode::Move => t!("task-moving"),
        };
        let catalog = self.paths.catalog();
        let waker = self.waker.clone();
        let to = into.clone();
        let task = self.tasks.spawn(title, move |cancel, progress| {
            // A connection of its own: the window's belongs to the window's
            // thread. A move whose rows cannot follow it is not started at
            // all, or every star on the way would be lost.
            let mut catalog = match (mode, Catalog::open(&catalog)) {
                (_, Ok(catalog)) => Some(catalog),
                (Mode::Copy, Err(_)) => None,
                (Mode::Move, Err(error)) => return Err(error),
            };
            files::carry_all(
                catalog.as_mut(),
                &files,
                &to,
                mode,
                &mut |done, total, path| {
                    progress.report(done as u64, Some(total as u64), path.display().to_string());
                    if let Some(ctx) = waker.get() {
                        ctx.request_repaint();
                    }
                    !cancel.cancelled()
                },
            )?;
            Ok(())
        });
        self.transferring = Some(Transferring {
            task,
            mode,
            into,
            remember,
            spends_cut,
        });
    }

    /// Notices that a copy or a move has finished, and says how it went.
    fn collect_transfer(&mut self) {
        let Some(transferring) = self.transferring.clone() else {
            return;
        };

        let Some(task) = self
            .tasks
            .snapshot()
            .into_iter()
            .find(|task| task.id == transferring.task && task.finished)
        else {
            return;
        };

        self.transferring = None;
        let count = task.done as i64;
        self.status = match (&task.error, transferring.mode) {
            (Some(error), _) => t!("files-stopped", count = count, error = error.as_str()),
            (None, _) if count == 0 => t!("files-already-there"),
            (None, Mode::Copy) => t!("files-copied", count = count),
            (None, Mode::Move) => t!("files-moved", count = count),
        };
        if let Some(error) = &task.error {
            tracing::error!(%error, "the file operation failed");
        }

        if transferring.remember && count > 0 {
            self.settings
                .gallery
                .remember_destination(&transferring.into, transferring.mode);
        }

        // A cut is spent once it is pasted. Leaving it on would move the
        // same photographs again on the next Ctrl+V, from a folder they are
        // no longer in.
        if transferring.spends_cut && task.error.is_none() {
            self.clipboard = clipboard::Held::default();
        }

        // A move takes photographs out of this folder and a copy can land in
        // it, so either way what is on screen may no longer be the truth.
        self.reopen();
        self.tasks.forget_finished();
    }

    /// Where the face models are: what the settings say, or the ordinary
    /// place beside the catalogue.
    pub fn model_folder(&self) -> PathBuf {
        let configured = self.settings.faces.models.trim();
        if configured.is_empty() {
            self.paths.models()
        } else {
            PathBuf::from(configured)
        }
    }

    /// How many threads background work may use. The same answer the
    /// decoding pool got, so a sweep and the grid are not each told a
    /// different number.
    pub fn worker_threads(&self) -> usize {
        match self.settings.loading.worker_threads {
            0 => jobs::worker_count(),
            count => count.clamp(1, 128) as usize,
        }
    }

    /// The texture a face chip is drawn from, and the part of it to draw.
    ///
    /// Nothing at all while the photograph is still being decoded — the
    /// window draws a plain frame then, rather than jumping about as things
    /// arrive.
    pub fn face_texture(
        &self,
        face: &photosite_core::people::Face,
    ) -> Option<(egui::TextureId, egui::Rect)> {
        let key = (face.path.clone(), Want::Face);
        let texture = self.textures.get(&key)?;
        let size = texture.size();
        let (x, y, width, height) = photosite_core::people::crop(
            face.rectangle(),
            self.settings.faces.crop_margin,
            (size[0] as u32, size[1] as u32),
        );
        Some((
            texture.id(),
            egui::Rect::from_min_size(
                egui::pos2(x as f32, y as f32),
                egui::vec2(width as f32, height as f32),
            ),
        ))
    }

    /// Asks where a batch conversion should put its output.
    pub fn ask_for_folder_for_batch(&mut self, ctx: &egui::Context) {
        self.ask_for_folder(ctx, Wanted::ToConvertInto);
    }

    /// Notices that a describe run has finished.
    fn collect_describing(&mut self) {
        let Some(id) = self.describe.running else {
            return;
        };

        let Some(task) = self
            .tasks
            .snapshot()
            .into_iter()
            .find(|task| task.id == id && task.finished)
        else {
            return;
        };

        self.describe.running = None;
        self.describe.summary = match &task.error {
            Some(error) => error.clone(),
            None => task.message.clone(),
        };
        // Titles, descriptions and keywords have changed, so the folder is
        // read again and the queue drained into the files.
        self.relist();
        self.start_writing();
        self.tasks.forget_finished();
    }

    /// Notices that a conversion has finished, and says how it went.
    fn collect_batch(&mut self) {
        let Some(id) = self.batch.running else {
            return;
        };

        let Some(task) = self
            .tasks
            .snapshot()
            .into_iter()
            .find(|task| task.id == id && task.finished)
        else {
            return;
        };

        self.batch.running = None;
        self.batch.summary = match &task.error {
            Some(error) => error.clone(),
            None => task.message.clone(),
        };
        // The outputs may have landed in the folder being looked at.
        self.batch.stale = true;
        self.reopen();
        self.tasks.forget_finished();
    }

    /// The faces of one photograph, read once and kept until another is
    /// looked at.
    pub fn load_faces(&mut self, photo: PhotoId) {
        if self.preview_faces_of == Some(photo) {
            return;
        }

        self.preview_faces = self
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.faces_of(photo).ok())
            .unwrap_or_default();
        self.preview_faces_of = Some(photo);
    }

    pub fn texture(&self, key: &Key) -> Option<&egui::TextureHandle> {
        self.textures.get(key)
    }

    pub fn has(&self, path: &Path, want: Want) -> bool {
        self.textures.contains_key(&(path.to_path_buf(), want))
    }

    /// Marks a texture as just used, so the LRU does not evict it from under
    /// our hands.
    pub fn touch(&mut self, key: &Key) {
        if let Some(at) = self.order.iter().position(|existing| existing == key) {
            let key = self.order.remove(at);
            self.order.push(key);
        }
    }

    /// Returns how many images arrived — that is how we know whether
    /// anything is still happening or repainting can stop.
    fn collect(&mut self, ctx: &egui::Context) -> usize {
        let uploads = self.settings.loading.uploads_per_frame.clamp(1, 4096) as usize;
        let delivered = self.images.drain(uploads);
        let count = delivered.len();
        for (key, pixels) in delivered {
            let image = egui::ColorImage::from_rgb(pixels.size, &pixels.rgb);
            let handle =
                ctx.load_texture(key.0.to_string_lossy(), image, egui::TextureOptions::LINEAR);
            self.order.retain(|existing| existing != &key);
            self.order.push(key.clone());

            // Once the sharp version is in place, the quick one from EXIF is
            // no use. Keeping both doubles the pressure on the cache for
            // nothing.
            if key.1 == Want::Thumb {
                let quick = (key.0.clone(), Want::Quick);
                self.textures.remove(&quick);
                self.order.retain(|existing| existing != &quick);
            }

            self.textures.insert(key, handle);
        }

        let budget = effective_budget(self.settings.loading.texture_budget, self.needed);
        while self.order.len() > budget {
            let oldest = self.order.remove(0);
            self.textures.remove(&oldest);
            // An evicted texture will have to be made again.
            self.images.forget(&oldest);
        }

        count
    }

    /// Runs a command that has no business with the window.
    ///
    /// The tests drive the commands the keyboard drives, and every one of
    /// them they reach — the ratings, the labels, the verdict, the selection
    /// — needs no context. Quitting and the folder dialog do, and are not
    /// among them.
    #[cfg(test)]
    fn run_for_test(&mut self, id: &str) {
        self.run_for_shot(id);
        self.settle_for_test();
    }

    /// Waits for a copy or a move a command started, and takes its result
    /// the way the frames after it would.
    #[cfg(test)]
    fn settle_for_test(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while self.transferring.is_some() {
            self.collect_transfer();
            assert!(
                std::time::Instant::now() < deadline,
                "the copy or move never finished"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// The same, for the command line flags that open a view before the
    /// first frame — there is no context to hand them yet either.
    fn run_for_shot(&mut self, id: &str) {
        let ctx = egui::Context::default();
        self.run(id, &ctx);
    }

    pub fn run(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "file.rescan" => {
                if let Some(folder) = self.folder.clone() {
                    self.open(folder);
                }
            }
            "file.quit" => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            "view.recursive" => {
                self.settings.gallery.recursive = !self.settings.gallery.recursive;
                if let Some(folder) = self.folder.clone() {
                    self.open(folder);
                }
            }
            // The keys walk the toolbar slider's steps, so that a key and the
            // slider never disagree about what the next size is.
            "view.bigger_tiles" | "view.smaller_tiles" => {
                let larger = id == "view.bigger_tiles";
                self.settings.gallery.tile_size =
                    next_tile_step(self.settings.gallery.tile_size, larger);
            }
            "view.next_theme" => {
                let at = palettes::THEMES
                    .iter()
                    .position(|theme| theme.id == self.theme.id)
                    .unwrap_or(0);
                let next = &palettes::THEMES[(at + 1) % palettes::THEMES.len()];
                self.settings.appearance.theme = next.id.to_owned();
                self.dress(ctx);
            }
            "view.as_list" => self.settings.gallery.as_list = !self.settings.gallery.as_list,
            "view.fullscreen" => {
                self.fullscreen = !self.fullscreen;
                self.apply_fullscreen(ctx);
            }
            "photo.edit" => self.edit_chosen(),
            "editor.close" => {
                self.close_tab(self.tabs.active(), ctx);
            }
            "editor.back" => self.editor_back(ctx),
            "editor.fullscreen" => {
                self.tabs.fullscreen = !self.tabs.fullscreen;
                self.apply_fullscreen(ctx);
            }
            "editor.next" => self.page_editor(1),
            "editor.previous" => self.page_editor(-1),
            "editor.next_ten" => self.page_editor(10),
            "editor.previous_ten" => self.page_editor(-10),
            // One pixel per point, about the middle of what is on screen —
            // and the whole of it again. The editor remembers the size of
            // its cell from the last frame, which is what the zoom is
            // measured against.
            "editor.actual" => {
                if let Some(editor) = self.tabs.active_editor_mut() {
                    let zoom = photosite_core::compare::one_to_one(editor.cell, editor.image);
                    editor.view = photosite_core::compare::settled(
                        photosite_core::compare::View {
                            zoom,
                            ..editor.view
                        },
                        editor.cell,
                        editor.image,
                    );
                }
            }
            "editor.fit" => {
                if let Some(editor) = self.tabs.active_editor_mut() {
                    editor.view = photosite_core::compare::View::FITTED;
                }
            }
            // A step closer or back about the middle of what is on screen —
            // the same step the tile zoom takes, so a key and a wheel notch
            // feel like the same thing.
            "editor.zoom_in" | "editor.zoom_out" => {
                if let Some(editor) = self.tabs.active_editor_mut() {
                    let factor = if id == "editor.zoom_in" {
                        1.2
                    } else {
                        1.0 / 1.2
                    };
                    let centre = editor.view.centre;
                    editor.view = photosite_core::compare::settled(
                        editor.view.zoom_about(factor, centre),
                        editor.cell,
                        editor.image,
                    );
                }
            }
            "view.settings" => self.show_settings = !self.show_settings,
            "photo.batch" => batch::open(self),
            "photo.describe" => describe::open(self),
            "photo.people" => {
                self.people.open = !self.people.open;
                if self.people.open {
                    self.people.stale = true;
                }
            }
            "view.filter" => self.show_filter = !self.show_filter,
            "view.clear_filter" => {
                self.filter_from.clear();
                self.filter_to.clear();
                self.set_filter(Filter::default());
            }
            "view.toggle_tree" => self.toggle_dock("tree"),
            "view.toggle_preview" => self.toggle_dock("preview"),
            "view.toggle_info" => self.toggle_dock("info"),
            "view.reset_layout" => {
                self.settings.window.layout = layout::DEFAULT.to_owned();
                self.settings.window.docks_hidden = String::new();
                self.layout = layout::parse_or_default(layout::DEFAULT);
                self.hidden.clear();
            }
            "go.back" => {
                let to = self.history.back().map(Path::to_path_buf);
                self.go(to);
            }
            "go.forward" => {
                let to = self.history.forward().map(Path::to_path_buf);
                self.go(to);
            }
            "go.up" => {
                let to = self.folder.as_deref().and_then(History::up_from);
                self.go(to);
            }
            "go.favourite" => {
                if let Some(folder) = self.folder.clone() {
                    self.toggle_favourite(&folder);
                }
            }
            "file.rename" => {
                if let Some(photo) = self.photo_at_cursor() {
                    let path = photo.path.clone();
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.asking = Some(files::Asking::Rename { path, name });
                }
            }
            "file.duplicate" => {
                let chosen = self.chosen_paths();
                if chosen.is_empty() {
                    self.status = t!("files-nothing-selected");
                } else {
                    let made = files::duplicate(&chosen);
                    self.did(made, |made| {
                        t!("files-duplicated", count = made.len() as i64)
                    });
                    self.reopen();
                }
            }
            // Delete takes a photograph out of the comparison rather than
            // off the disk. The same key, and in both places it means "get
            // this out of what I am looking at" — it is only in the gallery
            // that what one is looking at is the folder itself.
            "file.delete" if !self.tabs.manager_is_active() => self.delete_in_editor(ctx),
            "file.delete" if self.compare.is_some() => self.drop_from_comparison(),
            "file.delete" => {
                let chosen = self.chosen_paths();
                if chosen.is_empty() {
                    self.status = t!("files-nothing-selected");
                } else {
                    let count = chosen.len() as i64;
                    let outcome = files::delete(self, &chosen);
                    self.did(outcome, move |()| t!("files-deleted", count = count));
                    self.reopen();
                }
            }
            "file.new_folder" => {
                if let Some(folder) = self.folder.clone() {
                    self.asking = Some(files::Asking::NewFolder {
                        inside: folder,
                        name: String::new(),
                    });
                }
            }
            "file.reveal" => {
                if let Some(photo) = self.photo_at_cursor() {
                    files::reveal(&photo.path.clone());
                }
            }
            "photo.rate_0" => self.rate(0),
            "photo.rate_1" => self.rate(1),
            "photo.rate_2" => self.rate(2),
            "photo.rate_3" => self.rate(3),
            "photo.rate_4" => self.rate(4),
            "photo.rate_5" => self.rate(5),
            "photo.label_none" => self.label(ColorLabel::None),
            "photo.label_red" => self.label(ColorLabel::Red),
            "photo.label_yellow" => self.label(ColorLabel::Yellow),
            "photo.label_green" => self.label(ColorLabel::Green),
            "photo.label_blue" => self.label(ColorLabel::Blue),
            "photo.label_purple" => self.label(ColorLabel::Purple),
            "people.quick_1" => self.toggle_quick_person(0),
            "people.quick_2" => self.toggle_quick_person(1),
            "people.quick_3" => self.toggle_quick_person(2),
            "people.quick_4" => self.toggle_quick_person(3),
            "people.quick_5" => self.toggle_quick_person(4),
            "people.quick_6" => self.toggle_quick_person(5),
            "people.quick_7" => self.toggle_quick_person(6),
            "people.quick_8" => self.toggle_quick_person(7),
            "people.quick_9" => self.toggle_quick_person(8),
            "photo.pick" => self.flag(Flag::Picked),
            "photo.reject" => self.flag(Flag::Rejected),
            "photo.select_all" => self.select_all(),
            "nav.left" | "nav.right" | "nav.up" | "nav.down" | "nav.page_up" | "nav.page_down"
            | "nav.row_start" | "nav.row_end" | "nav.first" | "nav.last" => {
                self.navigate(id, false);
            }
            "photo.compare" => self.compare_chosen(),
            "photo.compare_next" => self.move_comparison_focus(1),
            "photo.compare_previous" => self.move_comparison_focus(-1),
            "sort.taken" => self.sort_by(SortField::TakenAt),
            "sort.name" => self.sort_by(SortField::Name),
            "sort.rating" => self.sort_by(SortField::Rating),
            "sort.modified" => self.sort_by(SortField::ModifiedAt),
            "sort.size" => self.sort_by(SortField::FileSize),
            "sort.dimensions" => self.sort_by(SortField::Dimensions),
            "sort.reverse" => {
                self.settings.gallery.sort_descending = !self.settings.gallery.sort_descending;
                self.relist();
            }
            "help.diagnostics" => self.show_diagnostics = !self.show_diagnostics,
            "file.open_folder" => self.ask_for_folder(ctx, Wanted::ToOpen),
            "file.copy" => self.onto_clipboard(ctx, false),
            "file.cut" => self.onto_clipboard(ctx, true),
            // In the manager, the files on the clipboard or else a picture;
            // in the editor, only ever a picture.
            "file.paste" if self.scope() == Scope::Manager => self.paste(ctx),
            "file.paste" | "file.new_from_clipboard" => {
                self.new_from_clipboard(ctx);
            }
            "file.save" | "file.save_as" => self.ask_where_to_save(ctx),
            "file.copy_to" => self.ask_where(Mode::Copy),
            "file.move_to" => self.ask_where(Mode::Move),
            "file.copy_again" => match self
                .settings
                .gallery
                .destination_for(Mode::Copy)
                .map(str::to_owned)
            {
                Some(folder) => self.send_to(Path::new(&folder), Mode::Copy),
                None => self.status = t!("files-nowhere-yet"),
            },
            "photo.rotate_left" => self.turn(-1),
            "photo.rotate_right" => self.turn(1),
            "file.open_with" => match self.photo_at_cursor() {
                Some(photo) => self.ask_shell(ShellAsk::ChooseApp(photo.path.clone())),
                None => self.status = t!("files-nothing-selected"),
            },
            "file.system_menu" => {
                let paths = self.one_folder_of_chosen();
                if !paths.is_empty() {
                    self.ask_shell(ShellAsk::Menu(paths));
                }
            }
            other => tracing::warn!(command = other, "command with no handler"),
        }
    }

    /// Puts what is chosen on the clipboard, ours and the system's both.
    fn onto_clipboard(&mut self, ctx: &egui::Context, cut: bool) {
        let chosen = clipboard::existing(&self.in_front_paths());
        if chosen.is_empty() {
            self.status = t!("files-nothing-selected");
            return;
        }

        let count = chosen.len() as i64;
        self.clipboard = clipboard::put(ctx, &chosen, cut);
        self.status = if cut {
            t!("files-cut-to-the-clipboard", count = count)
        } else {
            t!("files-on-the-clipboard", count = count)
        };
    }

    /// Brings whatever is on the clipboard into the open folder — or, when
    /// what is on it is a picture and no files, opens the picture as a new
    /// image.
    ///
    /// The system's files come first: somebody who copied files in Explorer
    /// means those files. Then a picture. What was copied here comes last,
    /// because on Windows it is on the system's clipboard as well whenever
    /// it is still the latest thing copied — and when it is not, a picture
    /// copied since is the one meant.
    fn paste(&mut self, ctx: &egui::Context) {
        let held = match clipboard::system_files() {
            Some(from_system) => from_system,
            None => match clipboard::picture() {
                Some(picture) => return self.new_image(ctx, picture),
                None => self.clipboard.clone(),
            },
        };

        let Some(folder) = self.folder.clone() else {
            self.status = t!("files-nowhere-to-paste");
            return;
        };

        let files = clipboard::pastable(&held);
        if files.is_empty() {
            self.status = t!("files-clipboard-empty");
            return;
        }

        self.start_transfer(files, folder, held.mode(), false, held.cut);
    }

    /// The picture on the clipboard, as a new image in a tab of its own.
    fn new_from_clipboard(&mut self, ctx: &egui::Context) -> bool {
        match clipboard::picture() {
            Some(picture) => {
                self.new_image(ctx, picture);
                true
            }
            None => {
                self.status = t!("files-no-picture");
                false
            }
        }
    }

    /// Opens pixels that have no file as a new image, in front.
    ///
    /// The picture is kept whole, to be saved whole. What is uploaded to be
    /// drawn is no larger than the graphics card takes — a fifty megapixel
    /// frame is wider than many of them allow a texture to be.
    pub fn new_image(&mut self, ctx: &egui::Context, picture: img::Rgb) {
        self.pasted_count += 1;
        let number = self.pasted_count;
        let (width, height) = (picture.width, picture.height);

        let largest = ctx.input(|input| input.max_texture_side).max(1) as u32;
        let drawn = if width > largest || height > largest {
            let (fitted_width, fitted_height) = img::fit(width, height, largest);
            img::resize(&picture, fitted_width, fitted_height).ok()
        } else {
            None
        };
        let shown = drawn.as_ref().unwrap_or(&picture);
        let texture = ctx.load_texture(
            format!("pasted {number}"),
            egui::ColorImage::from_rgb(
                [shown.width as usize, shown.height as usize],
                &shown.pixels,
            ),
            egui::TextureOptions::LINEAR,
        );

        self.tabs.open_pasted(editor::Pasted {
            number,
            pixels: Arc::new(picture),
            texture,
        });
        self.apply_fullscreen(ctx);
        self.status = t!(
            "files-pasted-picture",
            width = width as i64,
            height = height as i64
        );
    }

    /// Save, or Save as: only a pasted picture has anything to save yet.
    fn ask_where_to_save(&mut self, ctx: &egui::Context) {
        match self
            .tabs
            .active_editor()
            .and_then(|editor| editor.pasted.clone())
        {
            Some(pasted) => self.save_dialog(ctx, pasted.number),
            None => self.status = t!("files-nothing-to-save"),
        }
    }

    /// Asks where the pasted picture with this number goes. It starts in the
    /// folder open in the manager, which is where a picture put beside
    /// photographs is wanted.
    fn save_dialog(&mut self, ctx: &egui::Context, number: usize) {
        if self.folder_dialog.is_some() {
            return;
        }

        let start = picker::start_dir(
            self.folder.as_deref(),
            self.settings.gallery.last_folder.as_deref(),
        );
        let name = format!("{}.jpg", t!("editor-pasted", number = number as i64));
        self.folder_dialog = Some((
            picker::save(ctx, t!("save-as-title"), start, &name),
            Wanted::ToSaveAs(number),
        ));
    }

    /// Writes the pasted picture into the file chosen, on a thread of its
    /// own: a full-size photograph takes a noticeable moment to encode.
    fn save_pasted(&mut self, number: usize, path: PathBuf) {
        let Some(pixels) = self
            .tabs
            .editors()
            .iter()
            .filter_map(|editor| editor.pasted.as_ref())
            .find(|pasted| pasted.number == number)
            .map(|pasted| pasted.pixels.clone())
        else {
            return;
        };

        let path = with_a_format(path);
        let Some(format) = path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(img::encode::Format::of)
        else {
            return;
        };

        let to = path.clone();
        let task = self.tasks.spawn(t!("task-saving"), move |_, _| {
            img::encode::write(&to, &pixels, format, 92)
        });
        self.saving = Some((task, number, path));
    }

    /// Notices that a picture has been saved. From then on its tab is that
    /// file — and if saving it was the answer to closing it, it closes.
    fn collect_saving(&mut self, ctx: &egui::Context) {
        let Some((task, number, path)) = self.saving.clone() else {
            return;
        };

        let Some(task) = self
            .tasks
            .snapshot()
            .into_iter()
            .find(|finished| finished.id == task && finished.finished)
        else {
            return;
        };

        self.saving = None;
        self.tasks.forget_finished();
        if let Some(error) = task.error {
            tracing::error!(%error, "the picture could not be saved");
            self.status = error;
            self.close_after_save = None;
            self.quitting = false;
            return;
        }

        if let Some(tab) = self.tabs.of_pasted(number)
            && let Some(editor) = self.tabs.editor_mut(tab)
        {
            editor.saved_as(path.clone());
        }

        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.status = t!("files-saved-as", name = name);
        // Saved beside the photographs being looked at: there it is.
        if path.parent().is_some() && path.parent() == self.folder.as_deref() {
            self.reopen();
        }

        if self.close_after_save == Some(number) {
            self.close_after_save = None;
            if let Some(tab) = self
                .tabs
                .editors()
                .iter()
                .position(|editor| editor.path == path)
            {
                self.close_tab(tab + 1, ctx);
            }

            if self.quitting {
                self.carry_on_quitting(ctx);
            }
        }
    }

    /// The first pasted picture that has not been saved, and its tab.
    fn first_unsaved(&self) -> Option<(usize, usize)> {
        self.tabs
            .editors()
            .iter()
            .enumerate()
            .find_map(|(at, editor)| editor.pasted.as_ref().map(|pasted| (at + 1, pasted.number)))
    }

    /// On with closing the window: the next unsaved picture is asked about,
    /// and when there are none left the window closes.
    fn carry_on_quitting(&mut self, ctx: &egui::Context) {
        match self.first_unsaved() {
            Some((tab, number)) => {
                self.tabs.activate(tab);
                self.closing = Some(number);
            }
            None => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    /// The window was asked to close. Unsaved pictures hold it open until
    /// somebody has said what becomes of each of them.
    fn hold_the_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }

        if let Some((tab, number)) = self.first_unsaved() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.quitting = true;
            self.tabs.activate(tab);
            self.apply_fullscreen(ctx);
            self.closing = Some(number);
        }
    }

    /// The question asked before a pasted picture closes unsaved.
    fn closing_window(&mut self, ctx: &egui::Context) {
        let Some(number) = self.closing else {
            return;
        };

        if self.tabs.of_pasted(number).is_none() {
            self.closing = None;
            return;
        }

        let mut choice: Option<Closing> = None;
        let shown = dialog::window(ctx, &self.settings.window, "closing", t!("closing-title"))
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                dialog::spacious(ui);
                ui.label(t!(
                    "closing-question",
                    name = t!("editor-pasted", number = number as i64)
                ));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button(t!("closing-save")).clicked() {
                        choice = Some(Closing::Save);
                    }
                    if ui.button(t!("closing-discard")).clicked() {
                        choice = Some(Closing::Discard);
                    }
                    if ui.button(t!("ask-cancel")).clicked() {
                        choice = Some(Closing::Cancel);
                    }
                });

                if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    choice = Some(Closing::Cancel);
                }
            });
        dialog::remember(&mut self.settings.window, "closing", &shown);

        if let Some(choice) = choice {
            self.answer_closing(ctx, choice);
        }
    }

    /// Does what was answered about the pasted picture being closed.
    fn answer_closing(&mut self, ctx: &egui::Context, choice: Closing) {
        let Some(number) = self.closing else {
            return;
        };
        let Some(tab) = self.tabs.of_pasted(number) else {
            self.closing = None;
            return;
        };

        match choice {
            Closing::Save => {
                self.closing = None;
                self.close_after_save = Some(number);
                self.save_dialog(ctx, number);
            }
            Closing::Discard => {
                self.closing = None;
                self.tabs.close(tab);
                self.apply_fullscreen(ctx);
                if self.quitting {
                    self.carry_on_quitting(ctx);
                }
            }
            Closing::Cancel => {
                self.closing = None;
                self.quitting = false;
            }
        }
    }

    /// Whether a command can be given right now, beyond whether it can be
    /// given from here at all — which the menu greys out and the keys
    /// quietly do nothing about.
    pub fn can_run(&self, id: &str) -> bool {
        match id {
            "go.back" => self.history.can_go_back(),
            "go.forward" => self.history.can_go_forward(),
            "go.up" => self.folder.as_deref().and_then(History::up_from).is_some(),
            "photo.rotate_left" | "photo.rotate_right" => self.turnable() > 0,
            "file.save" | "file.save_as" => self
                .tabs
                .active_editor()
                .is_some_and(|editor| editor.pasted.is_some()),
            "view.clear_filter" => self.filter.is_active(),
            "file.rescan" | "file.new_folder" | "go.favourite" => self.folder.is_some(),
            "file.open_with" | "file.system_menu" => shell::AVAILABLE && !self.selection.is_empty(),
            "file.delete" | "file.copy" | "file.copy_to" | "file.copy_again"
                if !self.tabs.manager_is_active() =>
            {
                !self.in_front_paths().is_empty()
            }
            "file.copy" | "file.cut" | "file.delete" | "file.duplicate" | "file.rename"
            | "file.copy_to" | "file.move_to" | "file.copy_again" | "file.reveal"
            | "photo.edit" => !self.selection.is_empty(),
            _ => true,
        }
    }

    /// Whether a command that is a switch is on. Nothing for the ones that
    /// are not switches.
    pub fn checked(&self, id: &str) -> Option<bool> {
        let dock = |name: &str| !self.hidden.iter().any(|hidden| hidden == name);
        let sorted_by =
            |field: SortField| Some(SortField::from_id(&self.settings.gallery.sort_field) == field);
        match id {
            "view.recursive" => Some(self.settings.gallery.recursive),
            "view.as_list" => Some(self.settings.gallery.as_list),
            "go.favourite" => Some(
                self.folder
                    .as_deref()
                    .is_some_and(|folder| self.settings.gallery.is_favourite(folder)),
            ),
            "view.filter" => Some(self.show_filter),
            "view.toggle_tree" => Some(dock("tree")),
            "view.toggle_preview" => Some(dock("preview")),
            "view.toggle_info" => Some(dock("info")),
            "view.fullscreen" => Some(self.fullscreen),
            "editor.fullscreen" => Some(self.tabs.fullscreen),
            "sort.reverse" => Some(self.settings.gallery.sort_descending),
            "sort.taken" => sorted_by(SortField::TakenAt),
            "sort.name" => sorted_by(SortField::Name),
            "sort.rating" => sorted_by(SortField::Rating),
            "sort.modified" => sorted_by(SortField::ModifiedAt),
            "sort.size" => sorted_by(SortField::FileSize),
            "sort.dimensions" => sorted_by(SortField::Dimensions),
            _ => None,
        }
    }

    /// A quarter-turn, clockwise for a positive number, on everything chosen
    /// that can be turned without re-encoding it.
    ///
    /// The catalogue turns at once and the file follows on the writer's
    /// thread, the same way a star does. The tile turns once the file has:
    /// its picture is decoded from the file, and until the file says so a
    /// fresh one would come out the old way.
    fn turn(&mut self, quarters: i32) {
        let chosen: Vec<(PhotoId, bool)> = self
            .acting_on()
            .into_iter()
            .filter_map(|at| self.photo(at))
            .map(|photo| {
                let embedded =
                    photosite_meta::target_for(&photo.path) == photosite_meta::Target::Embedded;
                (photo.id, embedded)
            })
            .collect();
        if chosen.is_empty() {
            self.status = t!("files-nothing-selected");
            return;
        }

        let turnable: Vec<PhotoId> = chosen
            .iter()
            .filter(|(_, embedded)| *embedded)
            .map(|(id, _)| *id)
            .collect();
        let skipped = chosen.len() - turnable.len();
        if turnable.is_empty() {
            self.status = t!("files-turn-only-jpeg");
            return;
        }

        let Some(catalog) = self.catalog.as_mut() else {
            tracing::error!("there is no catalogue; nothing can be turned");
            return;
        };

        let turned = match catalog.turn(&turnable, quarters, now()) {
            Ok(turned) => turned,
            Err(error) => {
                let error = format!("{error:#}");
                tracing::error!(%error, "the turn could not be written");
                self.status = error;
                return;
            }
        };

        for (id, orientation) in &turned {
            if let Some(photo) = self.all.iter_mut().find(|photo| photo.id == *id) {
                photo.orientation = *orientation;
            }
        }

        // The face frames moved with it, and the details were worked out
        // for the frame the other way round.
        self.preview_faces_of = None;
        self.info_of = None;
        self.start_writing();

        let count = turned.len() as i64;
        self.status = if skipped == 0 {
            t!("files-turned", count = count)
        } else {
            t!(
                "files-turned-not-all",
                count = count,
                skipped = skipped as i64
            )
        };
    }

    /// How many of the photographs chosen can be turned.
    pub fn turnable(&self) -> usize {
        self.acting_on()
            .into_iter()
            .filter_map(|at| self.photo(at))
            .filter(|photo| {
                photosite_meta::target_for(&photo.path) == photosite_meta::Target::Embedded
            })
            .count()
    }

    /// Throws away the pictures of what the writer has just turned, so they
    /// are decoded again from the file that now says which way up it is.
    fn collect_turned(&mut self) {
        let turned: Vec<PathBuf> = self.turned.1.try_iter().collect();
        for path in turned {
            let gone: Vec<Key> = self
                .textures
                .keys()
                .filter(|(of, _)| *of == path)
                .cloned()
                .collect();
            for key in gone {
                self.textures.remove(&key);
                self.order.retain(|kept| kept != &key);
                self.images.forget(&key);
            }
        }
    }

    /// The key bound to a command, written the way the platform writes one
    /// in a menu: `Ctrl+Shift+S` on Windows and Linux, `⇧⌘S` on the Mac.
    pub fn shortcut_label(&self, id: &str) -> Option<String> {
        let shortcut = self.bindings.shortcut(id)?;
        if cfg!(target_os = "macos")
            && let Some(key) = egui::Key::from_name(&shortcut.key)
        {
            let mut modifiers = egui::Modifiers::NONE;
            modifiers.command = shortcut.ctrl;
            modifiers.mac_cmd = shortcut.ctrl;
            modifiers.shift = shortcut.shift;
            modifiers.alt = shortcut.alt;
            return Some(
                egui::KeyboardShortcut::new(modifiers, key)
                    .format(&egui::ModifierNames::SYMBOLS, true),
            );
        }

        Some(shortcut.to_string())
    }

    /// The kind of file the menu is about: the one under the cursor.
    pub fn menu_extension(&self) -> Option<String> {
        self.photo_at_cursor()?
            .path
            .extension()
            .map(|extension| extension.to_string_lossy().to_lowercase())
    }

    /// What is chosen, as far as one question to the system can cover it:
    /// the photographs in the folder of the first. Says so when that is not
    /// all of them.
    fn one_folder_of_chosen(&mut self) -> Vec<PathBuf> {
        let mut chosen = self.chosen_paths();
        // The one under the cursor first, so the folder asked about is the
        // folder of the photograph the menu was opened on.
        if let Some(current) = self.photo_at_cursor().map(|photo| photo.path.clone())
            && let Some(at) = chosen.iter().position(|path| *path == current)
        {
            let current = chosen.remove(at);
            chosen.insert(0, current);
        }

        let paths = shell::one_folder(&chosen);
        if chosen.is_empty() {
            self.status = t!("files-nothing-selected");
        } else if paths.len() < chosen.len() {
            let folder = paths
                .first()
                .and_then(|path| path.parent())
                .map(|folder| folder.display().to_string())
                .unwrap_or_default();
            self.status = t!(
                "files-one-folder-only",
                count = paths.len() as i64,
                folder = folder
            );
        }

        paths
    }

    /// Hands what is chosen to a program the system offered.
    pub fn open_in(&mut self, handler: &shell::Handler, extension: &str) {
        let paths = self.one_folder_of_chosen();
        if paths.is_empty() {
            return;
        }

        let outcome = shell::open_with(handler, extension, &paths);
        if let Err(error) = outcome {
            let error = format!("{error:#}");
            tracing::warn!(%error, program = handler.name, "the program would not open them");
            self.status = error;
        }
    }

    /// Asks for something of the system's, once the menu is off the screen.
    fn ask_shell(&mut self, ask: ShellAsk) {
        // One frame drawn without the menu, then the next one asks.
        self.shell_waiting = Some((ask, 1));
    }

    /// Shows what the menu asked the system for, when the frame that took
    /// the menu away has been drawn. Called before anything else is drawn,
    /// so the screen behind the system's menu is the one without ours.
    fn shell_when_clear(&mut self, ctx: &egui::Context) {
        let Some((_, frames)) = self.shell_waiting.as_mut() else {
            return;
        };

        if *frames > 0 {
            *frames -= 1;
            ctx.request_repaint();
            return;
        }

        let Some((ask, _)) = self.shell_waiting.take() else {
            return;
        };
        match ask {
            ShellAsk::Menu(paths) => match shell::system_menu(&paths) {
                Ok(shell::Chosen::Nothing) => {}
                Ok(shell::Chosen::Command(id)) => {
                    // The menu spoke for these and no others, so the command
                    // does too: a delete chosen on one folder's photographs
                    // must not reach the other folder's.
                    self.selection = self
                        .visible
                        .iter()
                        .enumerate()
                        .filter(|(_, at)| paths.contains(&self.all[**at].path))
                        .map(|(position, _)| position)
                        .collect();
                    self.run(id, ctx);
                }
                Err(error) => {
                    let error = format!("{error:#}");
                    tracing::warn!(%error, "the system menu could not be shown");
                    self.status = error;
                }
            },
            ShellAsk::ChooseApp(path) => {
                if let Err(error) = shell::choose_app(&path) {
                    let error = format!("{error:#}");
                    tracing::warn!(%error, "the system would not offer a program");
                    self.status = error;
                }
            }
        }
    }

    /// The photographs the next rating lands on.
    fn chosen(&self) -> Vec<PhotoId> {
        self.acting_on()
            .into_iter()
            .filter_map(|at| self.photo(at))
            .map(|photo| photo.id)
            .collect()
    }

    /// Where in the gallery the next rating lands.
    ///
    /// The selection — unless a comparison is open, and then it is the one
    /// photograph with the focus, or a photograph is open in the editor, and
    /// then it is that one. The keys are the same keys; what they land on is
    /// whatever is being looked at, which is the only thing anybody pressing
    /// `3` ever means. A photograph the gallery does not hold — one from
    /// another folder, a pasted picture — is nowhere to land, and nothing
    /// happens rather than the selection behind the tab being rated unseen.
    fn acting_on(&self) -> Vec<usize> {
        if let Some(editor) = self.tabs.active_editor() {
            return self.position_of(&editor.path).into_iter().collect();
        }

        match &self.compare {
            Some(compare) => self.position_of(compare.focused()).into_iter().collect(),
            None => self.selection.iter().copied().collect(),
        }
    }

    /// Where a photograph sits in the gallery right now.
    ///
    /// By path, because a comparison outlives a re-sort. It answers `None`
    /// for a photograph the filter has since hidden, and then the rating
    /// keys do nothing rather than landing on the wrong row.
    pub fn position_of(&self, path: &Path) -> Option<usize> {
        (0..self.count()).find(|at| self.photo(*at).map(|photo| photo.path.as_path()) == Some(path))
    }

    /// The photograph so many places on from this one, in the order the
    /// gallery shows. `None` at either end, and for a photograph that is no
    /// longer in the gallery at all.
    pub fn neighbour_of(&self, path: &Path, by: isize) -> Option<PathBuf> {
        let at = self.position_of(path)?;
        let to = at.checked_add_signed(by)?;
        self.photo(to).map(|photo| photo.path.clone())
    }

    /// Where the keys land: in the editor when a photograph is in front,
    /// otherwise in the manager.
    fn scope(&self) -> Scope {
        if self.tabs.manager_is_active() {
            Scope::Manager
        } else {
            Scope::Editor
        }
    }

    /// Opens the tile at this position in a tab of its own.
    pub fn edit(&mut self, at: usize) {
        let Some(path) = self.photo(at).map(|photo| photo.path.clone()) else {
            return;
        };

        self.tabs.open(path);
    }

    /// `Enter` in the manager: the tile the cursor is on, or a word about
    /// there being none.
    fn edit_chosen(&mut self) {
        match self.selected {
            Some(at) => self.edit(at),
            None => self.status = t!("editor-nothing-chosen"),
        }
    }

    /// Brings a tab to the front. The screen follows: the editor's
    /// fullscreen is the editor's, and the manager is never shown in it.
    pub fn activate_tab(&mut self, tab: usize, ctx: &egui::Context) {
        self.tabs.activate(tab);
        self.apply_fullscreen(ctx);
    }

    /// Closes a tab — from its cross or from the key. The one place the
    /// question about unsaved work will be asked, once there is any.
    pub fn close_tab(&mut self, tab: usize, ctx: &egui::Context) -> bool {
        let Some(editor) = self.tabs.editors().get(tab.wrapping_sub(1)) else {
            return false;
        };

        if !editor.can_close() {
            // The question, rather than a tab that will not close.
            if let Some(pasted) = &editor.pasted {
                self.closing = Some(pasted.number);
            }
            self.tabs.activate(tab);
            return false;
        }

        self.tabs.close(tab);
        self.apply_fullscreen(ctx);
        true
    }

    /// `Enter` in the editor: the tab closes and the manager stands on its
    /// photograph — the folder opened if it has to be, the tree unfolded to
    /// it, the tile chosen and scrolled into view.
    fn editor_back(&mut self, ctx: &egui::Context) {
        // A pasted picture stands nowhere in the manager, and going back to
        // the manager must not ask whether to throw it away.
        if self
            .tabs
            .active_editor()
            .is_some_and(|editor| editor.pasted.is_some())
        {
            self.tabs.activate(editor::Tabs::MANAGER);
            self.apply_fullscreen(ctx);
            return;
        }

        let tab = self.tabs.active();
        let Some(path) = self.tabs.active_editor().map(|editor| editor.path.clone()) else {
            return;
        };

        if !self.close_tab(tab, ctx) {
            return;
        }

        self.tabs.activate(editor::Tabs::MANAGER);
        self.apply_fullscreen(ctx);
        self.show_in_manager(&path);
    }

    /// Puts the manager on a photograph, wherever it is. The folder is
    /// opened only if the photograph is not already in the gallery —
    /// which it is, however deep, when subfolders are included.
    pub fn show_in_manager(&mut self, path: &Path) {
        if self.position_of(path).is_none()
            && let Some(folder) = path.parent().map(Path::to_path_buf)
            && folder.is_dir()
        {
            self.open(folder);
        }

        match self.position_of(path) {
            Some(at) => {
                self.select_only(at);
                self.scroll_grid_to = Some(at);
            }
            None => self.status = t!("editor-gone"),
        }
    }

    /// Turns the page in the editor: the same tab, the photograph so many
    /// places along in the gallery's order. Nothing happens at either end,
    /// and nothing happens for a photograph the gallery has moved on
    /// without. A jump of several that would run past an end stops on the
    /// last photograph there is: ten on with four left means the last one,
    /// not a key that does nothing.
    pub fn page_editor(&mut self, by: isize) {
        let Some(path) = self.tabs.active_editor().map(|editor| editor.path.clone()) else {
            return;
        };

        let Some(at) = self.position_of(&path) else {
            return;
        };
        let Some(last) = self.count().checked_sub(1) else {
            return;
        };
        let to = at.saturating_add_signed(by).min(last);
        if to == at {
            return;
        }
        let Some(next) = self.photo(to).map(|photo| photo.path.clone()) else {
            return;
        };

        // The tab is retargeted, not a new one opened: paging through a
        // folder must not leave a tab per photograph behind.
        if let Some(editor) = self.tabs.active_editor_mut()
            && editor.can_close()
        {
            editor.show(next);
            self.follow_in_manager(to);
        }
    }

    /// The manager follows the editor: the tile of the photograph the page
    /// was turned to is chosen and will be in view when the manager is next
    /// in front, so that leaving the editor any way at all — `Esc`, the
    /// cross, a click on the manager's tab — lands where the looking ended.
    ///
    /// A selection of several is left alone. Somebody built it, and turning
    /// a page to look at its neighbours must not throw it away.
    ///
    /// It costs nothing while the editor is in front: the grid is not drawn
    /// then, and the scroll waits until it is.
    fn follow_in_manager(&mut self, at: usize) {
        if self.selection.len() > 1 {
            return;
        }

        self.select_only(at);
        self.scroll_grid_to = Some(at);
    }

    /// `Delete` in the editor: the photograph in front goes to the recycle
    /// bin, and the tab moves on to the next one, the way a viewer does —
    /// somebody weeding a folder one photograph at a time wants the next
    /// one, not the manager. The one before when it was the last; the tab
    /// closes when it was the only one.
    ///
    /// A pasted picture has no file to delete, and nothing happens.
    fn delete_in_editor(&mut self, ctx: &egui::Context) {
        let Some(path) = self
            .tabs
            .active_editor()
            .filter(|editor| editor.pasted.is_none())
            .map(|editor| editor.path.clone())
        else {
            return;
        };

        let next = self.after_deleting(&path);
        let outcome = files::delete(self, std::slice::from_ref(&path));
        let deleted = outcome.is_ok();
        self.did(outcome, |()| t!("files-deleted", count = 1));
        if !deleted {
            return;
        }

        self.reopen();
        match next {
            Some(next) => {
                let at = self.position_of(&next);
                if let Some(editor) = self.tabs.active_editor_mut() {
                    editor.show(next);
                }
                if let Some(at) = at {
                    self.follow_in_manager(at);
                }
            }
            None => {
                self.close_tab(self.tabs.active(), ctx);
            }
        }
    }

    /// What the editor shows once this photograph is gone: the next one in
    /// the gallery, or the one before when it was the last. Nothing when it
    /// was the only one, or is not in the gallery at all.
    fn after_deleting(&self, path: &Path) -> Option<PathBuf> {
        self.neighbour_of(path, 1)
            .or_else(|| self.neighbour_of(path, -1))
    }

    /// Tells the window whether to fill the screen: when the manager asked
    /// for it, or when the editor did and is in front.
    fn apply_fullscreen(&self, ctx: &egui::Context) {
        let wanted = self.fullscreen || (!self.tabs.manager_is_active() && self.tabs.fullscreen);
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(wanted));
    }

    /// Opens the comparison on what is chosen, or closes the one that is
    /// open. One key, both ways: nobody should have to hunt for the way out.
    fn compare_chosen(&mut self) {
        if self.compare.take().is_some() {
            return;
        }

        let chosen = self.chosen_paths();
        match Compare::open(&chosen) {
            Some(compare) => {
                if chosen.len() > photosite_core::compare::MOST {
                    self.status = t!(
                        "compare-only-four",
                        count = photosite_core::compare::MOST as i64
                    );
                }

                self.compare = Some(compare);
            }
            None => self.status = t!("compare-needs-two"),
        }
    }

    fn move_comparison_focus(&mut self, by: isize) {
        if let Some(compare) = &mut self.compare {
            compare.move_focus(by);
        }
    }

    /// Takes the focused photograph out of the comparison, and closes the
    /// comparison when what is left is no longer one. The file is untouched.
    fn drop_from_comparison(&mut self) {
        if let Some(compare) = &mut self.compare
            && !compare.drop_focused()
        {
            self.compare = None;
        }
    }

    pub fn is_selected(&self, at: usize) -> bool {
        self.selection.contains(&at)
    }

    /// A click on a tile, with whatever was held: plain, Ctrl, Shift and
    /// Ctrl+Shift, the way Explorer has had them for thirty years. Getting
    /// this wrong is not a small thing: the rating keys land on whatever is
    /// selected.
    pub fn click_tile(&mut self, at: usize, ctrl: bool, shift: bool) {
        match (ctrl, shift) {
            (true, true) => self.select_through_also(at),
            (false, true) => self.select_through(at),
            (true, false) => self.select_also(at),
            (false, false) => self.select_only(at),
        }
    }

    /// A plain click: this one, and nothing else.
    pub fn select_only(&mut self, at: usize) {
        self.selection.clear();
        self.selection.insert(at);
        self.selected = Some(at);
        self.anchor = Some(at);
    }

    /// Ctrl-click: add it or take it away, and leave the rest alone.
    pub fn select_also(&mut self, at: usize) {
        self.anchor = Some(at);
        if !self.selection.remove(&at) {
            self.selection.insert(at);
            self.selected = Some(at);
        } else if self.selected == Some(at) {
            // The tile the preview follows was just taken out of the
            // selection, so the preview follows something still in it rather
            // than going blank.
            self.selected = self.selection.iter().next().copied();
        }
    }

    /// Shift-click: everything from the anchor to this one, and nothing
    /// else. The anchor stays where it was, so a second Shift-click
    /// measures from the same place and the range can be widened or
    /// narrowed rather than only ever grown.
    pub fn select_through(&mut self, at: usize) {
        self.selection = self.range_to(at);
        self.selected = Some(at);
    }

    /// Ctrl+Shift-click: everything from the anchor to this one, on top of
    /// what is already selected.
    pub fn select_through_also(&mut self, at: usize) {
        self.selection.extend(self.range_to(at));
        self.selected = Some(at);
    }

    fn range_to(&self, at: usize) -> BTreeSet<usize> {
        let from = self.anchor.or(self.selected).unwrap_or(at);
        let (first, last) = if from <= at { (from, at) } else { (at, from) };
        (first..=last).filter(|at| *at < self.count()).collect()
    }

    /// A key that moves through the gallery: the arrows, Home and End, the
    /// pages. With Shift held the selection stretches from the anchor to
    /// where the key landed; without it the landing tile is the selection.
    /// Either way the gallery scrolls to keep it in view.
    ///
    /// "Up" and "down" are a row apart, and a row is however many tiles the
    /// grid last fitted across — which the grid says, every frame, because
    /// nothing else knows. Home and End are the ends of the row; with Ctrl
    /// they are the ends of the folder, the way Explorer has them.
    pub fn navigate(&mut self, id: &str, extend: bool) {
        let count = self.count();
        if count == 0 {
            return;
        }

        let cols = self.grid_cols.max(1);
        let page = self.grid_page_rows.max(1) * cols;
        let last = count - 1;
        let at = match self.selected {
            Some(at) => at.min(last),
            // Nothing chosen yet: the first key lands on the first tile,
            // whichever key it is. Explorer does the same.
            None => {
                self.select_only(0);
                self.scroll_grid_to = Some(0);
                return;
            }
        };
        let row_start = at - at % cols;
        let target = match id {
            "nav.left" => at.saturating_sub(1),
            "nav.right" => (at + 1).min(last),
            "nav.up" => at.saturating_sub(cols),
            // A row that exists with no tile beneath this one lands on the
            // last tile there is, rather than doing nothing.
            "nav.down" => {
                if at + cols <= last {
                    at + cols
                } else if row_start + cols <= last {
                    last
                } else {
                    at
                }
            }
            "nav.page_up" => at.saturating_sub(page),
            "nav.page_down" => (at + page).min(last),
            "nav.row_start" => row_start,
            "nav.row_end" => (row_start + cols - 1).min(last),
            "nav.first" => 0,
            "nav.last" => last,
            _ => return,
        };

        if extend {
            self.select_through(target);
        } else {
            self.select_only(target);
        }

        self.scroll_grid_to = Some(target);
    }

    fn select_all(&mut self) {
        self.selection = (0..self.count()).collect();
        if self.selected.is_none() {
            self.selected = self.selection.iter().next().copied();
        }
    }

    /// Queues the selection to be written into the files themselves.
    ///
    /// Always in the same breath as the catalogue change, so the two cannot
    /// come apart: the queue names the photograph and the write reads the
    /// catalogue, so whatever order things happen in, what lands in the file
    /// is what the catalogue says.
    fn queue_write(&mut self, photos: &[PhotoId]) {
        if photos.is_empty() {
            return;
        }

        let now = now();
        self.write_catalog(|catalog| catalog.enqueue(photos, now));
        self.start_writing();
    }

    /// Drains the queue on a thread of its own.
    ///
    /// Writing metadata means rewriting a six megabyte file. Doing that on
    /// the way to the next frame would stall the window for as long as the
    /// disk takes, and somebody culling a folder makes one of these every
    /// time they press a key.
    fn start_writing(&mut self) {
        if self.writing.is_some() {
            return;
        }

        // Nothing waiting means no thread. Opening a folder asks every time,
        // and spawning one to find out there is nothing to do is a thread
        // per folder for no reason.
        let Some(catalog) = self.catalog.as_ref() else {
            return;
        };

        match catalog.outbox() {
            Ok((0, _)) => return,
            Ok(_) => {}
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "cannot tell what is unwritten");
                return;
            }
        }

        let path = self.paths.catalog();
        let waker = self.waker.clone();
        let turned = self.turned.0.clone();
        let title = t!("task-writing-metadata");
        self.writing = Some(self.tasks.spawn(title, move |cancel, progress| {
            let mut catalog = Catalog::open(&path)?;
            let mut done = 0u64;

            loop {
                if cancel.cancelled() {
                    break;
                }

                let due = catalog.due(now(), 64)?;
                if due.is_empty() {
                    // Anything left is waiting out a backoff or has given up.
                    // Waiting here rather than finishing is what makes a file
                    // that was open elsewhere get written once it is closed,
                    // without somebody having to touch it again.
                    let (waiting, given_up) = catalog.outbox()?;
                    if waiting <= given_up {
                        break;
                    }

                    for _ in 0..30 {
                        if cancel.cancelled() {
                            return Ok(());
                        }

                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }

                    continue;
                }

                for entry in due {
                    if cancel.cancelled() {
                        break;
                    }

                    let path = entry.photo.path.clone();
                    match photosite_meta::write_entry(&entry) {
                        Ok(_) => match photosite_core::FileIdentity::read(&path) {
                            Ok(identity) => {
                                catalog.written(&entry, &identity)?;
                                if entry.turned {
                                    // The window may be gone already, and
                                    // then there is nobody to tell.
                                    let _ = turned.send(path.clone());
                                }
                            }
                            // Written but we cannot see it any more: the
                            // entry stays so the row is brought up to date
                            // on another go.
                            Err(error) => catalog.write_failed(
                                entry.photo.id,
                                now(),
                                &format!("written, but cannot be read back: {error}"),
                            )?,
                        },
                        Err(error) => {
                            let error = format!("{error:#}");
                            tracing::warn!(path = %path.display(), %error, "the metadata could not be written");
                            catalog.write_failed(entry.photo.id, now(), &error)?;
                        }
                    }

                    done += 1;
                    progress.report(done, None, path.display().to_string());
                }

                if let Some(ctx) = waker.get() {
                    ctx.request_repaint();
                }
            }

            Ok(())
        }));
    }

    /// Notices that the drain has finished.
    fn collect_writing(&mut self) {
        let Some(id) = self.writing else {
            return;
        };

        if self
            .tasks
            .snapshot()
            .into_iter()
            .any(|task| task.id == id && task.finished)
        {
            self.writing = None;
            self.wrote_at = Some(std::time::Instant::now());
            self.tasks.forget_finished();
        }
    }

    /// Writes through to the catalogue, and says so when it cannot.
    ///
    /// A change that reached the screen and not the disk is the worst of the
    /// three possible outcomes, so it is never allowed to pass in silence.
    fn write_catalog<F>(&mut self, what: F)
    where
        F: FnOnce(&mut Catalog) -> anyhow::Result<()>,
    {
        let Some(catalog) = self.catalog.as_mut() else {
            tracing::error!("there is no catalogue; the change is on screen only");
            return;
        };

        if let Err(error) = what(catalog) {
            tracing::error!(error = %format!("{error:#}"), "the change could not be written");
        }
    }

    /// The stars, on everything selected.
    ///
    /// The rows on screen are changed too rather than being read back. The
    /// order is deliberately **not** redone: rating while sorted by rating
    /// would slide the tile out from under the hand that just rated it, and
    /// culling a folder is done by holding the keys down.
    fn rate(&mut self, stars: u8) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        self.write_catalog(|catalog| catalog.set_rating(&chosen, stars));
        self.queue_write(&chosen);
        let stars = stars.min(photosite_core::domain::Organisation::MAX_RATING);
        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                photo.organisation.rating = stars;
            }
        }
        self.facets.reorganised(&self.all);
    }

    /// A colour label, which toggles like the verdict: the same colour again
    /// takes it off. In the editor that is the only way to take it off, as
    /// `0` there fits the photograph to the screen.
    fn label(&mut self, label: ColorLabel) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        let already = label != ColorLabel::None
            && self
                .acting_on()
                .into_iter()
                .filter_map(|at| self.photo(at))
                .all(|photo| photo.organisation.label == label);
        let label = if already { ColorLabel::None } else { label };

        self.write_catalog(|catalog| catalog.set_label(&chosen, label));
        self.queue_write(&chosen);
        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                photo.organisation.label = label;
            }
        }
        // The filter offers the colours the folder holds, the one just given
        // among them.
        self.facets.reorganised(&self.all);
    }

    /// The culling verdict, which toggles.
    ///
    /// Pressing P on something already picked takes the pick off. Without
    /// that there is no way back to undecided from the keyboard, and culling
    /// is done with one hand on the keys.
    fn flag(&mut self, flag: Flag) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        let already = self
            .acting_on()
            .into_iter()
            .filter_map(|at| self.photo(at))
            .all(|photo| photo.organisation.flag == flag);
        let wanted = if already { Flag::None } else { flag };

        // The verdict is not an XMP property and nothing is written into
        // the file for it — but the queue is still nudged, because the file
        // is rewritten from the catalogue as a whole and this keeps one code
        // path rather than two.
        self.write_catalog(|catalog| catalog.set_flag(&chosen, wanted));
        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                photo.organisation.flag = wanted;
            }
        }
        self.facets.reorganised(&self.all);
    }

    /// Fills the text fields from the photograph, when it is a different one.
    ///
    /// Comparing by path and not by position: the position changes whenever
    /// the order does, and reloading a field somebody is typing into would
    /// take the words back out from under them.
    pub fn load_edits(&mut self, photo: &Photo) {
        if self.edit_of.as_deref() == Some(photo.path.as_path()) {
            return;
        }

        self.edit_of = Some(photo.path.clone());
        self.edit_title = photo.organisation.title.clone().unwrap_or_default();
        self.edit_description = photo.organisation.description.clone().unwrap_or_default();
        self.edit_keywords = photo.organisation.keywords.join(", ");
        self.edit_place = photo.place.map(|place| place.typed()).unwrap_or_default();
        self.edit_person.clear();
    }

    /// Says by hand that the person whose name was typed is on the chosen
    /// photographs — turned away, behind the camera, or simply not found by
    /// the detector. Ported from v1's "Assign person".
    ///
    /// The name goes into the keywords and the file exactly as a named face
    /// would, so nothing downstream can tell the two apart; the People
    /// window is where the faces themselves are named.
    pub fn tag_person_from_panel(&mut self) {
        let name = self.edit_person.trim().to_owned();
        let chosen = self.chosen();
        if name.is_empty() || chosen.is_empty() {
            return;
        }

        let now = now();
        self.write_catalog(move |catalog| {
            let person = catalog.person_named(&name)?;
            for photo in &chosen {
                catalog.tag_person(*photo, person, now)?;
            }

            Ok(())
        });
        self.edit_person.clear();
        // `tag_person` queues the file itself; what is left is to show it.
        self.relist();
        self.start_writing();
    }

    /// Who holds the nine places `Alt+1` to `Alt+9` stand for: the names
    /// in the settings, or with none written there, the first nine people
    /// by name.
    pub fn quick_people(&self) -> Vec<String> {
        let written = self.settings.faces.quick_names();
        if !written.is_empty() {
            return written;
        }

        self.catalog
            .as_ref()
            .and_then(|catalog| catalog.people().ok())
            .unwrap_or_default()
            .into_iter()
            .take(9)
            .map(|person| person.name)
            .collect()
    }

    /// Puts the person holding this place on what is being looked at, or
    /// takes them off when they are on all of it already — the way `P`
    /// works, and for the same reason: paging through a folder with one
    /// hand on the keys, a wrong press has to be undone by pressing again.
    ///
    /// The rows on screen are changed rather than read back, and nothing is
    /// filtered again: with a person chosen in the filter, taking them off
    /// would slide the photograph out from under whoever just pressed the
    /// key.
    fn toggle_quick_person(&mut self, place: usize) {
        let Some(name) = self.quick_people().into_iter().nth(place) else {
            self.status = t!("people-quick-none", slot = (place + 1) as i64);
            return;
        };

        let chosen = self.chosen();
        if chosen.is_empty() {
            self.status = t!("files-nothing-selected");
            return;
        }

        let same = |tag: &photosite_core::people::Tag| tag.name.eq_ignore_ascii_case(&name);
        let on_all = self
            .acting_on()
            .into_iter()
            .filter_map(|at| self.photo(at))
            .all(|photo| photo.people.iter().any(same));

        let now = now();
        let mut person: Option<(i64, String)> = None;
        {
            let (name, chosen, person) = (name.clone(), chosen.clone(), &mut person);
            self.write_catalog(move |catalog| {
                let id = catalog.person_named(&name)?;
                // As the catalogue spells it: "filip" in the settings is
                // the Filip already named.
                let spelled = catalog
                    .people()?
                    .into_iter()
                    .find(|known| known.id == id)
                    .map_or(name, |known| known.name);
                for photo in &chosen {
                    if on_all {
                        catalog.untag_person(*photo, id, now)?;
                    } else {
                        catalog.tag_person(*photo, id, now)?;
                    }
                }

                *person = Some((id, spelled));
                Ok(())
            });
        }

        let Some((id, name)) = person else {
            return;
        };

        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                let keywords = &mut photo.organisation.keywords;
                if on_all {
                    photo.people.retain(|tag| tag.id != id);
                    keywords.retain(|word| !word.eq_ignore_ascii_case(&name));
                } else {
                    if !photo.people.iter().any(|tag| tag.id == id) {
                        photo.people.push(photosite_core::people::Tag {
                            id,
                            name: name.clone(),
                        });
                    }

                    if !keywords.iter().any(|word| word.eq_ignore_ascii_case(&name)) {
                        keywords.push(name.clone());
                    }
                }
            }
        }

        // The panel shows the keywords it read before; it reads them again.
        self.edit_of = None;
        self.facets = Facets::of(&self.all);
        let count = chosen.len() as i64;
        self.status = if on_all {
            t!("people-quick-removed", name = name, count = count)
        } else {
            t!("people-quick-added", name = name, count = count)
        };
        self.start_writing();
    }

    /// Takes a person off the chosen photographs: the hand-written tag, and
    /// any face of theirs on them, which returns to the unnamed pool.
    pub fn untag_person_from_panel(&mut self, person: i64) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        let now = now();
        self.write_catalog(move |catalog| {
            for photo in &chosen {
                catalog.untag_person(*photo, person, now)?;
            }

            Ok(())
        });
        self.relist();
        self.start_writing();
    }

    /// Writes the title as it now stands. Called when the field is left, not
    /// while it is being typed in.
    pub fn commit_title(&mut self) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        let text = self.edit_title.clone();
        let value = (!text.trim().is_empty()).then(|| text.trim().to_owned());
        let written = value.clone();
        self.write_catalog(move |catalog| catalog.set_title(&chosen, written.as_deref()));
        let chosen = self.chosen();
        self.queue_write(&chosen);
        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                photo.organisation.title = value.clone();
            }
        }
    }

    pub fn commit_description(&mut self) {
        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        let text = self.edit_description.clone();
        let value = (!text.trim().is_empty()).then(|| text.trim().to_owned());
        let written = value.clone();
        self.write_catalog(move |catalog| catalog.set_description(&chosen, written.as_deref()));
        let chosen = self.chosen();
        self.queue_write(&chosen);
        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                photo.organisation.description = value.clone();
            }
        }
    }

    /// The keywords, as a line of them separated by commas.
    ///
    /// A comma and not a space, because a keyword can be two words —
    /// "Prague Castle" is one thing, not two.
    /// The keywords, from the box.
    ///
    /// **On one photograph they replace; on a selection they are added.** A
    /// person editing one photograph's keywords is editing a list they can
    /// see, and deleting a word out of the box must delete the word. Forty
    /// photographs have forty different lists and the box shows none of
    /// them, so setting would throw away everything already on thirty-nine
    /// of them — and nobody typing "holiday" into a box means that.
    pub fn commit_keywords(&mut self) {
        let chosen = self.chosen();
        let Some(first) = chosen.first().copied() else {
            return;
        };

        let words: Vec<String> = self
            .edit_keywords
            .split(',')
            .map(|word| word.trim().to_owned())
            .filter(|word| !word.is_empty())
            .collect();

        let many = chosen.len() > 1;
        let written = words.clone();
        let onto = chosen.clone();
        self.write_catalog(move |catalog| {
            if many {
                catalog.add_keywords(&onto, &written)
            } else {
                catalog.set_keywords(first, &written)
            }
        });
        self.queue_write(&chosen);

        // Read back what the catalogue made of it, so the field shows the
        // tidied list rather than what was typed. Only for one photograph —
        // a selection has no single list to show.
        let tidied = if many {
            words
        } else {
            self.catalog
                .as_ref()
                .and_then(|catalog| catalog.keywords_of(first).ok())
                .unwrap_or(words)
        };
        if !many {
            self.edit_keywords = tidied.join(", ");
        }

        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                if many {
                    for word in &tidied {
                        if !photo.organisation.keywords.contains(word) {
                            photo.organisation.keywords.push(word.clone());
                        }
                    }

                    photo.organisation.keywords.sort();
                } else {
                    photo.organisation.keywords = tidied.clone();
                }
            }
        }
    }

    /// A position typed by a person, which is worth more than one read off a
    /// file: it goes into the catalogue as precise, and into the photograph
    /// itself so that a rescan reads back what was typed.
    ///
    /// An empty box is not a position of nothing — it is somebody having
    /// second thoughts, and nothing happens.
    pub fn commit_place(&mut self) {
        let Some(typed) = self.edit_place.trim().to_owned().into() else {
            return;
        };
        let typed: String = typed;
        if typed.is_empty() {
            return;
        }

        let Some(place) = photosite_core::place::parse(&typed) else {
            self.status = t!("info-place-unreadable");
            return;
        };

        let chosen = self.chosen();
        if chosen.is_empty() {
            return;
        }

        let onto = chosen.clone();
        self.write_catalog(move |catalog| catalog.set_place(&onto, Some(place)));
        self.queue_write(&chosen);
        for at in self.acting_on() {
            if let Some(photo) = self.photo_mut(at) {
                photo.place = Some(place);
                photo.verdict = photosite_core::Verdict::Precise;
                photo.reason = None;
            }
        }

        self.edit_place = place.typed();
    }

    /// The stars, set with the mouse rather than the keyboard — from the
    /// details pane, or from the row beneath a photograph in the editor.
    /// Clicking the star a photograph already has takes the rating off, as
    /// the mark before the stars does without having to know that.
    pub fn rate_from_panel(&mut self, stars: u8) {
        let shown = match self.tabs.active_editor() {
            Some(editor) => self.position_of(&editor.path),
            None => self.selected,
        };
        let already = shown
            .and_then(|at| self.photo(at))
            .map(|photo| photo.organisation.rating == stars)
            .unwrap_or(false);
        self.rate(if already { 0 } else { stars });
    }

    /// A hover text with the key that does the same thing, when one is
    /// bound. Whoever stops over a swatch to read what it is called is the
    /// person about to want its key.
    pub fn hint(&self, text: String, command: &str) -> String {
        match self.bindings.shortcut(command) {
            Some(shortcut) => format!("{text}  ({shortcut})"),
            None => text,
        }
    }

    /// What so many stars are called, and their key.
    pub fn rating_hint(&self, stars: u8) -> String {
        let id = format!("photo.rate_{stars}");
        let title = commands::command(&id)
            .map(|command| command.title())
            .unwrap_or_default();
        self.hint(title, &id)
    }

    pub fn label_hint(&self, label: ColorLabel) -> String {
        let command = match label {
            ColorLabel::None => "photo.label_none",
            ColorLabel::Red => "photo.label_red",
            ColorLabel::Yellow => "photo.label_yellow",
            ColorLabel::Green => "photo.label_green",
            ColorLabel::Blue => "photo.label_blue",
            ColorLabel::Purple => "photo.label_purple",
        };
        self.hint(i18n::t(label.title_key()), command)
    }

    /// The verdict's name, with the key that gives it. Undecided has none:
    /// it is reached by pressing the other two again.
    pub fn flag_hint(&self, flag: Flag) -> String {
        let title = i18n::t(flag.title_key());
        match flag {
            Flag::Picked => self.hint(title, "photo.pick"),
            Flag::Rejected => self.hint(title, "photo.reject"),
            Flag::None => title,
        }
    }

    /// What a mark on a tile means, for whoever rests the pointer on it.
    pub fn mark_hint(&self, mark: theme::Mark, people: &[photosite_core::people::Tag]) -> String {
        match mark {
            theme::Mark::Position(verdict) => i18n::t(verdict.title_key()),
            theme::Mark::People => people
                .iter()
                .map(|tag| tag.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            theme::Mark::Described => t!("badge-described"),
            theme::Mark::Rating(stars) => self.rating_hint(stars),
            theme::Mark::Label(label) => self.label_hint(label),
            theme::Mark::Picked => self.flag_hint(Flag::Picked),
        }
    }

    pub fn label_from_panel(&mut self, label: ColorLabel) {
        self.label(label);
    }

    pub fn flag_from_panel(&mut self, flag: Flag) {
        self.flag(flag);
    }

    /// Reorders the gallery. Unlike a rating, this is meant to move things.
    fn sort_by(&mut self, field: SortField) {
        self.settings.gallery.sort_field = field.id().to_owned();
        self.relist();
    }

    /// Hides a pane or brings it back. Hidden panes go into the settings, so
    /// the application remembers what somebody has closed.
    fn toggle_dock(&mut self, id: &str) {
        match self.hidden.iter().position(|hidden| hidden == id) {
            Some(at) => {
                self.hidden.remove(at);
            }
            None => self.hidden.push(id.to_owned()),
        }

        self.settings.window.docks_hidden = layout::hidden_to_text(&self.hidden);
    }

    /// Resizes the tiles by any amount, for Ctrl and the wheel, which moves
    /// smoothly rather than by the slider's steps. The limits come from the
    /// field descriptions, not from numbers written here.
    pub fn resize_tiles(&mut self, factor: f64) {
        let (min, max) = tile_size_limits();
        self.settings.gallery.tile_size =
            (self.settings.gallery.tile_size * factor).clamp(min, max);
    }

    /// Shortcuts are read from the registry, not from hard-written
    /// conditions.
    ///
    /// **Nothing fires while a text field has the keys.** A bare `1` is a
    /// rating and a bare `P` is a pick — until somebody is typing a title,
    /// where they are a 1 and a P. Without this the keywords field cannot be
    /// filled in at all, which is the sort of thing that is noticed only
    /// once the feature is finished.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        // Taken before anything else, so that a paste pressed while a text
        // field had the keys is spent there and does not paste into the
        // gallery a frame later.
        let pasted = paste_key::take();
        if ctx.egui_wants_keyboard_input() || self.bar.has_keyboard() {
            return;
        }

        let chord = |key: &str| Shortcut {
            ctrl: true,
            shift: false,
            alt: false,
            key: key.to_owned(),
        };
        // Each press as the layout names it and, for a bare key of the row
        // with the digits, as the place it sits in. See [`key_in_the_row`].
        let mut pressed: Vec<(Shortcut, Option<Shortcut>)> = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    // The toolkit hands the clipboard's keys over as events
                    // of its own and never as keys. They are the keys again
                    // here, so that they can be bound like any other.
                    egui::Event::Copy => Some((chord("C"), None)),
                    egui::Event::Cut => Some((chord("X"), None)),
                    egui::Event::Paste(_) => Some((chord("V"), None)),
                    egui::Event::Key {
                        key,
                        physical_key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        let written = Shortcut {
                            ctrl: modifiers.command || modifiers.ctrl,
                            shift: modifiers.shift,
                            alt: modifiers.alt,
                            key: key.name().to_owned(),
                        };
                        let placed = key_in_the_row(*key, *physical_key)
                            // With Alt too: Alt and the first key of the
                            // row is the first person on a keyboard whose
                            // row types `+` there, as it is on one that
                            // types `1`.
                            .filter(|_| !(written.ctrl || written.shift))
                            .map(|key| Shortcut {
                                key: key.name().to_owned(),
                                ..written.clone()
                            });
                        Some((written, placed))
                    }
                    // A key the toolkit has no name for — `*` above all,
                    // which the numeric keypad sends and egui knows only as
                    // typed text. Letters and digits come through as keys
                    // already and are not taken twice.
                    egui::Event::Text(text)
                        if text.chars().count() == 1
                            && !text
                                .chars()
                                .all(|c| c.is_alphanumeric() || c.is_whitespace()) =>
                    {
                        let typed = Shortcut {
                            ctrl: false,
                            shift: false,
                            alt: false,
                            key: text.clone(),
                        };
                        Some((typed, None))
                    }
                    _ => None,
                })
                .collect()
        });
        // Heard by the hook as well as, sometimes, by the toolkit: one press
        // is one paste.
        if pasted && !pressed.iter().any(|(written, _)| *written == chord("V")) {
            pressed.push((chord("V"), None));
        }

        for (written, placed) in pressed {
            let scope = self.scope();
            // Where the key sits wins over what the layout prints on it, but
            // only where that place means something here: a Czech `+` rates
            // one star wherever one star can be given, and a French `-` on
            // the `6` still looks further out in the editor, where `6` does
            // nothing.
            let shortcut = match placed {
                Some(placed) if self.bindings.command_for(&placed, scope).is_some() => placed,
                _ => written.clone(),
            };
            // Shift over a key that moves through the gallery stretches the
            // selection instead of moving it, the way Explorer's arrows
            // work. One binding per movement, then, and Shift is read here
            // rather than as ten more bindings that would have to be kept
            // in step with the ten they shadow.
            let (command, extend) = match self.bindings.command_for(&shortcut, scope) {
                Some(command) => (command, false),
                None if shortcut.shift => {
                    let unshifted = Shortcut {
                        shift: false,
                        ..shortcut.clone()
                    };
                    match self.bindings.command_for(&unshifted, scope) {
                        Some(command) if command.id.starts_with("nav.") => (command, true),
                        _ => continue,
                    }
                }
                None => continue,
            };

            tracing::debug!(command = command.id, "shortcut");
            // Taken out of the input as well as acted on. Otherwise the
            // toolkit has its own use for the key afterwards — Tab moves
            // the focus to the search box while it is also moving the
            // focus in the comparison, and both happen at once. The key is
            // taken out under the name the toolkit knows it by.
            if let Some(key) = egui::Key::from_name(&written.key) {
                ctx.input_mut(|input| {
                    input.consume_key(
                        egui::Modifiers {
                            alt: shortcut.alt,
                            ctrl: shortcut.ctrl,
                            shift: shortcut.shift,
                            mac_cmd: false,
                            command: shortcut.ctrl,
                        },
                        key,
                    )
                });
            }

            if extend {
                self.navigate(command.id, true);
            } else {
                self.run(command.id, ctx);
            }
        }
    }
}

/// A key of the row above the letters, named by where it sits rather than
/// by what the layout prints on it.
///
/// The stars and the labels are on that row, and it is the one row that
/// differs between keyboards: a Czech one types `+ěščř` where the digits
/// are, a French one `&é"'(`. The toolkit names a key by what it types and
/// falls back to its place only for a letter it has no name for — so `ě`
/// already arrived as `2`, while `+` arrived as a plus and rated nothing.
///
/// Nothing for a key that already is what its place says, and nothing for
/// the numeric keypad with Num Lock off: its keys sit where digits are and
/// mean the arrows.
fn key_in_the_row(key: egui::Key, physical: Option<egui::Key>) -> Option<egui::Key> {
    use egui::Key;

    let physical = physical?;
    let in_the_row = matches!(
        physical,
        Key::Backtick
            | Key::Num0
            | Key::Num1
            | Key::Num2
            | Key::Num3
            | Key::Num4
            | Key::Num5
            | Key::Num6
            | Key::Num7
            | Key::Num8
            | Key::Num9
    );
    let moves = matches!(
        key,
        Key::ArrowDown
            | Key::ArrowLeft
            | Key::ArrowRight
            | Key::ArrowUp
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::Insert
            | Key::Delete
    );
    (in_the_row && !moves && key != physical).then_some(physical)
}

/// The texture cache ceiling.
///
/// The configured value is a wish, not a law: it must not go below what is
/// on screen right now. A smaller ceiling does not mean "less memory" but an
/// endless round — every frame something is evicted, ordered again at once
/// and decoded again. This is exactly what burned three quarters of a core
/// with 80px tiles and a ceiling of 300.
fn effective_budget(configured: i64, needed: usize) -> usize {
    let configured = configured.clamp(16, 65_536) as usize;
    // A quarter on top, so the cache does not touch the ceiling on every
    // scroll.
    let floor = needed + needed / 4 + 16;
    if configured < floor {
        tracing::debug!(
            configured,
            floor,
            "cache ceiling raised to the size of the screen"
        );
    }

    configured.max(floor)
}

/// What stands between the parts of the trail. Punctuation rather than a
/// word, so it needs no translation — and a single angle quote rather than
/// the greater-than sign, which reads as an operator.
const SEPARATOR_MARK: &str = "\u{203a}";

/// The path a picture is saved to, with an extension that says what to
/// write. A name typed without one — or with one nothing here writes — is
/// saved as a JPEG and says so, rather than being written in some format and
/// named as another.
fn with_a_format(path: PathBuf) -> PathBuf {
    let known = path
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(img::encode::Format::of)
        .is_some();
    if known {
        path
    } else {
        let mut named = path.into_os_string();
        named.push(".jpg");
        PathBuf::from(named)
    }
}

/// Seconds since the epoch.
///
/// The queue needs a clock for its backoff, and this is the only place the
/// application asks for one.
pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0)
}

/// Every photograph in a folder, with what the directory listing already
/// says about it.
///
/// Nothing is opened here. `metadata` on a walked entry is answered out of
/// what reading the directory already returned, so this stays a walk rather
/// than seven thousand file opens on the way to the first frame.
///
/// Says too whether the walk saw everything. One that stumbled — a share
/// that went away, a folder it may not read — has not seen what is missing,
/// only what it did not get to, and nothing may be forgotten on its word.
fn walk(folder: &Path, recursive: bool) -> (Vec<FileIdentity>, bool) {
    let mut complete = true;
    let mut files: Vec<FileIdentity> = Vec::new();
    let entries = walkdir::WalkDir::new(folder)
        .max_depth(if recursive { usize::MAX } else { 1 })
        .into_iter();
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        if !entry.file_type().is_file() || !photosite_core::is_photo(entry.path()) {
            continue;
        }

        let Ok(meta) = entry.metadata() else {
            complete = false;
            continue;
        };
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_secs() as i64)
            .unwrap_or(0);
        files.push(FileIdentity {
            file_size: meta.len(),
            modified_at,
            path: entry.into_path(),
        });
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    (files, complete)
}

fn into_pixels(rgb: img::Rgb) -> Pixels {
    Pixels {
        size: [rgb.width as usize, rgb.height as usize],
        rgb: rgb.pixels,
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if std::mem::take(&mut self.let_go) {
            drag::give_back_release(ctx, raw);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.first_frames(&ctx);
        self.collect_arrivals(&ctx);
        self.hold_the_close(&ctx);
        self.shell_when_clear(&ctx);
        self.collect_turned();
        let delivered = self.collect(&ctx);
        self.collect_indexing();
        self.collect_faces();
        people::collect_fetch(self);
        self.collect_batch();
        self.collect_describing();
        self.collect_writing();
        self.collect_transfer();
        self.collect_saving(&ctx);
        self.collect_disturbance();
        self.updates.poll();
        if self.updates.should_restart() {
            // The process ends inside `restart`, so `Drop` never runs:
            // what it would have saved is saved here.
            self.save_settings();
            self.updates.restart();
        }

        self.take_picked_folder();
        // The menu first: while it has the keyboard, it has all of it.
        menubar::keys(self, &ctx);
        self.shortcuts(&ctx);

        // The system may have switched to dark mode in the meantime.
        if self.settings.appearance.theme == palettes::AUTOMATIC {
            let system_dark = ctx.system_theme().map(|theme| theme == egui::Theme::Dark);
            if palettes::resolve(&self.settings.appearance, system_dark).id != self.theme.id {
                self.dress(&ctx);
            }
        }

        let palette = *self.palette();
        let panel = theme::color(palette.panel);
        let window = theme::color(palette.window);

        // The menu bar under the title bar, then the strip of tabs — unless
        // the editor is filling the screen: then the photograph has the
        // whole of it.
        if self.tabs.manager_is_active() || !self.tabs.fullscreen {
            egui::Panel::top("menu")
                .frame(egui::Frame::NONE.fill(panel).inner_margin(2.0))
                .show(ui, |ui| menubar::bar(self, ui));
        }

        if self.tabs.manager_is_active() || !self.tabs.fullscreen {
            egui::Panel::top("tabs")
                .frame(egui::Frame::NONE.fill(panel).inner_margin(4.0))
                .show(ui, |ui| editor::strip(self, ui, &palette, &ctx));
        }

        // Along the bottom, whichever tab is in front — but not over a
        // photograph filling the screen.
        if self.tabs.manager_is_active() || !self.tabs.fullscreen {
            egui::Panel::bottom("status")
                .frame(egui::Frame::NONE.fill(panel).inner_margin(3.0))
                .show(ui, |ui| status::bar(self, ui, &palette));
        }

        // Read after the strip: a click on it has just changed the answer.
        if !self.tabs.manager_is_active() {
            egui::CentralPanel::no_frame()
                .frame(egui::Frame::NONE.fill(window))
                .show(ui, |ui| editor::show(self, ui, &palette, &ctx));
        } else {
            egui::Panel::top("toolbar")
                .frame(egui::Frame::NONE.fill(panel).inner_margin(6.0))
                .show(ui, |ui| self.toolbar(ui, &palette, &ctx));

            egui::Panel::top("where")
                .frame(egui::Frame::NONE.fill(panel).inner_margin(4.0))
                .show(ui, |ui| self.where_we_are(ui, &palette, &ctx));

            egui::CentralPanel::no_frame()
                .frame(egui::Frame::NONE.fill(window))
                .show(ui, |ui| {
                    if self.compare.is_some() {
                        compare::show(self, ui, &palette);
                    } else {
                        docks::show(self, ui, &palette);
                    }
                });
        }

        self.diagnostics_window(&ctx);
        settings::window(self, &ctx, &palette);
        people::window(self, &ctx, &palette);
        batch::window(self, &ctx, &palette);
        describe::window(self, &ctx, &palette);
        filter::window(self, &ctx, &palette);
        self.ask_window(&ctx);
        self.sending_window(&ctx);
        self.closing_window(&ctx);

        // The wishlist is overwritten only here, once it is clear what is
        // visible and what is selected. Anything not on it stops being
        // decoded.
        self.images.wish(vec![
            // The People window's photographs go before anything else: it
            // is the window in front of somebody, and a face chip that
            // arrives after the tiles behind it is a window that fills in
            // backwards.
            std::mem::take(&mut self.wanted_faces)
                .into_iter()
                .map(|path| (path, Want::Face))
                .collect(),
            std::mem::take(&mut self.wanted_quick)
                .into_iter()
                .map(|path| (path, Want::Quick))
                .collect(),
            std::mem::take(&mut self.wanted_close)
                .into_iter()
                .map(|path| (path, Want::Close))
                .collect(),
            std::mem::take(&mut self.wanted_preview)
                .into_iter()
                .map(|path| (path, Want::Preview))
                .collect(),
            std::mem::take(&mut self.wanted_sharp)
                .into_iter()
                .map(|path| (path, Want::Thumb))
                .collect(),
        ]);

        // Another frame straight away only when something really is
        // happening. The condition "something is still missing" was here
        // before and it was a trap: when a missing tile could not be filled,
        // the application span at full speed for nothing. The threads
        // announce finished work themselves, so the interval below is only a
        // safety net in case a wake-up were lost.
        if delivered > 0 {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(
                self.settings.loading.idle_repaint_ms.clamp(1, 60_000) as u64,
            ));
        }

        // The window state is gathered every frame and saved only on close.
        // Not while the window is still on its way to where it was left
        // last time: it would write down the size and state of a window that
        // is about to change, and forget the maximize it has yet to make.
        if self.startup.is_none() {
            ctx.input(|input| {
                if let Some(rect) = input.viewport().inner_rect {
                    self.settings.window.width = rect.width() as f64;
                    self.settings.window.height = rect.height() as f64;
                }

                if let Some(outer) = input.viewport().outer_rect {
                    self.settings.window.x = Some(outer.min.x as f64);
                    self.settings.window.y = Some(outer.min.y as f64);
                }

                self.settings.window.maximized = input.viewport().maximized.unwrap_or(false);
            });
        }

        self.frames += 1;
        if self.selftest {
            self.run_selftest(&ctx);
        }

        self.grab(&ctx);
    }
}

impl App {
    fn toolbar(&mut self, ui: &mut egui::Ui, palette: &palettes::Palette, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            let mut recursive = self.settings.gallery.recursive;
            let subfolders = self.hint(t!("command-view-recursive"), "view.recursive");
            if ui
                .checkbox(&mut recursive, t!("toolbar-recursive"))
                .on_hover_text(subfolders)
                .changed()
            {
                self.run("view.recursive", ctx);
            }

            ui.separator();

            // One control for six commands. The registry still owns the
            // names and the keys — this only draws the choice, the same way
            // the checkbox above draws `view.recursive`.
            let mut field = SortField::from_id(&self.settings.gallery.sort_field);
            let chosen = field;
            egui::ComboBox::from_id_salt("sort")
                .selected_text(i18n::t(field.title_key()))
                .show_ui(ui, |ui| {
                    for option in SortField::ALL {
                        ui.selectable_value(&mut field, option, i18n::t(option.title_key()));
                    }
                });
            if field != chosen {
                self.sort_by(field);
            }

            // The direction is a triangle and not a sentence. "Oldest and
            // smallest first" is true of a date sort, true of a size sort
            // and wrong about a name sort, and it took a quarter of the
            // toolbar to be wrong in. The words are in the hover text for
            // whoever wants them.
            let descending = self.settings.gallery.sort_descending;
            let (rect, response) =
                ui.allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::click());
            theme::caret(
                ui.painter(),
                rect.center(),
                descending,
                theme::color(if response.hovered() {
                    palette.accent
                } else {
                    palette.text
                }),
            );
            let way = if descending {
                t!("toolbar-sort-descending")
            } else {
                t!("toolbar-sort-ascending")
            };
            let way = self.hint(way, "sort.reverse");
            if response.on_hover_text(way).clicked() {
                self.run("sort.reverse", ctx);
            }

            // The buttons and their order come from the command registry.
            // Which command belongs on the toolbar it says itself — the
            // drawing layer must not ask by name, or it gets rewritten with
            // every command added after it.
            let mut previous: Option<Group> = None;
            for command in commands::COMMANDS.iter().filter(|command| command.toolbar) {
                if previous != Some(command.group) {
                    ui.separator();
                }

                previous = Some(command.group);
                let title = command.title();
                let hint = self.hint(title.clone(), command.id);
                if ui.button(title).on_hover_text(hint).clicked() {
                    self.run(command.id, ctx);
                }
            }

            ui.separator();

            // The cross sits inside the box, at its end, and only while there
            // is something to take away. The box keeps room for it, so the
            // text never runs under it.
            const CROSS: f32 = 14.0;
            let mut search = self.filter.search.clone();
            let box_ = ui.add(
                egui::TextEdit::singleline(&mut search)
                    .desired_width(150.0)
                    .margin(egui::Margin {
                        left: 4,
                        right: 4 + CROSS as i8,
                        top: 2,
                        bottom: 2,
                    })
                    .hint_text(t!("filter-search")),
            );
            let mut changed = box_.changed();
            if !search.is_empty() {
                let spot = egui::Rect::from_center_size(
                    egui::pos2(box_.rect.max.x - 2.0 - CROSS * 0.5, box_.rect.center().y),
                    egui::Vec2::splat(CROSS),
                );
                let cleared = ui
                    .put(spot, |ui: &mut egui::Ui| editor::cross(ui, palette))
                    .on_hover_text(t!("filter-search-clear"))
                    .clicked();
                if cleared {
                    search.clear();
                    changed = true;
                }
            }

            if changed {
                let mut filter = self.filter.clone();
                filter.search = search;
                self.set_filter(filter);
            }

            // The button says what is set rather than saying "Filter". Half a
            // folder missing with nothing on screen to say why is the worst
            // thing a filter can do.
            let described = self.filter.describe();
            let active = self.filter.is_active();
            let label = egui::RichText::new(described).color(theme::color(if active {
                palette.accent
            } else {
                palette.text
            }));
            if ui.button(label).clicked() {
                self.show_filter = !self.show_filter;
            }

            ui.separator();

            // The tile size, by the same steps as the keys. A size the wheel
            // left between two steps shows at the nearer one and is only
            // changed when the slider is moved.
            let steps = TILE_STEPS;
            let mut step = nearest_tile_step(self.settings.gallery.tile_size);
            let size = t!("toolbar-tile-size", size = steps[step] as i64);
            let larger = self.hint(t!("command-view-bigger-tiles"), "view.bigger_tiles");
            let smaller = self.hint(t!("command-view-smaller-tiles"), "view.smaller_tiles");
            ui.spacing_mut().slider_width = 90.0;
            if ui
                .add(egui::Slider::new(&mut step, 0..=steps.len() - 1).show_value(false))
                .on_hover_text(format!("{size}\n{larger}\n{smaller}"))
                .changed()
            {
                self.settings.gallery.tile_size = steps[step];
            }

            ui.separator();

            // The right-hand side is claimed first and the folder gets what
            // is left, truncated. The path is the one thing here that can be
            // any length at all: laid out first it pushed the count and the
            // task off the edge, and they drew on top of each other.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let folder = self
                        .folder
                        .as_ref()
                        .map(|folder| folder.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(folder).color(theme::color(palette.dim)),
                        )
                        .truncate(),
                    );
                });
            });
        });
    }

    /// Asks for a name — for a rename, or for a new folder.
    ///
    /// One dialog for both, because they ask the same question and a second
    /// one would be a second place for Enter and Escape to behave slightly
    /// differently.
    /// Copy to, or Move to: where the chosen photographs go.
    ///
    /// It opens on where the last one of the same kind went, so the whole of
    /// sorting a folder into piles is the key and then Enter. Browse fills
    /// the field and waits; a recent folder clicked does the same. Nothing
    /// moves until the folder is confirmed, and a folder that is not there is
    /// said so rather than made.
    fn sending_window(&mut self, ctx: &egui::Context) {
        let Some(mut sending) = self.sending.clone() else {
            return;
        };

        let count = self.chosen_paths().len() as i64;
        let (title, heading, go_label, browse) = match sending.mode {
            Mode::Copy => (
                t!("menu-copy-to"),
                t!("send-copy-heading", count = count),
                t!("send-copy"),
                Wanted::ToCopyInto,
            ),
            Mode::Move => (
                t!("menu-move-to"),
                t!("send-move-heading", count = count),
                t!("send-move"),
                Wanted::ToMoveInto,
            ),
        };
        let recent = self.settings.gallery.recent_destinations.clone();
        let palette = *self.palette();

        // One window for both, so it stands in one place.
        let window = dialog::window(ctx, &self.settings.window, "send-to", title)
            .collapsible(false)
            .resizable(false);

        let mut open = true;
        let mut go = false;
        let mut cancelled = false;
        let mut browsing = false;
        let mut forget: Option<String> = None;
        let shown = window.open(&mut open).show(ctx, |ui| {
            dialog::spacious(ui);
            ui.label(heading);
            ui.horizontal(|ui| {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut sending.folder)
                        .desired_width(420.0)
                        .hint_text(t!("send-hint")),
                );
                // Always the field: Enter is the whole point of the
                // dialog, and it has to land here.
                if self.folder_dialog.is_none() {
                    field.request_focus();
                }
                // Asked of the field as it is now, not whether it lost
                // the keys: it was just given them back above, and a
                // field that always has the keys never loses them.
                if (field.has_focus() || field.lost_focus())
                    && ui.input(|input| input.key_pressed(egui::Key::Enter))
                {
                    go = true;
                }

                if ui.button(t!("send-browse")).clicked() {
                    browsing = true;
                }
            });

            if let Some(problem) = &sending.problem {
                ui.label(egui::RichText::new(problem).color(ui.visuals().error_fg_color));
            }

            if !recent.is_empty() {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(t!("send-recent")).weak());
                for folder in &recent {
                    ui.horizontal(|ui| {
                        // As wide as the field above, so the crosses
                        // stand in a column however long the names.
                        let chosen = sending.folder.trim() == folder;
                        let row = ui
                            .add(
                                egui::Button::selectable(
                                    chosen,
                                    (crate::menu::elided(folder, 72), egui::Atom::grow()),
                                )
                                .min_size(egui::vec2(420.0, 0.0)),
                            )
                            .on_hover_text(folder);
                        if row.double_clicked() {
                            sending.folder = folder.clone();
                            go = true;
                        } else if row.clicked() {
                            sending.folder = folder.clone();
                            sending.problem = None;
                        }

                        if crate::editor::cross(ui, &palette)
                            .on_hover_text(t!("send-forget"))
                            .clicked()
                        {
                            forget = Some(folder.clone());
                        }
                    });
                }
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button(go_label).clicked() {
                    go = true;
                }

                if ui.button(t!("ask-cancel")).clicked() {
                    cancelled = true;
                }
            });

            if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                cancelled = true;
            }
        });

        if let Some(folder) = forget {
            self.settings.gallery.forget_destination(&folder);
        }

        dialog::remember(&mut self.settings.window, "send-to", &shown);

        if !open || cancelled {
            self.sending = None;
            return;
        }

        if browsing {
            self.sending = Some(sending);
            self.ask_for_folder(ctx, browse);
            return;
        }

        if !go {
            self.sending = Some(sending);
            return;
        }

        let folder = PathBuf::from(sending.folder.trim());
        if sending.folder.trim().is_empty() {
            sending.problem = Some(t!("send-choose-first"));
            self.sending = Some(sending);
            return;
        }

        if !folder.is_dir() {
            sending.problem = Some(t!(
                "send-no-such-folder",
                path = folder.display().to_string()
            ));
            self.sending = Some(sending);
            return;
        }

        self.sending = None;
        self.send_to(&folder, sending.mode);
    }

    fn ask_window(&mut self, ctx: &egui::Context) {
        let Some(asking) = self.asking.clone() else {
            return;
        };

        let (title, mut name) = match &asking {
            files::Asking::Rename { name, .. } => (t!("ask-rename"), name.clone()),
            files::Asking::NewFolder { name, .. } => (t!("ask-new-folder"), name.clone()),
        };

        let mut open = true;
        let mut go = false;
        // The window's own close button and the Cancel button both mean the
        // same thing, but egui already holds `open` while the contents are
        // drawn, so the button says so through a second flag.
        let mut cancelled = false;
        let shown = dialog::window(ctx, &self.settings.window, "ask-name", title)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                dialog::spacious(ui);
                ui.horizontal(|ui| {
                    ui.label(t!("ask-name"));
                    let field = ui.add(egui::TextEdit::singleline(&mut name).desired_width(260.0));
                    field.request_focus();
                    // Whether it has the keys now, not whether it lost them:
                    // it is handed them back every frame, so it never does.
                    if (field.has_focus() || field.lost_focus())
                        && ui.input(|input| input.key_pressed(egui::Key::Enter))
                    {
                        go = true;
                    }
                });

                ui.horizontal(|ui| {
                    if ui.button(t!("ask-confirm")).clicked() {
                        go = true;
                    }

                    if ui.button(t!("ask-cancel")).clicked() {
                        cancelled = true;
                    }
                });
            });
        dialog::remember(&mut self.settings.window, "ask-name", &shown);

        if !open || cancelled {
            self.asking = None;
            return;
        }

        if !go {
            // Keep what has been typed so far.
            self.asking = Some(match asking {
                files::Asking::Rename { path, .. } => files::Asking::Rename { path, name },
                files::Asking::NewFolder { inside, .. } => {
                    files::Asking::NewFolder { inside, name }
                }
            });
            return;
        }

        self.asking = None;
        match asking {
            files::Asking::Rename { path, .. } => {
                let outcome = files::rename(self, &path, &name);
                self.did(outcome, |_| t!("files-renamed"));
                self.reopen();
            }
            files::Asking::NewFolder { inside, .. } => match files::new_folder(&inside, &name) {
                // Straight into it: making a folder and staying put means
                // hunting for it in the tree afterwards.
                Ok(made) => self.open(made),
                Err(error) => {
                    let error = format!("{error:#}");
                    tracing::error!(%error, "the folder could not be made");
                    self.status = error;
                }
            },
        }
    }

    /// Where we are, and how to get somewhere else.
    ///
    /// Its own row rather than more on the toolbar: the path is the one thing
    /// here of no fixed width, and a folder twelve deep would push everything
    /// else off the edge.
    fn where_we_are(
        &mut self,
        ui: &mut egui::Ui,
        palette: &palettes::Palette,
        ctx: &egui::Context,
    ) {
        ui.horizontal(|ui| {
            for (id, backwards) in [("go.back", true), ("go.forward", false)] {
                let allowed = if backwards {
                    self.history.can_go_back()
                } else {
                    self.history.can_go_forward()
                };
                let title = commands::command(id)
                    .map(|command| command.title())
                    .unwrap_or_default();
                if ui.add_enabled(allowed, egui::Button::new(title)).clicked() {
                    self.run(id, ctx);
                }
            }

            let can_go_up = self.folder.as_deref().and_then(History::up_from).is_some();
            let up = commands::command("go.up")
                .map(|command| command.title())
                .unwrap_or_default();
            if ui.add_enabled(can_go_up, egui::Button::new(up)).clicked() {
                self.run("go.up", ctx);
            }

            ui.separator();

            // What just happened is said in the status bar at the bottom,
            // and so is a newer release; the trail has the row to itself.
            let for_trail = ui.available_width();

            // The trail, outermost first. Each part opens the folder it names.
            let mut pick = None;
            let trail = self
                .folder
                .as_deref()
                .map(History::trail)
                .unwrap_or_default();
            let last = trail.len().saturating_sub(1);
            ui.allocate_ui_with_layout(
                egui::Vec2::new(for_trail, ui.available_height()),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    egui::ScrollArea::horizontal()
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for (at, part) in trail.iter().enumerate() {
                                    let name = part
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| part.to_string_lossy().into_owned());
                                    let text = egui::RichText::new(name).color(theme::color(
                                        if at == last {
                                            palette.text
                                        } else {
                                            palette.dim
                                        },
                                    ));
                                    if ui.add(egui::Button::new(text).frame(false)).clicked() {
                                        pick = Some(part.clone());
                                    }

                                    if at != last {
                                        ui.label(
                                            egui::RichText::new(SEPARATOR_MARK)
                                                .color(theme::color(palette.dim)),
                                        );
                                    }
                                }
                            });
                        });
                },
            );

            if let Some(folder) = pick {
                self.open(folder);
            }
        });
    }

    fn diagnostics_window(&mut self, ctx: &egui::Context) {
        if !self.show_diagnostics {
            return;
        }

        let mut rows = diagnostics::about(&self.paths);
        rows.push((t!("diagnostics-photos"), self.total().to_string()));
        rows.push((t!("diagnostics-showing"), self.count().to_string()));
        rows.push((t!("diagnostics-textures"), self.textures.len().to_string()));
        rows.push((
            t!("diagnostics-decoding"),
            self.images.running().to_string(),
        ));
        rows.push((
            t!("diagnostics-tasks"),
            self.tasks.running().len().to_string(),
        ));
        rows.push((t!("diagnostics-selected"), self.selection.len().to_string()));
        rows.push((t!("diagnostics-blank"), self.blank.to_string()));
        rows.push((t!("diagnostics-unsharp"), self.unsharp.to_string()));
        rows.push((t!("diagnostics-updates"), self.updates.state.describe()));

        // What the two downloaded things add up to. This is the first
        // question a support conversation opens with, and "the models are
        // missing" is exactly what somebody needs told here rather than
        // discovered from a People window that will not start.
        let models = self.model_folder();
        let availability = photosite_faces::Availability::of(&models);
        rows.push((
            t!("diagnostics-models"),
            if availability.missing.is_empty() {
                models.display().to_string()
            } else {
                t!(
                    "diagnostics-missing",
                    missing = availability.missing.join(", ")
                )
            },
        ));
        rows.push((
            t!("diagnostics-places"),
            match &self.places {
                Some(places) => format!("{} ({})", places.source, places.places),
                None => self.paths.places().display().to_string(),
            },
        ));
        if let Some(catalog) = self.catalog.as_ref()
            && let Ok((faces, named, people)) = catalog.face_counts()
        {
            rows.push((
                t!("diagnostics-faces"),
                t!("diagnostics-faces-of", named = named, faces = faces),
            ));
            rows.push((t!("diagnostics-people"), people.to_string()));
        }
        let width = rows
            .iter()
            .map(|(label, _)| label.chars().count())
            .max()
            .unwrap_or(0);

        let mut open = true;
        let shown = dialog::window(
            ctx,
            &self.settings.window,
            "diagnostics",
            t!("diagnostics-title"),
        )
        .open(&mut open)
        .show(ctx, |ui| {
            for (label, value) in &rows {
                ui.monospace(format!("{label:width$}  {value}"));
            }
        });
        dialog::remember(&mut self.settings.window, "diagnostics", &shown);
        self.show_diagnostics = open;
    }

    /// Writes one setting, for the settings window. A path or a value the
    /// settings refuse goes to the log and answers false.
    fn write(&mut self, path: &str, value: toml::Value) -> bool {
        match self.settings.set(path, value) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(path, error = %format!("{error:#}"), "the value cannot be set");
                false
            }
        }
    }

    /// Photographs the window once the tiles are in place, then quits.
    fn grab(&mut self, ctx: &egui::Context) {
        let Some(path) = self.shot.clone() else {
            return;
        };

        if self.frames == 60 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }

        let captured = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = captured {
            let rgba: Vec<u8> = image
                .pixels
                .iter()
                .flat_map(|color| color.to_array())
                .collect();
            match write_png(&path, &rgba, image.size[0] as u32, image.size[1] as u32) {
                Ok(()) => tracing::info!(path = %path.display(), "screenshot saved"),
                Err(error) => {
                    tracing::error!(error = %format!("{error:#}"), "the screenshot could not be saved")
                }
            }

            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// The self-check: open a folder, run for a while and verify that no
    /// visible tile was left blank. This is exactly the fault the WPF
    /// benchmark had, where one swallowed exception meant not a single
    /// thumbnail was produced while the application looked like it was
    /// running.
    fn run_selftest(&mut self, ctx: &egui::Context) {
        let elapsed = self.started.elapsed().as_secs_f64();
        if self.frames < 10 {
            return;
        }

        if self.count() == 0 {
            println!("{}", t!("selftest-no-photos"));
            std::process::exit(2);
        }

        if self.blank == 0 {
            println!(
                "{}",
                t!(
                    "selftest-ok",
                    count = self.count() as i64,
                    ms = elapsed * 1000.0
                )
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if elapsed > 20.0 {
            println!(
                "{}",
                t!(
                    "selftest-blank",
                    count = self.blank as i64,
                    seconds = elapsed
                )
            );
            std::process::exit(3);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.save_settings();
    }
}

/// Saves RGBA as a PNG. Written by hand so the UI does not drag in a whole
/// codec package for one debugging switch.
fn write_png(path: &Path, rgba: &[u8], width: u32, height: u32) -> Result<()> {
    use std::io::Write as _;

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut crc = 0xFFFF_FFFFu32;
        for byte in kind.iter().chain(body) {
            crc ^= *byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }

        out.extend_from_slice(&(!crc).to_be_bytes());
    }

    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);

    // Uncompressed deflate blocks: no codec needed here.
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in 0..height as usize {
        raw.push(0);
        let from = row * width as usize * 4;
        raw.extend_from_slice(&rgba[from..from + width as usize * 4]);
    }

    let mut zlib = vec![0x78, 0x01];
    for (index, block) in raw.chunks(65_535).enumerate() {
        let last = (index + 1) * 65_535 >= raw.len();
        zlib.push(if last { 1 } else { 0 });
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }

    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + *byte as u32) % 65_521;
        b = (b + a) % 65_521;
    }

    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    std::fs::File::create(path)?.write_all(&png)?;
    Ok(())
}

/// Expands the tree down to the given folder and leaves it that way.
///
/// More than one root may contain the folder — on Windows the home folder
/// sits under `C:\` and is a root in its own right. So every match is
/// expanded, not only the first.
fn reveal(nodes: &mut [Node], folder: &Path) {
    for node in nodes {
        if !folder.starts_with(&node.path) {
            continue;
        }

        node.load_children();
        node.expanded = true;
        if node.path != folder
            && let Some(children) = node.children.as_mut()
        {
            reveal(children, folder);
        }
    }
}

/// The roots of the tree. The one place where the platform matters.
fn roots() -> Vec<Node> {
    let mut found = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let path = PathBuf::from(home);
        if path.exists() {
            found.push(Node::new(path));
        }
    }

    #[cfg(windows)]
    for letter in 'A'..='Z' {
        let path = PathBuf::from(format!("{letter}:\\"));
        if path.exists() {
            let mut node = Node::new(path);
            node.name = format!("{letter}:");
            found.push(node);
        }
    }

    #[cfg(not(windows))]
    {
        found.push(Node::new(PathBuf::from("/")));
        let user = std::env::var("USER").unwrap_or_default();
        for mount in [
            PathBuf::from("/Volumes"),
            PathBuf::from(format!("/media/{user}")),
            PathBuf::from(format!("/run/media/{user}")),
            PathBuf::from("/mnt"),
        ] {
            let Ok(entries) = std::fs::read_dir(&mount) else {
                continue;
            };

            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    found.push(Node::new(entry.path()));
                }
            }
        }
    }

    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_ceiling_never_drops_below_the_screen() {
        // A setting of 300 against 400 needed textures meant endless
        // eviction and reloading, that is three quarters of a core for
        // nothing.
        assert!(effective_budget(300, 400) > 400);
        assert!(effective_budget(16, 1000) > 1000);
    }

    #[test]
    fn a_larger_setting_is_respected() {
        assert_eq!(effective_budget(5000, 100), 5000);
    }

    #[test]
    fn nonsense_values_do_not_get_through() {
        assert!(effective_budget(-1, 0) >= 16);
        assert!(effective_budget(i64::MAX, 0) <= 65_536);
    }

    fn child<'a>(node: &'a Node, name: &str) -> &'a Node {
        node.children
            .as_ref()
            .expect("children not loaded")
            .iter()
            .find(|child| child.name == name)
            .unwrap_or_else(|| panic!("{name} is missing from the tree"))
    }

    #[test]
    fn the_tree_expands_all_the_way_to_the_open_folder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2019").join("summer");
        std::fs::create_dir_all(path.join("sea")).unwrap();
        std::fs::create_dir_all(dir.path().join("2019").join("winter")).unwrap();
        std::fs::create_dir_all(dir.path().join("2020")).unwrap();

        let mut roots = vec![Node::new(dir.path().to_owned())];
        reveal(&mut roots, &path);

        assert!(roots[0].expanded);
        let year = child(&roots[0], "2019");
        assert!(
            year.expanded,
            "the path to the target has to be expanded all the way"
        );
        assert!(child(year, "summer").expanded);

        // Siblings are not expanded. Expanding everything along the way
        // means reading half the disk for one folder.
        assert!(!child(year, "winter").expanded);
        assert!(!child(&roots[0], "2020").expanded);

        // And below the target we do not descend: what is inside it we learn
        // when somebody asks by clicking.
        assert!(!child(child(year, "summer"), "sea").expanded);
    }

    #[test]
    fn a_folder_with_only_files_or_the_systems_own_has_no_subfolder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.jpg"), b"x").unwrap();
        assert!(!has_subfolder(dir.path()));

        std::fs::create_dir(dir.path().join("$RECYCLE.BIN")).unwrap();
        assert!(!has_subfolder(dir.path()), "the recycle bin counted");

        std::fs::create_dir(dir.path().join("2026")).unwrap();
        assert!(has_subfolder(dir.path()));

        assert!(!has_subfolder(&dir.path().join("not there")));
    }

    /// The plus stays until somebody has looked, and goes when the look
    /// found nothing.
    #[test]
    fn a_folder_is_offered_to_unfold_until_it_is_known_to_hold_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let node = Node::new(dir.path().to_path_buf());
        let mut known = HashMap::new();
        assert!(node.expandable(&known), "unknown, and not offered");

        known.insert(dir.path().to_path_buf(), false);
        assert!(!node.expandable(&known));

        known.insert(dir.path().to_path_buf(), true);
        assert!(node.expandable(&known));

        let mut loaded = Node::new(dir.path().to_path_buf());
        loaded.load_children();
        assert!(
            !loaded.expandable(&known),
            "what was read wins over what was guessed"
        );
    }

    /// The whole way round: the tree is drawn, the folders on it are looked
    /// into alongside, and the one with nothing in it loses its plus.
    #[test]
    fn the_tree_finds_out_which_folders_hold_folders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("years").join("2026")).unwrap();
        std::fs::create_dir(dir.path().join("empty")).unwrap();

        let (mut app, _data, _photos) = crate::culling::three();
        let mut root = Node::new(dir.path().to_path_buf());
        root.load_children();
        root.expanded = true;
        app.roots = vec![root];

        let ctx = egui::Context::default();
        let palette = *app.palette();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let (years, empty) = (dir.path().join("years"), dir.path().join("empty"));
        while !(app.subfolders.contains_key(&years) && app.subfolders.contains_key(&empty)) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(400.0, 800.0),
                )),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| grid::tree(&mut app, ui, &palette));
            out.textures_delta.clear();
            assert!(
                std::time::Instant::now() < deadline,
                "never looked: {:?}",
                app.subfolders
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        assert_eq!(app.subfolders.get(&years), Some(&true));
        assert_eq!(app.subfolders.get(&empty), Some(&false));
        let children = app.roots[0].children.as_ref().unwrap();
        let of = |name: &str| children.iter().find(|child| child.name == name).unwrap();
        assert!(of("years").expandable(&app.subfolders));
        assert!(!of("empty").expandable(&app.subfolders));
    }

    #[test]
    fn a_root_off_the_path_stays_closed() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("photos")).unwrap();

        let mut roots = vec![
            Node::new(elsewhere.path().to_owned()),
            Node::new(dir.path().to_owned()),
        ];
        reveal(&mut roots, &dir.path().join("photos"));

        assert!(!roots[0].expanded, "a foreign root is not opened");
        assert!(roots[0].children.is_none(), "nor read from the disk");
        assert!(roots[1].expanded);
    }

    #[test]
    fn a_folder_that_is_gone_does_not_upset_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let mut roots = vec![Node::new(dir.path().to_owned())];
        reveal(&mut roots, &dir.path().join("deleted").join("deeper"));

        // The root opens, because the path really does point under it;
        // deeper there is nothing to find and that is where it ends — not in
        // a panic.
        assert!(roots[0].expanded);
        assert!(has_no_child(&roots[0], "deleted"));
    }

    /// The log filter matches targets by crate name, and for a binary that
    /// is not the package name (`photosite_ui`) but the target name
    /// (`photosite`). Until that was fixed, not one line from the application
    /// itself reached the log — and there was no way to tell, because
    /// warnings and errors fell through the general level at the end.
    #[test]
    fn the_applications_own_log_gets_through_the_filter() {
        let name = module_path!().split("::").next().expect("empty path");
        for verbose in [false, true] {
            let filter = diagnostics::default_filter(verbose);
            assert!(
                filter.contains(&format!("{name}=")),
                "the default filter does not know {name}: {filter}"
            );
        }
    }

    fn has_no_child(node: &Node, name: &str) -> bool {
        node.children
            .as_ref()
            .is_some_and(|children| !children.iter().any(|child| child.name == name))
    }
}

/// Selecting tiles and saying things about them.
///
/// Kept apart from the module above, which is about the cache, the tree
/// and the log. Different subjects, and a hundred-line test module that
/// covers everything is one nobody reads.
#[cfg(test)]
mod culling {
    use super::*;

    /// An application over a folder of files that are not really
    /// photographs.
    ///
    /// Nothing here decodes anything: the selection and the catalogue do not
    /// care what is inside a file, and building real JPEGs would be testing
    /// the decoder instead. The length is what the sort has to tell them
    /// apart by.
    pub fn app_over(files: &[(&str, usize)]) -> (App, tempfile::TempDir, tempfile::TempDir) {
        let data = tempfile::tempdir().expect("no temp folder");
        let photos = tempfile::tempdir().expect("no temp folder");
        for (name, size) in files {
            std::fs::write(photos.path().join(name), vec![b'x'; *size]).expect("cannot write");
        }

        let paths = Paths::resolve(Some(data.path())).expect("no paths");
        paths.ensure().expect("cannot make the folders");
        let mut settings = Settings::default();
        // By name, so the order in the test is the order in the list rather
        // than whatever the files happen to say.
        settings.gallery.sort_field = SortField::Name.id().to_owned();
        let mut app = App::new(paths, settings);
        app.start(Startup {
            folder: Some(photos.path().to_path_buf()),
            ..Default::default()
        });
        (app, data, photos)
    }

    pub fn three() -> (App, tempfile::TempDir, tempfile::TempDir) {
        app_over(&[("a.jpg", 30), ("b.jpg", 20), ("c.jpg", 10)])
    }

    fn names(app: &App) -> Vec<String> {
        app.visible
            .iter()
            .filter_map(|at| app.all.get(*at))
            .map(|photo| {
                photo
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn chosen_names(app: &App) -> Vec<String> {
        app.selection
            .iter()
            .filter_map(|at| app.photo(*at))
            .map(|photo| {
                photo
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn a_folder_arrives_with_a_row_for_every_file() {
        let (app, _data, _photos) = three();
        assert_eq!(names(&app), ["a.jpg", "b.jpg", "c.jpg"]);
        // Every one of them has a catalogue row already, or there would be
        // nowhere for a rating to go.
        assert!(app.visible.iter().all(|at| app.all[*at].id.0 > 0));
    }

    #[test]
    fn a_plain_click_selects_one_and_only_one() {
        let (mut app, _data, _photos) = three();
        app.select_only(2);
        app.select_only(0);
        assert_eq!(chosen_names(&app), ["a.jpg"]);
        assert_eq!(app.selected, Some(0));
    }

    #[test]
    fn ctrl_click_adds_and_takes_away() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.select_also(2);
        assert_eq!(chosen_names(&app), ["a.jpg", "c.jpg"]);

        app.select_also(2);
        assert_eq!(chosen_names(&app), ["a.jpg"]);
    }

    #[test]
    fn taking_the_current_tile_out_moves_the_preview_to_another() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.select_also(1);
        assert_eq!(app.selected, Some(1));

        // The preview was following the tile just removed. It must follow
        // something still selected rather than going blank.
        app.select_also(1);
        assert_eq!(app.selected, Some(0));
    }

    #[test]
    fn shift_click_takes_everything_between() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.select_through(2);
        assert_eq!(chosen_names(&app), ["a.jpg", "b.jpg", "c.jpg"]);

        // And the other way round, which is the same range.
        app.select_only(2);
        app.select_through(0);
        assert_eq!(chosen_names(&app), ["a.jpg", "b.jpg", "c.jpg"]);
    }

    /// Explorer's anchor: a Shift-click measures from the last plain click,
    /// and stays there, so the range can be narrowed again from the same
    /// end. Ctrl+Shift adds the range to what is there.
    #[test]
    fn the_anchor_stays_put_while_shift_is_held() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.select_through(2);
        app.select_through(1);
        assert_eq!(chosen_names(&app), ["a.jpg", "b.jpg"]);

        app.select_only(2);
        app.click_tile(0, true, true);
        assert_eq!(chosen_names(&app), ["a.jpg", "b.jpg", "c.jpg"]);
    }

    /// The keys move one tile, one row or one page, and Shift stretches
    /// the selection instead of moving it. The grid tells the app how wide
    /// a row is; here it is two tiles wide.
    #[test]
    fn the_keys_walk_the_gallery_the_way_explorer_does() {
        let (mut app, _data, _photos) = three();
        app.grid_cols = 2;
        app.grid_page_rows = 1;

        // Nothing chosen: the first key lands on the first tile.
        app.navigate("nav.down", false);
        assert_eq!(chosen_names(&app), ["a.jpg"]);

        app.navigate("nav.right", false);
        assert_eq!(chosen_names(&app), ["b.jpg"]);
        app.navigate("nav.down", false);
        assert_eq!(
            chosen_names(&app),
            ["c.jpg"],
            "no tile beneath: the last one"
        );
        app.navigate("nav.up", false);
        assert_eq!(chosen_names(&app), ["a.jpg"]);
        app.navigate("nav.row_end", false);
        assert_eq!(chosen_names(&app), ["b.jpg"]);
        app.navigate("nav.last", false);
        assert_eq!(chosen_names(&app), ["c.jpg"]);
        app.navigate("nav.first", false);
        assert_eq!(chosen_names(&app), ["a.jpg"]);
        app.navigate("nav.page_down", false);
        assert_eq!(chosen_names(&app), ["c.jpg"]);
        app.navigate("nav.page_up", false);
        assert_eq!(chosen_names(&app), ["a.jpg"]);
        assert_eq!(app.scroll_grid_to, Some(0), "the gallery follows the key");

        // Shift stretches from the anchor, which is where the last plain
        // step left it.
        app.navigate("nav.right", true);
        app.navigate("nav.right", true);
        assert_eq!(chosen_names(&app), ["a.jpg", "b.jpg", "c.jpg"]);
        app.navigate("nav.left", true);
        assert_eq!(chosen_names(&app), ["a.jpg", "b.jpg"]);
    }

    #[test]
    fn select_all_takes_the_folder() {
        let (mut app, _data, _photos) = three();
        app.run_for_test("photo.select_all");
        assert_eq!(app.selection.len(), 3);
        assert!(app.selected.is_some());
    }

    #[test]
    fn the_stars_reach_both_the_rows_and_the_catalogue() {
        let (mut app, _data, _photos) = three();
        app.select_only(1);
        app.run_for_test("photo.rate_4");

        assert_eq!(app.photo(1).unwrap().organisation.rating, 4);
        let path = app.photo(1).unwrap().path.clone();
        let written = app
            .catalog
            .as_ref()
            .expect("no catalogue")
            .by_path(&path)
            .expect("cannot read")
            .expect("no row");
        assert_eq!(written.organisation.rating, 4);
    }

    /// The catalogue and the queue move together, or the file and the
    /// catalogue come apart.
    #[test]
    fn saying_something_queues_the_file_to_be_written() {
        let (mut app, _data, _photos) = three();
        let catalog = app.catalog.as_ref().expect("no catalogue");
        assert_eq!(catalog.outbox().unwrap(), (0, 0));

        app.select_only(0);
        app.select_through(1);
        app.run_for_test("photo.rate_4");

        let catalog = app.catalog.as_ref().expect("no catalogue");
        assert_eq!(
            catalog.outbox().unwrap().0,
            2,
            "the stars went into the catalogue but nowhere near the files"
        );
    }

    /// The verdict is ours alone — there is no XMP property for it and
    /// inventing one would be a private dialect nothing else reads.
    #[test]
    fn a_verdict_is_kept_here_and_not_pushed_into_the_file() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.run_for_test("photo.pick");
        assert_eq!(app.photo(0).unwrap().organisation.flag, Flag::Picked);
        assert_eq!(
            app.catalog.as_ref().unwrap().outbox().unwrap().0,
            0,
            "a verdict has nothing to write"
        );
    }

    #[test]
    fn the_stars_go_on_everything_selected() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.select_through(2);
        app.run_for_test("photo.rate_5");
        assert!(
            app.visible
                .iter()
                .all(|at| app.all[*at].organisation.rating == 5)
        );
    }

    /// The rows and the catalogue turn at once; the file follows on the
    /// writer's thread. Anything but a JPEG is left as it is.
    #[test]
    fn turning_turns_the_jpegs_and_leaves_the_rest_alone() {
        let (mut app, _data, photos) = app_over(&[("a.jpg", 30), ("b.nef", 20)]);
        app.select_all();
        assert_eq!(app.turnable(), 1);

        app.run_for_test("photo.rotate_right");

        fn row(app: &App, name: &str) -> u8 {
            app.all
                .iter()
                .find(|photo| photo.path.file_name().unwrap() == name)
                .unwrap()
                .orientation
        }
        assert_eq!(row(&app, "a.jpg"), 6);
        assert_eq!(row(&app, "b.nef"), 1, "a RAW was turned");
        let stored = app
            .catalog
            .as_ref()
            .unwrap()
            .by_path(&photos.path().join("a.jpg"))
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.orientation, 6,
            "the catalogue did not turn with the row"
        );

        app.run_for_test("photo.rotate_left");
        app.run_for_test("photo.rotate_left");
        assert_eq!(row(&app, "a.jpg"), 8);
    }

    /// The whole way round, on a real JPEG: the turn reaches the file on the
    /// writer's thread, the picture is decoded the new way up, and the
    /// window is told so it can throw the old picture away.
    #[test]
    fn a_turn_reaches_the_file_and_the_window_hears_of_it() {
        let (mut app, _data, photos) = app_over(&[]);
        let path = photos.path().join("wide.jpg");
        let pixels = img::Rgb::new(40, 20, vec![128; 40 * 20 * 3]).unwrap();
        img::encode::write(&path, &pixels, img::encode::Format::Jpeg, 90).unwrap();
        app.open(photos.path().to_path_buf());
        app.select_all();

        app.run_for_test("photo.rotate_right");

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let told = loop {
            if let Ok(told) = app.turned.1.try_recv() {
                break told;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the writer never said it had turned anything"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };

        assert_eq!(told, path);
        let raw = std::fs::read(&path).unwrap();
        assert_eq!(img::exif::read(&raw).orientation, 6);
        let shown = img::sized(&path, 100).unwrap();
        assert_eq!(
            (shown.width, shown.height),
            (20, 40),
            "the picture is still the old way up"
        );
    }

    /// A frame in which the toolkit delivered these events and nothing else.
    fn keys_in_a_frame(app: &mut App, events: Vec<egui::Event>) {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.shortcuts(ui.ctx()));
        out.textures_delta.clear();
        app.settle_for_test();
    }

    /// The toolkit never hands Ctrl+C over as a key, only as a copy event of
    /// its own — which is why the key did nothing in the window while the
    /// menu worked. The same goes for Ctrl+X and Ctrl+V.
    #[test]
    fn the_toolkits_clipboard_events_are_the_clipboard_keys() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        keys_in_a_frame(&mut app, vec![egui::Event::Copy]);
        assert_eq!(app.clipboard.paths.len(), 1, "Ctrl+C did not copy");
        assert!(!app.clipboard.cut);

        app.select_only(1);
        keys_in_a_frame(&mut app, vec![egui::Event::Cut]);
        assert!(app.clipboard.cut, "Ctrl+X did not cut");

        keys_in_a_frame(&mut app, vec![egui::Event::Paste("anything".to_owned())]);
        assert_eq!(
            app.status,
            t!("files-already-there"),
            "Ctrl+V did not paste"
        );
    }

    /// Ctrl+Shift+B makes the open folder a favourite, and pressed again
    /// takes it off.
    #[test]
    fn ctrl_shift_b_makes_the_open_folder_a_favourite_and_back() {
        let (mut app, _data, photos) = three();
        let key = egui::Event::Key {
            key: egui::Key::B,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL | egui::Modifiers::SHIFT,
        };

        keys_in_a_frame(&mut app, vec![key.clone()]);
        assert!(app.settings.gallery.is_favourite(photos.path()));

        keys_in_a_frame(&mut app, vec![key]);
        assert!(app.settings.gallery.favourites.is_empty());
    }

    /// A key as a keyboard sends it whose row of digits types something
    /// else: named for what it types, and for where it sits.
    fn key_at(key: egui::Key, physical: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(physical),
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// A Czech keyboard types `+ěščř` where the digits are. The toolkit
    /// hands `ě` over as the `2` it sits on and `+` as a plus — and that
    /// plus is one star, because the first key of the row is what it is.
    #[test]
    fn the_row_of_digits_rates_whatever_the_layout_types_on_it() {
        use egui::Key;

        let bare = egui::Modifiers::default();
        let (mut app, _data, _photos) = three();
        app.select_only(1);

        let plus = key_at(Key::Plus, Key::Num1, bare);
        keys_in_a_frame(&mut app, vec![plus]);
        assert_eq!(app.photo(1).unwrap().organisation.rating, 1);

        let caron_e = key_at(Key::Num2, Key::Num2, bare);
        keys_in_a_frame(&mut app, vec![caron_e]);
        assert_eq!(app.photo(1).unwrap().organisation.rating, 2);

        // And `;` sits where the backtick does, which takes the stars off.
        let semicolon = key_at(Key::Semicolon, Key::Backtick, bare);
        keys_in_a_frame(&mut app, vec![semicolon]);
        assert_eq!(app.photo(1).unwrap().organisation.rating, 0);
    }

    /// The same key in the editor, where a plus would otherwise look
    /// closer: the star wins, and the keypad's plus is still there to zoom.
    #[test]
    fn the_first_key_of_the_row_rates_in_the_editor_too() {
        use egui::Key;

        let (mut app, _data, _photos) = three();
        app.edit(2);
        let plus = key_at(Key::Plus, Key::Num1, egui::Modifiers::default());
        keys_in_a_frame(&mut app, vec![plus]);
        assert_eq!(app.photo(2).unwrap().organisation.rating, 1);
    }

    /// The gallery's keys in the editor: a Czech `ž` on the `6` puts the red
    /// label on the photograph in front and takes it off again, and P and X
    /// give their verdict there as they do over the grid.
    #[test]
    fn the_labels_and_the_verdict_reach_the_editor() {
        use egui::Key;

        let bare = egui::Modifiers::default();
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.edit(2);

        keys_in_a_frame(&mut app, vec![key_at(Key::Num6, Key::Num6, bare)]);
        assert_eq!(app.photo(2).unwrap().organisation.label, ColorLabel::Red);
        assert_eq!(
            app.photo(0).unwrap().organisation.label,
            ColorLabel::None,
            "the label went on the selection behind the tab"
        );
        keys_in_a_frame(&mut app, vec![key_at(Key::Num6, Key::Num6, bare)]);
        assert_eq!(app.photo(2).unwrap().organisation.label, ColorLabel::None);

        keys_in_a_frame(&mut app, vec![key_at(Key::P, Key::P, bare)]);
        assert_eq!(app.photo(2).unwrap().organisation.flag, Flag::Picked);
        keys_in_a_frame(&mut app, vec![key_at(Key::X, Key::X, bare)]);
        assert_eq!(app.photo(2).unwrap().organisation.flag, Flag::Rejected);
    }

    /// A colour over one already that colour takes it off; over a mixed
    /// selection it puts it on all of them.
    #[test]
    fn a_label_toggles_like_the_verdict() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.run_for_test("photo.label_green");
        app.select_also(1);
        app.run_for_test("photo.label_green");
        assert_eq!(app.photo(0).unwrap().organisation.label, ColorLabel::Green);
        assert_eq!(app.photo(1).unwrap().organisation.label, ColorLabel::Green);
        app.run_for_test("photo.label_green");
        assert_eq!(app.photo(0).unwrap().organisation.label, ColorLabel::None);
        assert_eq!(app.photo(1).unwrap().organisation.label, ColorLabel::None);
    }

    /// The filter offers a colour the moment it is given, not only once the
    /// folder has been read again, and stops offering it once it is gone.
    #[test]
    fn a_label_given_is_offered_by_the_filter_at_once() {
        let (mut app, _data, _photos) = three();
        assert_eq!(app.facets.labels, [ColorLabel::None]);
        app.select_only(1);
        app.run_for_test("photo.label_red");
        assert_eq!(app.facets.labels, [ColorLabel::None, ColorLabel::Red]);
        app.run_for_test("photo.pick");
        assert!(app.facets.flags.contains(&Flag::Picked));
        app.run_for_test("photo.label_red");
        assert_eq!(app.facets.labels, [ColorLabel::None]);
    }

    /// With Ctrl a key is what it types: Ctrl and `+` makes the tiles
    /// larger on every keyboard, wherever its plus happens to sit.
    #[test]
    fn a_chord_is_read_by_what_the_key_types() {
        use egui::Key;

        let (mut app, _data, _photos) = three();
        let before = app.settings.gallery.tile_size;
        let chord = key_at(Key::Plus, Key::Num1, egui::Modifiers::CTRL);
        keys_in_a_frame(&mut app, vec![chord]);
        assert!(app.settings.gallery.tile_size > before);
    }

    /// The numeric keypad with Num Lock off sits where digits are and means
    /// the arrows. Its `6` moves to the next tile; it does not label one.
    #[test]
    fn the_keypad_without_num_lock_still_moves() {
        use egui::Key;

        let (mut app, _data, _photos) = three();
        app.select_only(0);
        let right = key_at(Key::ArrowRight, Key::Num6, egui::Modifiers::default());
        keys_in_a_frame(&mut app, vec![right]);
        assert_eq!(app.selected, Some(1));
        assert!(
            app.all
                .iter()
                .all(|photo| photo.organisation.label == ColorLabel::None)
        );
    }

    fn who(app: &App, at: usize) -> Vec<String> {
        app.photo(at)
            .map(|photo| photo.people.iter().map(|tag| tag.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Somebody the detector never framed is put on a photograph by one
    /// key, and taken off by the same key — on a keyboard whose row types
    /// a digit there, and on one where the first key types `+`.
    #[test]
    fn alt_and_a_digit_puts_a_person_on_and_takes_them_off() {
        use egui::Key;

        let (mut app, _data, _photos) = three();
        app.settings.faces.quick_people = "Filip, Tereza".to_owned();
        app.select_only(0);
        app.selection.insert(1);

        let second = key_at(Key::Num2, Key::Num2, egui::Modifiers::ALT);
        keys_in_a_frame(&mut app, vec![second.clone()]);
        assert_eq!(who(&app, 0), ["Tereza"]);
        assert_eq!(who(&app, 1), ["Tereza"]);
        assert!(who(&app, 2).is_empty());
        assert!(
            app.photo(0)
                .unwrap()
                .organisation
                .keywords
                .contains(&"Tereza".to_owned()),
            "the name is a keyword, as it is for a face"
        );

        let czech = key_at(Key::Plus, Key::Num1, egui::Modifiers::ALT);
        keys_in_a_frame(&mut app, vec![czech]);
        assert_eq!(who(&app, 0), ["Tereza", "Filip"]);

        // What the screen says is what the catalogue says.
        app.relist();
        let mut read = who(&app, 0);
        read.sort();
        assert_eq!(read, ["Filip", "Tereza"]);

        keys_in_a_frame(&mut app, vec![second]);
        assert_eq!(who(&app, 0), ["Filip"]);
        assert_eq!(who(&app, 1), ["Filip"]);
        assert!(who(&app, 2).is_empty());
        app.relist();
        assert_eq!(who(&app, 0), ["Filip"]);
        assert_eq!(who(&app, 1), ["Filip"]);
    }

    /// With a photograph in front, the key lands on that photograph and not
    /// on the selection behind the tab.
    #[test]
    fn in_the_editor_the_person_goes_on_the_photograph_in_front() {
        use egui::Key;

        let (mut app, _data, _photos) = three();
        app.settings.faces.quick_people = "Filip".to_owned();
        app.select_only(0);
        app.edit(0);
        app.page_editor(1);

        let key = key_at(Key::Num1, Key::Num1, egui::Modifiers::ALT);
        keys_in_a_frame(&mut app, vec![key]);
        assert!(who(&app, 0).is_empty());
        assert_eq!(who(&app, 1), ["Filip"]);
    }

    /// With no names written in the settings the places go to the people
    /// there are, by name; a place nobody holds says so and does nothing.
    #[test]
    fn a_place_nobody_holds_does_nothing() {
        let (mut app, _data, _photos) = three();
        let ctx = egui::Context::default();
        app.select_only(0);
        app.run("people.quick_1", &ctx);
        assert!(who(&app, 0).is_empty());
        assert!(!app.status.is_empty());
    }

    /// A frame of the Copy to or Move to dialog with these events in it.
    fn a_frame_of_sending(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1200.0, 800.0),
            )),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.sending_window(ui.ctx()));
        out.textures_delta.clear();
    }

    fn enter() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }
    }

    /// The whole of sorting a card into piles: the key, then Enter.
    #[test]
    fn alt_x_then_enter_moves_them_to_where_the_last_move_went() {
        let (mut app, _data, photos) = three();
        let rejects = tempfile::tempdir().unwrap();
        let keepers = tempfile::tempdir().unwrap();
        app.settings
            .gallery
            .remember_destination(rejects.path(), Mode::Move);
        app.settings
            .gallery
            .remember_destination(keepers.path(), Mode::Copy);
        app.select_only(0);

        app.run_for_test("file.move_to");
        assert_eq!(
            app.sending.as_ref().map(|sending| sending.folder.clone()),
            Some(rejects.path().display().to_string()),
            "the dialog did not open on where the last move went"
        );

        let ctx = egui::Context::default();
        // The window measures itself in its first frame and the field takes
        // the keys in the second; Enter is pressed in the third.
        for _ in 0..2 {
            a_frame_of_sending(&mut app, &ctx, Vec::new());
        }
        a_frame_of_sending(&mut app, &ctx, vec![enter()]);
        app.settle_for_test();

        assert!(app.sending.is_none(), "Enter did not close the dialog");
        assert!(rejects.path().join("a.jpg").exists());
        assert!(!photos.path().join("a.jpg").exists());
        assert_eq!(app.status, t!("files-moved", count = 1));
    }

    /// The first time of all it opens in the middle; after that where it
    /// was left, which the settings keep for the next run.
    #[test]
    fn the_dialog_opens_in_the_middle_and_then_where_it_was_left() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        assert_eq!(app.settings.window.dialog_at("send-to"), None);

        app.run_for_test("file.copy_to");
        let ctx = egui::Context::default();
        for _ in 0..3 {
            a_frame_of_sending(&mut app, &ctx, Vec::new());
        }
        let (x, y) = app
            .settings
            .window
            .dialog_at("send-to")
            .expect("the place was not kept");
        // Within a point and a half: egui puts a window on whole pixels,
        // and the settings round the middle of an odd height once more.
        assert!(
            (x - 600.0).abs() < 1.5 && (y - 400.0).abs() < 1.5,
            "not in the middle of the screen: {x} {y}"
        );

        // Somewhere else, as a new run would read it from the settings.
        app.sending = None;
        app.settings.window.remember_dialog("send-to", 340.0, 260.0);
        app.run_for_test("file.move_to");
        let ctx = egui::Context::default();
        for _ in 0..3 {
            a_frame_of_sending(&mut app, &ctx, Vec::new());
        }
        let near = |kept: Option<(f64, f64)>, wanted: (f64, f64)| {
            kept.is_some_and(|(x, y)| (x - wanted.0).abs() < 1.5 && (y - wanted.1).abs() < 1.5)
        };
        assert!(near(
            app.settings.window.dialog_at("send-to"),
            (340.0, 260.0)
        ));

        // Left somewhere that is no longer on the screen — a monitor that
        // was unplugged — it comes back to the middle rather than opening
        // where nobody can reach it.
        app.sending = None;
        app.settings
            .window
            .remember_dialog("send-to", 5000.0, 5000.0);
        app.run_for_test("file.move_to");
        let ctx = egui::Context::default();
        for _ in 0..3 {
            a_frame_of_sending(&mut app, &ctx, Vec::new());
        }
        assert!(near(
            app.settings.window.dialog_at("send-to"),
            (600.0, 400.0)
        ));
    }

    /// Something else changing the folder must not take the selection
    /// away: a folder on OneDrive is touched for minutes after a sweep has
    /// written names into it, and losing the selection every few seconds
    /// for the duration made the gallery unusable.
    #[test]
    fn the_folder_changing_underneath_keeps_the_selection() {
        let (mut app, _data, photos) = three();
        app.select_only(1);
        let chosen = app.photo(1).unwrap().path.clone();
        // The real watcher is dropped: on Windows it reports the copy
        // below before the test gets to ask, which re-arms the debounce
        // and the test waits on nothing. The report is made by hand.
        app.watcher = None;

        // A new file appears, and the watcher has been quiet about it for
        // longer than the debounce.
        std::fs::copy(photos.path().join("a.jpg"), photos.path().join("d.jpg")).unwrap();
        app.disturbed
            .store(false, std::sync::atomic::Ordering::Relaxed);
        app.disturbed_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        app.collect_disturbance();

        assert_eq!(app.count(), 4, "the new file was not picked up");
        assert_eq!(chosen_names(&app), ["b.jpg"], "the selection was lost");
        let under_cursor = app
            .selected
            .and_then(|at| app.photo(at))
            .map(|photo| photo.path.clone());
        assert_eq!(under_cursor, Some(chosen));

        // Right after our own drain, the watcher's late reports are ours
        // and are let pass.
        app.wrote_at = Some(std::time::Instant::now());
        app.disturbed_at = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        app.collect_disturbance();
        assert_eq!(app.disturbed_at, None, "the report was not swallowed");
    }

    /// The cross beside a recent folder takes it off the list.
    #[test]
    fn the_cross_beside_a_recent_folder_takes_it_off_the_list() {
        let (mut app, _data, _photos) = three();
        app.settings
            .gallery
            .remember_destination(Path::new("/piles/old"), Mode::Copy);
        app.settings
            .gallery
            .remember_destination(Path::new("/piles/keep"), Mode::Copy);
        app.select_only(0);
        app.run_for_test("file.copy_to");

        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1200.0, 800.0));
        let frame = |app: &mut App, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.sending_window(ui.ctx()));
            out.textures_delta.clear();
            out
        };
        for _ in 0..2 {
            frame(&mut app, Vec::new());
        }

        // Where the row naming the old pile is, and so where its cross is:
        // past the row, which is as wide as the field.
        let out = frame(&mut app, Vec::new());
        let mut row: Option<egui::Rect> = None;
        for clipped in &out.shapes {
            let mut stack = vec![&clipped.shape];
            while let Some(shape) = stack.pop() {
                match shape {
                    egui::Shape::Text(text) if text.galley.text() == "/piles/old" => {
                        row = Some(text.galley.rect.translate(text.pos.to_vec2()));
                    }
                    egui::Shape::Vec(shapes) => stack.extend(shapes.iter()),
                    _ => {}
                }
            }
        }
        let row = row.expect("the old pile is not listed");
        let spacing = ctx.global_style().spacing.clone();
        let cross = egui::pos2(
            row.left() - spacing.button_padding.x + 420.0 + spacing.item_spacing.x + 7.0,
            row.center().y,
        );

        frame(&mut app, vec![egui::Event::PointerMoved(cross)]);
        for pressed in [true, false] {
            frame(
                &mut app,
                vec![egui::Event::PointerButton {
                    pos: cross,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                }],
            );
        }

        assert_eq!(app.settings.gallery.recent_destinations, ["/piles/keep"]);
        assert!(app.sending.is_some(), "the dialog closed");
    }

    /// F2, a new name, Enter. The field keeps the keys the whole time, so
    /// Enter has to be heard while it has them.
    #[test]
    fn enter_in_the_rename_dialog_renames() {
        let (mut app, _data, photos) = three();
        app.select_only(0);
        app.run_for_test("file.rename");
        if let Some(files::Asking::Rename { name, .. }) = app.asking.as_mut() {
            *name = "renamed.jpg".to_owned();
        }

        let ctx = egui::Context::default();
        for events in [Vec::new(), Vec::new(), vec![enter()]] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(1200.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ask_window(ui.ctx()));
            out.textures_delta.clear();
        }

        assert!(app.asking.is_none(), "Enter did not close the dialog");
        assert!(photos.path().join("renamed.jpg").exists());
    }

    #[test]
    fn a_folder_that_is_not_there_is_said_so_and_nothing_moves() {
        let (mut app, _data, photos) = three();
        app.select_only(0);
        app.run_for_test("file.move_to");
        let nowhere = photos.path().join("no such pile");
        if let Some(sending) = app.sending.as_mut() {
            sending.folder = nowhere.display().to_string();
        }

        let ctx = egui::Context::default();
        // The window measures itself in its first frame and the field takes
        // the keys in the second; Enter is pressed in the third.
        for _ in 0..2 {
            a_frame_of_sending(&mut app, &ctx, Vec::new());
        }
        a_frame_of_sending(&mut app, &ctx, vec![enter()]);

        let sending = app.sending.as_ref().expect("the dialog closed");
        assert!(sending.problem.is_some());
        assert!(photos.path().join("a.jpg").exists());
        assert!(!nowhere.exists(), "a folder was made from a typing mistake");
    }

    #[test]
    fn nothing_to_turn_says_why() {
        let (mut app, _data, _photos) = app_over(&[("b.nef", 20)]);
        app.select_all();
        app.run_for_test("photo.rotate_right");
        assert_eq!(app.status, t!("files-turn-only-jpeg"));
    }

    #[test]
    fn a_copy_puts_its_folder_at_the_top_of_the_recent_ones() {
        let (mut app, _data, _photos) = three();
        let piles = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        app.select_only(0);
        app.send_to(piles[0].path(), Mode::Copy);
        app.settle_for_test();
        app.select_only(1);
        app.send_to(piles[1].path(), Mode::Move);
        app.settle_for_test();

        assert_eq!(
            app.settings.gallery.recent_destinations,
            [
                piles[1].path().display().to_string(),
                piles[0].path().display().to_string()
            ]
        );
        assert!(piles[0].path().join("a.jpg").exists());
    }

    #[test]
    fn a_pick_pressed_twice_takes_itself_off() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.run_for_test("photo.pick");
        assert_eq!(app.photo(0).unwrap().organisation.flag, Flag::Picked);

        app.run_for_test("photo.pick");
        assert_eq!(app.photo(0).unwrap().organisation.flag, Flag::None);
    }

    #[test]
    fn rejecting_something_picked_rejects_it_rather_than_clearing_it() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.run_for_test("photo.pick");
        app.run_for_test("photo.reject");
        assert_eq!(app.photo(0).unwrap().organisation.flag, Flag::Rejected);
    }

    #[test]
    fn nothing_selected_means_nothing_written() {
        let (mut app, _data, _photos) = three();
        app.run_for_test("photo.rate_5");
        assert!(
            app.visible
                .iter()
                .all(|at| app.all[*at].organisation.rating == 0)
        );
    }

    #[test]
    fn back_and_forward_walk_the_folders_visited() {
        let (mut app, _data, photos) = three();
        let first = photos.path().to_path_buf();
        let deeper = first.join("deeper");
        std::fs::create_dir(&deeper).unwrap();

        app.open(deeper.clone());
        assert_eq!(app.folder.as_deref(), Some(deeper.as_path()));

        app.run_for_test("go.back");
        assert_eq!(app.folder.as_deref(), Some(first.as_path()));
        assert_eq!(app.count(), 3, "the folder came back without its contents");

        app.run_for_test("go.forward");
        assert_eq!(app.folder.as_deref(), Some(deeper.as_path()));
    }

    #[test]
    fn up_goes_up_and_stops_at_the_top() {
        let (mut app, _data, photos) = three();
        let deeper = photos.path().join("deeper");
        std::fs::create_dir(&deeper).unwrap();
        app.open(deeper);

        app.run_for_test("go.up");
        assert_eq!(app.folder.as_deref(), Some(photos.path()));
    }

    /// The one this slice is for. People rename files constantly and would
    /// never think to be careful about it.
    #[test]
    fn renaming_a_photograph_keeps_everything_said_about_it() {
        let (mut app, _data, photos) = three();
        app.select_only(0);
        app.run_for_test("photo.rate_5");
        let before = app.photo(0).unwrap().path.clone();

        files::rename(&mut app, &before, "renamed.jpg").expect("cannot rename");
        app.reopen();

        assert!(!before.exists(), "the old file is still there");
        let renamed = photos.path().join("renamed.jpg");
        assert!(renamed.exists());

        let photo = app
            .all
            .iter()
            .find(|photo| photo.path == renamed)
            .expect("the renamed photograph is not in the folder");
        assert_eq!(photo.organisation.rating, 5, "the stars did not follow");
        assert_eq!(app.total(), 3, "a second row was started");
    }

    #[test]
    fn a_rename_that_cannot_happen_leaves_the_file_alone() {
        let (mut app, _data, photos) = three();
        let path = photos.path().join("a.jpg");

        // Onto a name already taken, and onto something that is a path.
        assert!(files::rename(&mut app, &path, "b.jpg").is_err());
        assert!(files::rename(&mut app, &path, "../elsewhere.jpg").is_err());
        assert!(files::rename(&mut app, &path, "   ").is_err());
        assert!(path.exists(), "the file was moved anyway");
    }

    #[test]
    fn duplicating_leaves_the_original_where_it_was() {
        let (mut app, _data, photos) = three();
        app.select_only(0);
        app.run_for_test("file.duplicate");

        assert!(photos.path().join("a.jpg").exists());
        assert!(photos.path().join("a (2).jpg").exists());
        assert_eq!(app.total(), 4, "the copy is not in the folder");
    }

    #[test]
    fn a_file_operation_with_nothing_selected_says_so_rather_than_guessing() {
        let (mut app, _data, photos) = three();
        app.run_for_test("file.duplicate");
        assert_eq!(app.total(), 3);
        assert!(!photos.path().join("a (2).jpg").exists());
    }

    /// The one worth having. Rate something, change the order, and the stars
    /// must still be on the same photograph — not on whichever tile slid
    /// into that position.
    #[test]
    fn the_selection_follows_the_photographs_and_not_the_positions() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        assert_eq!(chosen_names(&app), ["a.jpg"]);

        // a.jpg is the largest, so by size it goes from first to last.
        app.settings.gallery.sort_descending = true;
        app.sort_by(SortField::FileSize);
        assert_eq!(names(&app), ["a.jpg", "b.jpg", "c.jpg"]);

        app.settings.gallery.sort_descending = false;
        app.sort_by(SortField::FileSize);
        assert_eq!(names(&app), ["c.jpg", "b.jpg", "a.jpg"]);
        assert_eq!(chosen_names(&app), ["a.jpg"], "the selection changed hands");
        assert_eq!(app.selected, Some(2));
    }

    /// The one that would be quiet and expensive to get wrong. With a
    /// filter on, position nought in the gallery is not row nought in the
    /// folder — and the rating keys work in positions.
    #[test]
    fn a_rating_lands_on_what_is_shown_and_not_on_what_is_hidden() {
        let (mut app, _data, _photos) = three();
        app.set_filter(Filter {
            search: "c.jpg".to_owned(),
            ..Default::default()
        });
        assert_eq!(app.count(), 1);
        assert_eq!(app.total(), 3);

        app.select_only(0);
        app.run_for_test("photo.rate_5");

        assert_eq!(app.photo(0).unwrap().organisation.rating, 5);
        let rated: Vec<&str> = app
            .all
            .iter()
            .filter(|photo| photo.organisation.rating == 5)
            .map(|photo| photo.path.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(rated, ["c.jpg"], "the stars went on the wrong photograph");
    }

    /// Copy here, paste there. The originals stay where they were — that is
    /// the whole difference between a copy and a move, and getting it the
    /// wrong way round loses photographs.
    #[test]
    fn copying_and_pasting_brings_the_files_and_leaves_the_originals() {
        let (mut app, _data, photos) = three();
        let elsewhere = tempfile::tempdir().unwrap();
        app.select_only(0);
        app.select_also(1);
        app.run_for_test("file.copy");

        app.open(elsewhere.path().to_owned());
        app.run_for_test("file.paste");

        assert!(elsewhere.path().join("a.jpg").exists());
        assert!(elsewhere.path().join("b.jpg").exists());
        assert!(
            photos.path().join("a.jpg").exists(),
            "the original was taken"
        );
        assert_eq!(app.total(), 2, "the folder does not show what arrived");
    }

    #[test]
    fn cutting_and_pasting_moves_them_and_spends_the_clipboard() {
        let (mut app, _data, photos) = three();
        let elsewhere = tempfile::tempdir().unwrap();
        app.select_only(0);
        app.run_for_test("file.cut");

        app.open(elsewhere.path().to_owned());
        app.run_for_test("file.paste");

        assert!(elsewhere.path().join("a.jpg").exists());
        assert!(!photos.path().join("a.jpg").exists(), "the original stayed");

        // A cut is spent. Pressing Ctrl+V again would otherwise try to move
        // the same photograph out of a folder it is no longer in.
        app.run_for_test("file.paste");
        assert!(!app.status.is_empty());
        assert_eq!(app.total(), 1, "it was pasted twice");
    }

    /// The catalogue follows a move, or the stars are left on a row pointing
    /// at a file that is not there any more.
    #[test]
    fn what_was_said_about_a_photograph_survives_a_move() {
        let (mut app, _data, _photos) = three();
        let elsewhere = tempfile::tempdir().unwrap();
        app.select_only(0);
        app.run_for_test("photo.rate_5");
        app.run_for_test("file.cut");

        app.open(elsewhere.path().to_owned());
        app.run_for_test("file.paste");

        assert_eq!(app.count(), 1);
        assert_eq!(
            app.photo(0).unwrap().organisation.rating,
            5,
            "the stars did not travel with the photograph"
        );
    }

    #[test]
    fn copying_to_the_last_folder_needs_a_last_folder() {
        let (mut app, _data, photos) = three();
        app.select_only(0);
        app.run_for_test("file.copy_again");
        assert!(
            !app.status.is_empty(),
            "nothing was said about having nowhere to go"
        );

        let elsewhere = tempfile::tempdir().unwrap();
        app.settings.gallery.last_destination = Some(elsewhere.path().display().to_string());
        app.run_for_test("file.copy_again");
        assert!(elsewhere.path().join("a.jpg").exists());
        assert!(photos.path().join("a.jpg").exists());
    }

    /// Reloading the folder used to say "3 photographs in 2 ms" over the top
    /// of whatever had just happened, which is not an answer to "did that
    /// work?".
    #[test]
    fn what_happened_survives_the_folder_being_read_again() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.run_for_test("file.duplicate");
        assert!(
            !app.status.contains("ms"),
            "the reload spoke over the operation: {}",
            app.status
        );
        assert_eq!(app.total(), 4);
    }

    #[test]
    fn pasting_with_nothing_held_says_so_rather_than_doing_nothing() {
        let (mut app, _data, _photos) = three();
        app.run_for_test("file.paste");
        assert!(!app.status.is_empty());
        assert_eq!(app.total(), 3);
    }

    #[test]
    fn a_comparison_needs_two_and_takes_at_most_four() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.run_for_test("photo.compare");
        assert!(app.compare.is_none(), "one photograph is not a comparison");
        assert!(!app.status.is_empty(), "and nothing was said about it");

        app.select_also(1);
        app.run_for_test("photo.compare");
        assert_eq!(app.compare.as_ref().map(Compare::len), Some(2));

        // The same key again closes it. Nobody should have to hunt for the
        // way out of a view that filled the window.
        app.run_for_test("photo.compare");
        assert!(app.compare.is_none());
    }

    #[test]
    fn the_focus_moves_round_the_comparison() {
        let (mut app, _data, _photos) = three();
        app.run_for_test("photo.select_all");
        app.run_for_test("photo.compare");

        app.run_for_test("photo.compare_next");
        assert_eq!(compared(&app), "b.jpg");
        app.run_for_test("photo.compare_previous");
        assert_eq!(compared(&app), "a.jpg");
        app.run_for_test("photo.compare_previous");
        assert_eq!(compared(&app), "c.jpg", "the focus fell off the front");
    }

    /// The one that would be expensive to get wrong. Delete in a comparison
    /// means "take this out of what I am looking at" — the file is on disk
    /// and nobody asked for it to go anywhere.
    #[test]
    fn delete_in_a_comparison_touches_the_comparison_and_not_the_disk() {
        let (mut app, _data, photos) = three();
        app.run_for_test("photo.select_all");
        app.run_for_test("photo.compare");
        assert_eq!(compared(&app), "a.jpg");

        app.run_for_test("file.delete");
        assert!(photos.path().join("a.jpg").exists(), "the file was deleted");
        assert_eq!(app.total(), 3, "the folder lost a photograph");
        assert_eq!(app.compare.as_ref().map(Compare::len), Some(2));
        assert_eq!(compared(&app), "b.jpg");

        // Down to one, and it is not a comparison any more.
        app.run_for_test("file.delete");
        assert!(app.compare.is_none());
        assert_eq!(app.total(), 3);
        assert!(photos.path().join("b.jpg").exists());
    }

    /// The keys are the gallery's keys. What they land on is whatever is
    /// being looked at — which in a comparison is one photograph, not the
    /// three that were selected when it opened.
    #[test]
    fn the_rating_keys_land_on_the_focused_photograph_alone() {
        let (mut app, _data, _photos) = three();
        app.run_for_test("photo.select_all");
        app.run_for_test("photo.compare");
        app.run_for_test("photo.compare_next");
        app.run_for_test("photo.rate_4");

        let rated: Vec<String> = app
            .all
            .iter()
            .filter(|photo| photo.organisation.rating == 4)
            .map(|photo| {
                photo
                    .path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(rated, ["b.jpg"], "the stars went on the whole selection");

        // And with the comparison closed they land on the selection again.
        app.run_for_test("photo.compare");
        app.run_for_test("photo.rate_1");
        assert!(
            app.all.iter().all(|photo| photo.organisation.rating == 1),
            "the selection stopped being what the keys act on"
        );
    }

    #[test]
    fn going_somewhere_else_closes_the_comparison() {
        let (mut app, _data, photos) = three();
        app.run_for_test("photo.select_all");
        app.run_for_test("photo.compare");
        assert!(app.compare.is_some());

        app.open(photos.path().to_owned());
        assert!(app.compare.is_none(), "it outlived the folder it came from");
    }

    /// Runs one frame of the comparison against a real context, with the
    /// pointer somewhere and the wheel turned.
    ///
    /// The arithmetic is tested where it lives; what this proves is the
    /// wiring — that the cell under the pointer is the one that answers, and
    /// that its answer reaches the shared view.
    fn a_frame_of_comparison(app: &mut App, ctx: &egui::Context, pointer: egui::Pos2, wheel: f32) {
        let palette = *app.palette();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        input.events.push(egui::Event::PointerMoved(pointer));
        if wheel != 0.0 {
            input.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, wheel),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::default(),
            });
        }

        let mut out = ctx.run_ui(input, |ui| compare::show(app, ui, &palette));
        // With no renderer nothing is ever uploaded, and epaint says so with
        // a panic when the output is dropped.
        out.textures_delta.clear();
    }

    /// One view, shared. The wheel over either cell moves both, because
    /// there is only one thing to move.
    #[test]
    fn the_wheel_over_a_cell_reaches_the_shared_view() {
        let (mut app, _data, _photos) = three();
        for photo in &mut app.all {
            photo.width = Some(6000);
            photo.height = Some(4000);
            photo.orientation = 1;
        }

        app.select_only(0);
        app.select_also(1);
        app.run_for_test("photo.compare");

        let ctx = egui::Context::default();
        // Twice: the first frame is where the cells come into being, so
        // there is nothing to be hovering over until the second.
        for _ in 0..2 {
            a_frame_of_comparison(&mut app, &ctx, egui::pos2(300.0, 400.0), 300.0);
        }

        let view = app.compare.as_ref().expect("the comparison closed").view;
        assert!(
            view.zoom > 1.0,
            "the wheel never reached the view: {view:?}"
        );

        // And with the pointer outside the cells nothing moves, or the wheel
        // would be a global gesture rather than one aimed at a photograph.
        let before = view;
        for _ in 0..2 {
            a_frame_of_comparison(&mut app, &ctx, egui::pos2(1199.0, 1.0), 300.0);
        }

        assert_eq!(
            app.compare.as_ref().unwrap().view,
            before,
            "the wheel moved the view from outside every cell"
        );
    }

    /// Which photograph the focused path is, by name.
    fn compared(app: &App) -> String {
        app.compare
            .as_ref()
            .expect("no comparison is open")
            .focused()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_filter_narrows_what_is_shown_and_leaves_the_folder_alone() {
        let (mut app, _data, _photos) = three();
        app.set_filter(Filter {
            minimum_rating: 1,
            ..Default::default()
        });
        assert_eq!(app.count(), 0);
        assert_eq!(app.total(), 3, "the folder is still the folder");

        app.set_filter(Filter::default());
        assert_eq!(app.count(), 3);
    }

    #[test]
    fn what_the_filter_hides_leaves_the_selection() {
        let (mut app, _data, _photos) = three();
        app.select_only(0);
        app.select_through(2);
        assert_eq!(app.selection.len(), 3);

        // Deliberate: the selection is what is in front of you. Keeping
        // hidden photographs in it means the next rating lands somewhere
        // nobody can see.
        app.set_filter(Filter {
            search: "b.jpg".to_owned(),
            ..Default::default()
        });
        assert_eq!(app.selection.len(), 1);
        assert_eq!(
            app.photo(app.selected.unwrap())
                .unwrap()
                .path
                .file_name()
                .unwrap(),
            "b.jpg"
        );

        app.set_filter(Filter::default());
        assert_eq!(app.selection.len(), 1, "hidden ones do not come back");
    }

    /// Found by a search, then the search cleared: the gallery is brought to
    /// where that photograph stands among all the others, so the ones taken
    /// with it are in view.
    #[test]
    fn clearing_a_search_brings_the_gallery_to_what_it_found() {
        let (mut app, _data, _photos) = three();
        app.set_filter(Filter {
            search: "c.jpg".to_owned(),
            ..Default::default()
        });
        app.select_only(0);
        app.scroll_grid_to = None;

        app.set_filter(Filter::default());
        let at = app.selected.expect("the photograph found is still chosen");
        assert_eq!(names(&app)[at], "c.jpg");
        assert_eq!(app.count(), 3, "the search is gone");
        assert_eq!(app.scroll_grid_to, Some(at));
    }

    #[test]
    fn the_facets_come_from_the_folder_and_not_from_what_is_showing() {
        let (mut app, _data, _photos) = three();
        let all = app.facets.clone();
        app.set_filter(Filter {
            search: "a.jpg".to_owned(),
            ..Default::default()
        });
        assert_eq!(app.count(), 1);
        assert_eq!(
            app.facets, all,
            "narrowing the gallery must not narrow what can be asked"
        );
    }

    /// A double-click on a photograph in Explorer while PhotoSite is open
    /// lands here: the photograph is stood on, in its folder.
    #[test]
    fn a_photograph_handed_over_by_a_second_start_is_opened_here() {
        let (mut app, _data, photos) = three();
        let (send, receive) = crossbeam_channel::unbounded();
        app.arrivals = Some(receive);
        send.send(Some(photos.path().join("b.jpg"))).unwrap();

        app.collect_arrivals(&egui::Context::default());
        let at = app.selected.expect("nothing was stood on");
        assert!(app.photo(at).unwrap().path.ends_with("b.jpg"));

        // A folder is the gallery; nothing at all only asks to be seen.
        assert_eq!(
            arriving(photos.path()).folder.as_deref(),
            Some(photos.path())
        );
        assert!(arriving(&photos.path().join("gone.jpg")).folder.is_none());
    }

    /// Deleted in Explorer, gone from the gallery once the folder is read
    /// again — not left standing as an empty tile with its stars on.
    #[test]
    fn a_photograph_deleted_outside_leaves_the_gallery() {
        let (mut app, _data, photos) = three();
        assert_eq!(app.total(), 3);

        std::fs::remove_file(photos.path().join("b.jpg")).unwrap();
        app.refresh();
        assert_eq!(app.total(), 2);
        assert!((0..app.count()).all(|at| {
            app.photo(at)
                .is_some_and(|photo| !photo.path.ends_with("b.jpg"))
        }));
    }

    #[test]
    fn clearing_the_filter_puts_the_folder_back() {
        let (mut app, _data, _photos) = three();
        app.filter_from = "2024-01-01".to_owned();
        app.set_filter(Filter {
            minimum_rating: 4,
            search: "nothing".to_owned(),
            ..Default::default()
        });
        assert_eq!(app.count(), 0);

        app.run_for_test("view.clear_filter");
        assert_eq!(app.count(), 3);
        assert!(!app.filter.is_active());
        assert!(app.filter_from.is_empty(), "the typed dates go too");
    }

    #[test]
    fn a_rating_does_not_reorder_the_folder_under_the_hand_that_made_it() {
        let (mut app, _data, _photos) = three();
        app.sort_by(SortField::Rating);
        let before = names(&app);
        app.select_only(0);
        app.run_for_test("photo.rate_5");
        assert_eq!(
            names(&app),
            before,
            "the tile moved out from under the key that rated it"
        );
    }
}

/// The editor tabs over a real gallery: opening, paging, and the way back.
///
/// Headless, like the culling tests above: nothing here decodes a pixel.
/// What is checked is that the tab follows the order of the gallery, and
/// that going back lands the manager on the right tile.
#[cfg(test)]
mod editing {
    use super::*;

    fn shown(app: &App) -> Option<String> {
        app.tabs.active_editor().and_then(|editor| {
            editor
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
    }

    #[test]
    fn a_tile_opens_in_a_tab_of_its_own_and_the_keys_follow() {
        let (mut app, _data, _photos) = culling::three();
        assert_eq!(app.scope(), Scope::Manager);
        app.edit(1);
        assert_eq!(shown(&app), Some("b.jpg".to_owned()));
        assert!(!app.tabs.manager_is_active());
        assert_eq!(app.scope(), Scope::Editor);
        assert_eq!(
            app.bindings
                .command_for(&"Ctrl+F".parse().unwrap(), app.scope())
                .map(|command| command.id),
            Some("editor.fullscreen")
        );
    }

    #[test]
    fn enter_opens_the_tile_the_cursor_is_on() {
        let (mut app, _data, _photos) = culling::three();
        let ctx = egui::Context::default();
        app.run("photo.edit", &ctx);
        assert!(app.tabs.manager_is_active(), "nothing was chosen");

        app.select_only(2);
        app.run("photo.edit", &ctx);
        assert_eq!(shown(&app), Some("c.jpg".to_owned()));
    }

    #[test]
    fn paging_follows_the_order_of_the_gallery_and_stops_at_the_ends() {
        let (mut app, _data, _photos) = culling::three();
        app.edit(0);
        app.page_editor(1);
        assert_eq!(shown(&app), Some("b.jpg".to_owned()));
        app.page_editor(1);
        assert_eq!(shown(&app), Some("c.jpg".to_owned()));
        app.page_editor(1);
        assert_eq!(shown(&app), Some("c.jpg".to_owned()), "the end is the end");
        app.page_editor(-1);
        assert_eq!(shown(&app), Some("b.jpg".to_owned()));
        // The same tab throughout, not one per photograph.
        assert_eq!(app.tabs.count(), 2);
    }

    /// Where the editor goes when `Delete` takes the photograph in front.
    /// Asked without deleting anything: a test that did would fill the
    /// recycle bin of whoever runs it.
    #[test]
    fn deleting_in_the_editor_moves_on_to_the_next_or_back_to_the_one_before() {
        let (app, _data, photos) = culling::three();
        let at = |name: &str| photos.path().join(name);
        let name = |path: Option<PathBuf>| {
            path.and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        };
        assert_eq!(
            name(app.after_deleting(&at("a.jpg"))),
            Some("b.jpg".to_owned())
        );
        assert_eq!(
            name(app.after_deleting(&at("b.jpg"))),
            Some("c.jpg".to_owned())
        );
        assert_eq!(
            name(app.after_deleting(&at("c.jpg"))),
            Some("b.jpg".to_owned()),
            "the last one falls back to the one before"
        );
        assert_eq!(app.after_deleting(&at("elsewhere.jpg")), None);
    }

    #[test]
    fn delete_is_a_key_of_the_editor_and_needs_a_file() {
        let (mut app, _data, _photos) = culling::three();
        app.edit(1);
        let delete: Shortcut = "Delete".parse().unwrap();
        assert_eq!(
            app.bindings
                .command_for(&delete, Scope::Editor)
                .map(|command| command.id),
            Some("file.delete")
        );
        assert!(app.can_run("file.delete"));
    }

    /// Copying from the editor is of the photograph in front, not of the
    /// selection left behind in the manager.
    #[test]
    fn copying_in_the_editor_takes_the_photograph_in_front() {
        let (mut app, _data, photos) = culling::three();
        app.select_only(0);
        app.edit(2);
        assert_eq!(app.in_front_paths(), [photos.path().join("c.jpg")]);
        assert!(app.can_run("file.copy_to"));
        app.tabs.activate(crate::editor::Tabs::MANAGER);
        assert_eq!(app.in_front_paths(), [photos.path().join("a.jpg")]);
    }

    #[test]
    fn a_jump_of_ten_past_the_end_stops_on_the_last_photograph() {
        let (mut app, _data, _photos) = culling::three();
        let ctx = egui::Context::default();
        app.edit(0);
        app.run("editor.next_ten", &ctx);
        assert_eq!(shown(&app), Some("c.jpg".to_owned()));
        app.run("editor.next_ten", &ctx);
        assert_eq!(shown(&app), Some("c.jpg".to_owned()), "the end is the end");
        app.run("editor.previous_ten", &ctx);
        assert_eq!(shown(&app), Some("a.jpg".to_owned()));
        assert_eq!(app.tabs.count(), 2);
    }

    #[test]
    fn going_back_lands_the_manager_on_the_photograph() {
        let (mut app, _data, _photos) = culling::three();
        let ctx = egui::Context::default();
        app.select_only(0);
        app.edit(0);
        app.page_editor(1);
        app.page_editor(1);
        app.run("editor.back", &ctx);
        assert!(app.tabs.manager_is_active());
        assert_eq!(app.tabs.count(), 1);
        assert_eq!(app.selected, Some(2));
        assert_eq!(app.selection.iter().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(app.scroll_grid_to, Some(2));
    }

    #[test]
    fn closing_leaves_the_selection_where_it_was() {
        let (mut app, _data, _photos) = culling::three();
        let ctx = egui::Context::default();
        app.select_only(1);
        app.edit(1);
        app.run("editor.close", &ctx);
        assert!(app.tabs.manager_is_active());
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.scroll_grid_to, None);
    }

    /// Turning the page in the editor moves the manager's cursor with it,
    /// so that the tab can be left any way at all and the manager stands on
    /// the photograph that was last looked at.
    #[test]
    fn the_manager_follows_the_page_turned_in_the_editor() {
        let (mut app, _data, _photos) = culling::three();
        let ctx = egui::Context::default();
        app.select_only(0);
        app.edit(0);
        app.page_editor(1);
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.selection.iter().copied().collect::<Vec<_>>(), [1]);
        assert_eq!(app.scroll_grid_to, Some(1));

        app.page_editor(1);
        app.run("editor.close", &ctx);
        assert!(app.tabs.manager_is_active());
        assert_eq!(app.selected, Some(2));
        assert_eq!(app.selection.iter().copied().collect::<Vec<_>>(), [2]);
        assert_eq!(app.scroll_grid_to, Some(2));
    }

    /// A page that does not turn moves nothing: the end is the end in the
    /// manager too.
    #[test]
    fn a_page_that_does_not_turn_leaves_the_manager_alone() {
        let (mut app, _data, _photos) = culling::three();
        app.select_only(2);
        app.edit(2);
        app.page_editor(1);
        assert_eq!(app.selected, Some(2));
        assert_eq!(app.scroll_grid_to, None);
    }

    /// A selection of several was built by somebody, and looking at its
    /// neighbours in the editor does not throw it away.
    #[test]
    fn paging_leaves_a_selection_of_several_alone() {
        let (mut app, _data, _photos) = culling::three();
        app.select_only(0);
        app.select_also(1);
        app.edit(0);
        app.page_editor(1);
        app.page_editor(1);
        assert_eq!(shown(&app), Some("c.jpg".to_owned()));
        assert_eq!(app.selection.iter().copied().collect::<Vec<_>>(), [0, 1]);
        assert_eq!(app.scroll_grid_to, None);
    }

    #[test]
    fn going_back_from_another_folder_opens_that_folder() {
        let (mut app, _data, photos) = culling::three();
        let ctx = egui::Context::default();
        let elsewhere = photos.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let there = elsewhere.join("d.jpg");
        std::fs::write(&there, b"xxxx").unwrap();

        app.tabs.open(there.clone());
        app.run("editor.back", &ctx);
        assert_eq!(app.folder.as_deref(), Some(elsewhere.as_path()));
        assert_eq!(
            app.photo_at_cursor().map(|photo| photo.path.clone()),
            Some(there)
        );
        assert_eq!(app.scroll_tree_to.as_deref(), Some(elsewhere.as_path()));
    }

    /// The keys that rate a tile rate the photograph filling the screen —
    /// that one, and not whatever is selected behind the tab.
    #[test]
    fn the_stars_land_on_the_photograph_in_the_editor() {
        let (mut app, _data, _photos) = culling::three();
        app.select_only(0);
        app.edit(0);
        app.page_editor(1);
        app.run_for_test("photo.rate_4");
        assert_eq!(app.photo(1).unwrap().organisation.rating, 4);
        assert_eq!(
            app.photo(0).unwrap().organisation.rating,
            0,
            "the tile behind the tab was rated"
        );

        // From the row beneath it, the star it already has takes them off.
        app.rate_from_panel(4);
        assert_eq!(app.photo(1).unwrap().organisation.rating, 0);
        app.rate_from_panel(3);
        assert_eq!(app.photo(1).unwrap().organisation.rating, 3);
    }

    /// A photograph from another folder is not in the gallery, and the
    /// stars meant for it must not land on the selection instead.
    #[test]
    fn a_photograph_the_gallery_does_not_hold_is_not_rated_by_proxy() {
        let (mut app, _data, photos) = culling::three();
        let elsewhere = photos.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let there = elsewhere.join("d.jpg");
        std::fs::write(&there, b"xxxx").unwrap();

        app.select_only(0);
        app.tabs.open(there);
        app.run_for_test("photo.rate_5");
        assert!(
            app.all.iter().all(|photo| photo.organisation.rating == 0),
            "the stars landed on a photograph nobody was looking at"
        );
    }

    #[test]
    fn the_editor_fullscreen_is_left_with_the_editor() {
        let (mut app, _data, _photos) = culling::three();
        let ctx = egui::Context::default();
        app.edit(0);
        app.run("editor.fullscreen", &ctx);
        assert!(app.tabs.fullscreen);
        app.run("editor.close", &ctx);
        assert!(!app.tabs.fullscreen);
        assert!(
            !app.fullscreen,
            "the window's own fullscreen was never asked for"
        );
    }
}

/// Pictures that come off the clipboard: the new image they open as, the
/// question before one closes unsaved, saving one, and the window that will
/// not close with one still open. And the menu bar that offers all of it.
#[cfg(test)]
mod pasting {
    use super::*;

    fn picture(width: u32, height: u32) -> img::Rgb {
        img::Rgb::new(width, height, vec![200; (width * height * 3) as usize]).unwrap()
    }

    /// A frame whose input is this, drawing nothing but what `draw` draws.
    fn a_frame(
        app: &mut App,
        ctx: &egui::Context,
        input: egui::RawInput,
        mut draw: impl FnMut(&mut App, &mut egui::Ui),
    ) -> egui::FullOutput {
        let mut out = ctx.run_ui(input, |ui| draw(app, ui));
        out.textures_delta.clear();
        out
    }

    #[test]
    fn a_picture_opens_as_a_new_image_in_front() {
        let (mut app, _data, _photos) = crate::culling::three();
        let ctx = egui::Context::default();
        app.new_image(&ctx, picture(40, 20));

        let editor = app.tabs.active_editor().expect("no tab in front");
        assert_eq!(editor.name(), t!("editor-pasted", number = 1));
        assert!(
            !editor.can_close(),
            "an unsaved picture would close silently"
        );
    }

    /// Ctrl+V in the manager with a picture and no files on the clipboard.
    #[test]
    fn ctrl_v_with_only_a_picture_opens_it_rather_than_pasting_files() {
        let (mut app, _data, _photos) = crate::culling::three();
        clipboard::put_picture_for_test(Some(picture(16, 9)));
        app.run_for_test("file.paste");
        clipboard::put_picture_for_test(None);

        assert!(!app.tabs.manager_is_active());
        assert!(app.tabs.active_editor().unwrap().pasted.is_some());
    }

    #[test]
    fn with_nothing_to_paste_new_from_clipboard_says_so() {
        let (mut app, _data, _photos) = crate::culling::three();
        clipboard::put_picture_for_test(None);
        app.run_for_test("file.new_from_clipboard");
        assert!(app.tabs.manager_is_active());
        assert_eq!(app.status, t!("files-no-picture"));
    }

    /// Closing an unsaved picture asks first, and nothing closes until the
    /// answer comes.
    #[test]
    fn closing_an_unsaved_picture_asks_and_waits_for_the_answer() {
        let (mut app, _data, _photos) = crate::culling::three();
        let ctx = egui::Context::default();
        app.new_image(&ctx, picture(40, 20));

        app.run_for_test("editor.close");
        assert_eq!(app.closing, Some(1), "nothing was asked");
        assert_eq!(app.tabs.count(), 2, "it closed without asking");

        app.answer_closing(&ctx, Closing::Cancel);
        assert_eq!(app.tabs.count(), 2);
        assert_eq!(app.closing, None);

        app.run_for_test("editor.close");
        app.answer_closing(&ctx, Closing::Discard);
        assert_eq!(app.tabs.count(), 1);
        assert!(app.tabs.manager_is_active());
    }

    /// Back to the manager leaves the picture open: it stands nowhere in
    /// the manager, and going there is not throwing it away.
    #[test]
    fn going_back_to_the_manager_keeps_the_picture() {
        let (mut app, _data, _photos) = crate::culling::three();
        let ctx = egui::Context::default();
        app.new_image(&ctx, picture(40, 20));
        app.run_for_test("editor.back");
        assert!(app.tabs.manager_is_active());
        assert_eq!(app.tabs.count(), 2);
        assert_eq!(app.closing, None);
    }

    fn wait_for_the_save(app: &mut App, ctx: &egui::Context) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while app.saving.is_some() {
            app.collect_saving(ctx);
            assert!(std::time::Instant::now() < deadline, "never saved");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Saved, the tab is that file; saved as the answer to closing, it
    /// closes too.
    #[test]
    fn a_saved_picture_becomes_its_file_and_closes_when_that_was_asked() {
        let (mut app, _data, photos) = crate::culling::three();
        let ctx = egui::Context::default();
        app.new_image(&ctx, picture(40, 20));

        // Named without an extension: it is written as a JPEG and says so.
        let chosen = photos.path().join("screenshot");
        app.save_pasted(1, chosen);
        wait_for_the_save(&mut app, &ctx);

        let saved = photos.path().join("screenshot.jpg");
        assert!(saved.exists(), "{}", app.status);
        let editor = app.tabs.active_editor().unwrap();
        assert_eq!(editor.path, saved);
        assert!(editor.can_close());
        assert!(
            app.position_of(&saved).is_some(),
            "saved beside the photographs, and the gallery does not show it"
        );

        app.new_image(&ctx, picture(8, 8));
        app.run_for_test("editor.close");
        app.close_after_save = app.closing.take();
        app.save_pasted(2, photos.path().join("second.png"));
        wait_for_the_save(&mut app, &ctx);
        assert!(photos.path().join("second.png").exists());
        assert_eq!(app.tabs.count(), 2, "the saved picture did not close");
    }

    /// The window will not close over an unsaved picture: the close is held
    /// and the question asked, and once it is answered the window closes.
    #[test]
    fn the_window_waits_for_an_unsaved_picture() {
        let (mut app, _data, _photos) = crate::culling::three();
        let ctx = egui::Context::default();
        app.new_image(&ctx, picture(40, 20));
        app.run_for_test("editor.back");

        let mut input = egui::RawInput::default();
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events = vec![egui::ViewportEvent::Close];
        let out = a_frame(&mut app, &ctx, input, |app, ui| {
            app.hold_the_close(&ui.ctx().clone())
        });
        let commands = &out.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            commands.contains(&egui::ViewportCommand::CancelClose),
            "{commands:?}"
        );
        assert!(app.quitting);
        assert_eq!(app.closing, Some(1));
        assert!(!app.tabs.manager_is_active(), "the picture is not in front");

        let out = a_frame(&mut app, &ctx, egui::RawInput::default(), |app, ui| {
            app.answer_closing(&ui.ctx().clone(), Closing::Discard)
        });
        let commands = &out.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            commands.contains(&egui::ViewportCommand::Close),
            "{commands:?}"
        );
    }

    fn texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect)> {
        fn walk(shape: &egui::Shape, into: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => into.push((
                    text.galley.text().to_owned(),
                    text.galley.rect.translate(text.pos.to_vec2()),
                )),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| walk(shape, into)),
                _ => {}
            }
        }

        let mut found = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut found);
        }
        found
    }

    fn screen(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1200.0, 800.0),
            )),
            events,
            ..Default::default()
        }
    }

    /// The menus are there, in the order every program has them, and File
    /// opens on what the registry puts in it, with the keys beside.
    #[test]
    fn the_menu_bar_has_the_menus_and_file_opens() {
        let (mut app, _data, _photos) = crate::culling::three();
        let ctx = egui::Context::default();
        let draw = |app: &mut App, ui: &mut egui::Ui| menubar::bar(app, ui);

        let out = a_frame(&mut app, &ctx, screen(Vec::new()), draw);
        let drawn = texts(&out.shapes);
        let titles: Vec<&str> = drawn.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(
            titles,
            ["File", "Edit", "View", "Go", "Photo", "Editor", "Help"]
        );

        let file = drawn[0].1.center();
        a_frame(
            &mut app,
            &ctx,
            screen(vec![egui::Event::PointerMoved(file)]),
            draw,
        );
        for pressed in [true, false] {
            a_frame(
                &mut app,
                &ctx,
                screen(vec![egui::Event::PointerButton {
                    pos: file,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                }]),
                draw,
            );
        }
        let out = a_frame(&mut app, &ctx, screen(Vec::new()), draw);
        let drawn: Vec<String> = texts(&out.shapes)
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        for wanted in [
            "Open folder…",
            "New from clipboard",
            "Save as…",
            "Move to…",
            "Quit",
        ] {
            assert!(
                drawn.iter().any(|text| text == wanted),
                "{wanted} is not in File: {drawn:?}"
            );
        }
        // Written the platform's way: Ctrl+Shift+S here, ⇧⌘S on the Mac.
        let save_as = app.shortcut_label("file.save_as").unwrap();
        assert!(
            drawn.contains(&save_as),
            "the keys are not beside the entries: {drawn:?}"
        );
    }
}
