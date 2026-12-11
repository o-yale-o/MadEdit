//! Local diagnostics flight recorder: best-effort appends of the key events that explain
//! "why did the process exit" (panics, wgpu errors, runner lifecycle, ...) to
//! `madedit-probe.log` in the settings directory, so a silently vanished window can be
//! investigated after the fact. Recording never panics and never blocks for long; every
//! error is ignored — diagnostics must never affect functionality.

use std::path::Path;

/// Whether the recorder is active. Test builds never write anything, so tests can run
/// in parallel without touching the user's settings directory.
pub fn enabled() -> bool {
    !cfg!(test)
}

/// The append-only log grows without a limit on its own; called at startup it rotates
/// it once it exceeds `max_bytes` (best-effort, errors ignored). Rotating — not
/// truncating — keeps the previous log readable after a crash, and a second instance
/// sharing the settings directory cannot wipe a log another instance is writing to.
pub fn rotate_at_start(max_bytes: u64) {
    if !enabled() {
        return;
    }
    let Some(path) = log_path() else {
        return;
    };
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > max_bytes
    {
        let rotated = path.with_extension("1.log");
        let _ = std::fs::remove_file(&rotated);
        let _ = std::fs::rename(&path, rotated);
    }
}

/// Append one best-effort line to `madedit-probe.log` next to the settings file.
/// Never panics, never blocks for long: open failures, write failures and flush
/// failures are all ignored.
pub fn record(line: impl AsRef<str>) {
    if !enabled() {
        return;
    }
    let Some(path) = log_path() else {
        return;
    };
    let text = format!(
        "[{}] {}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
        line.as_ref()
    );
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| {
            use std::io::Write;
            f.write_all(text.as_bytes()).and_then(|()| f.flush())
        });
}

/// The log lives next to the settings file.
fn log_path() -> Option<std::path::PathBuf> {
    crate::core::settings::Settings::path()
        .and_then(|p| p.parent().map(Path::to_owned))
        .map(|dir| dir.join("madedit-probe.log"))
}
