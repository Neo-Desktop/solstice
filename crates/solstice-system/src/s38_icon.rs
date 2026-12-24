//! The System/38 console's icon, and its entry with the desktop.
//!
//! The icon is the console drawn small, the way a 1990s desktop drew its icons: 32 pixels square, a black
//! outline, a few flat colours, a bevel of one light and one dark pixel -- the cabinet with its screen (green
//! text on the glass) and its operator/service panel (the lights, the two rotary switches, Power On and Load).
//! It is kept as its pixels ([`ROWS`]) and scaled up whole pixels at a time, so it
//! stays sharp at every size.
//!
//! A desktop shows a window's name and icon from the desktop entry whose name is the window's application
//! id; without one it shows the id itself (`org.solstice...`) and no icon.  [`install`] keeps that entry and
//! the icon's files in the user's own data directory, written again only when they differ.

use std::path::{Path, PathBuf};

/// The application id of a System/38's console window: the desktop entry's name.
pub const APP_ID: &str = "org.solstice.s38console";
/// What the desktop calls the window.
pub const NAME: &str = "System/38 Console";

/// The icon's side, in its own pixels.
pub const SIDE: usize = 32;

/// The icon, a character a pixel: `.` clear, `K` the outline, `W` `C` `S` the cabinet's cream (lit, plain,
/// in shadow), `D` the dark face, `B` the monitor's bezel, `G` the glass, `L` text, `H` white, `R` `Y` `N`
/// lights, `M` a switch's knob, `T` `Q` the Load button and its shadow.
const ROWS: [&str; SIDE] = [
    "................................",
    "................................",
    "................................",
    "................................",
    "................................",
    ".KKKKKKKKKKKKKKKKKKKKKKKKKKKKKK.",
    "KWWWWWWWWWWWWWWWWWWWWWWWWWWWWWSK",
    "KWCCCCCCCCCCCCCCCCCCCCCCCCCCCCSK",
    "KWCKKKKKKKKKKKKKKKKKKKKKKKKKKCSK",
    "KWCKBBBBBBBBBBBBBBBKDDDDDDDDKCSK",
    "KWCKBBBBBBBBBBBBBBBKDDDDDDDDKCSK",
    "KWCKBBBGGGGGGGGGBBBKDRDYDNDNKCSK",
    "KWCKBBGGGGGGGGGGGBBKDDDDDDDDKCSK",
    "KWCKBBGGLLLLLLLGGBBKDDDDDDDDKCSK",
    "KWCKBBGGGGGGGGGGGBBKDMHMDMHMKCSK",
    "KWCKBBGGLLLLLGGGGBBKDMKMDMKMKCSK",
    "KWCKBBGGGGGGGGGGGBBKDSMSDSMSKCSK",
    "KWCKBBGGLLLLLLLLGBBKDDDDDDDDKCSK",
    "KWCKBBGGGGGGGGGGGBBKDDDDDDDDKCSK",
    "KWCKBBGGLLLGHGGGGBBKDWWWDTTTKCSK",
    "KWCKBBGGGGGGGGGGGBBKDWWWDTTTKCSK",
    "KWCKBBBGGGGGGGGGBBBKDSSSDQQQKCSK",
    "KWCKBBBBBBBBBBBBBBBKDDDDDDDDKCSK",
    "KWCKBBBBBBBBBBBBBBBKDDDDDDDDKCSK",
    "KWCKKKKKKKKKKKKKKKKKKKKKKKKKKCSK",
    "KWCCCCCCCCCCCCCCCCCCCCCCCCCCCCSK",
    "KSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSK",
    ".KKKKKKKKKKKKKKKKKKKKKKKKKKKKKK.",
    "................................",
    "................................",
    "................................",
    "................................",
];

/// A pixel's colour: alpha, red, green, blue.
fn colour(c: u8) -> u32 {
    match c {
        b'K' => 0xff00_0000,
        b'W' => 0xffff_fbf0,
        b'C' => 0xffe6_e0d4,
        b'S' => 0xff9b_9484,
        b'D' => 0xff33_3338,
        b'B' => 0xff18_181a,
        b'G' => 0xff0c_2c14,
        b'L' => 0xff4c_ff70,
        b'H' => 0xffff_ffff,
        b'R' => 0xffff_3020,
        b'Y' => 0xffff_d020,
        b'N' => 0xff30_e040,
        b'M' => 0xffc0_c0c0,
        b'T' => 0xff20_c8c0,
        b'Q' => 0xff10_8080,
        _ => 0,
    }
}

/// The icon with each of its pixels `scale` across: the side, and the pixels row by row.
pub fn pixels(scale: usize) -> (usize, Vec<u32>) {
    let side = SIDE * scale;
    let mut out = Vec::with_capacity(side * side);
    for row in ROWS {
        let line: Vec<u32> = row.bytes().flat_map(|c| std::iter::repeat(colour(c)).take(scale)).collect();
        for _ in 0..scale {
            out.extend_from_slice(&line);
        }
    }
    (side, out)
}

/// The icon as a PNG file's bytes, each of its pixels `scale` across: made here, in memory, with
/// no file written on the way (a file in the shared temporary directory is one another user can
/// have put a link at) and without cairo.
pub fn png(scale: usize) -> Result<Vec<u8>, String> {
    let (side, px) = pixels(scale);
    Ok(encode_png(side, side, &px))
}

/// An RGBA PNG of `px` (0xAARRGGBB, row by row), its image data in deflate's stored blocks: an icon
/// is small, and needs no compressor to be one.
fn encode_png(width: usize, height: usize, px: &[u32]) -> Vec<u8> {
    // each row: filter type 0, then the pixels as R G B A
    let mut raw = Vec::with_capacity(height * (1 + 4 * width));
    for row in px.chunks(width).take(height) {
        raw.push(0);
        for &p in row {
            raw.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]);
        }
    }
    // zlib: its header, the stored blocks (at most 65535 bytes each, the last one marked), Adler-32
    let mut z = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xffff).peekable();
    if blocks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(b) = blocks.next() {
        let len = b.len() as u16;
        z.push(u8::from(blocks.peek().is_none()));
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8 bits a sample, RGBA, deflate, no filtering choice, no interlace
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", &ihdr[..]), (b"IDAT", &z[..]), (b"IEND", &[][..])] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out
}

/// The CRC-32 a PNG chunk carries (ISO 3309, as zlib's).
fn crc32(bytes: &[u8]) -> u32 {
    let mut c = !0u32;
    for &byte in bytes {
        c ^= u32::from(byte);
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// The user's data directory (`$XDG_DATA_HOME`, or `.local/share` in the home directory).
fn data_dir() -> Option<PathBuf> {
    match std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        Some(d) if d.is_absolute() => Some(d),
        _ => Some(solstice_host::user::home()?.join(".local/share")),
    }
}

/// `bytes` as the file at `path`, written only when the file is not already that.
fn keep(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// The desktop entry: the name and the icon of the window whose application id is [`APP_ID`].  It is not
/// shown among the applications to start (a console is opened on a machine, with `solstice panel DIR
/// --window`).
fn entry(exe: &Path) -> String {
    entry_of(APP_ID, NAME, "The console of a System/38 that Solstice runs", exe, " panel")
}

/// A desktop entry: the name and the icon of the window whose application id is `app_id`, opened by
/// `exe` with `args` after it (a space first, or none).  Not shown among the applications to start.
fn entry_of(app_id: &str, name: &str, comment: &str, exe: &Path, args: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={name}\nComment={comment}\nExec={}{args}\nIcon={app_id}\nStartupWMClass={app_id}\nNoDisplay=true\n",
        exec_arg(&exe.to_string_lossy())
    )
}

/// Keep `png` as the icon, `side` pixels square, of the window whose application id is `app_id`, under
/// the data directory `data`.
///
/// A desktop that finds an `icon-theme.cache` in the theme's directory, no older than the directory,
/// looks icons up in the cache alone, and one another program made does not hold this icon: the
/// window would have none.  So when the icon's file is written and such a cache is there, the cache
/// is rebuilt with `gtk-update-icon-cache` (or GTK 4's `gtk4-update-icon-cache`) when one is on the
/// path.  When neither is, the directory is changed instead (a file made in it and removed), which
/// makes the cache older than it and so not used.  That directory is the user's whole `hicolor`
/// theme, not only ours: until something rebuilds the cache, every icon in it is then looked up by
/// scanning the directory, for every program.  Harmless, only slower.
pub fn keep_icon(data: &Path, app_id: &str, side: usize, png: &[u8]) -> Result<(), String> {
    let file = icon_file(data, app_id, side);
    if std::fs::read(&file).ok().as_deref() == Some(png) {
        return Ok(());
    }
    keep(&file, png)?;
    let theme = data.join("icons/hicolor");
    if !theme.join("icon-theme.cache").exists() || rebuild_cache(&theme) {
        return Ok(());
    }
    let mark = theme.join(".solstice-changed");
    std::fs::write(&mark, b"").and_then(|()| std::fs::remove_file(&mark)).map_err(|e| format!("{}: {e}", mark.display()))
}

/// Rebuild the icon cache of the theme directory `theme` with the first of GTK's cache programs found on
/// the path; whether one ran and succeeded.  `-t`: a theme in the user's data directory has no
/// `index.theme` of its own.
fn rebuild_cache(theme: &Path) -> bool {
    ["gtk-update-icon-cache", "gtk4-update-icon-cache"].iter().any(|program| {
        solstice_host::process::program(program)
            .args(["-q", "-t", "-f"])
            .arg(theme)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    })
}

/// Where the icon of the window whose application id is `app_id` is kept under the data directory
/// `data`, `side` pixels square.
pub fn icon_file(data: &Path, app_id: &str, side: usize) -> PathBuf {
    data.join(format!("icons/hicolor/{side}x{side}/apps/{app_id}.png"))
}

/// Keep, in the user's data directory, the desktop entry of another of Solstice's windows -- the one
/// whose application id is `app_id`, which this program opens -- so that the desktop calls it `name`
/// and not by its id.  The data directory, for the window's icons ([`keep_icon`]); `None`,
/// and nothing kept, on a desktop that has no such entries (one no variable names the display of).
pub fn keep_entry(app_id: &str, name: &str, comment: &str) -> Result<Option<PathBuf>, String> {
    if solstice_host::display::variables().is_empty() {
        return Ok(None);
    }
    let data = data_dir().ok_or_else(|| "no data directory".to_string())?;
    let exe = std::env::current_exe().map_err(|e| format!("this program's own path: {e}"))?;
    keep(&data.join(format!("applications/{app_id}.desktop")), entry_of(app_id, name, comment, &exe, "").as_bytes())?;
    Ok(Some(data))
}

/// `arg` as one quoted argument of a desktop entry's `Exec` key: inside the quotes `"`, `` ` ``, `$` and `\`
/// escaped with a backslash and `%` doubled (a field code otherwise), then the string escapes every value takes
/// (`\\`, `\n`, `\t`, `\r`), which come first when the entry is read -- so a backslash in the path is four.
fn exec_arg(arg: &str) -> String {
    let mut quoted = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' | '\\' => quoted.extend(['\\', c]),
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    let mut value = String::new();
    for c in quoted.chars() {
        match c {
            '\\' => value.push_str("\\\\"),
            '\n' => value.push_str("\\n"),
            '\t' => value.push_str("\\t"),
            '\r' => value.push_str("\\r"),
            c => value.push(c),
        }
    }
    value
}

/// Keep the console's desktop entry and its icon (32, 64, 128 and 256 pixels) under `data`.
fn install_in(data: &Path, exe: &Path) -> Result<(), String> {
    for scale in [1, 2, 4, 8] {
        let side = SIDE * scale;
        keep_icon(data, APP_ID, side, &png(scale)?)?;
    }
    keep(&data.join(format!("applications/{APP_ID}.desktop")), entry(exe).as_bytes())
}

/// Keep the console's desktop entry and icon in the user's data directory, best effort: without them the
/// window still opens, named by its application id.
pub fn install() {
    let done = data_dir().ok_or_else(|| "no data directory".to_string()).and_then(|data| {
        let exe = std::env::current_exe().map_err(|e| format!("this program's own path: {e}"))?;
        install_in(&data, &exe)
    });
    if let Err(why) = done {
        eprintln!("solstice: the console's desktop entry and icon were not kept ({why}); the desktop names the window {APP_ID}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_square_and_every_pixel_has_a_colour() {
        for row in ROWS {
            assert_eq!(row.len(), SIDE, "{row}");
            assert!(row.bytes().all(|c| c == b'.' || colour(c) != 0), "{row}");
        }
        // scaled, each pixel is a block of its colour
        let (side, px) = pixels(4);
        assert_eq!((side, px.len()), (128, 128 * 128));
        assert_eq!(px[0], 0, "the corner is clear");
        assert_eq!(px[24 * 128 + 4], colour(b'W'), "the cabinet's lit edge, row 6 column 1");
        assert_eq!(px[27 * 128 + 7], px[24 * 128 + 4], "a block of sixteen pixels");
    }

    /// The PNG is made in memory, and reads back as the icon's pixels: each chunk's CRC holds, and
    /// the stored blocks hold the rows, each after its filter byte, as R G B A.
    #[test]
    fn the_png_reads_back_as_the_icon() {
        let (side, px) = pixels(3);
        let png = png(3).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (mut at, mut chunks, mut z) = (8, Vec::new(), Vec::new());
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            let body = &png[at + 4..at + 8 + len];
            assert_eq!(crc32(body).to_be_bytes(), png[at + 8 + len..at + 12 + len], "the CRC of {:?}", &body[..4]);
            chunks.push(body[..4].to_vec());
            if &body[..4] == b"IHDR" {
                assert_eq!(&body[4..], [0, 0, 0, side as u8, 0, 0, 0, side as u8, 8, 6, 0, 0, 0]);
            }
            if &body[..4] == b"IDAT" {
                z.extend_from_slice(&body[4..]);
            }
            at += 12 + len;
        }
        assert_eq!(chunks, [b"IHDR".to_vec(), b"IDAT".to_vec(), b"IEND".to_vec()]);
        let (mut raw, mut i) = (Vec::new(), 2);
        loop {
            let last = z[i] & 1 != 0;
            let len = u16::from_le_bytes([z[i + 1], z[i + 2]]) as usize;
            assert_eq!(u16::from_le_bytes([z[i + 3], z[i + 4]]), !(len as u16));
            raw.extend_from_slice(&z[i + 5..i + 5 + len]);
            i += 5 + len;
            if last {
                break;
            }
        }
        assert_eq!(i + 4, z.len(), "the Adler-32 ends it");
        for (y, row) in raw.chunks(1 + 4 * side).enumerate() {
            assert_eq!(row[0], 0);
            for x in 0..side {
                let p = px[y * side + x];
                assert_eq!(row[1 + 4 * x..5 + 4 * x], [(p >> 16) as u8, (p >> 8) as u8, p as u8, (p >> 24) as u8]);
            }
        }
    }

    #[test]
    fn the_exec_path_is_quoted_and_escaped_as_the_desktop_entry_format_says() {
        assert_eq!(exec_arg("/opt/solstice/solstice"), r#""/opt/solstice/solstice""#);
        assert_eq!(exec_arg("/home/a b/$x/100%/solstice"), r#""/home/a b/\\$x/100%%/solstice""#);
        assert_eq!(exec_arg(r#"/q"u`o\te"#), r#""/q\\"u\\`o\\\\te""#);
        assert!(entry(Path::new("/w/$HOME/solstice")).contains("Exec=\"/w/\\\\$HOME/solstice\" panel\n"));
        // another window's entry: its own id and name, the program alone to open it
        let other = entry_of("org.solstice.other", "Other Window", "Another window", Path::new("/opt/other"), "");
        assert!(other.contains("Name=Other Window\n") && other.contains("Exec=\"/opt/other\"\n") && other.contains("StartupWMClass=org.solstice.other\n"), "{other}");
    }

    #[test]
    fn the_entry_and_the_icons_are_kept_and_not_written_again_unchanged() {
        let data = std::env::temp_dir().join(format!("solstice-s38-icon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        install_in(&data, Path::new("/opt/solstice/solstice")).unwrap();
        let entry = data.join(format!("applications/{APP_ID}.desktop"));
        let text = std::fs::read_to_string(&entry).unwrap();
        assert!(text.contains("Name=System/38 Console\n") && text.contains("Icon=org.solstice.s38console\n"), "{text}");
        assert!(text.contains("Exec=\"/opt/solstice/solstice\" panel\n") && text.contains("NoDisplay=true\n"), "{text}");
        for side in [32, 64, 128, 256] {
            let png = std::fs::read(data.join(format!("icons/hicolor/{side}x{side}/apps/{APP_ID}.png"))).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{side}");
        }
        // a cache another program left in the theme's directory is older than the directory once an
        // icon is written there, and the directory is not touched when none is
        let theme = data.join("icons/hicolor");
        let touched = std::fs::metadata(&theme).unwrap().modified().unwrap();
        install_in(&data, Path::new("/opt/solstice/solstice")).unwrap();
        assert_eq!(std::fs::metadata(&theme).unwrap().modified().unwrap(), touched);
        assert!(!theme.join(".solstice-changed").exists());
        // a cache that is there is rebuilt, or made older than the directory, when an icon changes
        let cache = theme.join("icon-theme.cache");
        std::fs::write(&cache, b"stale").unwrap();
        keep_icon(&data, "org.solstice.other", 32, b"another icon").unwrap();
        let (cached, changed) = (std::fs::metadata(&cache).unwrap().modified().unwrap(), std::fs::metadata(&theme).unwrap().modified().unwrap());
        assert!(std::fs::read(&cache).unwrap() != b"stale" || changed >= cached, "cache {cached:?}, directory {changed:?}");
        assert!(!theme.join(".solstice-changed").exists());
        std::fs::remove_file(data.join("icons/hicolor/32x32/apps/org.solstice.other.png")).unwrap();
        // unchanged: the files are left as they are
        let before = std::fs::metadata(&entry).unwrap().modified().unwrap();
        install_in(&data, Path::new("/opt/solstice/solstice")).unwrap();
        assert_eq!(std::fs::metadata(&entry).unwrap().modified().unwrap(), before);
        // another program's path: the entry is written again
        install_in(&data, Path::new("/usr/bin/solstice")).unwrap();
        assert!(std::fs::read_to_string(&entry).unwrap().contains("Exec=\"/usr/bin/solstice\" panel\n"));
        let _ = std::fs::remove_dir_all(&data);
    }
}
