//! Console look: the start-up banner, the short start-up summary, colours and the detail
//! switch. Described in `../specs/console.md`.
//!
//! The same program runs in Windows Terminal, the old Windows console, Linux and macOS
//! terminals, and with its output sent to a file or a pipe. `decide` picks what the output can
//! carry: colour or none, Unicode or 7-bit ASCII, and how wide the banner may be.

use std::io::IsTerminal;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Colors {
    None,
    /// The 256-colour palette (macOS Terminal has no more).
    C256,
    True,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    pub colors: Colors,
    pub unicode: bool,
    pub width: usize,
}

const PLAIN: Look = Look { colors: Colors::None, unicode: false, width: 80 };

static LOOK: OnceLock<Look> = OnceLock::new();
static VERBOSE: AtomicBool = AtomicBool::new(true);

pub fn look() -> Look {
    *LOOK.get().unwrap_or(&PLAIN)
}

/// Whether the per-table start-up lines are printed. True until `init` runs, so tools that never
/// call it (the admin commands, the tests) print as before.
pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

/// A start-up detail line: printed only with `--verbose on`.
#[macro_export]
macro_rules! detail {
    ($($t:tt)*) => {
        if $crate::term::verbose() {
            println!("{}", $crate::term::dim(&format!($($t)*)));
        }
    };
}

/// `color` is `auto`, `always` or `never` (the `--color` option).
pub fn init(color: &str, verbose: bool) {
    let tty = std::io::stdout().is_terminal();
    let l = decide(color, &|k| std::env::var(k).ok(), tty, if tty { sys::vt() } else { sys::vt().map(|_| false) }, if tty { sys::width() } else { None });
    let _ = LOOK.set(l);
    VERBOSE.store(verbose, Ordering::Relaxed);
}

/// What the output can carry. `windows_vt` is `None` away from Windows, else whether the
/// console accepted escape sequences.
fn decide(color: &str, env: &dyn Fn(&str) -> Option<String>, tty: bool, windows_vt: Option<bool>, width: Option<usize>) -> Look {
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    let forced = color == "always";
    let wanted = match color {
        "never" => false,
        "always" => true,
        _ => tty && !set("NO_COLOR") && env("TERM").as_deref() != Some("dumb") && windows_vt != Some(false),
    };
    let rich = env("COLORTERM").is_some_and(|v| v.contains("truecolor") || v.contains("24bit")) || set("WT_SESSION") || windows_vt == Some(true);
    let colors = match (wanted, rich) {
        (false, _) => Colors::None,
        (true, true) => Colors::True,
        (true, false) => Colors::C256,
    };
    let utf8 = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|k| env(k).filter(|v| !v.is_empty()))
        .is_some_and(|v| v.to_ascii_lowercase().replace('-', "").contains("utf8"));
    let unicode = (tty || forced) && match windows_vt {
        Some(ok) => ok,
        None => utf8,
    };
    Look { colors, unicode, width: width.unwrap_or(80) }
}

#[cfg(windows)]
mod sys {
    use core::ffi::c_void;

    #[repr(C)]
    struct Info {
        size: [i16; 2],
        cursor: [i16; 2],
        attrs: u16,
        window: [i16; 4],
        max: [i16; 2],
    }

    unsafe extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(h: *mut c_void, info: *mut Info) -> i32;
    }

    const STDOUT: u32 = -11i32 as u32;
    const VT: u32 = 0x0004;

    /// Turns on escape sequences in this console; false on consoles that have none.
    pub fn vt() -> Option<bool> {
        // SAFETY: plain Win32 calls on this process's own output handle, with a local out value.
        Some(unsafe {
            let h = GetStdHandle(STDOUT);
            let mut mode = 0u32;
            GetConsoleMode(h, &mut mode) != 0 && SetConsoleMode(h, mode | VT) != 0
        })
    }

    pub fn width() -> Option<usize> {
        // SAFETY: as above; `Info` has the layout of CONSOLE_SCREEN_BUFFER_INFO.
        unsafe {
            let mut info: Info = core::mem::zeroed();
            if GetConsoleScreenBufferInfo(GetStdHandle(STDOUT), &mut info) == 0 {
                return None;
            }
            usize::try_from(i32::from(info.window[2]) - i32::from(info.window[0]) + 1).ok()
        }
    }
}

#[cfg(not(windows))]
mod sys {
    pub fn vt() -> Option<bool> {
        None
    }

    #[cfg(any(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")), target_os = "macos"))]
    pub fn width() -> Option<usize> {
        #[repr(C)]
        struct Winsize {
            row: u16,
            col: u16,
            x: u16,
            y: u16,
        }
        unsafe extern "C" {
            fn ioctl(fd: i32, request: core::ffi::c_ulong, ...) -> i32;
        }
        #[cfg(target_os = "linux")]
        const TIOCGWINSZ: core::ffi::c_ulong = 0x5413;
        #[cfg(target_os = "macos")]
        const TIOCGWINSZ: core::ffi::c_ulong = 0x4008_7468;
        let mut w = Winsize { row: 0, col: 0, x: 0, y: 0 };
        // SAFETY: asks the terminal on standard output for its size into a local struct.
        let ok = unsafe { ioctl(1, TIOCGWINSZ, &mut w as *mut Winsize) } == 0;
        (ok && w.col > 0).then_some(usize::from(w.col))
    }

    #[cfg(not(any(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")), target_os = "macos")))]
    pub fn width() -> Option<usize> {
        None
    }
}

type Rgb = (u8, u8, u8);
const GRAD: [Rgb; 5] = [(230, 169, 43), (229, 132, 48), (220, 84, 56), (201, 50, 78), (165, 45, 104)];
const GOLD: Rgb = (230, 169, 43);
const RED: Rgb = (220, 84, 56);
const RULE: Rgb = (168, 122, 40);
const GREEN: Rgb = (96, 170, 84);
const BLUE: Rgb = (86, 156, 214);
const RESET: &str = "\x1b[0m";

/// Nearest entry of the 6x6x6 colour cube of the 256-colour palette.
fn cube((r, g, b): Rgb) -> u8 {
    let q = |v: u8| if v < 48 { 0 } else if v < 115 { 1 } else { (v - 35) / 40 };
    16 + 36 * q(r) + 6 * q(g) + q(b)
}

fn paint(l: Look, c: Rgb, text: &str) -> String {
    match l.colors {
        Colors::None => text.to_string(),
        Colors::True => format!("\x1b[38;2;{};{};{}m{text}{RESET}", c.0, c.1, c.2),
        Colors::C256 => format!("\x1b[38;5;{}m{text}{RESET}", cube(c)),
    }
}

fn styled(l: Look, code: &str, text: &str) -> String {
    if l.colors == Colors::None { text.to_string() } else { format!("\x1b[{code}m{text}{RESET}") }
}

/// Faint text in the terminal's own colour, so it reads on dark and on light backgrounds.
pub fn dim(text: &str) -> String {
    styled(look(), "2", text)
}

const ART: [&str; 5] = [
    "█████▄ ████ ██▄ ██ ▄████▄ ██▄ ▄██ ▄████▄ ▄████▄ ██████ ██████ █████▄",
    "██  ██  ██  ███▄██ ██  ▀▀ ███████ ██  ██ ██  ▀▀   ██   ██     ██  ██",
    "████▀   ██  ██▀███ ██ ▄▄▄ ██ █ ██ ██▄▄██ ▀████▄   ██   █████  ████▀",
    "██ ▀█▄  ██  ██ ▀██ ██ ▀██ ██   ██ ██▀▀██ ▄▄  ██   ██   ██     ██ ▀█▄",
    "██  ██ ████ ██  ██ ▀████▀ ██   ██ ██  ██ ▀████▀   ██   ██████ ██  ██",
];
const ART_ASCII: [&str; 5] = [
    "#####   ####  ##  ##   #####  ##   ##   ####    #####  ######  ######  #####",
    "##  ##   ##   ### ##  ##      ### ###  ##  ##  ##        ##    ##      ##  ##",
    "#####    ##   ######  ## ###  ## # ##  ######   ####     ##    #####   #####",
    "## ##    ##   ## ###  ##  ##  ##   ##  ##  ##      ##    ##    ##      ## ##",
    "##  ##  ####  ##  ##   #####  ##   ##  ##  ##  #####     ##    ######  ##  ##",
];
const WIDE: usize = 68;
const WIDE_ASCII: usize = 77;
const TAG: &str = "private offline game server";

/// The banner's lines for this output: block letters with pennants, `#` letters, or one line
/// when the window is too narrow for either.
pub fn banner(l: Look, version: &str) -> Vec<String> {
    let ver = format!("v{version}");
    let mut out = Vec::new();
    if l.unicode && l.width > WIDE {
        out.push(paint(l, RULE, &"═".repeat(WIDE)));
        let pennants: String = (0..WIDE)
            .map(|i| match (i % 4 == 1, (i / 4) % 3) {
                (false, _) => " ".to_string(),
                (true, 0) => paint(l, GOLD, "▼"),
                (true, 1) => paint(l, RED, "▼"),
                (true, _) => "▼".to_string(),
            })
            .collect();
        out.push(pennants.trim_end().to_string());
        out.push(String::new());
        out.extend(ART.iter().zip(GRAD).map(|(row, c)| paint(l, c, row)));
        out.push(String::new());
        let pad = WIDE - (TAG.chars().count() + 6) - ver.len();
        out.push(format!("{}  {TAG}  {}{}{}", paint(l, GOLD, "♦"), paint(l, GOLD, "♦"), " ".repeat(pad), styled(l, "2", &ver)));
        out.push(paint(l, RULE, &"═".repeat(WIDE)));
    } else if !l.unicode && l.width > WIDE_ASCII {
        out.push(paint(l, RULE, &"=".repeat(WIDE_ASCII)));
        out.push(String::new());
        out.extend(ART_ASCII.iter().zip(GRAD).map(|(row, c)| paint(l, c, row)));
        out.push(String::new());
        let pad = WIDE_ASCII - (TAG.len() + 6) - ver.len();
        out.push(format!("*  {TAG}  *{}{}", " ".repeat(pad), styled(l, "2", &ver)));
        out.push(paint(l, RULE, &"=".repeat(WIDE_ASCII)));
    } else if l.unicode {
        out.push(format!(
            "{} {} {}{}{} {} {} {}",
            paint(l, RULE, "══"),
            paint(l, GOLD, "♦"),
            styled(l, "1", &paint(l, GRAD[1], "R I N G ")),
            styled(l, "1", &paint(l, GRAD[2], "M A S ")),
            styled(l, "1", &paint(l, GRAD[3], "T E R")),
            paint(l, GOLD, "♦"),
            paint(l, RULE, "══"),
            styled(l, "2", &ver)
        ));
    } else {
        out.push(format!("== * RINGMASTER * == {ver}"));
    }
    out
}

/// One line of the start-up summary: a mark, the name, the value and a note.
pub fn row(l: Look, key: &str, value: &str, notes: &[&str]) -> String {
    let mark = paint(l, GREEN, if l.unicode { "●" } else { "*" });
    let note = notes.join(if l.unicode { " · " } else { ", " });
    format!("  {mark} {}{}{}", styled(l, "2", &format!("{key:<11}")), styled(l, "1", &format!("{value:<12}")), styled(l, "2", &note)).trim_end().to_string()
}

/// The last start-up line: the server takes requests at `url`.
pub fn ready(l: Look, url: &str) -> String {
    format!("  {} {}{}", paint(l, GOLD, if l.unicode { "►" } else { ">" }), styled(l, "1", &format!("{:<11}", "ready")), paint(l, BLUE, url))
}

/// A request log line (`HH:MM:SS METHOD host/path -> status`) with its parts coloured; any
/// other text comes back unchanged. The log file always gets the plain line.
pub fn request_line(l: Look, line: &str) -> String {
    if l.colors == Colors::None {
        return line.to_string();
    }
    let mut parts = line.splitn(3, ' ');
    let (Some(time), Some(method), Some(rest)) = (parts.next(), parts.next(), parts.next()) else { return line.to_string() };
    let Some((target, status)) = rest.rsplit_once(" -> ") else { return line.to_string() };
    if time.len() != 8 || !time.is_char_boundary(2) || time.as_bytes()[2] != b':' {
        return line.to_string();
    }
    let code = match status.as_bytes().first() {
        Some(b'2') => paint(l, GREEN, status),
        Some(b'3') => paint(l, GOLD, status),
        _ => paint(l, RED, status),
    };
    format!("{} {} {target} {} {code}", styled(l, "2", time), paint(l, if method == "GET" { BLUE } else { GOLD }, &format!("{method:<4}")), styled(l, "2", "->"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    /// Text as the screen shows it: escape sequences taken out.
    fn shown(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\x1b' {
                for d in it.by_ref() {
                    if d == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn the_art_is_drawn_straight() {
        assert!(ART.iter().all(|r| r.chars().count() <= WIDE) && ART[0].chars().count() == WIDE, "block rows are {WIDE} wide at most");
        assert!(ART_ASCII.iter().all(|r| r.is_ascii() && r.len() <= WIDE_ASCII));
        assert!(ART.concat().chars().all(|c| " █▀▄".contains(c)));
    }

    #[test]
    fn the_output_decides_the_look() {
        let utf = [("LANG", "en_US.UTF-8")];
        // a Linux or macOS terminal: colour from the 256 palette unless it says it has more
        assert_eq!(decide("auto", &env(&utf), true, None, Some(100)), Look { colors: Colors::C256, unicode: true, width: 100 });
        assert_eq!(decide("auto", &env(&[("LANG", "en_US.UTF-8"), ("COLORTERM", "truecolor")]), true, None, None).colors, Colors::True);
        // a file or a pipe: plain text
        assert_eq!(decide("auto", &env(&utf), false, None, None), PLAIN);
        // NO_COLOR and TERM=dumb switch colour off and leave the letters alone
        assert_eq!(decide("auto", &env(&[("LANG", "C.UTF-8"), ("NO_COLOR", "1")]), true, None, None), Look { colors: Colors::None, unicode: true, width: 80 });
        assert_eq!(decide("auto", &env(&[("LANG", "C.UTF-8"), ("TERM", "dumb")]), true, None, None).colors, Colors::None);
        // a locale without UTF-8: 7-bit letters, colour stays
        assert_eq!(decide("auto", &env(&[("LANG", "C")]), true, None, None), Look { colors: Colors::C256, unicode: false, width: 80 });
        // Windows: a console that takes escape sequences gets everything, the old one nothing
        assert_eq!(decide("auto", &env(&[]), true, Some(true), Some(120)), Look { colors: Colors::True, unicode: true, width: 120 });
        assert_eq!(decide("auto", &env(&[]), true, Some(false), Some(80)), PLAIN);
        // the option overrules the guess
        assert_eq!(decide("never", &env(&utf), true, None, None).colors, Colors::None);
        assert_eq!(decide("always", &env(&utf), false, None, None), Look { colors: Colors::C256, unicode: true, width: 80 });
    }

    #[test]
    fn every_banner_fits_its_window() {
        for unicode in [true, false] {
            for colors in [Colors::None, Colors::C256, Colors::True] {
                for width in [40, 60, 69, 70, 78, 80, 120] {
                    let l = Look { colors, unicode, width };
                    let lines = banner(l, "1.0.0");
                    for line in &lines {
                        let text = shown(line);
                        assert!(text.chars().count() < width, "{l:?}: {text:?}");
                        assert_eq!(unicode || text.is_ascii(), true, "{l:?}: {text:?}");
                        assert_eq!(colors != Colors::None || !line.contains('\x1b'), true);
                    }
                    assert!(lines.iter().any(|x| shown(x).contains("v1.0.0")));
                }
            }
        }
        assert_eq!(banner(Look { colors: Colors::None, unicode: true, width: 80 }, "1.0.0").len(), 11);
        assert_eq!(banner(PLAIN, "1.0.0").len(), 10);
        assert_eq!(banner(Look { width: 60, ..PLAIN }, "1.0.0"), ["== * RINGMASTER * == v1.0.0"]);
    }

    #[test]
    fn lines_keep_their_text_under_the_colour() {
        let rich = Look { colors: Colors::True, unicode: true, width: 100 };
        let line = "05:23:17 POST 127.0.0.1/gs/login -> 200";
        assert_eq!(request_line(PLAIN, line), line);
        assert_eq!(shown(&request_line(rich, line)), line);
        assert_eq!(shown(&request_line(rich, "05:23:17 GET 127.0.0.1/gs/gacha -> 404")), "05:23:17 GET  127.0.0.1/gs/gacha -> 404");
        assert_eq!(request_line(rich, "    UNHANDLED GET /favicon.ico (body 0 bytes)"), "    UNHANDLED GET /favicon.ico (body 0 bytes)");
        assert_eq!(row(PLAIN, "storage", "sqlite", &["data/nuc.db"]), "  * storage    sqlite      data/nuc.db");
        assert_eq!(shown(&row(rich, "events", "16 running", &["5 reruns", "x"])), "  ● events     16 running  5 reruns · x");
        assert_eq!(ready(PLAIN, "https://127.0.0.1:8443"), "  > ready      https://127.0.0.1:8443");
        assert_eq!(cube((230, 169, 43)), 16 + 36 * 4 + 6 * 3);
        assert_eq!(cube((0, 0, 0)), 16);
        assert_eq!(cube((255, 255, 255)), 231);
    }
}
