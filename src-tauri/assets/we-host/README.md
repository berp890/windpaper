# webwallgl (Wallpaper Engine scene renderer)

- Source: https://github.com/oneincase/webwallgl
- npm package: `webwallgl@3.2.0`
- File used: `webwallgl.global.min.js` (UMD build, bundled with `mediabunny`)
- License: MIT (see `webwallgl.LICENSE`)

`scene-host.html` is Windpaper's own glue page. It is served from the asset
protocol in an isolated cross-origin iframe, receives `scene.pkg` bytes over
`postMessage` and mounts them with `WebWallGL.bytesSource()`.
