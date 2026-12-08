//! Looping alarm playback and system sounds on Linux.
//!
//! There is no audio library dependency: sound files are played by whichever command-line player is
//! installed (`paplay`, `pw-play`, `ffplay`, `mpv`, `gst-play-1.0`), restarted until stopped so the alarm loops.
//! The .deb depends on one of them.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub enum SystemSound {
    Exclamation,
    Hand,
    Beep,
}

/// Candidate players for a file, best first. WAV/OGG/FLAC are handled natively by the sound servers' tools;
/// MP3 prefers the general-purpose players (libsndfile only supports MP3 from 1.1).
fn players(path: &str) -> Vec<(&'static str, Vec<String>)> {
    let p = path.to_string();
    let paplay = ("paplay", vec![p.clone()]);
    let pwplay = ("pw-play", vec![p.clone()]);
    let ffplay = ("ffplay", vec!["-nodisp".into(), "-autoexit".into(), "-loglevel".into(), "quiet".into(), p.clone()]);
    let mpv = ("mpv", vec!["--no-video".into(), "--really-quiet".into(), p.clone()]);
    let gst = ("gst-play-1.0", vec!["--quiet".into(), p]);
    let mp3 = Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3"));
    if mp3 { vec![ffplay, mpv, gst, paplay, pwplay] } else { vec![paplay, pwplay, ffplay, mpv, gst] }
}

/// Whether an executable of this name is on `$PATH`.
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

fn spawn(cmd: &(&'static str, Vec<String>)) -> Option<Child> {
    Command::new(cmd.0).args(&cmd.1).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()
}

/// Spawns the first player that starts and does not fail straight away. Returns it with its index.
fn spawn_working(cands: &[(&'static str, Vec<String>)], from: usize) -> Option<(usize, Child)> {
    for (i, c) in cands.iter().enumerate().skip(from) {
        let Some(mut child) = spawn(c) else { continue };
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(250) {
            match child.try_wait() {
                Ok(Some(st)) if !st.success() => break, // could not decode / no sound server: try the next player
                Ok(Some(_)) => return Some((i, child)), // a very short clip that already finished
                _ => std::thread::sleep(Duration::from_millis(25)),
            }
        }
        if matches!(child.try_wait(), Ok(Some(st)) if !st.success()) {
            continue;
        }
        return Some((i, child));
    }
    None
}

/// Plays a looping alarm sound. Every instance owns its own player process.
pub struct AlarmPlayer {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    finished: Arc<AtomicBool>,
    open: bool,
}

impl AlarmPlayer {
    pub fn new() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(true)),
            child: Arc::new(Mutex::new(None)),
            finished: Arc::new(AtomicBool::new(true)),
            open: false,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.open && !self.finished.load(Ordering::SeqCst)
    }

    /// Starts looping playback. Returns false (and plays nothing) if the file is missing or none of the players
    /// is installed, so the caller can fall back to a system sound. Probing which player can actually decode the
    /// file happens on the playback thread (it can take a moment); if none can, `is_playing` turns false.
    pub fn play(&mut self, path: &str) -> bool {
        self.stop();
        if path.trim().is_empty() || !Path::new(path).is_file() {
            return false;
        }
        let cands: Vec<_> = players(path).into_iter().filter(|c| on_path(c.0)).collect();
        if cands.is_empty() {
            return false;
        }

        // Fresh flags per playback, so a lingering old thread can never be revived by a new start.
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        self.stop = stop.clone();
        self.finished = finished.clone();
        self.child = child_slot.clone();
        self.open = true;

        std::thread::spawn(move || {
            let Some((mut idx, first)) = spawn_working(&cands, 0) else {
                finished.store(true, Ordering::SeqCst);
                return;
            };
            {
                let mut g = child_slot.lock().unwrap_or_else(|e| e.into_inner());
                if stop.load(Ordering::SeqCst) {
                    let mut c = first;
                    let _ = c.kill();
                    let _ = c.wait();
                    finished.store(true, Ordering::SeqCst);
                    return;
                }
                *g = Some(first);
            }
            let mut fast_failures = 0;
            loop {
                let started = Instant::now();
                // Wait for the current clip to end (or for stop() to kill it).
                let status = loop {
                    if stop.load(Ordering::SeqCst) {
                        finished.store(true, Ordering::SeqCst);
                        return;
                    }
                    let mut g = child_slot.lock().unwrap_or_else(|e| e.into_inner());
                    match g.as_mut().map(|c| c.try_wait()) {
                        Some(Ok(Some(st))) => break Some(st),
                        Some(Ok(None)) => {}
                        _ => break None,
                    }
                    drop(g);
                    std::thread::sleep(Duration::from_millis(50));
                };
                if stop.load(Ordering::SeqCst) {
                    finished.store(true, Ordering::SeqCst);
                    return;
                }
                if status.is_some_and(|s| s.success()) && started.elapsed() >= Duration::from_millis(150) {
                    fast_failures = 0;
                } else {
                    fast_failures += 1;
                    if fast_failures >= 3 {
                        idx += 1; // this player keeps failing: move on to the next one
                        fast_failures = 0;
                    }
                }
                if idx >= cands.len() {
                    finished.store(true, Ordering::SeqCst);
                    return;
                }
                let next = spawn(&cands[idx]);
                let mut g = child_slot.lock().unwrap_or_else(|e| e.into_inner());
                if stop.load(Ordering::SeqCst) {
                    if let Some(mut c) = next {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    finished.store(true, Ordering::SeqCst);
                    return;
                }
                *g = next;
                if g.is_none() {
                    finished.store(true, Ordering::SeqCst);
                    return;
                }
            }
        });
        true
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let mut g = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut c) = g.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.open = false;
    }
}

impl Drop for AlarmPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Short built-in sounds from the freedesktop sound theme (fire and forget).
pub fn play_system_sound(s: SystemSound) {
    let id = match s {
        SystemSound::Exclamation => "dialog-warning",
        SystemSound::Hand => "dialog-error",
        SystemSound::Beep => "bell",
    };
    std::thread::spawn(move || {
        let file = ["/usr/share/sounds/freedesktop/stereo", "/usr/local/share/sounds/freedesktop/stereo"]
            .iter()
            .flat_map(|d| ["oga", "wav"].map(move |e| format!("{d}/{id}.{e}")))
            .find(|f| Path::new(f).is_file());
        if let Some(f) = file {
            for player in ["paplay", "pw-play"] {
                if Command::new(player).arg(&f).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
                    return;
                }
            }
        }
        let _ = Command::new("canberra-gtk-play").args(["-i", id]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    });
}
