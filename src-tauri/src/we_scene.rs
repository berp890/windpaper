// Wallpaper Engine scene support.
//
// A scene is a folder with project.json + scene.pkg (or a .zip of those).
// Rendering happens in the WebView: the frontend loads a dedicated host page
// from the asset protocol (different origin) and passes the pkg bytes to the
// webwallgl renderer inside it. This module only does the filesystem part:
// pick a folder/zip, extract zips into <config>/we-scenes, read pkg/project
// bytes and ship the renderer host files into <config>/we-host.
//
// Host files are embedded into the binary so an app update always ships the
// matching renderer; they are (re)written to appdata because the asset
// protocol can only serve real files.

use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use tauri::Manager;

const HOST_HTML: &str = include_str!("../assets/we-host/scene-host.html");
const HOST_JS: &str = include_str!("../assets/we-host/webwallgl.global.min.js");
const HOST_JS_MARKER: &str = "/*__WEBWALLGL_JS__*/";

#[derive(Serialize)]
pub struct PickedScene {
    path: String,
    name: String,
    kind: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WeSceneInfo {
    /// Wallpaper root (contains scene.pkg or project.json + video).
    path: String,
    /// "folder" or "zip" — how the wallpaper was imported.
    kind: String,
    /// "scene" (scene.pkg rendered by webwallgl) or "video" (project.json
    /// with a plain video file, a WE video wallpaper).
    scene_type: String,
    title: String,
    pkg_path: Option<String>,
    video_path: Option<String>,
    web_path: Option<String>,
    project_path: Option<String>,
    preview_path: Option<String>,
}

fn sanitize_name(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    clean.trim_end_matches(['.', ' ']).trim().to_string()
}

fn path_hash(path: &str) -> String {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn scene_root(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("we-scenes");
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir failed: {}", e))?;
    Ok(dir)
}

fn read_project(dir: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(dir.join("project.json")).ok()?;
    serde_json::from_str(&text).ok()
}

fn project_str<'a>(project: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    project
        .get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
}

fn find_video_file(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if !path.is_file() {
            return None;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        matches!(ext.as_str(), "mp4" | "webm" | "mov" | "m4v" | "mkv").then_some(path)
    })
}

fn allow_asset_file(app: &tauri::AppHandle, path: &Path) {
    if let Ok(path) = path.canonicalize() {
        let _ = app.asset_protocol_scope().allow_file(path);
    }
}

/// Web wallpapers load an HTML page that pulls its scripts/styles/images with
/// relative paths, so the whole wallpaper folder must be readable by the asset
/// protocol (otherwise the page loads but every subresource is blocked).
fn allow_asset_dir(app: &tauri::AppHandle, dir: &Path) {
    if let Ok(path) = dir.canonicalize() {
        let _ = app.asset_protocol_scope().allow_directory(path, true);
    }
}

fn build_info(app: &tauri::AppHandle, dir: &Path, kind: &str) -> Result<WeSceneInfo, String> {
    let project = read_project(dir);
    let project_path = dir.join("project.json");

    // A scene uses scene.pkg; a WE "video" wallpaper has no pkg and points at
    // a plain video file in project.json ("file"); a WE "web" wallpaper points
    // at an HTML page. All share project.json. "application" (.exe) wallpapers
    // cannot be embedded and are rejected with a clear message.
    let proj_type = project
        .as_ref()
        .and_then(|p| project_str(p, "type"))
        .unwrap_or("")
        .to_lowercase();
    if proj_type == "application" {
        return Err(
            "Wallpaper Engine application (.exe) wallpapers are not supported".into(),
        );
    }
    let pkg = dir.join("scene.pkg");
    let pkg = pkg.is_file().then_some(pkg);
    let declared = project
        .as_ref()
        .and_then(|p| project_str(p, "file"))
        .map(|file| dir.join(file))
        .filter(|path| path.is_file());
    if let Some(d) = &declared {
        if d.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false)
        {
            return Err(
                "Wallpaper Engine application (.exe) wallpapers are not supported".into(),
            );
        }
    }
    let is_html = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| matches!(e.to_lowercase().as_str(), "html" | "htm"))
            .unwrap_or(false)
    };
    let is_video = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                matches!(
                    e.to_lowercase().as_str(),
                    "mp4" | "webm" | "mov" | "m4v" | "mkv" | "avi"
                )
            })
            .unwrap_or(false)
    };
    let mut web = declared
        .as_ref()
        .filter(|p| is_html(p))
        .cloned()
        .or_else(|| {
            if proj_type == "web" {
                ["index.html", "index.htm"]
                    .iter()
                    .map(|n| dir.join(n))
                    .find(|p| p.is_file())
            } else {
                None
            }
        });
    let _ = &mut web;
    // Only real video files count: scene projects declare "file": "scene.json",
    // which must never be handed to the <video> element.
    let mut video = declared
        .as_ref()
        .filter(|p| is_video(p))
        .cloned()
        .filter(|_| proj_type != "web");
    if pkg.is_none() && video.is_none() && web.is_none() {
        // Tolerate project.json without a usable "file" field: use the first
        // video in the folder (common when a zip was repacked by hand).
        video = find_video_file(dir);
    }
    if pkg.is_none() && video.is_none() && web.is_none() {
        if proj_type == "scene" || declared.is_some() {
            return Err(
                "scene.pkg was not found in the selected wallpaper folder (a scene project.json alone cannot be rendered — import the original Wallpaper Engine zip/folder with scene.pkg)"
                    .into(),
            );
        }
        return Err(
            "scene.pkg, an HTML page (web wallpaper) or a video file (project.json \"file\") was not found in the selected wallpaper"
                .into(),
        );
    }
    if let Some(video) = &video {
        allow_asset_file(app, video);
    }
    if let Some(web) = &web {
        allow_asset_dir(app, dir);
        allow_asset_file(app, web);
    }

    let scene_type = if pkg.is_some() {
        "scene"
    } else if web.is_some() {
        "web"
    } else {
        "video"
    };
    let fallback = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "Wallpaper Engine wallpaper".into());
    let title = project
        .as_ref()
        .and_then(|p| project_str(p, "title"))
        .map(str::to_string)
        .unwrap_or(fallback);

    // project.json "preview" is preview.jpg for video wallpapers and often
    // preview.gif for scenes. Keep the old preview.gif fallback.
    let preview = project
        .as_ref()
        .and_then(|p| project_str(p, "preview"))
        .map(|p| dir.join(p))
        .filter(|p| p.is_file())
        .or_else(|| {
            ["preview.gif", "preview.jpg", "preview.png", "preview.webp"]
                .iter()
                .map(|name| dir.join(name))
                .find(|p| p.is_file())
        });

    Ok(WeSceneInfo {
        path: dir.to_string_lossy().to_string(),
        kind: kind.to_string(),
        scene_type: scene_type.to_string(),
        title,
        pkg_path: pkg.map(|p| p.to_string_lossy().to_string()),
        video_path: video.map(|p| p.to_string_lossy().to_string()),
        web_path: web.map(|p| p.to_string_lossy().to_string()),
        project_path: project_path
            .is_file()
            .then(|| project_path.to_string_lossy().to_string()),
        preview_path: preview.map(|p| p.to_string_lossy().to_string()),
    })
}

/// Native folder dialog for a Wallpaper Engine wallpaper (scene.pkg or video).
#[tauri::command]
pub async fn pick_we_scene_folder() -> Option<PickedScene> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose a Wallpaper Engine wallpaper folder")
        .pick_folder()
        .await
        .map(|f| {
            let p = f.path().to_path_buf();
            PickedScene {
                path: p.to_string_lossy().to_string(),
                name: p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "scene".into()),
                kind: "folder".into(),
            }
        })
}

/// Native file dialog for a zipped Wallpaper Engine wallpaper.
#[tauri::command]
pub async fn pick_we_scene_zip() -> Option<PickedScene> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose a zipped Wallpaper Engine wallpaper")
        .add_filter("Wallpaper Engine wallpaper (*.zip)", &["zip"])
        .pick_file()
        .await
        .map(|f| {
            let p = f.path().to_path_buf();
            PickedScene {
                path: p.to_string_lossy().to_string(),
                name: p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "scene".into()),
                kind: "zip".into(),
            }
        })
}

/// Validate / re-open a previously chosen wallpaper folder.
#[tauri::command]
pub fn we_scene_info(app: tauri::AppHandle, path: String) -> Result<WeSceneInfo, String> {
    let dir = PathBuf::from(&path);
    if !dir.is_dir() {
        return Err("Wallpaper folder no longer exists".into());
    }
    build_info(&app, &dir, "folder")
}

/// Import a wallpaper folder or .zip. Zips are extracted into <config>/we-scenes
/// and stay there (the original zip can be moved or deleted afterwards).
#[tauri::command]
pub fn import_we_scene(app: tauri::AppHandle, src_path: String) -> Result<WeSceneInfo, String> {
    let src = PathBuf::from(&src_path);
    if src.is_dir() {
        return build_info(&app, &src, "folder");
    }
    if !src.is_file() {
        return Err(format!("Path not found: {}", src_path));
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext != "zip" {
        return Err("Choose a scene folder or a .zip archive".into());
    }

    let base = scene_root(&app)?;
    let stem = src
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "scene".into());
    let dir_name = format!("{}-{}", sanitize_name(&stem), &path_hash(&src_path)[..8]);
    let dest = base.join(&dir_name);

    // Re-importing the same zip replaces the extracted copy.
    if dest.exists() {
        std::fs::remove_dir_all(&dest)
            .map_err(|e| format!("failed to replace the old scene copy: {}", e))?;
    }
    std::fs::create_dir_all(&dest).map_err(|e| format!("mkdir failed: {}", e))?;

    let file = std::fs::File::open(&src).map_err(|e| format!("open zip: {}", e))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("not a valid zip: {}", e))?;
    archive
        .extract(&dest)
        .map_err(|e| format!("unzip failed: {}", e))?;

    // Some archives wrap everything in a top-level folder (and may also carry
    // PDFs/readmes next to it), so try the root first, then every subfolder.
    if let Ok(info) = build_info(&app, &dest, "zip") {
        return Ok(info);
    }
    let dirs: Vec<PathBuf> = std::fs::read_dir(&dest)
        .map_err(|e| format!("read dir: {}", e))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    for dir in dirs {
        if let Ok(info) = build_info(&app, &dir, "zip") {
            return Ok(info);
        }
    }
    Err("No Wallpaper Engine wallpaper found in the zip: expected scene.pkg or project.json with a video or HTML (web) file".into())
}

/// Delete an imported wallpaper copy from <config>/we-scenes. Only paths
/// inside that root are accepted, so a corrupted settings entry can never
/// delete an arbitrary folder. Idempotent: a missing folder is not an error.
#[tauri::command]
pub fn delete_we_scene(app: tauri::AppHandle, path: String) -> Result<(), String> {
    let root = scene_root(&app)?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let dir = PathBuf::from(&path);
    let dir = match dir.canonicalize() {
        Ok(dir) => dir,
        Err(_) => return Ok(()),
    };
    // Only our own extracted copies may be removed. Legacy folder imports point
    // at the user's original scene folder; deleting such an entry must never
    // touch it, so outside the root this is simply a no-op.
    if dir == root {
        return Err("Invalid wallpaper path".into());
    }
    if !dir.starts_with(&root) {
        return Ok(());
    }
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("delete failed: {}", e))?;
    }
    // Zip imports extract into <root>/<stem>-<hash>/<subfolder>. Removing the
    // wallpaper folder leaves an empty wrapper directory behind; drop it too
    // when nothing else is stored there.
    if let Some(parent) = dir.parent() {
        if parent != root && parent.starts_with(&root) {
            if let Ok(mut entries) = std::fs::read_dir(parent) {
                if entries.next().is_none() {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
    }
    Ok(())
}

/// scene.pkg bytes for the WebView renderer (returned as an ArrayBuffer).
#[tauri::command]
pub fn read_we_scene_pkg(path: String) -> Result<tauri::ipc::Response, String> {
    let p = PathBuf::from(&path);
    if p.file_name().and_then(|n| n.to_str()) != Some("scene.pkg") {
        return Err("not a scene.pkg file".into());
    }
    if !p.is_file() {
        return Err("scene.pkg is missing".into());
    }
    let bytes = std::fs::read(&p).map_err(|e| format!("read failed: {}", e))?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// project.json parsed for the renderer (title/properties/type).
#[tauri::command]
pub fn read_we_scene_project(path: String) -> Result<serde_json::Value, String> {
    let p = PathBuf::from(&path);
    if p.file_name().and_then(|n| n.to_str()) != Some("project.json") {
        return Err("not a project.json file".into());
    }
    let text = std::fs::read_to_string(&p).map_err(|e| format!("read failed: {}", e))?;
    serde_json::from_str(&text).map_err(|e| format!("invalid project.json: {}", e))
}

/// preview.gif bytes for the scene settings card.
#[tauri::command]
pub fn read_we_scene_preview(path: String) -> Result<tauri::ipc::Response, String> {
    let p = PathBuf::from(&path);
    let ok = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| matches!(e.to_lowercase().as_str(), "gif" | "png" | "jpg" | "jpeg" | "webp"))
        .unwrap_or(false);
    if !ok {
        return Err("unsupported preview format".into());
    }
    let bytes = std::fs::read(&p).map_err(|e| format!("read failed: {}", e))?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Path to the renderer host page (served through the asset protocol).
/// The host page and the renderer UMD are embedded in the binary and combined
/// into ONE self-contained HTML file: no subresource requests are made from the
/// asset-protocol iframe, which keeps it working regardless of MIME/CORS rules.
#[tauri::command]
pub fn we_scene_host_path(app: tauri::AppHandle) -> Result<String, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("we-host");
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir failed: {}", e))?;

    let html = dir.join("scene-host.html");
    if !HOST_HTML.contains(HOST_JS_MARKER) {
        return Err("host template is missing the renderer marker".into());
    }
    let combined = HOST_HTML.replace(HOST_JS_MARKER, HOST_JS);

    // The file is ~1.1 MB; rewriting it is cheap and guarantees the host page
    // and the renderer always come from the same binary.
    std::fs::write(&html, combined).map_err(|e| format!("write host html: {}", e))?;

    Ok(html.to_string_lossy().to_string())
}
