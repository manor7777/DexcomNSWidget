# Dexcom / Nightscout Desktop Widget

A small, always-on-top Windows widget that shows your latest glucose reading from **Dexcom Share** or a **Nightscout** site, with trend arrows, alarms, and optional pump data. Written in Rust, a native Win32 + Direct2D app with no runtime dependencies.

This is the Rust rewrite of the original VB.NET *DexcomNightscoutMonitor*. It reads the same settings file, so an existing configuration is picked up as-is.

## Screenshots

| Collapsed | Expanded |
| --- | --- |
| ![Collapsed widget](screenshots/widget.png) | ![Expanded widget](screenshots/widget-expanded.png) |

## Features

### Glucose data
- **Dexcom Share** support, with region selection and the same login flow as the official app.
- **Nightscout** support, with an optional API secret or token for private sites.
- Trend arrows and time since the last reading.
- Time in range (TIR) calculated from the last 24 hours of Nightscout data.

### Optional Nightscout extras
- Insulin on board (IOB) and carbs on board (COB), from device status with a Pebble endpoint fallback.
- Pump reservoir level, pump and phone battery, and sensor age.
- Insulin profile name, mapped from the AAPS insulin ID (e.g. Fiasp/Ultra-Rapid).
- Low reservoir warning banner, with a configurable threshold and a preview button.

### Alarms
- Four alarm levels: **Urgent low**, **Low**, **High**, and **Urgent high**.
- Each level can be turned on or off, and can use its own WAV or MP3 sound.
- Looping playback with a **Test** button for every sound.
- **Snooze** from the tray menu, with a configurable snooze length.
- Thresholds are validated so that urgent low < low < high < urgent high.

### Widget
- Frameless, draggable, always-on-top window, with an option to turn "always on top" off.
- Remembers its position. **Reset Window Position** brings it back if it ends up off-screen.
- Interface scale setting.
- Glucose in **mmol/L** or **mg/dL**. The unit is applied everywhere in the widget.
- Animated **Classy RGB Glow** behind the readings (Windows only).
- **Magnifier Lens** that zooms the text under the cursor.
- DWM (acrylic) styling where Windows supports it.

### System integration
- System tray icon with a context menu: Refresh Data, Settings, Snooze, Reset Window Position, Exit.
- **Start with Windows** (per-user, no admin rights needed).
- Single-instance guard, so the app cannot run twice.
- Credentials are stored with Windows DPAPI, tied to your Windows account.
- Errors are written to `error.log` in the data folder (capped at 512 KB).

## Requirements

- Windows 10 or Windows 11 (x64).
- A Dexcom Share account, a Nightscout site, or both.
- To build from source: a recent Rust toolchain with the `x86_64-pc-windows-msvc` target.

## Building

```powershell
cargo build --release
```

The executable is written to `target\release\dexns-viewer.exe`. The release profile uses LTO and a statically linked CRT, so the exe runs without the Visual C++ redistributable.

## Settings and data

Settings are stored in:

```
%APPDATA%\DexcomNightscoutMonitor\settings.json
```

Credentials are encrypted with DPAPI and cannot be read by another Windows user account. Settings from the original VB.NET app are read from the same location when no Rust settings file exists yet.

## Project layout

| File | Purpose |
| --- | --- |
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
