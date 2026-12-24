//! The host's GTK 4 and cairo, for the panel's window: loaded when the window (or its picture) is
//! asked for, never linked, so the program builds and runs on a host that has neither.
//!
//! The libraries are opened by their versioned names, as the host names a library (cairo 2,
//! GTK 4's interface 1 and the GLib it stands on: `libgtk-4.so.1` on Linux) and every function
//! used is looked up by name and called through the C signature declared here; a library that
//! is not there, or one without a function, is an [`Unavailable`] that names it.  Nothing else
//! in the crate touches a toolkit pointer: the rest of the program sees
//!
//! * [`Context`]: a cairo context to draw on, with the handful of operations the panel's picture
//!   uses, and [`Image`]: a picture in memory (the window's frame without a display, a PNG, a
//!   sprite of pixel art drawn into the picture);
//! * [`run`]: one window -- a picture that draws itself through a [`Face`], under it a row of
//!   labels and buttons, over it a menu bar when the face gives it menus ([`Menu`]) -- driven by
//!   a tick, the buttons' clicks and the menus' choices, the file and folder dialogs they open,
//!   the mouse's presses on the picture and the keyboard.
//!
//! Everything unsafe about the toolkit is in this module.

use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::os::raw::{c_char, c_double, c_int, c_uint, c_ulong, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

type Ptr = *mut c_void;

/// The library cairo is, by its versioned name on this host.
pub fn cairo_library() -> String {
    versioned("cairo", 2)
}

/// GTK 4, and the GLib libraries it stands on, by their versioned names on this host.
pub fn gtk_libraries() -> [String; 4] {
    [versioned("gtk-4", 1), versioned("gio-2.0", 0), versioned("gobject-2.0", 0), versioned("glib-2.0", 0)]
}

/// The console screen's font: IBM's 3270 terminal face (rbanffy/3270font, BSD-3), as the web
/// console uses it, bundled with the crate as a subset holding code page 037's characters
/// from 0x40 to 0xFF, the only ones the screen draws (`assets/README.md`, `assets/3270-LICENSE.txt`).
const CONSOLE_FONT_OTF: &[u8] = include_bytes!("assets/3270-Regular.otf");
/// The font's family name; what [`Context::font`] is asked for to draw in it.
pub const CONSOLE_FONT: &str = "IBM 3270";

/// The bundled 3270 font as a cairo font face, made once: FreeType reads it from the bytes the
/// crate carries, and cairo draws with that face whatever font system it would otherwise ask
/// (fontconfig on Linux, Quartz on macOS, Win32 or DirectWrite on Windows, none of which knows
/// a font that is not installed).  `None` where FreeType, or cairo's FreeType backend, is not
/// to be had.  The face, FreeType's library and the font's bytes live as long as the process.
fn console_face() -> Option<Ptr> {
    static FACE: OnceLock<Result<usize, String>> = OnceLock::new();
    FACE.get_or_init(|| {
        let cairo = open(&cairo_library())?;
        let create = cairo.symbol("cairo_ft_font_face_create_for_ft_face").ok_or("cairo has no FreeType backend")?;
        let ft = open(&versioned("freetype", 6))?;
        let init = ft.symbol("FT_Init_FreeType").ok_or("libfreetype has no FT_Init_FreeType")?;
        let new_face = ft.symbol("FT_New_Memory_Face").ok_or("libfreetype has no FT_New_Memory_Face")?;
        // SAFETY: the three functions have the C signatures declared here (FT_Error is an int,
        // FT_Long a C long); the library and face are written through pointers to live locals,
        // and the font's bytes are static, as FreeType requires of a memory face.
        unsafe {
            let init: unsafe extern "C" fn(*mut Ptr) -> c_int = std::mem::transmute(init);
            let new_face: unsafe extern "C" fn(Ptr, *const u8, std::os::raw::c_long, std::os::raw::c_long, *mut Ptr) -> c_int = std::mem::transmute(new_face);
            let create: unsafe extern "C" fn(Ptr, c_int) -> Ptr = std::mem::transmute(create);
            let mut lib: Ptr = std::ptr::null_mut();
            if init(&mut lib) != 0 || lib.is_null() {
                return Err("FreeType did not start".to_string());
            }
            let mut face: Ptr = std::ptr::null_mut();
            if new_face(lib, CONSOLE_FONT_OTF.as_ptr(), CONSOLE_FONT_OTF.len() as std::os::raw::c_long, 0, &mut face) != 0 || face.is_null() {
                return Err("FreeType refused the font".to_string());
            }
            let cf = create(face, 0);
            if cf.is_null() {
                return Err("cairo made no face of it".to_string());
            }
            Ok(cf as usize)
        }
    })
    .as_ref()
    .ok()
    .map(|&f| f as Ptr)
}

/// Make the bundled 3270 font available to the console's screen, once, best effort: the face
/// FreeType reads from the crate's bytes ([`console_face`]), else the font file registered with
/// fontconfig; a host with neither keeps the system monospace the screen falls back to.  The
/// console's screen calls it before it is first drawn; no other picture uses the font.
pub fn register_console_font() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        if console_face().is_some() {
            return;
        }
        if let Err(why) = try_register_console_font() {
            eprintln!("solstice: the console's 3270 font was not loaded ({why}); the screen uses the system monospace");
        }
    });
}

fn try_register_console_font() -> Result<(), String> {
    let lib = open(&versioned("fontconfig", 1))?;
    let get_current = lib.symbol("FcConfigGetCurrent").ok_or("libfontconfig has no FcConfigGetCurrent")?;
    let add_file = lib.symbol("FcConfigAppFontAddFile").ok_or("libfontconfig has no FcConfigAppFontAddFile")?;
    // fontconfig takes a font by its file: the user's own cache directory holds it (not the
    // shared temporary directory, where another user could leave a file of that name), and it
    // is written again unless it is the bundled font byte for byte
    let dir = font_cache_dir().ok_or("no cache directory to keep the font in")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("ibm3270.otf");
    if std::fs::read(&path).ok().as_deref() != Some(CONSOLE_FONT_OTF) {
        std::fs::write(&path, CONSOLE_FONT_OTF).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let cpath = cstr(&path.to_string_lossy());
    // SAFETY: the two fontconfig functions have the C signatures declared here; the config is the
    // process's current one and the path a valid C string that lives across the call.
    unsafe {
        let get_current: unsafe extern "C" fn() -> Ptr = std::mem::transmute(get_current);
        let add_file: unsafe extern "C" fn(Ptr, *const c_char) -> c_int = std::mem::transmute(add_file);
        if add_file(get_current(), cpath.as_ptr()) == 0 {
            return Err("FcConfigAppFontAddFile refused the font".to_string());
        }
    }
    Ok(())
}

/// Where the bundled font's file is kept: `solstice` in the user's cache directory
/// (`$XDG_CACHE_HOME`, or `.cache` in the home directory).
fn font_cache_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from) {
        Some(d) if d.is_absolute() => d,
        _ => solstice_host::user::home()?.join(".cache"),
    };
    Some(base.join("solstice"))
}

/// Why the toolkit cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// A library is not on this host, or lacks a function: what the loader said.
    Library(String),
    /// No display is reachable: the host names none, or GTK cannot open the one it names.
    Display,
    /// This host uses no window toolkit at all ([`solstice_host::display::windowed`]): its
    /// panel is the terminal's, and neither GTK nor cairo is looked for.
    Unsupported(String),
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unavailable::Library(why) | Unavailable::Unsupported(why) => f.write_str(why),
            Unavailable::Display => f.write_str("no display is reachable"),
        }
    }
}

use solstice_host::dylib::{versioned, Library};

fn open(name: &str) -> Result<Library, String> {
    Library::open(name)
}

/// The function `name`, from the first of `libs` that has it.
fn find(libs: &[Library], name: &str) -> Result<Ptr, String> {
    if let Some(p) = libs.iter().find_map(|lib| lib.symbol(name)) {
        return Ok(p);
    }
    let names: Vec<&str> = libs.iter().map(|l| l.name()).collect();
    Err(format!("{} has no function {name} (an older release?)", names.join(" / ")))
}

/// A table of C functions, each declared with its C signature and found by its name.
macro_rules! table {
    ($table:ident { $( $f:ident : fn($($t:ty),*) $(-> $r:ty)? ; )* }) => {
        struct $table {
            $( $f: unsafe extern "C" fn($($t),*) $(-> $r)?, )*
        }

        impl $table {
            const NAMES: &'static [&'static str] = &[$(stringify!($f)),*];

            fn resolve(libs: &[Library]) -> Result<$table, String> {
                Ok($table {
                    $( $f: {
                        let p = find(libs, stringify!($f))?;
                        // SAFETY: `p` is the library's function of that name, whose C signature
                        // is the one declared here.
                        unsafe { std::mem::transmute::<Ptr, unsafe extern "C" fn($($t),*) $(-> $r)?>(p) }
                    }, )*
                })
            }
        }
    };
}

table!(CairoApi {
    cairo_image_surface_create: fn(c_int, c_int, c_int) -> Ptr;
    cairo_image_surface_get_data: fn(Ptr) -> *mut u8;
    cairo_image_surface_get_stride: fn(Ptr) -> c_int;
    cairo_surface_flush: fn(Ptr);
    cairo_surface_status: fn(Ptr) -> c_int;
    cairo_surface_destroy: fn(Ptr);
    cairo_surface_mark_dirty: fn(Ptr);
    cairo_surface_write_to_png: fn(Ptr, *const c_char) -> c_int;
    cairo_create: fn(Ptr) -> Ptr;
    cairo_destroy: fn(Ptr);
    cairo_save: fn(Ptr);
    cairo_restore: fn(Ptr);
    cairo_translate: fn(Ptr, c_double, c_double);
    cairo_scale: fn(Ptr, c_double, c_double);
    cairo_set_source_rgb: fn(Ptr, c_double, c_double, c_double);
    cairo_set_source_rgba: fn(Ptr, c_double, c_double, c_double, c_double);
    cairo_set_source_surface: fn(Ptr, Ptr, c_double, c_double);
    cairo_get_source: fn(Ptr) -> Ptr;
    cairo_pattern_set_filter: fn(Ptr, c_int);
    cairo_set_line_width: fn(Ptr, c_double);
    cairo_set_line_join: fn(Ptr, c_int);
    cairo_new_path: fn(Ptr);
    cairo_new_sub_path: fn(Ptr);
    cairo_move_to: fn(Ptr, c_double, c_double);
    cairo_line_to: fn(Ptr, c_double, c_double);
    cairo_close_path: fn(Ptr);
    cairo_arc: fn(Ptr, c_double, c_double, c_double, c_double, c_double);
    cairo_rectangle: fn(Ptr, c_double, c_double, c_double, c_double);
    cairo_paint: fn(Ptr);
    cairo_fill: fn(Ptr);
    cairo_fill_preserve: fn(Ptr);
    cairo_clip: fn(Ptr);
    cairo_stroke: fn(Ptr);
    cairo_stroke_preserve: fn(Ptr);
    cairo_select_font_face: fn(Ptr, *const c_char, c_int, c_int);
    cairo_set_font_face: fn(Ptr, Ptr);
    cairo_set_font_size: fn(Ptr, c_double);
    cairo_text_extents: fn(Ptr, *const c_char, *mut TextExtents);
    cairo_show_text: fn(Ptr, *const c_char);
    cairo_text_path: fn(Ptr, *const c_char);
    cairo_font_options_create: fn() -> Ptr;
    cairo_font_options_destroy: fn(Ptr);
    cairo_font_options_set_hint_style: fn(Ptr, c_int);
    cairo_font_options_set_hint_metrics: fn(Ptr, c_int);
    cairo_set_font_options: fn(Ptr, Ptr);
});

table!(GtkApi {
    gtk_init_check: fn() -> c_int;
    gtk_get_major_version: fn() -> c_uint;
    gtk_get_minor_version: fn() -> c_uint;
    gtk_get_micro_version: fn() -> c_uint;
    gtk_application_new: fn(*const c_char, c_int) -> Ptr;
    g_application_run: fn(Ptr, c_int, *mut *mut c_char) -> c_int;
    g_signal_connect_data: fn(Ptr, *const c_char, Ptr, Ptr, Ptr, c_int) -> c_ulong;
    g_object_unref: fn(Ptr);
    g_timeout_add: fn(c_uint, Ptr, Ptr) -> c_uint;
    g_source_remove: fn(c_uint) -> c_int;
    g_free: fn(Ptr);
    g_error_free: fn(Ptr);
    gtk_application_window_new: fn(Ptr) -> Ptr;
    gtk_window_set_title: fn(Ptr, *const c_char);
    gtk_window_set_resizable: fn(Ptr, c_int);
    gtk_window_set_default_size: fn(Ptr, c_int, c_int);
    gtk_window_get_default_size: fn(Ptr, *mut c_int, *mut c_int);
    gtk_window_is_maximized: fn(Ptr) -> c_int;
    gtk_window_is_fullscreen: fn(Ptr) -> c_int;
    gtk_window_set_child: fn(Ptr, Ptr);
    gtk_window_present: fn(Ptr);
    gtk_window_close: fn(Ptr);
    gtk_box_new: fn(c_int, c_int) -> Ptr;
    gtk_box_append: fn(Ptr, Ptr);
    gtk_drawing_area_new: fn() -> Ptr;
    gtk_drawing_area_set_draw_func: fn(Ptr, Ptr, Ptr, Ptr);
    gtk_drawing_area_set_content_width: fn(Ptr, c_int);
    gtk_drawing_area_set_content_height: fn(Ptr, c_int);
    gtk_drawing_area_get_content_height: fn(Ptr) -> c_int;
    gtk_widget_realize: fn(Ptr);
    gtk_widget_measure: fn(Ptr, c_int, c_int, *mut c_int, *mut c_int, *mut c_int, *mut c_int);
    gdk_display_get_monitors: fn(Ptr) -> Ptr;
    g_list_model_get_item: fn(Ptr, c_uint) -> Ptr;
    gdk_monitor_get_geometry: fn(Ptr, *mut [c_int; 4]);
    gtk_label_new: fn(*const c_char) -> Ptr;
    gtk_button_new_with_label: fn(*const c_char) -> Ptr;
    gtk_widget_set_hexpand: fn(Ptr, c_int);
    gtk_widget_set_vexpand: fn(Ptr, c_int);
    gtk_widget_set_sensitive: fn(Ptr, c_int);
    gtk_widget_set_visible: fn(Ptr, c_int);
    gtk_widget_get_visible: fn(Ptr) -> c_int;
    gtk_widget_set_focusable: fn(Ptr, c_int);
    gtk_widget_grab_focus: fn(Ptr) -> c_int;
    gtk_widget_set_cursor_from_name: fn(Ptr, *const c_char);
    gtk_event_controller_motion_new: fn() -> Ptr;
    gtk_widget_queue_draw: fn(Ptr);
    gtk_widget_add_css_class: fn(Ptr, *const c_char);
    gtk_widget_add_controller: fn(Ptr, Ptr);
    gtk_event_controller_key_new: fn() -> Ptr;
    gtk_event_controller_get_current_event_state: fn(Ptr) -> c_uint;
    gtk_event_controller_get_current_event: fn(Ptr) -> Ptr;
    gtk_im_multicontext_new: fn() -> Ptr;
    gtk_im_context_set_client_widget: fn(Ptr, Ptr);
    gtk_im_context_focus_in: fn(Ptr);
    gtk_im_context_focus_out: fn(Ptr);
    gtk_im_context_reset: fn(Ptr);
    gtk_window_is_active: fn(Ptr) -> c_int;
    gtk_im_context_filter_keypress: fn(Ptr, Ptr) -> c_int;
    gtk_gesture_click_new: fn() -> Ptr;
    gtk_gesture_single_set_button: fn(Ptr, c_uint);
    gtk_gesture_single_get_current_button: fn(Ptr) -> c_uint;
    gdk_display_beep: fn(Ptr);
    gtk_css_provider_new: fn() -> Ptr;
    gtk_css_provider_load_from_data: fn(Ptr, *const c_char, isize);
    gdk_display_get_default: fn() -> Ptr;
    gtk_style_context_add_provider_for_display: fn(Ptr, Ptr, c_uint);
    gtk_file_dialog_new: fn() -> Ptr;
    gtk_file_dialog_set_title: fn(Ptr, *const c_char);
    gtk_file_dialog_set_modal: fn(Ptr, c_int);
    gtk_file_dialog_set_filters: fn(Ptr, Ptr);
    gtk_file_dialog_set_default_filter: fn(Ptr, Ptr);
    gtk_file_dialog_set_initial_folder: fn(Ptr, Ptr);
    gtk_file_dialog_set_initial_name: fn(Ptr, *const c_char);
    gtk_file_dialog_open: fn(Ptr, Ptr, Ptr, Ptr, Ptr);
    gtk_file_dialog_open_finish: fn(Ptr, Ptr, *mut Ptr) -> Ptr;
    gtk_file_dialog_save: fn(Ptr, Ptr, Ptr, Ptr, Ptr);
    gtk_file_dialog_save_finish: fn(Ptr, Ptr, *mut Ptr) -> Ptr;
    gtk_file_filter_new: fn() -> Ptr;
    gtk_file_filter_set_name: fn(Ptr, *const c_char);
    gtk_file_filter_add_pattern: fn(Ptr, *const c_char);
    gtk_file_filter_get_type: fn() -> usize;
    g_list_store_new: fn(usize) -> Ptr;
    g_list_store_append: fn(Ptr, Ptr);
    g_file_new_for_path: fn(*const c_char) -> Ptr;
    g_file_get_path: fn(Ptr) -> *mut c_char;
    gtk_file_dialog_select_folder: fn(Ptr, Ptr, Ptr, Ptr, Ptr);
    gtk_file_dialog_select_folder_finish: fn(Ptr, Ptr, *mut Ptr) -> Ptr;
    g_menu_new: fn() -> Ptr;
    g_menu_append: fn(Ptr, *const c_char, *const c_char);
    g_menu_append_submenu: fn(Ptr, *const c_char, Ptr);
    g_menu_append_section: fn(Ptr, *const c_char, Ptr);
    g_simple_action_new: fn(*const c_char, Ptr) -> Ptr;
    g_simple_action_set_enabled: fn(Ptr, c_int);
    g_action_map_add_action: fn(Ptr, Ptr);
    gtk_popover_menu_bar_new_from_model: fn(Ptr) -> Ptr;
    gtk_popover_menu_bar_set_menu_model: fn(Ptr, Ptr);
    gtk_application_set_menubar: fn(Ptr, Ptr);
});

const CAIRO_FORMAT_ARGB32: c_int = 0;
const CAIRO_FONT_SLANT_NORMAL: c_int = 0;
const CAIRO_HINT_STYLE_NONE: c_int = 1;
const CAIRO_HINT_METRICS_OFF: c_int = 1;
const CAIRO_FONT_WEIGHT_NORMAL: c_int = 0;
const CAIRO_FONT_WEIGHT_BOLD: c_int = 1;
const CAIRO_LINE_JOIN_ROUND: c_int = 1;
const CAIRO_FILTER_NEAREST: c_int = 3;
const G_APPLICATION_NON_UNIQUE: c_int = 1 << 5;
const GTK_ORIENTATION_HORIZONTAL: c_int = 0;
const GTK_ORIENTATION_VERTICAL: c_int = 1;
const GTK_STYLE_PROVIDER_PRIORITY_APPLICATION: c_uint = 600;
const GDK_KEY_ESCAPE: c_uint = 0xff1b;
const GDK_SHIFT_MASK: c_uint = 1;
/// The secondary (right) mouse button.
const GDK_BUTTON_SECONDARY: c_uint = 3;

/// `cairo_text_extents_t`.
#[repr(C)]
#[derive(Default)]
struct TextExtents {
    x_bearing: c_double,
    y_bearing: c_double,
    width: c_double,
    height: c_double,
    x_advance: c_double,
    y_advance: c_double,
}

static CAIRO: OnceLock<Result<CairoApi, String>> = OnceLock::new();
static GTK: OnceLock<Result<GtkApi, String>> = OnceLock::new();

fn cairo_api() -> Result<&'static CairoApi, Unavailable> {
    // The host that uses no toolkit is answered here, before a library is opened: every window
    // and every picture comes through cairo.
    solstice_host::display::windowed().map_err(Unavailable::Unsupported)?;
    CAIRO
        .get_or_init(|| CairoApi::resolve(&[open(&cairo_library())?]))
        .as_ref()
        .map_err(|e| Unavailable::Library(e.clone()))
}

fn gtk_api() -> Result<&'static GtkApi, Unavailable> {
    GTK.get_or_init(|| {
        let libs = gtk_libraries().iter().map(|n| open(n)).collect::<Result<Vec<_>, _>>()?;
        GtkApi::resolve(&libs)
    })
    .as_ref()
    .map_err(|e| Unavailable::Library(e.clone()))
}

/// The C functions this module binds: cairo's, and GTK's with GLib's.
pub fn bound() -> (usize, usize) {
    (CairoApi::NAMES.len(), GtkApi::NAMES.len())
}

/// Whether cairo is on this host, every function found.
pub fn cairo_available() -> Result<(), Unavailable> {
    cairo_api().map(|_| ())
}

/// Whether GTK 4 (and cairo) is on this host, every function found: its version.  Opens no
/// display.
pub fn gtk_available() -> Result<(u32, u32, u32), Unavailable> {
    cairo_api()?;
    let g = gtk_api()?;
    // SAFETY: the version calls take nothing and need no initialisation.
    Ok(unsafe { ((g.gtk_get_major_version)(), (g.gtk_get_minor_version)(), (g.gtk_get_micro_version)()) })
}

/// A C string of `s` (a NUL inside it is dropped).
fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).expect("no NUL left")
}

// ---- cairo ------------------------------------------------------------------------------------

/// An RGB colour, each channel 0..1.
pub type Rgb = (f64, f64, f64);

/// A colour as a page writes it, `0xRRGGBB`.
pub fn rgb24(v: u32) -> Rgb {
    (f64::from((v >> 16) & 0xff) / 255.0, f64::from((v >> 8) & 0xff) / 255.0, f64::from(v & 0xff) / 255.0)
}

/// A cairo context to draw on: one an [`Image`] made, or the one GTK hands the window's picture.
pub struct Context<'a> {
    api: &'static CairoApi,
    cr: Ptr,
    _on: PhantomData<&'a ()>,
}

impl Context<'_> {
    // SAFETY (every method): `cr` is a live cairo context for the life of `self`; cairo checks
    // its own arguments and records an error in the context rather than failing.
    pub fn rgb(&self, c: Rgb) {
        unsafe { (self.api.cairo_set_source_rgb)(self.cr, c.0, c.1, c.2) }
    }
    pub fn rgba(&self, c: Rgb, a: f64) {
        unsafe { (self.api.cairo_set_source_rgba)(self.cr, c.0, c.1, c.2, a) }
    }
    pub fn line_width(&self, w: f64) {
        unsafe { (self.api.cairo_set_line_width)(self.cr, w) }
    }
    pub fn line_join_round(&self) {
        unsafe { (self.api.cairo_set_line_join)(self.cr, CAIRO_LINE_JOIN_ROUND) }
    }
    pub fn save(&self) {
        unsafe { (self.api.cairo_save)(self.cr) }
    }
    pub fn restore(&self) {
        unsafe { (self.api.cairo_restore)(self.cr) }
    }
    pub fn translate(&self, x: f64, y: f64) {
        unsafe { (self.api.cairo_translate)(self.cr, x, y) }
    }
    pub fn scale(&self, x: f64, y: f64) {
        unsafe { (self.api.cairo_scale)(self.cr, x, y) }
    }
    pub fn new_path(&self) {
        unsafe { (self.api.cairo_new_path)(self.cr) }
    }
    pub fn new_sub_path(&self) {
        unsafe { (self.api.cairo_new_sub_path)(self.cr) }
    }
    pub fn move_to(&self, x: f64, y: f64) {
        unsafe { (self.api.cairo_move_to)(self.cr, x, y) }
    }
    pub fn line_to(&self, x: f64, y: f64) {
        unsafe { (self.api.cairo_line_to)(self.cr, x, y) }
    }
    pub fn close_path(&self) {
        unsafe { (self.api.cairo_close_path)(self.cr) }
    }
    pub fn arc(&self, x: f64, y: f64, r: f64, a1: f64, a2: f64) {
        unsafe { (self.api.cairo_arc)(self.cr, x, y, r, a1, a2) }
    }
    pub fn rectangle(&self, x: f64, y: f64, w: f64, h: f64) {
        unsafe { (self.api.cairo_rectangle)(self.cr, x, y, w, h) }
    }
    pub fn paint(&self) {
        unsafe { (self.api.cairo_paint)(self.cr) }
    }
    pub fn fill(&self) {
        unsafe { (self.api.cairo_fill)(self.cr) }
    }
    pub fn fill_preserve(&self) {
        unsafe { (self.api.cairo_fill_preserve)(self.cr) }
    }
    /// Draw only inside the path from here (until the state is restored).
    pub fn clip(&self) {
        unsafe { (self.api.cairo_clip)(self.cr) }
    }
    pub fn stroke(&self) {
        unsafe { (self.api.cairo_stroke)(self.cr) }
    }
    pub fn stroke_preserve(&self) {
        unsafe { (self.api.cairo_stroke_preserve)(self.cr) }
    }

    /// `img` with its top left at (x, y), each of its pixels `scale` x `scale` and hard-edged:
    /// pixel art kept crisp at any scale.
    pub fn image(&self, img: &Image, x: f64, y: f64, scale: f64) {
        unsafe {
            (self.api.cairo_save)(self.cr);
            (self.api.cairo_translate)(self.cr, x, y);
            (self.api.cairo_scale)(self.cr, scale, scale);
            (self.api.cairo_set_source_surface)(self.cr, img.surface, 0.0, 0.0);
            (self.api.cairo_pattern_set_filter)((self.api.cairo_get_source)(self.cr), CAIRO_FILTER_NEAREST);
            (self.api.cairo_rectangle)(self.cr, 0.0, 0.0, img.width as f64, img.height as f64);
            (self.api.cairo_fill)(self.cr);
            (self.api.cairo_restore)(self.cr);
        }
    }

    /// The font text is shown in from here: `family`, upright, bold or not, `size` units.
    pub fn font(&self, family: &str, bold: bool, size: f64) {
        // the bundled console font is drawn with its own face, where there is one: the host's font
        // system does not know it
        if family == CONSOLE_FONT {
            if let Some(face) = console_face() {
                // SAFETY: a live context, and a face made once and never destroyed
                unsafe {
                    (self.api.cairo_set_font_face)(self.cr, face);
                    (self.api.cairo_set_font_size)(self.cr, size);
                }
                return;
            }
        }
        let f = cstr(family);
        let weight = if bold { CAIRO_FONT_WEIGHT_BOLD } else { CAIRO_FONT_WEIGHT_NORMAL };
        unsafe {
            (self.api.cairo_select_font_face)(self.cr, f.as_ptr(), CAIRO_FONT_SLANT_NORMAL, weight);
            (self.api.cairo_set_font_size)(self.cr, size);
        }
    }

    /// Take glyphs as the font draws them, not fitted to the pixel grid, until the matching
    /// [`Context::restore`]: fitting moves each glyph's outline on its own, so of letters set
    /// one at a time some stand a pixel higher than their neighbours.
    pub fn unhinted(&self) {
        // SAFETY: the options are made, set on a live context (which copies them) and freed.
        unsafe {
            let o = (self.api.cairo_font_options_create)();
            (self.api.cairo_font_options_set_hint_style)(o, CAIRO_HINT_STYLE_NONE);
            (self.api.cairo_font_options_set_hint_metrics)(o, CAIRO_HINT_METRICS_OFF);
            (self.api.cairo_set_font_options)(self.cr, o);
            (self.api.cairo_font_options_destroy)(o);
        }
    }

    /// How far `s` advances the current point in the current font.
    pub fn text_advance(&self, s: &str) -> f64 {
        let t = cstr(s);
        let mut e = TextExtents::default();
        unsafe { (self.api.cairo_text_extents)(self.cr, t.as_ptr(), &mut e) };
        e.x_advance
    }

    /// `s` at the current point, in the current font and source.
    pub fn show_text(&self, s: &str) {
        let t = cstr(s);
        unsafe { (self.api.cairo_show_text)(self.cr, t.as_ptr()) }
    }

    /// Add `s`'s glyph outlines to the current path (at the current point, in the current font),
    /// to fill and/or stroke -- a thin stroke thickens a single-weight font.
    pub fn text_path(&self, s: &str) {
        let t = cstr(s);
        unsafe { (self.api.cairo_text_path)(self.cr, t.as_ptr()) }
    }
}

/// A picture in memory: 32-bit ARGB, premultiplied, in the host's byte order.
pub struct Image {
    api: &'static CairoApi,
    surface: Ptr,
    width: usize,
    height: usize,
}

impl Image {
    /// A clear picture `width` x `height`.
    pub fn new(width: usize, height: usize) -> Result<Image, Unavailable> {
        let api = cairo_api()?;
        let (w, h) = (c_int::try_from(width).unwrap_or(0), c_int::try_from(height).unwrap_or(0));
        // SAFETY: cairo makes the surface or an error surface it reports through the status.
        let surface = unsafe { (api.cairo_image_surface_create)(CAIRO_FORMAT_ARGB32, w, h) };
        // SAFETY: a surface cairo made.
        if unsafe { (api.cairo_surface_status)(surface) } != 0 {
            unsafe { (api.cairo_surface_destroy)(surface) };
            return Err(Unavailable::Library(format!("cairo could not make a {width}x{height} picture")));
        }
        Ok(Image { api, surface, width, height })
    }

    /// A picture of `pixels`, row by row, `0xAARRGGBB`: a straight (non-premultiplied) colour and
    /// an alpha (0 clear, 255 opaque, or anything between for an anti-aliased edge).
    pub fn from_pixels(width: usize, height: usize, pixels: &[u32]) -> Result<Image, Unavailable> {
        assert_eq!(pixels.len(), width * height, "a pixel for every place");
        let img = Image::new(width, height)?;
        // SAFETY: the surface's data is `stride` bytes a row for `height` rows of `width` 32-bit
        // pixels; cairo is told it changed before it is drawn from.
        unsafe {
            (img.api.cairo_surface_flush)(img.surface);
            let data = (img.api.cairo_image_surface_get_data)(img.surface);
            let stride = (img.api.cairo_image_surface_get_stride)(img.surface) as usize;
            if !data.is_null() {
                for (y, row) in pixels.chunks_exact(width.max(1)).enumerate().take(height) {
                    let out = std::slice::from_raw_parts_mut(data.add(y * stride), width * 4);
                    for (o, p) in out.chunks_exact_mut(4).zip(row) {
                        // cairo's ARGB32 is premultiplied: a clear pixel is all zero, an opaque one
                        // is unchanged, and a partly-transparent edge has its colour scaled by alpha
                        let a = p >> 24;
                        let out_px = if a == 0 {
                            0
                        } else if a == 255 {
                            *p
                        } else {
                            let m = |c: u32| ((c & 0xff) * a / 255) & 0xff;
                            (a << 24) | (m(p >> 16) << 16) | (m(p >> 8) << 8) | m(*p)
                        };
                        o.copy_from_slice(&out_px.to_ne_bytes());
                    }
                }
            }
            (img.api.cairo_surface_mark_dirty)(img.surface);
        }
        Ok(img)
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Draw on the picture.
    pub fn draw(&mut self, f: impl FnOnce(&Context)) {
        // SAFETY: a live surface; the context is destroyed before this returns.
        let cr = unsafe { (self.api.cairo_create)(self.surface) };
        let cx = Context { api: self.api, cr, _on: PhantomData };
        f(&cx);
        unsafe {
            (self.api.cairo_destroy)(cr);
            (self.api.cairo_surface_flush)(self.surface);
        }
    }

    /// Every pixel, row by row: `0xAARRGGBB`, premultiplied.
    pub fn pixels(&self) -> Vec<u32> {
        // SAFETY: the surface is flushed after every draw; its data is `stride` bytes a row for
        // `height` rows, each row `width` 32-bit pixels, and lives as long as the surface.
        unsafe {
            let data = (self.api.cairo_image_surface_get_data)(self.surface);
            let stride = (self.api.cairo_image_surface_get_stride)(self.surface) as usize;
            if data.is_null() {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(self.width * self.height);
            for y in 0..self.height {
                let row = std::slice::from_raw_parts(data.add(y * stride), self.width * 4);
                out.extend(row.chunks_exact(4).map(|p| u32::from_ne_bytes([p[0], p[1], p[2], p[3]])));
            }
            out
        }
    }

    /// The picture as a PNG file.
    pub fn write_png(&self, path: &Path) -> Result<(), String> {
        let p = cstr(&path.display().to_string());
        // SAFETY: a live, flushed surface and a NUL-terminated path.
        let status = unsafe { (self.api.cairo_surface_write_to_png)(self.surface, p.as_ptr()) };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("cairo could not write {} (status {status})", path.display()))
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: the surface this image made, destroyed once.
        unsafe { (self.api.cairo_surface_destroy)(self.surface) }
    }
}

// ---- the window ------------------------------------------------------------------------------

/// One control under the picture: a label, or a button whose clicks reach [`Face::clicked`].
#[derive(Clone, Debug)]
pub struct Control {
    pub id: usize,
    pub text: &'static str,
    pub button: bool,
    /// Which row of controls it is in, from the top.
    pub row: usize,
}

/// A file dialog a button asks for; what is chosen reaches [`Face::chosen`].
#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    /// Choose an existing file: the filter's name and its patterns, the folder it opens in.
    Open { title: String, filter: (String, Vec<String>), folder: Option<PathBuf> },
    /// Name a new file: the name offered, the folder it opens in.
    Save { title: String, name: String, folder: Option<PathBuf> },
    /// Choose an existing folder: the folder it opens in.
    Folder { title: String, folder: Option<PathBuf> },
}

/// A menu of the window's menu bar: its title and what it holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Menu {
    pub title: String,
    pub entries: Vec<Entry>,
}

/// A line of a menu.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    /// Something to choose: choosing it is [`Face::clicked`] with `id`, as a button's click is.
    /// One not `enabled` is shown greyed (a line that only says something is one).
    Item { id: usize, text: String, enabled: bool },
    /// A menu within the menu.
    Sub(String, Vec<Entry>),
    /// A rule between what is above and what is below.
    Rule,
}

impl Entry {
    pub fn item(id: usize, text: impl Into<String>) -> Entry {
        Entry::Item { id, text: text.into(), enabled: true }
    }

    /// A line that says something and cannot be chosen.
    pub fn says(text: impl Into<String>) -> Entry {
        Entry::Item { id: usize::MAX, text: text.into(), enabled: false }
    }
}

/// The window: its application id, title, the picture's size, its style sheet, the controls.
#[derive(Clone, Debug)]
pub struct Spec {
    pub app_id: &'static str,
    pub title: String,
    /// The size the window opens at.
    pub width: i32,
    pub height: i32,
    /// The smallest the picture may be resized to (the face scales to fit).  Equal to the size
    /// it opens at for a window that does not scale: that window cannot be resized, and follows
    /// its picture's size ([`Ui::set_min`]).
    pub min_width: i32,
    pub min_height: i32,
    pub css: &'static str,
    pub controls: Vec<Control>,
    /// Milliseconds between ticks.
    pub tick_ms: u32,
    /// The application's icon, a PNG file's bytes, for a host where the application sets its own
    /// ([`solstice_host::display::set_application_icon`]).
    pub icon: Option<Vec<u8>>,
}

/// What the window shows and how it answers.
pub trait Face {
    /// Draw the picture, `width` x `height`.
    fn draw(&mut self, cx: &Context, width: i32, height: i32);
    /// Every tick: change what needs changing through `ui`.
    fn tick(&mut self, ui: &mut Ui);
    /// A button was clicked: a dialog to open, if it wants one.
    fn clicked(&mut self, id: usize) -> Option<Dialog>;
    /// The dialog `id`'s button asked for ended: the file chosen, or `None` (cancelled).
    fn chosen(&mut self, id: usize, path: Option<PathBuf>);
    /// A mouse button went down on the picture at (x, y): `back` when it was the secondary
    /// button or Shift was held.
    fn pressed(&mut self, _x: f64, _y: f64, _back: bool) {}
    /// The mouse button that went down on the picture came up.
    fn released(&mut self) {}
    /// A key went down: its GDK keyval and modifier state.  True if the face took it (it is not
    /// handled further -- in particular Escape does not then close the window).
    fn key(&mut self, _keyval: u32, _state: u32) -> bool {
        false
    }
    /// Whether the picture has something to click at (x, y): the window shows the link (hand)
    /// cursor there.  Default: nothing is clickable on the picture.
    fn clickable(&self, _x: f64, _y: f64) -> bool {
        false
    }
    /// A key came up, for a face that tracks one held down (the console's Hex).
    fn key_up(&mut self, _keyval: u32) {}
    /// Whether the keys this face does not take ([`Face::key`] false) go through the window's input
    /// method, for text ([`Face::text`]).  Default: no -- a face with no use for text leaves
    /// them to the window.
    fn takes_text(&self) -> bool {
        false
    }
    /// Text the input method made of keys: a character typed, composed from a dead key, or made
    /// with Option or AltGr.  True if the face took it.
    fn text(&mut self, _text: &str) -> bool {
        false
    }
    /// A key the face did not take and the input method let by (or there is none): the face's
    /// last look at it.  True if the face took it.
    fn key_unfiltered(&mut self, _keyval: u32, _state: u32) -> bool {
        false
    }
}

/// The window, as a tick may change it.
pub struct Ui<'a> {
    api: &'static GtkApi,
    window: Ptr,
    area: Ptr,
    controls: &'a [(usize, Ptr)],
    /// The row each control is in, control for control.
    rows: &'a [Ptr],
    menu: &'a mut MenuState,
    close: bool,
}

/// The menu bar: its widget and the group its items' actions are in, the action made for each
/// item id (with the click it carries, which stays where it is), and the menus last shown.
struct MenuState {
    shell: *mut Shell,
    /// The application, whose menu bar the desktop shows where menus are the desktop's.
    app: Ptr,
    bar: Ptr,
    /// The window, as the map its items' actions are in (`win.`).
    group: Ptr,
    actions: Vec<(usize, Ptr, Box<Click>)>,
    shown: Vec<Menu>,
}

impl Ui<'_> {
    // SAFETY (every method): the window and its widgets live while the application runs, and a
    // tick only runs then.
    pub fn set_title(&mut self, title: &str) {
        let t = cstr(title);
        unsafe { (self.api.gtk_window_set_title)(self.window, t.as_ptr()) }
    }

    /// Make the window `dh` pixels taller (shorter, when negative), its width as it is: so a bar
    /// added under the picture adds to the window, and the picture keeps its size.  A window
    /// that is maximized or fullscreen keeps its size, and the face fits into it as it can.  True
    /// if the window's size was changed.
    pub fn grow(&mut self, dh: i32) -> bool {
        unsafe {
            if (self.api.gtk_window_is_maximized)(self.window) != 0 || (self.api.gtk_window_is_fullscreen)(self.window) != 0 {
                return false;
            }
            let (mut w, mut h) = (0, 0);
            (self.api.gtk_window_get_default_size)(self.window, &mut w, &mut h);
            if w > 0 && h > 0 {
                (self.api.gtk_window_set_default_size)(self.window, w, (h + dh).max(1));
                return true;
            }
            false
        }
    }

    /// The drawing area's requested size.  A window that scales may be resized down to it; one
    /// that does not ([`Spec`]) is this size, and follows it.  Setting the window's own size
    /// after it is shown would pin its minimum, so the size it opens at is left to [`Spec`].
    pub fn set_min(&mut self, width: i32, height: i32) {
        unsafe {
            (self.api.gtk_drawing_area_set_content_width)(self.area, width);
            (self.api.gtk_drawing_area_set_content_height)(self.area, height);
        }
    }

    /// The menu bar's menus: none hides the bar.  Nothing is done while they are as last set, so
    /// a tick may set them every time.
    pub fn set_menus(&mut self, menus: Vec<Menu>) {
        if self.menu.bar.is_null() || menus == self.menu.shown {
            return;
        }
        let api = self.api;
        // SAFETY: the bar and the group live with the window; each model is released once the
        // menu that holds it does, the bar holding the outermost.
        unsafe {
            let model = (api.g_menu_new)();
            for m in &menus {
                let sub = self.build(&m.entries);
                let title = cstr(&m.title);
                (api.g_menu_append_submenu)(model, title.as_ptr(), sub);
                (api.g_object_unref)(sub);
            }
            if solstice_host::display::desktop_menu_bar() {
                // the desktop's menu bar shows the application's; the bar in the window stays hidden
                (api.gtk_application_set_menubar)(self.menu.app, model);
            } else {
                (api.gtk_popover_menu_bar_set_menu_model)(self.menu.bar, model);
                (api.gtk_widget_set_visible)(self.menu.bar, c_int::from(!menus.is_empty()));
            }
            (api.g_object_unref)(model);
        }
        self.menu.shown = menus;
    }

    /// A menu model of `entries`, a section between each rule; each item's action made if it is
    /// new, and enabled as the item says.
    unsafe fn build(&mut self, entries: &[Entry]) -> Ptr {
        let api = self.api;
        unsafe {
            let menu = (api.g_menu_new)();
            let mut section = (api.g_menu_new)();
            for e in entries {
                match e {
                    Entry::Rule => {
                        (api.g_menu_append_section)(menu, std::ptr::null(), section);
                        (api.g_object_unref)(section);
                        section = (api.g_menu_new)();
                    }
                    Entry::Sub(title, inner) => {
                        let sub = self.build(inner);
                        let t = cstr(title);
                        (api.g_menu_append_submenu)(section, t.as_ptr(), sub);
                        (api.g_object_unref)(sub);
                    }
                    Entry::Item { id, text, enabled } => {
                        let action = match self.menu.actions.iter().find(|(i, _, _)| i == id) {
                            Some((_, a, _)) => *a,
                            None => {
                                let name = cstr(&format!("i{id}"));
                                let a = (api.g_simple_action_new)(name.as_ptr(), std::ptr::null_mut());
                                let click = Box::new(Click { shell: self.menu.shell, id: *id });
                                let activate = cstr("activate");
                                let at = &*click as *const Click as Ptr;
                                (api.g_signal_connect_data)(a, activate.as_ptr(), fnptr(on_menu as *const ()), at, std::ptr::null_mut(), 0);
                                (api.g_action_map_add_action)(self.menu.group, a);
                                self.menu.actions.push((*id, a, click));
                                a
                            }
                        };
                        (api.g_simple_action_set_enabled)(action, c_int::from(*enabled));
                        let (t, name) = (cstr(text), cstr(&format!("win.i{id}")));
                        (api.g_menu_append)(section, t.as_ptr(), name.as_ptr());
                    }
                }
            }
            (api.g_menu_append_section)(menu, std::ptr::null(), section);
            (api.g_object_unref)(section);
            menu
        }
    }

    /// Show or hide the control `id`.  A row with none of its controls shown is hidden too, so it
    /// takes no room under the picture.
    pub fn set_visible(&mut self, id: usize, on: bool) {
        for (at, (_, w)) in self.controls.iter().enumerate().filter(|(_, (i, _))| *i == id) {
            let row = self.rows[at];
            // SAFETY: the widgets live with the window.
            unsafe {
                (self.api.gtk_widget_set_visible)(*w, c_int::from(on));
                let any = self.controls.iter().zip(self.rows).any(|((_, c), r)| *r == row && (self.api.gtk_widget_get_visible)(*c) != 0);
                (self.api.gtk_widget_set_visible)(row, c_int::from(any));
            }
        }
    }

    pub fn set_sensitive(&mut self, id: usize, on: bool) {
        for (_, w) in self.controls.iter().filter(|(i, _)| *i == id) {
            unsafe { (self.api.gtk_widget_set_sensitive)(*w, c_int::from(on)) }
        }
    }

    /// Draw the picture again.
    pub fn redraw(&mut self) {
        unsafe { (self.api.gtk_widget_queue_draw)(self.area) }
    }

    /// The display's bell.
    pub fn beep(&mut self) {
        unsafe { (self.api.gdk_display_beep)((self.api.gdk_display_get_default)()) }
    }

    /// Close the window (the program ends with it).
    pub fn close(&mut self) {
        self.close = true;
    }
}

struct Shell {
    api: &'static GtkApi,
    cairo: &'static CairoApi,
    spec: Spec,
    face: Box<dyn Face>,
    window: Ptr,
    area: Ptr,
    controls: Vec<(usize, Ptr)>,
    /// The row each control is in, control for control.
    control_rows: Vec<Ptr>,
    menu: MenuState,
    /// One per button, made before any is connected: each click is handed its own.
    clicks: Vec<Click>,
    source: Cell<c_uint>,
    /// Whether the picture currently shows the link (hand) cursor, so a motion only changes it
    /// when the pointer crosses between a clickable thing and the rest.
    cursor_pointer: Cell<bool>,
    /// The window's input method: the keys a face asks text of ([`Face::takes_text`]) and does
    /// not take as keys go through it, so a dead key composes and a character the layout makes
    /// with Option (macOS) or AltGr is the character.  What it commits goes to [`Face::text`].
    im: Ptr,
}

/// What a button's click carries back.
struct Click {
    shell: *mut Shell,
    id: usize,
}

/// What a dialog's end carries back.
struct Pending {
    shell: *mut Shell,
    id: usize,
    kind: Kind,
}

/// Which dialog is out, so its end is read with the matching function.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Open,
    Save,
    Folder,
}

/// A callback runs Rust; a panic must not unwind into C.
fn guarded(f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        std::process::abort();
    }
}

fn fnptr(f: *const ()) -> Ptr {
    f as Ptr
}

/// Open the window and run it until it closes: the exit status of the application.  No display
/// reachable, as the host tells it, is [`Unavailable::Display`], before GTK is loaded; so is a
/// display GTK cannot open.
pub fn run(spec: Spec, face: Box<dyn Face>) -> Result<i32, Unavailable> {
    solstice_host::display::reachable().map_err(|_| Unavailable::Display)?;
    let cairo = cairo_api()?;
    let api = gtk_api()?;
    // SAFETY: GTK initialises once, on this thread, which runs the window from here on.
    if unsafe { (api.gtk_init_check)() } == 0 {
        return Err(Unavailable::Display);
    }
    let id = cstr(spec.app_id);
    let shell = Box::into_raw(Box::new(Shell {
        api,
        cairo,
        spec,
        face,
        window: std::ptr::null_mut(),
        area: std::ptr::null_mut(),
        controls: Vec::new(),
        control_rows: Vec::new(),
        menu: MenuState { shell: std::ptr::null_mut(), app: std::ptr::null_mut(), bar: std::ptr::null_mut(), group: std::ptr::null_mut(), actions: Vec::new(), shown: Vec::new() },
        clicks: Vec::new(),
        source: Cell::new(0),
        cursor_pointer: Cell::new(false),
        im: std::ptr::null_mut(),
    }));
    // SAFETY: the shell lives until the application has run and its tick is removed; every
    // callback is handed it and runs on this thread, one at a time.
    unsafe {
        let app = (api.gtk_application_new)(id.as_ptr(), G_APPLICATION_NON_UNIQUE);
        let activate = cstr("activate");
        (api.g_signal_connect_data)(app, activate.as_ptr(), fnptr(on_activate as *const ()), shell as Ptr, std::ptr::null_mut(), 0);
        let status = (api.g_application_run)(app, 0, std::ptr::null_mut());
        let source = (*shell).source.get();
        if source != 0 {
            (api.g_source_remove)(source);
        }
        (api.g_object_unref)(app);
        drop(Box::from_raw(shell));
        Ok(status)
    }
}

unsafe extern "C" fn on_activate(_app: Ptr, data: Ptr) {
    guarded(|| {
        let shell = data as *mut Shell;
        // SAFETY: the shell `run` made; this is the only callback running.
        let s = unsafe { &mut *shell };
        let api = s.api;
        unsafe {
            let css = cstr(s.spec.css);
            let provider = (api.gtk_css_provider_new)();
            (api.gtk_css_provider_load_from_data)(provider, css.as_ptr(), -1);
            (api.gtk_style_context_add_provider_for_display)((api.gdk_display_get_default)(), provider, GTK_STYLE_PROVIDER_PRIORITY_APPLICATION);
            (api.g_object_unref)(provider);

            let win = (api.gtk_application_window_new)(_app);
            if let Some(png) = &s.spec.icon {
                if let Err(why) = solstice_host::display::set_application_icon(png) {
                    eprintln!("solstice: the window's icon was not set ({why})");
                }
            }
            let title = cstr(&s.spec.title);
            (api.gtk_window_set_title)(win, title.as_ptr());
            let solstice = cstr("solstice");
            (api.gtk_widget_add_css_class)(win, solstice.as_ptr());
            // a face that scales its picture may be resized; one that does not keeps the size
            // of its picture, as its drawing area asks for it
            let scales = s.spec.min_width < s.spec.width || s.spec.min_height < s.spec.height;
            (api.gtk_window_set_resizable)(win, c_int::from(scales));

            let area = (api.gtk_drawing_area_new)();
            // the drawing area requests only the picture's minimum, so the window may be resized
            // down to it (the face scales to fit); the default size (set once, before the window
            // is shown, so it does not pin the minimum) opens it at the natural size, and the area
            // takes whatever room the window gives it
            (api.gtk_drawing_area_set_content_width)(area, s.spec.min_width);
            (api.gtk_drawing_area_set_content_height)(area, s.spec.min_height);
            (api.gtk_window_set_default_size)(win, s.spec.width, s.spec.height);
            (api.gtk_widget_set_hexpand)(area, 1);
            (api.gtk_widget_set_vexpand)(area, 1);
            // the picture takes the keyboard: without a focusable widget to hold it, the drive
            // buttons below would grab the window's default focus and swallow the console's keys
            // before the window's key controller ever saw them
            (api.gtk_widget_set_focusable)(area, 1);
            (api.gtk_drawing_area_set_draw_func)(area, fnptr(on_draw as *const ()), data, std::ptr::null_mut());
            // a click on the picture: any button
            let click = (api.gtk_gesture_click_new)();
            (api.gtk_gesture_single_set_button)(click, 0);
            let pressed = cstr("pressed");
            let released = cstr("released");
            (api.g_signal_connect_data)(click, pressed.as_ptr(), fnptr(on_pressed as *const ()), data, std::ptr::null_mut(), 0);
            (api.g_signal_connect_data)(click, released.as_ptr(), fnptr(on_released as *const ()), data, std::ptr::null_mut(), 0);
            (api.gtk_widget_add_controller)(area, click);

            // the pointer's motion: show the link (hand) cursor over anything clickable
            let motion = (api.gtk_event_controller_motion_new)();
            let motion_sig = cstr("motion");
            let leave = cstr("leave");
            (api.g_signal_connect_data)(motion, motion_sig.as_ptr(), fnptr(on_motion as *const ()), data, std::ptr::null_mut(), 0);
            (api.g_signal_connect_data)(motion, leave.as_ptr(), fnptr(on_leave as *const ()), data, std::ptr::null_mut(), 0);
            (api.gtk_widget_add_controller)(area, motion);

            let column = (api.gtk_box_new)(GTK_ORIENTATION_VERTICAL, 0);
            // the menu bar, above the picture: hidden until the face gives it menus
            // the items' actions are the window's own (`win.`): the bar in the window finds them
            // there, and so does a desktop's menu bar, which looks nowhere else
            let group = win;
            let empty = (api.g_menu_new)();
            let bar = (api.gtk_popover_menu_bar_new_from_model)(empty);
            (api.g_object_unref)(empty);
            (api.gtk_widget_set_visible)(bar, 0);
            (api.gtk_box_append)(column, bar);
            s.menu.shell = shell;
            s.menu.app = _app;
            s.menu.bar = bar;
            s.menu.group = group;
            (api.gtk_box_append)(column, area);
            // one box per row of controls, in the rows' order
            let controls = cstr("controls");
            let rows: Vec<Ptr> = (0..=s.spec.controls.iter().map(|c| c.row).max().unwrap_or(0))
                .map(|_| {
                    let row = (api.gtk_box_new)(GTK_ORIENTATION_HORIZONTAL, 8);
                    (api.gtk_widget_add_css_class)(row, controls.as_ptr());
                    row
                })
                .collect();
            let mut buttons = Vec::new();
            for c in s.spec.controls.clone() {
                let row = rows[c.row];
                let text = cstr(c.text);
                let w = if c.button { (api.gtk_button_new_with_label)(text.as_ptr()) } else { (api.gtk_label_new)(text.as_ptr()) };
                if c.button {
                    s.clicks.push(Click { shell, id: c.id });
                    buttons.push(w);
                }
                (api.gtk_box_append)(row, w);
                s.controls.push((c.id, w));
                s.control_rows.push(row);
            }
            // the clicks are all made: from here they stay where they are
            let clicked = cstr("clicked");
            for (w, click) in buttons.into_iter().zip(&s.clicks) {
                let at = click as *const Click as Ptr;
                (api.g_signal_connect_data)(w, clicked.as_ptr(), fnptr(on_clicked as *const ()), at, std::ptr::null_mut(), 0);
            }
            for row in rows {
                (api.gtk_box_append)(column, row);
            }
            (api.gtk_window_set_child)(win, column);

            let keys = (api.gtk_event_controller_key_new)();
            let pressed = cstr("key-pressed");
            (api.g_signal_connect_data)(keys, pressed.as_ptr(), fnptr(on_key as *const ()), data, std::ptr::null_mut(), 0);
            let released = cstr("key-released");
            (api.g_signal_connect_data)(keys, released.as_ptr(), fnptr(on_key_up as *const ()), data, std::ptr::null_mut(), 0);
            (api.gtk_widget_add_controller)(win, keys);
            // the input method is asked by `on_key`, for the keys the face does not take itself,
            // rather than set on the controller, which would hand it every key first; it is given
            // the window once the window has a surface (below), and let go when the window goes
            let im = (api.gtk_im_multicontext_new)();
            let commit = cstr("commit");
            (api.g_signal_connect_data)(im, commit.as_ptr(), fnptr(on_commit as *const ()), data, std::ptr::null_mut(), 0);
            s.im = im;
            let destroy = cstr("destroy");
            (api.g_signal_connect_data)(win, destroy.as_ptr(), fnptr(on_destroy as *const ()), data, std::ptr::null_mut(), 0);

            s.window = win;
            s.area = area;
        }
        tick(shell);
        // SAFETY: as above.
        unsafe {
            let s = &mut *shell;
            if s.window.is_null() {
                return;
            }
            s.source.set((api.g_timeout_add)(s.spec.tick_ms, fnptr(on_tick as *const ()), data));
            if s.spec.min_width < s.spec.width || s.spec.min_height < s.spec.height {
                let (w, h) = opening_size(s);
                (api.gtk_window_set_default_size)(s.window, w, h);
            }
            (api.gtk_window_present)(s.window);
            // the input method takes the window only now that it is realized: a platform's
            // context (macOS's among them) reads the window's native surface when it is given
            // the widget, and a window not yet realized has none.  From here it follows the
            // window's focus: in while the window is active, out (its composition dropped) when not.
            if !s.im.is_null() {
                (api.gtk_widget_realize)(s.window);
                (api.gtk_im_context_set_client_widget)(s.im, s.window);
                let active = cstr("notify::is-active");
                (api.g_signal_connect_data)(s.window, active.as_ptr(), fnptr(on_active as *const ()), data, std::ptr::null_mut(), 0);
                im_follow_focus(s);
            }
            // give the picture the keyboard once the window is up, so console keys land on it
            if !s.area.is_null() {
                (api.gtk_widget_grab_focus)(s.area);
            }
        }
    });
}

/// The size a window that scales opens at, the first tick done (the menu bar and the controls
/// are as the face wants them): the picture at the size [`Spec`] names, with room for what is
/// above and below it, and all of it brought within nine tenths of the first monitor, keeping
/// the picture's proportions, when the display is smaller than that.
///
/// # Safety
/// The window and its drawing area are live.
unsafe fn opening_size(s: &Shell) -> (i32, i32) {
    let api = s.api;
    let (mut w, mut h) = (s.spec.width, s.spec.height);
    unsafe {
        // what the window asks for beyond the picture: its title bar, the menu bar, the controls shown
        // (realized first: the title bar the window draws itself is made then)
        (api.gtk_widget_realize)(s.window);
        let (mut min, mut natural) = (0, 0);
        (api.gtk_widget_measure)(s.window, GTK_ORIENTATION_VERTICAL, -1, &mut min, &mut natural, std::ptr::null_mut(), std::ptr::null_mut());
        let around = (natural - (api.gtk_drawing_area_get_content_height)(s.area)).max(0);
        let display = (api.gdk_display_get_default)();
        let monitors = if display.is_null() { std::ptr::null_mut() } else { (api.gdk_display_get_monitors)(display) };
        let monitor = if monitors.is_null() { std::ptr::null_mut() } else { (api.g_list_model_get_item)(monitors, 0) };
        if !monitor.is_null() {
            let mut g = [0 as c_int; 4];
            (api.gdk_monitor_get_geometry)(monitor, &mut g);
            (api.g_object_unref)(monitor);
            let room = (f64::from(g[2]) * 0.9, f64::from(g[3]) * 0.9 - f64::from(around));
            let fit = (room.0 / f64::from(w)).min(room.1 / f64::from(h));
            if g[2] > 0 && g[3] > 0 && fit < 1.0 {
                w = ((f64::from(w) * fit) as i32).max(s.spec.min_width);
                h = ((f64::from(h) * fit) as i32).max(s.spec.min_height);
            }
        }
        (w, h + around)
    }
}

/// One tick of the face; true while the window stays.
fn tick(shell: *mut Shell) -> bool {
    // SAFETY: the shell `run` made; no other callback is running.
    let s = unsafe { &mut *shell };
    if s.window.is_null() {
        return false;
    }
    let mut ui = Ui { api: s.api, window: s.window, area: s.area, controls: &s.controls, rows: &s.control_rows, menu: &mut s.menu, close: false };
    s.face.tick(&mut ui);
    if ui.close {
        release_im(s);
        // SAFETY: the window is live; closing the application's only window ends it.
        unsafe { (s.api.gtk_window_close)(s.window) };
        s.window = std::ptr::null_mut();
        return false;
    }
    true
}

unsafe extern "C" fn on_tick(data: Ptr) -> c_int {
    let mut more = false;
    guarded(|| {
        more = tick(data as *mut Shell);
        if !more {
            // SAFETY: the shell `run` made; the source ends as this returns.
            unsafe { (*(data as *mut Shell)).source.set(0) };
        }
    });
    c_int::from(more)
}

unsafe extern "C" fn on_draw(_area: Ptr, cr: Ptr, width: c_int, height: c_int, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made, and the context GTK hands this draw.
        let s = unsafe { &mut *(data as *mut Shell) };
        let cx = Context { api: s.cairo, cr, _on: PhantomData };
        s.face.draw(&cx, width, height);
    });
}

unsafe extern "C" fn on_key(ctl: Ptr, keyval: c_uint, _code: c_uint, state: c_uint, data: Ptr) -> c_int {
    let mut taken = false;
    guarded(|| {
        // SAFETY: the shell `run` made; this is the only callback running.  The borrow ends
        // before the input method is asked: its commit is a callback of its own, made at once.
        let (api, im) = {
            let s = unsafe { &mut *(data as *mut Shell) };
            // the face takes the key first (the console's keyboard); if it does, redraw at once
            taken = s.face.key(keyval, state);
            if taken {
                redraw(s);
                return;
            }
            // otherwise Escape closes the window, as it does throughout
            if keyval == GDK_KEY_ESCAPE && !s.window.is_null() {
                release_im(s);
                unsafe { (s.api.gtk_window_close)(s.window) };
                s.window = std::ptr::null_mut();
                taken = true;
                return;
            }
            if !s.face.takes_text() {
                return;
            }
            (s.api, s.im)
        };
        // then the input method, for a face that takes text: a dead key, a character it makes
        let event = if im.is_null() { std::ptr::null_mut() } else { unsafe { (api.gtk_event_controller_get_current_event)(ctl) } };
        if !event.is_null() && unsafe { (api.gtk_im_context_filter_keypress)(im, event) } != 0 {
            taken = true;
            return;
        }
        // and with no input method, or one that let the key by, the face has it as typed
        let s = unsafe { &mut *(data as *mut Shell) };
        taken = s.face.key_unfiltered(keyval, state);
        if taken {
            redraw(s);
        }
    });
    c_int::from(taken)
}

/// The picture drawn again at once, as a key has changed it.
fn redraw(s: &Shell) {
    if !s.area.is_null() {
        // SAFETY: the drawing area lives while the window does.
        unsafe { (s.api.gtk_widget_queue_draw)(s.area) };
    }
}

unsafe extern "C" fn on_commit(_im: Ptr, text: *const c_char, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made; the input method commits from within `on_key`'s ask, which
        // holds no borrow of it then, or on its own (a composition ended by the platform).
        let s = unsafe { &mut *(data as *mut Shell) };
        if text.is_null() {
            return;
        }
        // SAFETY: GTK hands a NUL-terminated UTF-8 string, live for the call.
        let text = unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy();
        if s.face.text(&text) {
            redraw(s);
        }
    });
}

unsafe extern "C" fn on_key_up(ctl: Ptr, keyval: c_uint, _code: c_uint, _state: c_uint, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made.  The borrow ends before the input method is asked, as
        // in `on_key`: a release may end a composition, and its commit is a callback of its own.
        let (api, im) = {
            let s = unsafe { &mut *(data as *mut Shell) };
            s.face.key_up(keyval);
            if !s.face.takes_text() || s.im.is_null() {
                return;
            }
            (s.api, s.im)
        };
        // the input method sees the releases as well as the presses: one may act on a release
        unsafe {
            let event = (api.gtk_event_controller_get_current_event)(ctl);
            if !event.is_null() {
                (api.gtk_im_context_filter_keypress)(im, event);
            }
        }
    });
}

/// The input method told whether the window has the keyboard: focus in while the window is
/// active; focus out and reset when it is not, so a dead key pressed before the window lost the
/// keyboard does not compose with the first key typed when it is back.
fn im_follow_focus(s: &Shell) {
    if s.im.is_null() || s.window.is_null() {
        return;
    }
    // SAFETY: the window and the input method are live (the method is let go before the window goes).
    unsafe {
        if (s.api.gtk_window_is_active)(s.window) != 0 {
            (s.api.gtk_im_context_focus_in)(s.im);
        } else {
            (s.api.gtk_im_context_focus_out)(s.im);
            (s.api.gtk_im_context_reset)(s.im);
        }
    }
}

/// The input method lets go of the window, while it is still a widget, and is released; once.
/// Called before the face closes the window, and by `on_destroy` for a window closed otherwise
/// (its title bar, the application ending).
fn release_im(s: &mut Shell) {
    let im = std::mem::replace(&mut s.im, std::ptr::null_mut());
    if im.is_null() {
        return;
    }
    // SAFETY: the method this window made, released once; the window is still alive.
    unsafe {
        (s.api.gtk_im_context_set_client_widget)(im, std::ptr::null_mut());
        (s.api.g_object_unref)(im);
    }
}

unsafe extern "C" fn on_active(_win: Ptr, _pspec: Ptr, data: Ptr) {
    guarded(|| {
        let shell = data as *mut Shell;
        // SAFETY: the shell `run` made.  Read through the pointer first: a window the face closes
        // may notify as it goes, from within a callback that holds the shell, and by then its
        // input method has been let go, so nothing more is done.
        if unsafe { (*shell).im }.is_null() {
            return;
        }
        im_follow_focus(unsafe { &*shell });
    });
}

/// The window is going: its input method is let go, if the face closing it has not done so.
unsafe extern "C" fn on_destroy(_win: Ptr, data: Ptr) {
    guarded(|| {
        let shell = data as *mut Shell;
        // SAFETY: as in `on_active`: a window the face closes has let go of its method already.
        if unsafe { (*shell).im }.is_null() {
            return;
        }
        release_im(unsafe { &mut *shell });
    });
}

unsafe extern "C" fn on_pressed(gesture: Ptr, _n: c_int, x: c_double, y: c_double, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made, and the gesture GTK hands this press.
        let s = unsafe { &mut *(data as *mut Shell) };
        let (button, state) =
            unsafe { ((s.api.gtk_gesture_single_get_current_button)(gesture), (s.api.gtk_event_controller_get_current_event_state)(gesture)) };
        s.face.pressed(x, y, button == GDK_BUTTON_SECONDARY || state & GDK_SHIFT_MASK != 0);
    });
}

unsafe extern "C" fn on_released(_gesture: Ptr, _n: c_int, _x: c_double, _y: c_double, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made.
        let s = unsafe { &mut *(data as *mut Shell) };
        s.face.released();
    });
}

/// The pointer moved over the picture at (x, y): show the link (hand) cursor where something is
/// clickable, the ordinary one elsewhere.  The cursor is set only when it crosses the boundary.
unsafe extern "C" fn on_motion(_ctl: Ptr, x: c_double, y: c_double, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made; this is the only callback running.
        let s = unsafe { &mut *(data as *mut Shell) };
        let want = s.face.clickable(x, y);
        if want != s.cursor_pointer.get() && !s.area.is_null() {
            s.cursor_pointer.set(want);
            if want {
                let name = cstr("pointer");
                unsafe { (s.api.gtk_widget_set_cursor_from_name)(s.area, name.as_ptr()) };
            } else {
                unsafe { (s.api.gtk_widget_set_cursor_from_name)(s.area, std::ptr::null()) };
            }
        }
    });
}

/// The pointer left the picture: back to the ordinary cursor.
unsafe extern "C" fn on_leave(_ctl: Ptr, data: Ptr) {
    guarded(|| {
        // SAFETY: the shell `run` made.
        let s = unsafe { &mut *(data as *mut Shell) };
        if s.cursor_pointer.get() && !s.area.is_null() {
            s.cursor_pointer.set(false);
            unsafe { (s.api.gtk_widget_set_cursor_from_name)(s.area, std::ptr::null()) };
        }
    });
}

/// A menu's item was chosen: as a button's click.
unsafe extern "C" fn on_menu(_action: Ptr, _parameter: Ptr, data: Ptr) {
    unsafe { on_clicked(std::ptr::null_mut(), data) }
}

unsafe extern "C" fn on_clicked(_button: Ptr, data: Ptr) {
    guarded(|| {
        // SAFETY: a click the shell keeps, naming the shell `run` made.
        let (shell, id) = unsafe {
            let c = &*(data as *const Click);
            (c.shell, c.id)
        };
        let s = unsafe { &mut *shell };
        let Some(dialog) = s.face.clicked(id) else { return };
        if s.window.is_null() {
            return;
        }
        open_dialog(s, shell, id, &dialog);
    });
}

fn open_dialog(s: &mut Shell, shell: *mut Shell, id: usize, dialog: &Dialog) {
    let api = s.api;
    // SAFETY: the window is live; the dialog is released when it ends (`on_dialog_done`), and
    // the filter and the store once the dialog holds them.
    unsafe {
        let d = (api.gtk_file_dialog_new)();
        (api.gtk_file_dialog_set_modal)(d, 1);
        let folder_of = |folder: &Option<PathBuf>| {
            if let Some(f) = folder {
                let p = cstr(&f.display().to_string());
                let file = (api.g_file_new_for_path)(p.as_ptr());
                (api.gtk_file_dialog_set_initial_folder)(d, file);
                (api.g_object_unref)(file);
            }
        };
        let kind = match dialog {
            Dialog::Open { title, filter, folder } => {
                let t = cstr(title);
                (api.gtk_file_dialog_set_title)(d, t.as_ptr());
                let flt = (api.gtk_file_filter_new)();
                let name = cstr(&filter.0);
                (api.gtk_file_filter_set_name)(flt, name.as_ptr());
                for pattern in &filter.1 {
                    let p = cstr(pattern);
                    (api.gtk_file_filter_add_pattern)(flt, p.as_ptr());
                }
                let store = (api.g_list_store_new)((api.gtk_file_filter_get_type)());
                (api.g_list_store_append)(store, flt);
                (api.gtk_file_dialog_set_filters)(d, store);
                (api.gtk_file_dialog_set_default_filter)(d, flt);
                (api.g_object_unref)(store);
                (api.g_object_unref)(flt);
                folder_of(folder);
                Kind::Open
            }
            Dialog::Save { title, name, folder } => {
                let t = cstr(title);
                (api.gtk_file_dialog_set_title)(d, t.as_ptr());
                let n = cstr(name);
                (api.gtk_file_dialog_set_initial_name)(d, n.as_ptr());
                folder_of(folder);
                Kind::Save
            }
            Dialog::Folder { title, folder } => {
                let t = cstr(title);
                (api.gtk_file_dialog_set_title)(d, t.as_ptr());
                folder_of(folder);
                Kind::Folder
            }
        };
        let pending = Box::into_raw(Box::new(Pending { shell, id, kind })) as Ptr;
        let done = fnptr(on_dialog_done as *const ());
        match kind {
            Kind::Save => (api.gtk_file_dialog_save)(d, s.window, std::ptr::null_mut(), done, pending),
            Kind::Open => (api.gtk_file_dialog_open)(d, s.window, std::ptr::null_mut(), done, pending),
            Kind::Folder => (api.gtk_file_dialog_select_folder)(d, s.window, std::ptr::null_mut(), done, pending),
        }
    }
}

unsafe extern "C" fn on_dialog_done(dialog: Ptr, result: Ptr, data: Ptr) {
    guarded(|| {
        // SAFETY: the pending record `open_dialog` made for this dialog, taken back once; the
        // shell it names; the dialog and its result as GTK hands them.
        let pending = unsafe { Box::from_raw(data as *mut Pending) };
        let s = unsafe { &mut *pending.shell };
        let api = s.api;
        let path = unsafe {
            let mut error: Ptr = std::ptr::null_mut();
            let file = match pending.kind {
                Kind::Save => (api.gtk_file_dialog_save_finish)(dialog, result, &mut error),
                Kind::Open => (api.gtk_file_dialog_open_finish)(dialog, result, &mut error),
                Kind::Folder => (api.gtk_file_dialog_select_folder_finish)(dialog, result, &mut error),
            };
            if !error.is_null() {
                (api.g_error_free)(error);
            }
            let mut path = None;
            if !file.is_null() {
                let p = (api.g_file_get_path)(file);
                if !p.is_null() {
                    path = Some(PathBuf::from(CStr::from_ptr(p).to_string_lossy().into_owned()));
                    (api.g_free)(p as Ptr);
                }
                (api.g_object_unref)(file);
            }
            (api.g_object_unref)(dialog);
            path
        };
        s.face.chosen(pending.id, path);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The console's 3270 font is drawn from the crate's own bytes wherever cairo has its FreeType
    /// backend: no font system of the host is asked for it.
    #[test]
    fn the_console_font_is_a_face_of_its_own() {
        if cairo_api().is_err() || open(&versioned("freetype", 6)).is_err() {
            eprintln!("skipped: no cairo or FreeType here");
            return;
        }
        let has_ft = open(&cairo_library()).ok().and_then(|c| c.symbol("cairo_ft_font_face_create_for_ft_face")).is_some();
        assert_eq!(console_face().is_some(), has_ft);
    }

    #[test]
    fn a_picture_in_memory_takes_a_drawing() {
        let mut img = match Image::new(40, 20) {
            Ok(i) => i,
            Err(e) => {
                eprintln!("skipped: no cairo on this host ({e})");
                return;
            }
        };
        img.draw(|cx| {
            cx.rgb((1.0, 0.0, 0.0));
            cx.paint();
            cx.rectangle(10.0, 5.0, 10.0, 10.0);
            cx.rgb((0.0, 0.0, 1.0));
            cx.fill();
            cx.font("DejaVu Sans Mono", true, 10.0);
            assert!(cx.text_advance("AS/400") > 10.0);
            assert_eq!(cx.text_advance(""), 0.0);
        });
        let px = img.pixels();
        assert_eq!(px.len(), 800);
        assert_eq!(px[0], 0xFFFF_0000);
        assert_eq!(px[10 * 40 + 15], 0xFF00_00FF);
        assert_eq!((img.width(), img.height()), (40, 20));
    }

    #[test]
    fn every_function_is_found_without_a_display() {
        match gtk_available() {
            Ok((major, minor, _)) => {
                assert_eq!(major, 4);
                assert!(minor >= 10, "the file dialog is GTK 4.10's");
            }
            Err(Unavailable::Library(why)) => {
                let named = gtk_libraries().iter().chain([&cairo_library()]).any(|n| why.contains(n.as_str()));
                assert!(named || why.contains("has no function"), "{why}");
                eprintln!("skipped: {why}");
            }
            Err(Unavailable::Display) => unreachable!("no display is asked for"),
            Err(Unavailable::Unsupported(why)) => eprintln!("skipped: {why}"),
        }
        let (c, g) = bound();
        assert_eq!((c, g), (CairoApi::NAMES.len(), GtkApi::NAMES.len()));
        let mut all: Vec<&str> = CairoApi::NAMES.iter().chain(GtkApi::NAMES).copied().collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), c + g, "each function bound once");
    }

    #[test]
    fn a_missing_library_is_named() {
        let missing = versioned("solstice-no-such-library", 9);
        let e = open(&missing).err().expect("not there");
        assert!(e.contains(&missing), "{e}");
    }
}
