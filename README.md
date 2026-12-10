# windppaper

Desktop wallpaper app for Windows 10/11: an **animated background with desktop windows** (clock, calendar, task manager, terminals, settings) that is embedded **into the desktop itself** (behind your icons, Win+D-proof) — Lively-style, no browser needed.

![icon](src-tauri/icons/128x128.png)

## Features

- **Animated backgrounds**: WebGL smoke + shader scenes (Clouds, Aurora, Nebula, Light flows, Ink, Sky) and 2D modes (random contours, wireframe cube, bounce). Per-mode colors, presets, speed and quality.
- **Real wallpaper mode**: the window is embedded into the desktop (Progman/WorkerW + watchdog), stays behind icons, survives Win+D and explorer restarts.
- **Desktop windows**: clock+date, calendar, task manager (real CPU/RAM/GPU/disk via sysinfo + PDH), CMD / PowerShell / bash terminals, settings, background editor.
- **Window color**: every widget window tints to any color, with a visibility slider (0% = pure blur).
- **Power saving**: occlusion detection (GPU drops to 0 when the desktop is covered), pause on fullscreen, eco/normal/high quality presets, 30-60 FPS limits, per-mode shader quality.
- **Tray icon** with Show/Hide/Quit, single-instance guard, autostart support.
- **Multi-monitor**: choose which monitor the wallpaper attaches to.

## Requirements

- Windows 10/11 (dual monitor works, tested on Win10)
- [Rust](https://rustup.rs/) (stable) with the MSVC toolchain
- [Node.js](https://nodejs.org/) (any recent LTS)
- WebView2 runtime (preinstalled on Win11, usually present on Win10)

## Build and run

```powershell
# 1. unzip the project, e.g. to E:\windppaper
cd E:\windppaper

# 2. install frontend deps (once)
npm install

# 3. dev mode (first run compiles Rust — takes a few minutes)
npm run dev

# 4. release build
npm run build
```

The exe ends up in `src-tauri/target/release/windppaper.exe` (~10 MB, fully offline).

### One-time toolchain setup

1. Rust: https://win.rustup.rs/x86_64 → run `rustup-init.exe` → Enter (default) → reopen the terminal.
2. **Microsoft Visual C++ Build Tools**: https://visualstudio.microsoft.com/visual-cpp-build-tools/ → tick "Desktop development with C++".
3. Node.js LTS: https://nodejs.org

If npm is slow:

```powershell
Set-ExecutionPolicy -ExecutionPolicy RemoteSigned -Scope CurrentUser
npm config set registry https://registry.npmmirror.com
```

## Settings storage

`C:\Users\<user>\AppData\Roaming\com.windppaper.app\settings.json` — all colors, presets, window layout and wallpaper quality. Reset = delete the file.

## Notes

- **Set as wallpaper** embeds the window into the desktop (behind icons). **Normal mode** returns it to a regular window.
- The wallpaper freezes when fully covered by another window (GPU → 0) and resumes automatically.
- Quality presets: Eco · 30 FPS · 0.5x / Normal · 30 FPS · 0.75x / High · 60 FPS · 1x. Shader scenes additionally reduce noise octaves on lower presets.
- This build has **no music/audio features** — the background is pure procedural animation.
