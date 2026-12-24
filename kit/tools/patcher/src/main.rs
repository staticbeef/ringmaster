//! Ringmaster patcher: makes a copy of the game APK that connects to a local server of your
//! choice. Started without options it opens a window (`gui.rs`); with options it works from the
//! command line. Needs nothing else installed: the helper library is built in, and aligning and
//! signing are done here (`apk.rs`, `sign.rs`).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod apk;
mod axml;
mod code;
mod gui;
mod sign;

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

const HELP: &str = "Ringmaster patcher

Without options a window opens. From the command line:

  ringmaster-patcher --apk <game.apk> --out <patched.apk> --code <RM1-...>
  ringmaster-patcher --apk <game.apk> --out <patched.apk> --host <address or name>
                     [--http-port 8080] [--port 8443] --pin <key text or file>

  --code      the one line the server prints when it is started for the network
  --host      the server's address; a name is looked up now and stored as today's address
  --pin       the server's public key: the text of its local/tls/pin_hex.txt, or a file with it
  --key-dir   where this computer's signing key is kept (made on first use)

  ringmaster-patcher --make-code --host <address or name> [--http-port 8080] [--port 8443]
                     --pin <key text or file>
              prints the server code for those values (for the host to send)

The original file is not changed. The patched game connects to that one server and nothing else.";

/// Prints a line, also when the program was started from a console on Windows, where a window
/// program has no output of its own.
fn say(line: &str) {
    #[cfg(windows)]
    {
        use std::io::Write;
        use std::sync::OnceLock;
        extern "system" {
            fn AttachConsole(pid: u32) -> i32;
            fn GetStdHandle(which: u32) -> isize;
        }
        static CONSOLE: OnceLock<Option<std::fs::File>> = OnceLock::new();
        let console = CONSOLE.get_or_init(|| {
            // SAFETY: plain Win32 calls without pointers.
            let piped = unsafe { GetStdHandle(-11i32 as u32) };
            if piped != 0 && piped != -1 {
                return None;
            }
            unsafe { AttachConsole(u32::MAX) };
            std::fs::OpenOptions::new().write(true).open("CONOUT$").ok()
        });
        if let Some(mut c) = console.as_ref() {
            let _ = writeln!(c, "{line}");
            return;
        }
    }
    println!("{line}");
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn command_line(args: &[String]) -> Result<(), String> {
    let need = |name: &str| opt(args, name).ok_or(format!("give {name} (see --help)"));
    let making = args.iter().any(|a| a == "--make-code");
    let fields = match opt(args, "--code").filter(|_| !making) {
        Some(c) => code::decode(&c)?,
        None => {
            let pin = need("--pin")?;
            let pin = if std::path::Path::new(&pin).is_file() {
                std::fs::read_to_string(&pin).map_err(|e| format!("cannot read {pin}: {e}"))?
            } else {
                pin
            };
            code::Fields {
                host: need("--host")?,
                http: opt(args, "--http-port").unwrap_or("8080".into()),
                https: opt(args, "--port").unwrap_or("8443".into()),
                pin,
            }
        }
    };
    if making {
        let (http, https) = (code::port(&fields.http, "plain port")?, code::port(&fields.https, "TLS port")?);
        say(&code::encode(&fields.host, http, https, &fields.pin)?);
        return Ok(());
    }
    let (apk_path, out) = (PathBuf::from(need("--apk")?), PathBuf::from(need("--out")?));
    let settings = apk::Settings {
        addr: code::address(&fields.host)?,
        http: code::port(&fields.http, "plain port")?,
        https: code::port(&fields.https, "TLS port")?,
        pin: code::pin(&fields.pin)?,
    };
    let dir = opt(args, "--key-dir").map(PathBuf::from).unwrap_or_else(sign::default_dir);
    let (key, made) = sign::SignKey::load_or_make(&dir)?;
    if made {
        say(&format!("made a signing key in {} (keep it: updates must use the same key)", dir.display()));
    }
    let looked_up = if settings.addr == fields.host.trim() { String::new() } else { format!(" (the address {} has today)", fields.host.trim()) };
    say(&format!(
        "settings: server {}{looked_up}, plain port {}, TLS port {}, key ...{}",
        settings.addr,
        settings.http,
        settings.https,
        &settings.pin[settings.pin.len() - 8..]
    ));
    apk::patch(&apk_path, &out, &settings, &key, &|_, _, _| {}, &AtomicBool::new(false))?;
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    say(&format!("wrote {} ({} MB)", out.display(), size >> 20));
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        say(HELP);
        return;
    }
    if let Some(dir) = opt(&args, "--shots") {
        // Draws each screen once and saves a picture of it (for checking the look).
        if let Err(e) = gui::run(Some(PathBuf::from(dir))) {
            say(&e);
            std::process::exit(1);
        }
        return;
    }
    if args.is_empty() {
        if let Err(e) = gui::run(None) {
            say(&e);
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = command_line(&args) {
        say(&e);
        std::process::exit(1);
    }
}
