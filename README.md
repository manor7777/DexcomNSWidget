# Dexcom / Nightscout Desktop Widget

A small, always-on-top widget for Windows and Ubuntu/Linux that shows your latest glucose reading from **Dexcom Share** or a **Nightscout** site, with trend arrows, alarms, and optional pump data. Written in Rust: a native Win32 + Direct2D app on Windows (no runtime dependencies) and a GTK 3 app on Linux. The glucose, alarm and Nightscout/Dexcom logic is shared.

This is the Rust rewrite of the original VB.NET *DexcomNightscoutMonitor*. It reads the same settings file, so an existing configuration is picked up as-is.

## Screenshots

| Collapsed | Expanded |
| --- | --- |
| ![Collapsed widget](screenshots/widget.png) | ![Expanded widget](screenshots/widget-expanded.png) |

## Install

- **Windows:** download `DexNSViewer.exe` from the latest release and run it.
- **Ubuntu / Debian:** download `dexns-viewer_<version>-1_amd64.deb` from the latest release and install it:

  ```bash
  sudo apt install ./dexns-viewer_*_amd64.deb
  ```

  Then start **Dexcom / Nightscout Viewer** from the app menu.

| Linux screenshot | Expanded |
| --- | --- |
| ![Linux widget](screenshots/widget-linux.png) | ![Linux widget expanded](screenshots/widget-linux-expanded.png) |

- **Android:** download `DexNSViewer.apk` from the latest release, allow installing from your browser/files app, then long-press the home screen, pick **Widgets → Dexcom / NS Viewer** and enter your Dexcom and/or Nightscout details. Android 8.0 or newer.

### Android widget

- Resizable (default 4x2): the text scales to the space, and a short widget drops the name and the IOB/COB rows. A taller widget also shows pump reservoir, pump battery and sensor age, then time in range and the predicted glucose (from Nightscout).
- Updates every minute while the screen is on, and only talks to Dexcom/Nightscout when a new reading can exist (every ~5 minutes), so it is easy on the battery.
- **Alerts** (on by default, needs a widget on the home screen): notifications for urgent low, low, high, urgent high, falling fast and no new reading for 20 minutes, repeated while they last (urgent low every 5 minutes), with a **Snooze 30 min** button. With alerts on, the phone is woken when the next reading is due (about every 5 minutes; Android may delay this in deep sleep). They are best effort and do not replace the official app's alarms.
- Tap the widget to refresh now (or to set it up the first time). Long-press it to change settings.
- Passwords and tokens are encrypted with a key held in the Android Keystore.
- Build: `cd android && gradle assembleRelease` (JDK 17, Android SDK). Without the CI signing key the APK is signed with the debug key.

### Linux notes

- Settings are stored in `~/.config/DexNSViewer/settings.json` (mode 0600). Credentials go in the desktop keyring (GNOME Keyring / KWallet via the Secret Service); if none is available they are kept in that private file instead.
- The widget runs through XWayland on Wayland sessions, because plain Wayland apps cannot stay on top of other windows or remember their position. Set `GDK_BACKEND=wayland` to override (always-on-top and position memory then stop working).
- The tray icon is a StatusNotifier item, shown by the desktop's AppIndicator support (enabled by default on Ubuntu's GNOME). Without a host, use the widget's right-click menu.
- Alarm sounds (WAV/MP3/OGG) are played with whichever of `paplay`, `pw-play`, `ffplay`, `mpv` or `gst-play-1.0` is installed. The built-in alarm uses the freedesktop sound theme.
- "Start at login" writes `~/.config/autostart/dexns-viewer.desktop`. Existing Windows settings are not imported.

## Features

### Glucose data
- **Dexcom Share** support, with region selection and the same login flow as the official app.
- **Nightscout** support, with an optional API secret or token for private sites.
- Trend arrows and time since the last reading.
- A **trend graph** of the last 3 hours in the expanded widget, over the target-range band.
- When both sources are set up, **Nightscout stands in for Dexcom** while Dexcom fails or lags behind ("via NS" is shown next to the update time).
- Time in range (TIR) calculated from the last 24 hours of Nightscout data (loaded once, then fetched incrementally; duplicate uploads count once).

### Optional Nightscout extras
- Insulin on board (IOB) and carbs on board (COB), from device status with a Pebble endpoint fallback.
- Pump reservoir level, pump and phone battery, and sensor age.
- Insulin profile name, mapped from the AAPS insulin ID (e.g. Fiasp/Ultra-Rapid).
- Low reservoir warning banner, with a configurable threshold and a preview button.

### Alarms
- Four alarm levels: **Urgent low**, **Low**, **High**, and **Urgent high**.
- Each level can be turned on or off, and can use its own WAV or MP3 sound.
- Looping playback with a **Test** button for every sound.
- **Early warnings** (each can be switched off): **Falling fast** (double-down arrow or about 3 mg/dL per minute) and **Predicted low** (Nightscout's eventual glucose below the low threshold), shown as a banner with one warning sound.
- If a custom sound cannot be played, the built-in alarm sound takes over.
- **Snooze** from the tray menu, with a configurable snooze length.
- Thresholds are validated so that urgent low < low < high < urgent high.

### Widget
- Frameless, draggable, always-on-top window, with an option to turn "always on top" off.
- Remembers its position. **Reset Window Position** brings it back if it ends up off-screen.
- Interface scale setting.
- Glucose in **mmol/L** or **mg/dL**. The unit is applied everywhere in the widget.
- Animated **Classy RGB Glow** behind the readings.
- **Magnifier Lens** that zooms the text under the cursor.
- DWM (acrylic) styling where Windows supports it.

### System integration
- System tray icon with a context menu: Refresh Data, Settings, Snooze, Reset Window Position, Exit. Its tooltip shows the current reading.
- **Start with Windows** (per-user, no admin rights needed).
- Single-instance guard, so the app cannot run twice.
- Credentials are stored with Windows DPAPI, tied to your Windows account.
- Errors are written to `error.log` in the data folder (capped at 512 KB).

## Requirements

- Windows 10 or Windows 11 (x64), or Ubuntu 22.04+ (x64) with a GTK 3 desktop.
- A Dexcom Share account, a Nightscout site, or both.
- To build from source: a recent Rust toolchain. On Windows the `x86_64-pc-windows-msvc` target; on Linux `libgtk-3-dev` and `pkg-config`.

## Building

```powershell
cargo build --release
```

On Linux, `cargo build --release` builds the GTK app, and `cargo install cargo-deb && cargo deb` builds the `.deb` into `target/debian/`. `dexns-viewer --screenshot out.png [--expanded]` renders the widget to a PNG without opening a window.

On Windows the executable is written to `target\release\dexns-viewer.exe`. The release profile uses LTO and a statically linked CRT, so the exe runs without the Visual C++ redistributable.

## Settings and data

Settings are stored in:

```
%APPDATA%\DexcomNightscoutMonitor\settings.json
```

Credentials are encrypted with DPAPI and cannot be read by another Windows user account. Settings from the original VB.NET app are read from the same location when no Rust settings file exists yet.

## Project layout

| File | Purpose |
| --- | --- |
| `src/monitor.rs` | Platform-neutral state: fetching, alarms, stale-signal detection, display text |
| `src/linux/` | Linux front end: GTK window, Cairo/Pango drawing, tray icon, settings dialog, autostart |
| `src/audio_linux.rs` | Linux alarm playback through command-line players |
| `android/` | Android widget (Kotlin): Dexcom/Nightscout clients, widget provider, settings screen |
| `src/main.rs` | Entry point, single-instance check, shared helpers, error logging |
| `src/app.rs` | Application state and main update loop |
| `src/window.rs` | Main window procedure, tray icon, context menu |
| `src/render.rs`, `src/gfx.rs` | Direct2D drawing of the widget |
| `src/dexcom.rs` | Dexcom Share client |
| `src/nightscout.rs` | Nightscout client, IOB/COB/pump data, TIR |
| `src/settings.rs` | Persistent settings and DPAPI credential handling |
| `src/settings_ui.rs` | Settings window |
| `src/audio.rs` | Looping alarm playback and system sounds |
| `src/autostart.rs` | "Start with Windows" registry entry |
| `src/http.rs` | HTTP helper (ureq, uses the Windows system proxy) |
| `build.rs` | Embeds the application icon and version info |

## Disclaimer

This app is a convenience display and is **not a medical device**. Do not make treatment decisions based only on this widget. Always confirm readings with your meter or official app, and follow your care team's guidance.
