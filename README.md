<img src="src-tauri/icons/icon.png" align="right" width="350" alt="Windpaper logo" />

# Windpaper

Live wallpapers for Windows with widgets and WebGL backgrounds. Rust + Tauri.

README is relevant for version `v1.0.0`

<br clear="right"/>

## What it does

**Widgets on the wallpaper:** clock+date, calendar, system info, terminal (cmd/powershell/auto), settings, background. Each one has visibility, color, and blur controls.

**Modes:** starts as a normal app, goes to the desktop with one button.

**Layout:** auto-layout on — windows snap to a grid; off — drag and resize freely.

**Monitors & quality:** pick a monitor, three profiles — High (60fps, 1x), Normal (30fps, 0.75x), Eco (30fps, 0.5x).

**Optimization:** wallpaper is split into a 400-tile grid. If more than 90% is covered, the background pauses.

**Tray:** hide/show wallpaper, kill background processes.

## Backgrounds

10 of them: smoke waves, random, cube, bounce, clouds, aurora, nebula, light flows, ink, sky.

Each has color controls for most elements, 6 built-in presets, and saving your own (right-click a preset to store current colors). Background speed is adjustable too.

## Screenshots

<table>
<tr>
<td width="50%" valign="top" align="left">
<p align="center"><img src="/screenshots/1.jpg" width="100%" alt="Clans" /></p>
</ul>
</td>
<td width="50%" valign="top" align="left">
<p align="center"><img src="screenshots/2.jpg" width="100%" alt="Multimapping" /></p>
</ul>
</td>
</tr>
