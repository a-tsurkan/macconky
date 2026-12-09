//! Small helpers shared by all modules.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\")) {
        return home_dir().join(rest);
    }
    if p == "~" {
        return home_dir();
    }
    // %VAR% expansion for Windows-style paths
    let mut out = String::new();
    let mut rest = p;
    while let Some(a) = rest.find('%') {
        out.push_str(&rest[..a]);
        let after = &rest[a + 1..];
        if let Some(b) = after.find('%') {
            let name = &after[..b];
            match std::env::var(name) {
                Ok(v) if !name.is_empty() => out.push_str(&v),
                _ => {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
            }
            rest = &after[b + 1..];
        } else {
            out.push('%');
            rest = after;
        }
    }
    out.push_str(rest);
    PathBuf::from(out)
}

static REDRAW: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Installs the callback background threads use to ask for a redraw.
pub fn set_redraw_handler(f: Box<dyn Fn() + Send + Sync>) {
    let _ = REDRAW.set(f);
}

pub fn request_redraw() {
    if let Some(f) = REDRAW.get() {
        f();
    }
}

#[cfg(windows)]
fn shell_command(cmd: &str) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = Command::new("cmd");
    c.raw_arg("/D /S /C \"").raw_arg(cmd).raw_arg("\"");
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

#[cfg(not(windows))]
fn shell_command(cmd: &str) -> Command {
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(cmd);
    c
}

/// Runs a command and returns its stdout (None on failure or timeout).
pub fn run_shell(cmd: &str, timeout: Duration) -> Option<String> {
    run(shell_command(cmd), timeout)
}

pub fn run(mut command: Command, timeout: Duration) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(_) => return None,
        }
    }
    let bytes = reader.join().ok()?;
    Some(decode_output(&bytes))
}

/// Console programs on Windows may print in the OEM code page; prefer UTF-8 when it decodes.
fn decode_output(bytes: &[u8]) -> String {
    match String::from_utf8(bytes.to_vec()) {
        Ok(s) => s,
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// HTTP GET through the system curl (bundled with Windows 10 1803+).
pub fn http_get(url: &str, timeout: Duration) -> Option<String> {
    let exe = if cfg!(windows) { "curl.exe" } else { "curl" };
    let mut c = Command::new(exe);
    c.args(["-fsSL", "--max-time", &timeout.as_secs().max(1).to_string(), url]);
    run(c, timeout + Duration::from_secs(2))
}

pub fn trim_end_newlines(s: &str) -> String {
    s.trim_end_matches(['\n', '\r']).to_string()
}

/// Splits on whitespace, honouring "double quotes".
pub fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        if c == '"' {
            quoted = !quoted;
            continue;
        }
        if (c == ' ' || c == '\t') && !quoted {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// NUL-terminated UTF-16 for Win32 calls.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
