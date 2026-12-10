# windpaper

Animated wallpaper for Windows 10/11: background windows (clock, calendar, task manager, terminals, settings) embedded into the desktop, behind icons. No browser.

## Features
- Backgrounds: WebGL scenes (clouds, aurora, nebula, light, ink, sky) + 2D modes; per-mode colors, presets, speed, quality.
- Wallpaper mode: embedded into desktop (Progman/WorkerW), survives Win+D and explorer restart.
- Desktop windows: clock, calendar, task manager (real CPU/RAM/GPU/disk), CMD/PowerShell/bash, settings, editor.
- Window tint + visibility slider (0% = pure blur).
- Power saving: pauses when covered (GPU → 0), pause on fullscreen, eco/normal/high, 30–60 FPS.
- Tray (show/hide/quit), single instance, autostart, multi-monitor pick.

## Requirements
Windows 10/11, Rust (stable, MSVC), Node.js LTS, WebView2.

## Build
npm install
npm run dev      # first run compiles Rust, few minutes
npm run build    # exe: src-tauri/target/release/windppaper.exe (~10 MB, offline)

Toolchain: Rust (win.rustup.rs/x86_64), VS C++ Build Tools ("Desktop development with C++"), Node.js LTS.
Slow npm: Set-ExecutionPolicy RemoteSigned -Scope CurrentUser; npm config set registry https://registry.npmmirror.com

## Settings
%APPDATA%\com.windppaper.app\settings.json — colors, presets, layout, quality. Reset = delete file.

## Notes
- Set as wallpaper = embed behind icons; Normal mode = regular window.
- Freezes when fully covered, resumes automatically.
- Presets: Eco 30 FPS 0.5x / Normal 30 FPS 0.75x / High 60 FPS 1x.
- No audio — pure procedural animation.