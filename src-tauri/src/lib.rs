// Main module — commands for the JS side
use serde_json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use tauri::{AppHandle, Emitter, Manager};
use tokio::process::Command;
use tokio::sync::Mutex;

// ===== Settings path (AppData on Windows) =====
// On Windows: C:\Users\<user>\AppData\Roaming\com.windppaper.app\settings.json
// On Mac:     ~/Library/Application Support/com.windppaper.app/settings.json
// On Linux:   ~/.config/com.windppaper.app/settings.json
fn settings_path(app: &AppHandle) -> std::path::PathBuf {
    let dir = app
        .path()
        .app_config_dir()
        .expect("failed to get the config folder");
    std::fs::create_dir_all(&dir).ok();
    dir.join("settings.json")
}

// ===== "Wallpaper mode" flag for restore after PC restart/autostart.
// Stored in a SEPARATE file (wallpaper-mode.json) so that save_settings from
// the frontend does not overwrite it: the frontend writes settings.json as a whole from its copy.
fn wallpaper_flag_path(app: &AppHandle) -> std::path::PathBuf {
    let dir = app
        .path()
        .app_config_dir()
        .expect("failed to get the config folder");
    std::fs::create_dir_all(&dir).ok();
    dir.join("wallpaper-mode.json")
}

fn persist_wallpaper_mode(app: &AppHandle, on: bool, monitor: Option<usize>) {
    let path = wallpaper_flag_path(app);
    let mut v = serde_json::json!({ "enabled": on });
    if let Some(m) = monitor {
        v["monitor"] = serde_json::json!(m);
    }
    std::fs::write(&path, serde_json::to_string(&v).unwrap_or_default()).ok();
}

fn saved_wallpaper_mode(app: &AppHandle) -> (bool, Option<usize>) {
    let path = wallpaper_flag_path(app);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .map(|v| {
            (
                v.get("enabled").and_then(|b| b.as_bool()).unwrap_or(false),
                v.get("monitor")
                    .and_then(|m| m.as_u64())
                    .map(|m| m as usize),
            )
        })
        .unwrap_or((false, None))
}

// ===== Сохранения =====
#[tauri::command]
fn load_settings(app: AppHandle) -> Result<serde_json::Value, String> {
    let path = settings_path(&app);
    if !path.exists() {
        return Ok(serde_json::json!({}));
    }
    let content = std::fs::read_to_string(&path).map_err(|e| format!("read error: {}", e))?;
    let data: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("parse error: {}", e))?;
    Ok(data)
}

#[tauri::command]
fn save_settings(
    app: AppHandle,
    state: serde_json::Value,
    source: Option<String>,
) -> Result<(), String> {
    let path = settings_path(&app);
    let pretty =
        serde_json::to_string_pretty(&state).map_err(|e| format!("serialize error: {}", e))?;
    std::fs::write(&path, pretty).map_err(|e| format!("write error: {}", e))?;
    // The settings window edits the same file while the desktop window keeps
    // running. Both sides listen for this event and ignore their own writes, so
    // a change made in one window is applied live in the other.
    let _ = app.emit(
        "wp-settings-changed",
        serde_json::json!({
            "source": source.unwrap_or_else(|| "main".to_string()),
            "state": state,
        }),
    );
    Ok(())
}

/// Merge a PARTIAL state into settings.json. Used by the control center so it
/// never has to rewrite (and therefore never clobbers) fields it does not own,
/// such as the saved desktop-window positions.
#[tauri::command]
fn save_settings_patch(app: AppHandle, patch: serde_json::Value) -> Result<(), String> {
    let path = settings_path(&app);
    let mut state = if path.exists() {
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .unwrap_or_else(|| serde_json::json!({}))
    } else {
        serde_json::json!({})
    };
    {
        let dst = state
            .as_object_mut()
            .ok_or_else(|| "settings.json is not an object".to_string())?;
        let src = patch
            .as_object()
            .ok_or_else(|| "settings patch is not an object".to_string())?;
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let pretty =
        serde_json::to_string_pretty(&state).map_err(|e| format!("serialize error: {}", e))?;
    std::fs::write(&path, pretty).map_err(|e| format!("write error: {}", e))?;
    let _ = app.emit(
        "wp-settings-changed",
        serde_json::json!({ "source": "settings", "patch": patch }),
    );
    Ok(())
}

// ===== Custom backgrounds (files: video / webp-gif / html) =====
// Files are stored in <config>/backgrounds/<Name>/ — a COPY, not a link:
// if the original file is deleted, the background keeps working.
// On Windows: C:\Users\<user>\AppData\Roaming\com.windppaper.app\backgrounds\

#[derive(serde::Serialize)]
struct PickedFile {
    path: String,
    name: String,
}

#[derive(serde::Serialize)]
struct AddedBg {
    name: String,
    file: String,
    kind: String,
}

/// Native file open dialog (explorer) with an extension filter.
#[tauri::command]
async fn pick_background_file() -> Option<PickedFile> {
    rfd::AsyncFileDialog::new()
        .set_title("Choose a background file")
        .add_filter(
            "Backgrounds (video / webp / gif / html / Wallpaper Engine zip)",
            &["mp4", "webm", "mov", "m4v", "mkv", "webp", "gif", "png", "jpg", "jpeg", "html", "htm", "zip"],
        )
        .pick_file()
        .await
        .map(|f| {
            let p = f.path().to_path_buf();
            PickedFile {
                path: p.to_string_lossy().to_string(),
                name: p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "New background".into()),
            }
        })
}

/// Root folder with custom background files (created on demand).
#[tauri::command]
fn custom_bg_root(app: AppHandle) -> Result<String, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("backgrounds");
    let _ = std::fs::create_dir_all(&dir);
    Ok(dir.to_string_lossy().to_string())
}

/// Windows-illegal folder characters + trailing dots/spaces quirk
fn sanitize_bg_name(name: &str) -> String {
    let clean: String = name
        .trim()
        .chars()
        .map(|c| if "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    clean.trim_end_matches(['.', ' ']).trim().to_string()
}

/// Copy the picked file into <config>/backgrounds/<Name>/ and return its
/// metadata. Name is sanitized for Windows folder names; an existing folder
/// with the same name is overwritten (re-adding the same name = replace).
#[tauri::command]
fn add_custom_background(app: AppHandle, name: String, src_path: String) -> Result<AddedBg, String> {
    let clean = sanitize_bg_name(&name);
    if clean.is_empty() {
        return Err("Name is empty".into());
    }
    let src = std::path::PathBuf::from(&src_path);
    if !src.is_file() {
        return Err(format!("Source file not found: {}", src_path));
    }
    let file_name = match src.file_name() {
        Some(f) => f.to_os_string(),
        None => return Err("Source path has no file name".into()),
    };
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("backgrounds")
        .join(&clean);
    std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir failed: {}", e))?;
    std::fs::copy(&src, dir.join(&file_name)).map_err(|e| format!("copy failed: {}", e))?;
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let kind = match ext.as_str() {
        "mp4" | "webm" | "mov" | "m4v" | "mkv" => "video",
        "webp" | "gif" | "png" | "jpg" | "jpeg" => "image",
        _ => "html",
    };
    Ok(AddedBg {
        name: clean,
        file: file_name.to_string_lossy().to_string(),
        kind: kind.into(),
    })
}

/// Delete a custom background: removes the whole <config>/backgrounds/<Name>/
/// folder together with the copied file. Built-in backgrounds exist only in
/// the JS state and never reach this command (the UI hides the button for
/// them). Idempotent: a missing folder is not an error.
#[tauri::command]
fn delete_custom_background(app: AppHandle, name: String) -> Result<(), String> {
    let clean = sanitize_bg_name(&name);
    if clean.is_empty() {
        return Err("Name is empty".into());
    }
    let root = app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("backgrounds");
    let dir = root.join(&clean);
    // Sanitization already strips path separators; this is a second guard
    // so the joined path can never escape the backgrounds root.
    if !dir.starts_with(&root) {
        return Err("Invalid background name".into());
    }
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("delete failed: {}", e))?;
    }
    Ok(())
}

// ===== Терминал =====
struct TerminalState {
    stdin: Option<tokio::process::ChildStdin>,
    child: Option<tokio::process::Child>,
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

fn sessions() -> &'static Mutex<HashMap<u64, TerminalState>> {
    use std::sync::OnceLock;
    static S: OnceLock<Mutex<HashMap<u64, TerminalState>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

#[tauri::command]
async fn term_start(app: AppHandle, shell: Option<String>) -> Result<u64, String> {
    let shell_kind = shell.unwrap_or_else(|| {
        if cfg!(target_os = "windows") {
            "cmd".into()
        } else if std::path::Path::new("/bin/bash").exists() {
            "bash".into()
        } else {
            "sh".into()
        }
    });

    let (program, args): (String, Vec<String>) = match shell_kind.as_str() {
        "cmd" => {
            let sys_root =
                std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
            let cmd_path = format!("{}\\System32\\cmd.exe", sys_root);
            let path = if std::path::Path::new(&cmd_path).exists() {
                cmd_path
            } else {
                "cmd.exe".to_string()
            };
            (
                path,
                vec![
                    "/Q".to_string(),
                    "/K".to_string(),
                    "chcp 65001 >nul".to_string(),
                ],
            )
        }
        "powershell" | "pwsh" => {
            let sys_root =
                std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
            let ps_path = format!(
                "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
                sys_root
            );
            let path = if std::path::Path::new(&ps_path).exists() {
                ps_path
            } else {
                "powershell.exe".to_string()
            };
            let setup = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; [Console]::InputEncoding=[System.Text.Encoding]::UTF8; $OutputEncoding=[System.Text.Encoding]::UTF8";
            (
                path,
                vec![
                    "-NoLogo".to_string(),
                    "-NoExit".to_string(),
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    setup.to_string(),
                ],
            )
        }
        "bash" => ("/bin/bash".to_string(), vec!["-i".to_string()]),
        "sh" => ("/bin/sh".to_string(), vec!["-i".to_string()]),
        other => return Err(format!("unknown shell: {}", other)),
    };

    eprintln!(
        "[term_start] launching {} {:?} (shell={})",
        program, args, shell_kind
    );

    // CREATE_NO_WINDOW (0x08000000): в release-сборке у процесса НЕТ
    // родительской консоли (запуск из Проводника/автозапуска, не из npm run
    // dev) — Windows создаёт для cmd.exe/powershell.exe НОВОЕ КОНСОЛЬНОЕ
    // ОКНО поверх стола. Терминал в обоях при этом всё равно работает через
    // piped stdin/stdout/stderr — окно консоли никому не нужно, гасим его.
    let mut cmd_builder = Command::new(&program);
    cmd_builder.args(&args);
    // tokio::process::Command на Windows имеет СВОЙ inherent-метод
    // creation_flags (без std-трейта CommandExt — тот для std::process::Command)
    #[cfg(windows)]
    cmd_builder.creation_flags(0x0800_0000);
    let mut child = cmd_builder
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            let msg = format!("spawn {}: {}", program, e);
            eprintln!("[term_start] ERROR: {}", msg);
            msg
        })?;

    let stdin = child.stdin.take().ok_or("no stdin")?;
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let stderr = child.stderr.take().ok_or("no stderr")?;

    let session_id = NEXT_SESSION.fetch_add(1, Ordering::SeqCst);
    eprintln!(
        "[term_start] session {} started (shell={})",
        session_id, shell_kind
    );

    {
        let mut map = sessions().lock().await;
        map.insert(
            session_id,
            TerminalState {
                stdin: Some(stdin),
                child: Some(child),
            },
        );
    }

    // Читаем stdout по байтам — prompt приходит мгновенно
    let app_clone = app.clone();
    let stdout_event = format!("term-stdout-{}", session_id);
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut reader = stdout;
        let mut buf = [0u8; 4096];
        let mut accum = String::new();
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    accum.push_str(&chunk);
                    while let Some(idx) = accum.find('\n') {
                        let line: String = accum.drain(..=idx).collect();
                        let _ =
                            app_clone.emit(&stdout_event, line.trim_end_matches('\r').to_string());
                    }
                    if accum.len() > 200 {
                        let _ = app_clone.emit(&stdout_event, accum.clone());
                        accum.clear();
                    }
                }
                Err(_) => break,
            }
        }
        if !accum.is_empty() {
            let _ = app_clone.emit(&stdout_event, accum);
        }
        let _ = app_clone.emit(&format!("term-exit-{}", session_id), ());
    });

    let app_clone2 = app.clone();
    let stderr_event = format!("term-stderr-{}", session_id);
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut reader = stderr;
        let mut buf = [0u8; 4096];
        let mut accum = String::new();
        loop {
            match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    accum.push_str(&chunk);
                    while let Some(idx) = accum.find('\n') {
                        let line: String = accum.drain(..=idx).collect();
                        let _ =
                            app_clone2.emit(&stderr_event, line.trim_end_matches('\r').to_string());
                    }
                    if accum.len() > 200 {
                        let _ = app_clone2.emit(&stderr_event, accum.clone());
                        accum.clear();
                    }
                }
                Err(_) => break,
            }
        }
        if !accum.is_empty() {
            let _ = app_clone2.emit(&stderr_event, accum);
        }
    });

    Ok(session_id)
}

#[tauri::command]
async fn term_write(session_id: u64, data: String) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let mut map = sessions().lock().await;
    let state = map
        .get_mut(&session_id)
        .ok_or_else(|| format!("session {} not found", session_id))?;
    let stdin = state.stdin.as_mut().ok_or("stdin closed")?;
    stdin
        .write_all(data.as_bytes())
        .await
        .map_err(|e| format!("write error: {}", e))?;
    Ok(())
}

#[tauri::command]
async fn term_kill(session_id: u64) -> Result<(), String> {
    let mut map = sessions().lock().await;
    if let Some(mut state) = map.remove(&session_id) {
        state.stdin.take();
        if let Some(mut child) = state.child.take() {
            let _ = child.kill().await;
        }
    }
    Ok(())
}

#[tauri::command]
fn get_os_info() -> serde_json::Value {
    serde_json::json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "shell": if cfg!(target_os = "windows") { "cmd" } else if std::path::Path::new("/bin/bash").exists() { "bash" } else { "sh" }
    })
}

#[tauri::command]
fn get_cwd() -> String {
    std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| {
            if cfg!(target_os = "windows") {
                "C:\\".to_string()
            } else {
                "/".to_string()
            }
        })
}

// ===== GPU-нагрузка через PDH (те же счетчики, что показывает Диспетчер
// задач Windows: "\GPU Engine(*)\Utilization Percentage"). Запрос открывается
// ОДИН раз и живет до конца процесса: PDH считает скорость по двум последним
// семплам, поэтому на каждый вызов достаточно собрать еще один семпл.
#[cfg(windows)]
fn gpu_usage_percent() -> Option<f64> {
    use std::sync::Mutex;
    use windows_sys::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
        PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W,
        PDH_FMT_DOUBLE, PDH_MORE_DATA,
    };
    // PDH_HQUERY/PDH_HCOUNTER в windows-sys 0.59 — это isize (PDH-хендлы).
    // Mutex сериализует вызовы (окон таск-менеджера может быть несколько, а
    // PDH-запрос не потокобезопасен).
    static GPU: Mutex<Option<(isize, isize)>> = Mutex::new(None);

    let mut guard = GPU.lock().ok()?;
    let (q, cnt) = match *guard {
        Some((q, c)) => (q, c),
        None => unsafe {
            let mut q: isize = 0;
            if PdhOpenQueryW(std::ptr::null(), 0, &mut q) != 0 {
                return None;
            }
            let path: Vec<u16> = "\\GPU Engine(*)\\Utilization Percentage\0"
                .encode_utf16()
                .collect();
            let mut c: isize = 0;
            if PdhAddEnglishCounterW(q, path.as_ptr(), 0, &mut c) != 0 {
                PdhCloseQuery(q);
                return None;
            }
            *guard = Some((q, c));
            (q, c)
        },
    };
    unsafe {
        if PdhCollectQueryData(q) != 0 {
            return None;
        }
        let mut size = 0u32;
        let mut count = 0u32;
        // Первый проход — узнать размер буфера: при нулевом размере PDH вернет
        // PDH_MORE_DATA и запишет требуемый размер в size. Если вернется не
        // PDH_MORE_DATA (например PDH_INVALID_DATA на первом семпл счетчика
        // скорости — нужно два семпла) — просто None, на следующем вызове
        // через секунду данные уже будут.
        let st = PdhGetFormattedCounterArrayW(
            cnt,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            std::ptr::null_mut(),
        );
        if st != PDH_MORE_DATA || size == 0 {
            return None;
        }
        // Буфер байтов size с выравниванием 8 (u64): внутри — массив
        // PDH_FMT_COUNTERVALUE_ITEM_W (по count элементов), имена инстансов
        // лежат в хвосте того же буфера и нам не нужны — суммируем всё.
        let mut buf: Vec<u64> = vec![0u64; (size as usize + 7) / 8];
        let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        if PdhGetFormattedCounterArrayW(
            cnt,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            items,
        ) != 0
        {
            return None;
        }
        let mut total = 0f64;
        for i in 0..count as usize {
            let v = (*items.add(i)).FmtValue.Anonymous.doubleValue;
            if v.is_finite() && v > 0.0 {
                total += v;
            }
        }
        Some(total.min(100.0))
    }
}

#[cfg(not(windows))]
fn gpu_usage_percent() -> Option<f64> {
    None
}

// ===== Реальные системные характеристики =====
#[tauri::command]
fn get_system_info() -> serde_json::Value {
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration, Instant};
    use sysinfo::{Components, Disks, Networks, System};

    // ОДИН System на процесс. Загрузка CPU в sysinfo — разница между двумя
    // ПОСЛЕДНИМИ замерами refresh_cpu_usage(): новый System::new_all() на
    // каждый вызов мерил загрузку за время собственного создания и показывал
    // 80-90% вместо честных ~25% (как в Диспетчере задач). Замер не чаще
    // раза в 800мс: окна таск-менеджера опрашивают раз в секунду, лишние
    // вызовы просто читают последнее значение.
    static SYS: StdMutex<Option<(System, Instant)>> = StdMutex::new(None);
    let (cpu_usage, cpu_count, cpu_name, cpu_freq, total_ram, used_ram, total_swap, used_swap) = {
        let mut guard = SYS.lock().unwrap_or_else(|e| e.into_inner());
        let (sys, last) = guard.get_or_insert_with(|| {
            let mut s = System::new();
            s.refresh_cpu_usage(); // первый замер — база, значения будут со следующего вызова
            s.refresh_memory();
            (s, Instant::now())
        });
        if last.elapsed() >= Duration::from_millis(800) {
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            *last = Instant::now();
        }
        let cpus = sys.cpus();
        (
            sys.global_cpu_usage(),
            cpus.len(),
            cpus.first()
                .map(|c| c.brand().to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            cpus.first().map(|c| c.frequency()).unwrap_or(0),
            sys.total_memory(),
            sys.used_memory(),
            sys.total_swap(),
            sys.used_swap(),
        )
    };
    let ram_percent = if total_ram > 0 {
        (used_ram as f64 / total_ram as f64 * 100.0).round() as u32
    } else {
        0
    };

    let disks = Disks::new_with_refreshed_list();
    let disk_list: Vec<serde_json::Value> = disks
        .list()
        .iter()
        .map(|d| {
            let total = d.total_space();
            let free = d.available_space();
            let used = total.saturating_sub(free);
            let percent = if total > 0 {
                (used as f64 / total as f64 * 100.0).round() as u32
            } else {
                0
            };
            serde_json::json!({
                "name": d.name().to_string_lossy().to_string(),
                "mount_point": d.mount_point().to_string_lossy().to_string(),
                "file_system": d.file_system().to_string_lossy().to_string(),
                "total_bytes": total,
                "free_bytes": free,
                "used_bytes": used,
                "percent": percent
            })
        })
        .collect();

    let main_disk = disk_list.first().cloned().unwrap_or(serde_json::json!({}));

    let networks = Networks::new_with_refreshed_list();
    let net_list: Vec<serde_json::Value> = networks
        .list()
        .iter()
        .map(|(name, data)| {
            serde_json::json!({
                "name": name.to_string(),
                "rx_bytes": data.received(),
                "tx_bytes": data.transmitted()
            })
        })
        .collect();

    let components = Components::new_with_refreshed_list();
    let temps: Vec<serde_json::Value> = components
        .iter()
        .map(|c| {
            serde_json::json!({
                "label": c.label().to_string(),
                "temperature": c.temperature(),
                "max": c.max(),
                "critical": c.critical().unwrap_or(f32::NAN)
            })
        })
        .collect();

    let uptime = System::uptime();
    let hostname = System::host_name().unwrap_or_else(|| "unknown".into());
    let os_version = System::long_os_version().unwrap_or_else(|| "unknown".into());

    let gpu_percent = gpu_usage_percent();

    serde_json::json!({
        "cpu": {
            "usage": cpu_usage,
            "count": cpu_count,
            "name": cpu_name,
            "frequency_mhz": cpu_freq
        },
        "gpu": {
            "percent": gpu_percent
        },
        "ram": {
            "total_bytes": total_ram,
            "used_bytes": used_ram,
            "free_bytes": total_ram.saturating_sub(used_ram),
            "percent": ram_percent
        },
        "swap": {
            "total_bytes": total_swap,
            "used_bytes": used_swap
        },
        "disks": disk_list,
        "main_disk": main_disk,
        "networks": net_list,
        "temperatures": temps,
        "uptime_seconds": uptime,
        "hostname": hostname,
        "os_version": os_version,
        "kernel_version": System::kernel_version().unwrap_or_else(|| "unknown".into())
    })
}

#[tauri::command]
fn get_processes() -> serde_json::Value {
    use sysinfo::{ProcessRefreshKind, System};

    let mut sys = System::new();
    sys.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::everything(),
    );

    let mut procs: Vec<serde_json::Value> = sys.processes().iter().map(|(pid, process)| {
        let cpu = process.cpu_usage();
        let memory = process.memory();
        serde_json::json!({
            "pid": pid.as_u32(),
            "name": process.name().to_string_lossy().to_string(),
            "cpu_usage": cpu,
            "memory_bytes": memory,
            "command": process.cmd().iter().map(|s| s.to_string_lossy().to_string()).collect::<Vec<_>>().join(" ")
        })
    }).collect();

    procs.sort_by(|a, b| {
        let a_cpu = a["cpu_usage"].as_f64().unwrap_or(0.0);
        let b_cpu = b["cpu_usage"].as_f64().unwrap_or(0.0);
        b_cpu
            .partial_cmp(&a_cpu)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    procs.truncate(20);

    serde_json::json!({ "processes": procs })
}

// ===== Bluetooth-устройства и уровень заряда =====
// Список подключённых Bluetooth-устройств и заряд читаются напрямую через
// SetupAPI: Windows хранит уровень, полученный по HFP / GATT Battery Service,
// в PnP-свойстве PKEY_Bluetooth_Battery — это то же значение, что показывает
// «Параметры → Bluetooth». PowerShell не используется (на некоторых системах
// его PnP/WinRT-командлеты сломаны и молча возвращают пусто).
#[cfg(windows)]
#[tauri::command]
async fn get_bluetooth_devices() -> Result<serde_json::Value, String> {
    tokio::task::spawn_blocking(bluetooth::list_devices)
        .await
        .map_err(|e| format!("bluetooth task failed: {e}"))?
}

#[cfg(not(windows))]
#[tauri::command]
async fn get_bluetooth_devices() -> Result<serde_json::Value, String> {
    Ok(serde_json::json!([]))
}

// ===== Список мониторов (для выбора в настройках) =====
#[tauri::command]
fn list_monitors(app: AppHandle) -> Vec<serde_json::Value> {
    let monitors = app
        .webview_windows()
        .values()
        .next()
        .map(|w| w.available_monitors().unwrap_or_default())
        .unwrap_or_default();
    monitors
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let name = match m.name() {
                Some(s) => s.as_str().to_string(),
                None => format!("Monitor {}", i + 1),
            };
            serde_json::json!({
                "index": i,
                "name": name,
                "size": {
                    "width": m.size().width,
                    "height": m.size().height
                },
                "position": {
                    "x": m.position().x,
                    "y": m.position().y
                },
                "scale_factor": m.scale_factor()
            })
        })
        .collect()
}

// ===== Режим обоев — архитектура Lively Wallpaper =====
// Окно встраивается ВНУТРЬ рабочего стола (SetParent в WorkerW — тот же
// механизм, что у Lively и Wallpaper Engine):
//   1. шлем 0x052C в Progman -> shell создает WorkerW за слоем иконок;
//   2. наше окно получает WS_CHILD и парентится в этот WorkerW.
// Результат:
//   - Win+D скрывает только top-level окна, ДОЧЕРНИЕ окна оболочки он не
//     трогает — поэтому «обои» не исчезают вообще;
//   - окно не участвует в z-order приложений — панель задач и обычные окна
//     работают как обычно;
//   - иконки рабочего стола остаются ВИДНЫМИ (окно ниже слоя иконок).
// Клики: слой иконок (SHELLDLL_DefView) накрывает весь экран, поэтому
// физический ввод всегда достается оболочке. Ставим WH_MOUSE_LL /
// WH_KEYBOARD_LL и пересылаем события в дочернее окно WebView2 — так же
// делает Lively. Пересылаем ТОЛЬКО когда клик физически ушел в рабочий
// стол (проверка процесса и класса — безопасные вызовы). Никаких сообщений
// с указателями в чужой процесс: LVM_HITTEST из нашей памяти валил
// explorer (чёрный экран, обои пропадали после любого клика). Клавиатура
// пересылается только когда активен рабочий стол (чтобы буквы не
// дублировались в чужие приложения).
// Fallback: если встраивание не удалось — режим «поверх обоев, дно
// z-order» со страховкой через DWM-клоак (Win+D на Win10 клоакит окна) и
// молчаливыми ретраями встраивания раз в 2 секунды.
// Перезапуск explorer: WS_CHILD умирает вместе с WorkerW — приложение
// остается в трее, пересоздает главное окно и встраивает его заново.

mod we_scene;

#[cfg(windows)]
pub mod bluetooth;
#[cfg(windows)]
mod hid_battery;

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
    use windows_sys::Win32::Foundation::{BOOL, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_CLOAK, DWMWA_CLOAKED,
        DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        InvalidateRect, MapWindowPoints, RedrawWindow, ScreenToClient, UpdateWindow,
        RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    // Клавиатура/мышь: GetAsyncKeyState (состояние кнопок в хуке),
    // GetKeyboardLayout + ToUnicodeEx (пересылка клавиатуры с ПРАВИЛЬНОЙ
    // раскладкой — с раскладкой активного окна, а не потока webview)
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetKeyboardLayout, ToUnicodeEx, VK_CAPITAL, VK_CONTROL, VK_SHIFT,
    };

    pub type Hwnd = *mut core::ffi::c_void;

    pub static WALLPAPER_ON: AtomicBool = AtomicBool::new(false);
    /// true = окно встроено в рабочий стол (WorkerW/Progman), false = «дно z-order»
    pub static CHILD_MODE: AtomicBool = AtomicBool::new(false);
    pub static WATCHDOG_RUNNING: AtomicBool = AtomicBool::new(false);
    pub static OLD_WNDPROC: AtomicIsize = AtomicIsize::new(0);
    /// HWND, на котором сейчас установлен наш WndProc-хук
    pub static HOOK_HWND: AtomicIsize = AtomicIsize::new(0);
    /// HWND нашего окна и дочернего окна WebView2 (Chrome_WidgetWin_*)
    pub static WALL_HWND: AtomicIsize = AtomicIsize::new(0);
    pub static WEBVIEW_CHILD: AtomicIsize = AtomicIsize::new(0);
    /// true = первичное встраивание не удалось, watchdog ретраит раз в 2с
    pub static RETRY_EMBED: AtomicBool = AtomicBool::new(false);
    /// Прямоугольник монитора для повторного встраивания watchdog'ом
    pub static MON_X: AtomicIsize = AtomicIsize::new(0);
    pub static MON_Y: AtomicIsize = AtomicIsize::new(0);
    pub static MON_W: AtomicIsize = AtomicIsize::new(0);
    pub static MON_H: AtomicIsize = AtomicIsize::new(0);
    /// Время последней попытки встраивания (мс) и число неудач подряд.
    /// Ограничивают частоту попыток, чтобы не дёргать оболочку.
    pub static LAST_EMBED_MS: AtomicU64 = AtomicU64::new(0);
    pub static EMBED_FAILS: AtomicU64 = AtomicU64::new(0);
    /// Момент последней пересылки WM_MOUSEMOVE (мс) — троттлинг: каждый
    /// пересыл это hit-test и пересчёт hover в Chromium, на слабых CPU
    /// спам движений дёргал курсор и перетаскивание окон.
    static LAST_FWD_MS: AtomicU64 = AtomicU64::new(0);
    /// HWND родителя, в который окно ФАКТИЧЕСКИ встроено (spawned WorkerW или
    /// Progman). Watchdog сверяет с ним текущий GetParent: если shell выкинул
    /// окно из рабочего стола или парент умер — тихо переприкрепляем.
    pub static EMBED_PARENT: AtomicIsize = AtomicIsize::new(0);
    /// 0x052C шлём не более одного раза за сессию обоев: повторная отправка
    /// может пересоздать spawned WorkerW и обрушить уже встроенное окно.
    static MSG_052C_SENT: AtomicBool = AtomicBool::new(false);
    /// Корни оболочки (Progman и хозяин слоя иконок) для БЫСТРОЙ проверки в
    /// хуках мыши: вместо GetClassNameW на каждое движение — два сравнения.
    pub static SHELL_ROOT_PROGMAN: AtomicIsize = AtomicIsize::new(0);
    pub static SHELL_ROOT_HOST: AtomicIsize = AtomicIsize::new(0);
    /// true = идет штатный выход (Выход в трее): Destroyed-событие не должно
    /// пересоздавать окно.
    pub static APP_QUITTING: AtomicBool = AtomicBool::new(false);
    /// Рендер обоев на паузе: рабочий стол полностью закрыт активным окном
    /// (экономия GPU, как «pause on fullscreen app» у Lively).
    pub static RENDER_PAUSED: AtomicBool = AtomicBool::new(false);
    /// Окно спрятано ПОЛЬЗОВАТЕЛЕМ через трей («Скрыть»). Сторож и
    /// occlusion-сторож его обратно не показывают и паузу не снимают до
    /// «Показать». Режим обоев при этом НЕ выключается.
    pub static HIDDEN_BY_USER: AtomicBool = AtomicBool::new(false);
    /// Сколько тиков подряд (по 500мс) рабочий стол полностью закрыт.
    static COVERED_TICKS: AtomicU64 = AtomicU64::new(0);
    /// «Скрыть» из режима обоев: окно открепляется от стола и прячется в трей
    /// (стол становится обычным). При «Показать» режим обоев включается
    /// обратно — окно встраивается заново на сохраненном мониторе.
    pub static RESTORE_WALLPAPER_ON_SHOW: AtomicBool = AtomicBool::new(false);
    /// Монитор последнего включения режима обоев (-1 = монитор по умолчанию).
    pub static LAST_WALLPAPER_MONITOR: AtomicIsize = AtomicIsize::new(-1);
    /// Интерактивные зоны окон приложения (clock/task manager/settings,
    /// всплывающие панели) в ФИЗИЧЕСКИХ экранных координатах. Заполняет JS
    /// через set_interactive_rects. Низкоуровневый хук мыши пересылает в
    /// webview клики/колесо ТОЛЬКО по зонам: клики вне зон уходят слою
    /// иконок как есть — иконки двигаются без заеданий (Chromium больше не
    /// перехватывает capture у listview посреди перетаскивания иконки).
    pub static INTERACTIVE_RECTS: std::sync::Mutex<Vec<(i32, i32, i32, i32)>> =
        std::sync::Mutex::new(Vec::new());
    /// Последний WM_LBUTTONDOWN ушёл в НАШЕ окно (клик попал в интерактивную
    /// зону приложения и был съеден на LL-хуке — DefView его не получил).
    /// Флаг нужен, чтобы:
    ///  1) Съесть и WM_LBUTTONUP — иначе DefView получил бы «подвисший» UP
    ///     без DOWN и начинал бы выделение/марку без причины.
    ///  2) Не съедать UP от drag'а иконки (DOWN был в DefView, LMB_IN_APP=false)
    ///     — иначе DefView не завершит перетаскивание иконки и она «застрянет».
    ///  3) Знать, что курсор в активном drag'е приложения, и не пытаться
    ///     дублировать клик в target_webview ещё раз.
    static LMB_IN_APP: AtomicBool = AtomicBool::new(false);
    /// Аналог LMB_IN_APP для правой кнопки: DOWN был съеден на хуке (клик
    /// попал в интерактивную зону приложения) — тогда UP тоже съедаем и
    /// пересылаем в webview. Иначе DefView получил бы пару DOWN/UP и открыл
    /// бы СВОЕ меню рабочего стола («Вид/Сортировка») поверх приложения.
    static RMB_IN_APP: AtomicBool = AtomicBool::new(false);

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Сброс счётчиков встраивания (при включении режима обоев)
    pub fn reset_embed_state() {
        LAST_EMBED_MS.store(0, Ordering::SeqCst);
        EMBED_FAILS.store(0, Ordering::SeqCst);
        MSG_052C_SENT.store(false, Ordering::SeqCst);
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn get_class_name(hwnd: Hwnd) -> String {
        if hwnd.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 128];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), 128);
        if n <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..n as usize])
    }

    // Свой WndProc. В режиме обоев перехватываем только:
    //  - WM_NCCALCSIZE -> клиентская область = весь прямоугольник окна (0 границ);
    //  - SC_MINIMIZE -> не сворачиваемся (Win+M и подобное).
    // Больше НИЧЕГО не блокируем: перехват z-order путал оболочку, из-за чего
    // глючили панель задач и обычные окна. Вместо борьбы с системой watchdog
    // мягко возвращает окно на место (см. ensure_visible_at_bottom).
    pub unsafe extern "system" fn wallpaper_wndproc(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if WALLPAPER_ON.load(Ordering::SeqCst) {
            if msg == WM_NCCALCSIZE && wparam != 0 {
                return 0; // ноль границ: клиент = окно = прямоугольник монитора
            }
            if msg == WM_SYSCOMMAND && (wparam & 0xFFF0) == SC_MINIMIZE as usize {
                return 0; // не сворачиваемся
            }
        }
        let old = OLD_WNDPROC.load(Ordering::SeqCst);
        if old != 0 {
            let prev: WNDPROC = std::mem::transmute(old);
            CallWindowProcW(prev, hwnd, msg, wparam, lparam)
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    /// Подмена WndProc. Ставится на КАЖДОЕ новое главное окно: после
    /// пересоздания окна (перезапуск explorer) OLD_WNDPROC должен указывать
    /// на wndproc УЖЕ НОВОГО окна, поэтому храним HOOK_HWND.
    pub unsafe fn install_hook(hwnd: Hwnd) {
        if HOOK_HWND.load(Ordering::SeqCst) == hwnd as isize {
            return; // уже установлен именно на это окно
        }
        type Proc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;
        let hook: Proc = wallpaper_wndproc;
        let addr: isize = std::mem::transmute(hook);
        let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, addr);
        OLD_WNDPROC.store(old, Ordering::SeqCst);
        HOOK_HWND.store(hwnd as isize, Ordering::SeqCst);
        eprintln!("[wallpaper] wndproc hook installed");
    }

    /// Чистим ВСЕ биты рамки (невидимые границы WS_THICKFRAME давали полоску
    /// слева и сдвиг вправо) и задаем точный прямоугольник монитора в
    /// физических пикселях.
    pub unsafe fn apply_wallpaper_geometry(hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32) {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let clean = (style
            & !(WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX))
            | WS_POPUP;
        SetWindowLongPtrW(hwnd, GWL_STYLE, clean as isize);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y,
            w,
            h,
            SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
    }

    /// Опустить окно на дно z-order (за все окна, но над обоями рабочего стола)
    pub unsafe fn send_to_bottom(hwnd: Hwnd) {
        SetWindowPos(
            hwnd,
            1 as Hwnd,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }

    /// Вернуть обычный стиль окна с рамкой
    pub unsafe fn restore_window_style(hwnd: Hwnd) {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let restored = (style & !WS_POPUP) | WS_OVERLAPPEDWINDOW;
        SetWindowLongPtrW(hwnd, GWL_STYLE, restored as isize);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
    }

    /// Страховка: возвращаем окно на место, если система его тронула.
    /// В режиме «дно z-order» Win+D на Win10 НЕ прячет окна через ShowWindow —
    /// он «клоакит» их через DWM (IsWindowVisible при этом возвращает true!).
    /// В режиме WorkerW Win+D детей оболочки не трогает — там только
    /// проверяем парента и видимость, DWM-shell-детей НЕ трогаем.
    pub unsafe fn ensure_wallpaper_state(hwnd: Hwnd, _app: &tauri::AppHandle) {
        let child_mode = CHILD_MODE.load(Ordering::SeqCst);

        if child_mode {
            // Окно уничтожено (explorer перезапустился и снёс дерево — WS_CHILD
            // умирает вместе с родителем). WALLPAPER_ON НЕ выключаем: приложение
            // остаётся жить и пересоздаёт окно (см. recreate_main_window).
            if hwnd.is_null() || IsWindow(hwnd) == 0 {
                if CHILD_MODE.swap(false, Ordering::SeqCst) {
                    eprintln!(
                        "[wallpaper] окно уничтожено (explorer перезапустился?) — пересоздаю"
                    );
                }
                return;
            }

            // 1) Парент умер/отвалился (перезапуск explorer) ЛИБО окно висит
            //    не на том родителе, куда встраивали (shell выкинул) —
            //    переприкрепляем. Кулдаун 2с: редкие аккуратные попытки,
            //    никакого спама в shell.
            let parent = GetParent(hwnd);
            let want = EMBED_PARENT.load(Ordering::SeqCst) as Hwnd;
            let parent_ok =
                !parent.is_null() && IsWindow(parent) != 0 && !want.is_null() && parent == want;
            if !parent_ok {
                let now = now_ms();
                let last = LAST_EMBED_MS.load(Ordering::SeqCst);
                if last == 0 || now.saturating_sub(last) >= 2000 {
                    LAST_EMBED_MS.store(now, Ordering::SeqCst);
                    let mx = MON_X.load(Ordering::SeqCst) as i32;
                    let my = MON_Y.load(Ordering::SeqCst) as i32;
                    let mw = MON_W.load(Ordering::SeqCst) as i32;
                    let mh = MON_H.load(Ordering::SeqCst) as i32;
                    if mw > 0 && make_shell_child(hwnd, mx, my, mw, mh) {
                        // успех: try_embed уже обновил EMBED_PARENT и счётчики
                    } else {
                        let fails = EMBED_FAILS.fetch_add(1, Ordering::SeqCst) + 1;
                        if fails == 1 {
                            eprintln!(
                                "[wallpaper] повторное встраивание не удалось — пробую раз в 2с"
                            );
                        } else if fails == 30 {
                            // Хватит дёргать shell каждые 2с — уходим в
                            // резервный режим «дно z-order» с тихими ретраями.
                            CHILD_MODE.store(false, Ordering::SeqCst);
                            RETRY_EMBED.store(true, Ordering::SeqCst);
                            apply_wallpaper_geometry(hwnd, mx, my, mw, mh - 1);
                            send_to_bottom(hwnd);
                            eprintln!("[wallpaper] повторное встраивание не удалось 30 раз — режим «дно z-order»");
                        }
                    }
                }
            }
            // 2) Спрятали через ShowWindow (кроме случаев «рендер на паузе» и
            //    «скрыто пользователем через трей» — тогда окно скрыто
            //    НАМЕРЕННО, см. apply_render_pause / hide_main_window)
            if !RENDER_PAUSED.load(Ordering::SeqCst)
                && !HIDDEN_BY_USER.load(Ordering::SeqCst)
                && IsWindowVisible(hwnd) == 0
            {
                ShowWindow(hwnd, SW_SHOW);
            }
            // 3) Геометрия: окно обязано занимать РОВНО монитор. Shell может
            //    дорастянуть/пересоздать spawned WorkerW уже после нашего
            //    встраивания — тихо возвращаем окно на место. Без этого
            //    по краям оставались полосы обоев («недоливка»).
            //    ВАЖНО: GetWindowRect для ДОЧЕРНЕГО окна возвращает координаты
            //    относительно КЛИЕНТА родителя, а MON_* — экранные. Раньше они
            //    сравнивались напрямую: там, где клиент родителя не совпадает
            //    с (0,0) экрана (второй монитор слева/сверху/справа), проверка
            //    промахивалась КАЖДЫЙ тик и дёргала SetWindowPos c
            //    SWP_FRAMECHANGED раз в 500мс — каждое такое дёрганье
            //    перерисовывает окно под курсором и shell снова ставит
            //    стрелку: мигание курсора НА МЕСТЕ, без всякого движения.
            //    Теперь считаем смещение в ОБЕИХ трактовках координат
            //    (как есть и как parent-client → экран) и правим геометрию
            //    только если не совпала ни одна.
            let mx = MON_X.load(Ordering::SeqCst) as i32;
            let my = MON_Y.load(Ordering::SeqCst) as i32;
            let mw = MON_W.load(Ordering::SeqCst) as i32;
            let mh = MON_H.load(Ordering::SeqCst) as i32;
            let parent = GetParent(hwnd);
            if mw > 0 && !parent.is_null() && IsWindow(parent) != 0 {
                let mut r = RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if GetWindowRect(hwnd, &mut r) != 0 {
                    let raw_off = (r.left - mx).abs()
                        + (r.top - my).abs()
                        + (((r.right - r.left) - mw).abs() + ((r.bottom - r.top) - mh).abs());
                    let mut pts = [
                        POINT {
                            x: r.left,
                            y: r.top,
                        },
                        POINT {
                            x: r.right,
                            y: r.bottom,
                        },
                    ];
                    MapWindowPoints(parent, std::ptr::null_mut(), pts.as_mut_ptr(), 2);
                    let mapped_off = (pts[0].x - mx).abs()
                        + (pts[0].y - my).abs()
                        + (((pts[1].x - pts[0].x) - mw).abs()
                            + ((pts[1].y - pts[0].y) - mh).abs());
                    if raw_off.min(mapped_off) > 2 {
                        set_child_rect(hwnd, parent, mx, my, mw, mh);
                    }
                }
            }
            // 4) Обновляем кэш HWND WebView2 (его дети могут пересоздаться)
            find_webview_child();
        } else {
            // Fallback-режим (дно z-order): DWM-клоакинг актуален только тут.
            // В WorkerW-режиме НЕ трогаем DWM у shell-детей — это лишний раз
            // дёргает DWM/shell.
            if IsWindow(hwnd) != 0 {
                let mut cloaked: u32 = 0;
                let hr = DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED as u32,
                    (&mut cloaked as *mut u32) as *mut core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
                if hr == 0 && cloaked != 0 {
                    let zero: u32 = 0;
                    DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_CLOAK as u32,
                        (&zero as *const u32) as *const core::ffi::c_void,
                        std::mem::size_of::<u32>() as u32,
                    );
                    eprintln!("[wallpaper] снят DWM-клоак (Win+D вернул обои)");
                }

                // Повторные попытки встроиться в рабочий стол, если первичная
                // не удалась (например, shell был занят/зомби-WorkerW). Раз в 2с,
                // максимум ~30 попыток, потом честно остаёмся в fallback.
                if RETRY_EMBED.load(Ordering::SeqCst) {
                    let now = now_ms();
                    let last = LAST_EMBED_MS.load(Ordering::SeqCst);
                    if last == 0 || now.saturating_sub(last) >= 2000 {
                        LAST_EMBED_MS.store(now, Ordering::SeqCst);
                        let mx = MON_X.load(Ordering::SeqCst) as i32;
                        let my = MON_Y.load(Ordering::SeqCst) as i32;
                        let mw = MON_W.load(Ordering::SeqCst) as i32;
                        let mh = MON_H.load(Ordering::SeqCst) as i32;
                        if mw > 0 && make_shell_child(hwnd, mx, my, mw, mh) {
                            RETRY_EMBED.store(false, Ordering::SeqCst);
                            eprintln!("[wallpaper] повторное встраивание удалось — обои встроены в рабочий стол");
                        } else {
                            let fails = EMBED_FAILS.fetch_add(1, Ordering::SeqCst) + 1;
                            if fails >= 30 {
                                RETRY_EMBED.store(false, Ordering::SeqCst);
                                EMBED_FAILS.store(0, Ordering::SeqCst);
                                eprintln!("[wallpaper] встраивание не удалось после 30 попыток — остаюсь в режиме «дно z-order»");
                            }
                        }
                    }
                }

                let mut need_bottom = false;
                let stay_hidden = RENDER_PAUSED.load(Ordering::SeqCst)
                    || HIDDEN_BY_USER.load(Ordering::SeqCst);
                if IsIconic(hwnd) != 0 && !stay_hidden {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    need_bottom = true;
                }
                if IsWindowVisible(hwnd) == 0 && !stay_hidden {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    need_bottom = true;
                }
                if need_bottom {
                    send_to_bottom(hwnd);
                }
            }
        }

        // Экономия GPU (пауза рендера при полном перекрытии) делает ОТДЕЛЬНЫЙ
        // сторож, который тикает ВСЕГДА — и в режиме обоев, и в обычном окне.
        // Вызов отсюда убран, чтобы тики не задваивались.
    }

    // ---------- Экономия GPU: пауза рендера при полном перекрытии ----------

    /// Окно — корень рабочего стола (Progman / spawned WorkerW / хозяин
    /// слоя иконок)? Кэш корней обновляется при встраивании.
    unsafe fn is_shell_root(w: Hwnd) -> bool {
        if w.is_null() {
            return false;
        }
        let progman = SHELL_ROOT_PROGMAN.load(Ordering::SeqCst) as Hwnd;
        if !progman.is_null() && w == progman {
            return true;
        }
        let host = SHELL_ROOT_HOST.load(Ordering::SeqCst) as Hwnd;
        if !host.is_null() && w == host {
            return true;
        }
        if w == GetShellWindow() {
            return true;
        }
        let cls = get_class_name(w);
        cls == "Progman" || cls == "WorkerW"
    }

    // ===== Сетка перекрытия (алгоритм Lively) =====
    // Монитор делится на GRID_COLS×GRID_ROWS тайлов; тайл «закрыт», если его
    // центр попал хотя бы в одно видимое окно. Доля закрытых тайлов >= 95% —
    // обои на паузу. В отличие от старой проверки «одно окно закрыло >=92%
    // площади» видит закрытие НЕСКОЛЬКИМИ окнами сразу (два браузера по
    // пол-экрана, браузер + плеер и т.п.) — пауза работала только от одного
    // окна на весь экран, поэтому «оптимизация не работала».
    const GRID_COLS: usize = 20;
    const GRID_ROWS: usize = 20;
    // 90% (а не 95%): окно «Развернуть» (не F11) оставляет рамку в 1-2px и
    // не покрывает таскбар (~3-5% высоты). На 95%-пороге пауза НЕ срабатывает
    // для обычного maximize — пользователь видел «диспетчер задач на весь
    // экран, а GPU не падает». 90% ловит и maximize с рамкой, и два окна
    // по пол-экрана, оставляя 10% на случайные таскбары/панели.
    const COVERAGE_THRESHOLD: usize = 90;

    /// Контекст перечисления окон: собираем РЕАЛЬНЫЕ видимые прямоугольники
    /// (без DWM-теней), обрезанные по области обоев.
    struct CoverCtx {
        wall: RECT,
        self_pid: u32,
        rects: Vec<RECT>,
    }

    unsafe extern "system" fn enum_cover_cb(hwnd: Hwnd, lparam: LPARAM) -> BOOL {
        let ctx = lparam as *mut CoverCtx;
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == (*ctx).self_pid {
            return 1;
        }
        // Окна, спрятанные под Win+D (DWM cloak) и UWP в фоне, экран НЕ закрывают
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32) as *mut core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if hr == 0 && cloaked != 0 {
            return 1;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        // Toolwindow (тултипы, вспомогательные окна утилит) и клик-сквозные
        // оверлеи содержимое стола не закрывают
        if ex & WS_EX_TOOLWINDOW != 0 || ex & WS_EX_TRANSPARENT != 0 || is_shell_root(hwnd) {
            return 1;
        }
        let cls = get_class_name(hwnd);
        if cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd" {
            return 1;
        }
        // РЕАЛЬНЫЕ границы без невидимых рамок и теней Windows 10/11 —
        // иначе соседние окна «наезжают» друг на друга на тайл-сетку
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut ok = false;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut r as *mut RECT) as *mut core::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        );
        if hr == 0 && r.right > r.left && r.bottom > r.top {
            ok = true;
        } else if GetWindowRect(hwnd, &mut r) != 0 && r.right > r.left && r.bottom > r.top {
            ok = true;
        }
        if !ok {
            return 1;
        }
        let ix0 = r.left.max((*ctx).wall.left);
        let iy0 = r.top.max((*ctx).wall.top);
        let ix1 = r.right.min((*ctx).wall.right);
        let iy1 = r.bottom.min((*ctx).wall.bottom);
        if ix1 > ix0 && iy1 > iy0 {
            (*ctx).rects.push(RECT {
                left: ix0,
                top: iy0,
                right: ix1,
                bottom: iy1,
            });
        }
        1
    }

    /// Стол закрыт на >=95% видимых окнами (сетка 20×20)? Перебираем ВСЕ
    /// top-level окна и считаем покрытие тайлов: фуллскрин может висеть над
    /// монитором с обоями, а АКТИВНОЕ окно — на другом мониторе. Сетка видит
    /// и комбинированное закрытие несколькими окнами — то, чего не видела
    /// старая проверка «одно окно >=92% площади».
    unsafe fn desktop_fully_covered(hwnd: Hwnd) -> bool {
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return false;
        }
        // Пользователь сейчас на рабочем столе (кликнул по обоям/иконкам) —
        // обои видны, никакой паузы
        let fg = GetForegroundWindow();
        if !fg.is_null() && is_shell_root(fg) {
            return false;
        }
        // ПРЯМОУГОЛЬНИК ОБЛАСТИ ОБ ОЕВ/ОКНА для сетки покрытия:
        // - В режиме обоев: MON_X/Y/W/H (точный rect монитора с обоями).
        //   Раньше брали GetWindowRect(hwnd) окна обоев — но оно встроено в
        //   Progman/WorkerW, чей клиентский rect = ВЕСЬ виртуальный экран
        //   (оба монитора + чёрное пространство между ними). Из-за этого при
        //   закрытии одного монитора покрытие было 44% (один из двух), а при
        //   закрытии обоих — 89% (с чёрным пространством) — пауза не срабатывала.
        // - В обычном режиме: GetWindowRect(hwnd) — окно приложения обычное,
        //   его rect = реальные экранные координаты окна (не весь экран).
        let wall = if WALLPAPER_ON.load(Ordering::SeqCst) {
            let mx = MON_X.load(Ordering::SeqCst) as i32;
            let my = MON_Y.load(Ordering::SeqCst) as i32;
            let mw = MON_W.load(Ordering::SeqCst) as i32;
            let mh = MON_H.load(Ordering::SeqCst) as i32;
            if mw <= 0 || mh <= 0 {
                // MON_* ещё не заполнен (старт): fallback на GetWindowRect
                let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                if GetWindowRect(hwnd, &mut r) == 0 {
                    return false;
                }
                let mut pts = [
                    POINT { x: r.left, y: r.top },
                    POINT { x: r.right, y: r.bottom },
                ];
                let parent = GetParent(hwnd);
                if !parent.is_null() {
                    MapWindowPoints(parent, std::ptr::null_mut(), pts.as_mut_ptr(), 2);
                }
                RECT { left: pts[0].x, top: pts[0].y, right: pts[1].x, bottom: pts[1].y }
            } else {
                RECT { left: mx, top: my, right: mx + mw, bottom: my + mh }
            }
        } else {
            // Обычный режим: окно приложения — обычное top-level окно.
            // GetWindowRect отдаёт его экранные координаты напрямую.
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd, &mut r) == 0 {
                return false;
            }
            let mut pts = [
                POINT { x: r.left, y: r.top },
                POINT { x: r.right, y: r.bottom },
            ];
            let parent = GetParent(hwnd);
            if !parent.is_null() {
                MapWindowPoints(parent, std::ptr::null_mut(), pts.as_mut_ptr(), 2);
            }
            RECT { left: pts[0].x, top: pts[0].y, right: pts[1].x, bottom: pts[1].y }
        };
        let mut ctx = CoverCtx {
            wall,
            self_pid: GetCurrentProcessId(),
            rects: Vec::new(),
        };
        EnumWindows(Some(enum_cover_cb), (&mut ctx as *mut CoverCtx) as LPARAM);
        if ctx.rects.is_empty() {
            return false;
        }
        let wall_w = (wall.right - wall.left) as f32;
        let wall_h = (wall.bottom - wall.top) as f32;
        if wall_w <= 0.0 || wall_h <= 0.0 {
            return false;
        }
        let tile_w = wall_w / GRID_COLS as f32;
        let tile_h = wall_h / GRID_ROWS as f32;
        let mut covered: usize = 0;
        for row in 0..GRID_ROWS {
            for col in 0..GRID_COLS {
                let cx = (wall.left as f32 + (col as f32 + 0.5) * tile_w) as i32;
                let cy = (wall.top as f32 + (row as f32 + 0.5) * tile_h) as i32;
                if ctx
                    .rects
                    .iter()
                    .any(|w| cx >= w.left && cx <= w.right && cy >= w.top && cy <= w.bottom)
                {
                    covered += 1;
                }
            }
        }
        let total = GRID_COLS * GRID_ROWS;
        let pct = covered * 100 / total;
        // Отладочный лог покрытия (раз в 500мс от сторожа). Видно в консоли
        // npm run dev: какой процент монитора закрыт и сработает ли пауза.
        // Помогает понять, почему «оптимизация не работает»: если pct < 90 —
        // окно не закрывает достаточно (например таскбар или рамка отъели
        // проценты), если >= 90 и паузы нет — проблема в JS-стороне.
        eprintln!(
            "[wallpaper] occlusion: {}% покрыто ({} тайлов из {}), порог {}%",
            pct, covered, total, COVERAGE_THRESHOLD
        );
        covered * 100 >= total * COVERAGE_THRESHOLD
    }

    /// Пауза/возобновление рендера. Пауза после ДВУХ тиков подряд (1с) —
    /// чтобы не мигало при перетаскивании окон и мимолетных оверлеях,
    /// возврат — сразу при первом же открытом тике.
    /// РЕНДЕР НЕ ПРЯЧЕМ (никаких ShowWindow SW_HIDE): JS-циклы останавливаются
    /// через wp-occlusion → __wpPaused, кадр просто замирает на месте (как у
    /// Lively). Раньше окно обоев пряталось: обои исчезали с рабочего стола и
    /// картинка «прыгала», а SW_SHOW/SW_HIDE дергался вместе со сторожем.
    /// Замершие обои ничего не рисуют: нет rAF, нет DOM-обновлений, нет
    /// CSS-анимаций — композитор WebView2 простаивает, GPU → ~0.
    pub unsafe fn apply_render_pause(hwnd: Hwnd, app: &tauri::AppHandle) {
        use tauri::Emitter;
        // Окно спрятано пользователем через трей (обычный режим): рендер
        // обязан стоять на паузе, сторож не будит его до «Показать»
        if HIDDEN_BY_USER.load(Ordering::SeqCst) {
            if !RENDER_PAUSED.swap(true, Ordering::SeqCst) {
                let _ = app.emit_to("main", "wp-occlusion", true);
            }
            return;
        }
        if desktop_fully_covered(hwnd) {
            let ticks = COVERED_TICKS.fetch_add(1, Ordering::SeqCst) + 1;
            if ticks >= 2 {
                let first = !RENDER_PAUSED.swap(true, Ordering::SeqCst);
                if first {
                    eprintln!(
                        "[wallpaper] рабочий стол полностью закрыт — рендер обоев на паузе (GPU→0)"
                    );
                    let _ = app.emit_to("main", "wp-occlusion", true);
                }
            }
        } else {
            COVERED_TICKS.store(0, Ordering::SeqCst);
            if RENDER_PAUSED.swap(false, Ordering::SeqCst) {
                eprintln!("[wallpaper] рабочий стол снова виден — рендер обоев возобновлён");
                let _ = app.emit_to("main", "wp-occlusion", false);
            }
        }
    }

    // ---------- Режим Lively: встраивание в рабочий стол ----------

    /// Живое ли окно shell: отвечает на WM_NULL (зомби после падения explorer
    /// отвечать не будет — именно они давали «os error 87» на SetParent).
    /// WM_NULL безопасен для чужих процессов: никаких указателей в lParam.
    unsafe fn shell_window_alive(w: Hwnd) -> bool {
        const WM_NULL: u32 = 0x0000;
        let mut res: usize = 0;
        SendMessageTimeoutW(w, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, 300, &mut res) != 0
    }

    // SetParent отклоняет встраивание (os error 87 — «Параметр задан
    // неверно»), если DPI-awareness вызывающего потока не совпадает с
    // целевым окном. Разные WorkerW создаются потоками shell с РАЗНОЙ
    // awareness — поэтому одни кандидаты отказывали, а другие принимали.
    // Стандартный обход (как в скриптах Lively): временно переключить
    // контекст потока на значения -3/-4/-2 и повторить SetParent.
    type DpiCtx = *mut core::ffi::c_void;
    extern "system" {
        fn SetThreadDpiAwarenessContext(ctx: DpiCtx) -> DpiCtx;
    }

    /// SetParent с перебором DPI-awareness контекстов потока.
    /// Успех проверяем по фактическому GetParent: SetParent возвращает
    /// ПРЕЖНЕГО родителя, а у top-level окна он NULL и при успехе.
    /// Возвращает (успех, последняя ошибка SetParent).
    unsafe fn set_parent_any_dpi(child: Hwnd, parent: Hwnd) -> (bool, std::io::Error) {
        let mut err;
        SetParent(child, parent);
        err = std::io::Error::last_os_error();
        if GetParent(child) == parent {
            return (true, err);
        }
        // -3 = PER_MONITOR_AWARE (v1), -4 = PER_MONITOR_AWARE_V2, -2 = SYSTEM_AWARE
        for raw in [-3isize, -4, -2] {
            let old = SetThreadDpiAwarenessContext(raw as DpiCtx);
            if old.is_null() {
                continue;
            }
            SetParent(child, parent);
            err = std::io::Error::last_os_error();
            SetThreadDpiAwarenessContext(old);
            if GetParent(child) == parent {
                return (true, err);
            }
        }
        (false, err)
    }

    /// Прямоугольник дочернего окна: координаты считаются от КЛИЕНТА
    /// родителя (берём фактическое начало клиента на экране).
    unsafe fn set_child_rect(hwnd: Hwnd, parent: Hwnd, mx: i32, my: i32, mw: i32, mh: i32) {
        if parent.is_null() || IsWindow(parent) == 0 {
            return;
        }
        let mut origin = POINT { x: 0, y: 0 };
        MapWindowPoints(parent, std::ptr::null_mut(), &mut origin, 1);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            mx - origin.x,
            my - origin.y,
            mw,
            mh,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }

    /// Встраиваем окно в родителя оболочки (spawned WorkerW или Progman).
    /// Стиль WS_CHILD выставляется ДО SetParent (как в Lively/Wallpaper
    /// Engine); WS_POPUP обязательно снимается — окно с WS_POPUP SetParent
    /// отклоняет. При провале — полный откат к состоянию до попытки.
    unsafe fn try_embed(
        hwnd: Hwnd,
        parent: Hwnd,
        label: &str,
        as_progman: bool,
        mx: i32,
        my: i32,
        mw: i32,
        mh: i32,
    ) -> bool {
        let orig_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let orig_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);

        let child = ((orig_style as u32)
            & !(WS_POPUP
                | WS_CAPTION
                | WS_THICKFRAME
                | WS_SYSMENU
                | WS_MINIMIZEBOX
                | WS_MAXIMIZEBOX))
            | WS_CHILD
            | WS_VISIBLE
            | WS_CLIPSIBLINGS;
        SetWindowLongPtrW(hwnd, GWL_STYLE, child as isize);

        let (ok, err) = set_parent_any_dpi(hwnd, parent);
        if !ok || GetParent(hwnd) != parent {
            // Полный откат к состоянию до попытки
            SetWindowLongPtrW(hwnd, GWL_STYLE, orig_style);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, orig_ex);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                mx,
                my,
                mw,
                mh,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOZORDER,
            );
            eprintln!(
                "[wallpaper] SetParent в {} отклонён (os error {}) — пробую следующую цель",
                label, err
            );
            return false;
        }

        // Стиль-хвосты после успеха: окно обоев не должно быть TOPMOST или
        // «приложением» в панели задач
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(
            hwnd,
            GWL_EXSTYLE,
            (ex & !(WS_EX_APPWINDOW | WS_EX_TOPMOST)) as isize,
        );

        // Progman: наше окно — сосед слоя иконок. SetParent ставит новое окно
        // ПОВЕРХ соседей — опускаем ПОД слой иконок (иконки остаются видимыми).
        if as_progman {
            let dv = FindWindowExW(
                parent,
                std::ptr::null_mut(),
                wide("SHELLDLL_DefView").as_ptr(),
                std::ptr::null_mut(),
            );
            if !dv.is_null() {
                SetWindowPos(
                    hwnd,
                    dv,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }

        // Координаты дочернего окна — от КЛИЕНТА родителя, затем сообщаем
        // tao/WebView2 новый размер: после прямой SetWindowPos событие
        // Resized может не прийти, и контент рисуется в СТАРЫХ границах —
        // отсюда тёмная «недоливка» не на весь монитор.
        set_child_rect(hwnd, parent, mx, my, mw, mh);
        PostMessageW(
            hwnd,
            WM_SIZE,
            0,
            ((((mh as usize) & 0xFFFF) << 16) | (mw as usize & 0xFFFF)) as LPARAM,
        );
        ShowWindow(hwnd, SW_SHOW);
        InvalidateRect(hwnd, std::ptr::null(), 0);
        UpdateWindow(hwnd);

        CHILD_MODE.store(true, Ordering::SeqCst);
        EMBED_PARENT.store(parent as isize, Ordering::SeqCst);
        MON_X.store(mx as isize, Ordering::SeqCst);
        MON_Y.store(my as isize, Ordering::SeqCst);
        MON_W.store(mw as isize, Ordering::SeqCst);
        MON_H.store(mh as isize, Ordering::SeqCst);
        EMBED_FAILS.store(0, Ordering::SeqCst);
        find_webview_child();
        eprintln!(
            "[wallpaper] окно встроено в рабочий стол ({}): иконки сверху, Win+D не трогает",
            label
        );
        true
    }

    /// top-level окно, внутри которого живет слой иконок (SHELLDLL_DefView).
    unsafe extern "system" fn enum_defview_host(hwnd: Hwnd, lparam: LPARAM) -> BOOL {
        let out = lparam as *mut Hwnd;
        if (*out).is_null() {
            let dv = FindWindowExW(
                hwnd,
                std::ptr::null_mut(),
                wide("SHELLDLL_DefView").as_ptr(),
                std::ptr::null_mut(),
            );
            if !dv.is_null() {
                *out = hwnd;
                return 0; // нашли — прекращаем перечисление
            }
        }
        1
    }

    /// Все top-level WorkerW (для перерисовки стола)
    unsafe extern "system" fn enum_workerw_top(hwnd: Hwnd, lparam: LPARAM) -> BOOL {
        let out = lparam as *mut Vec<Hwnd>;
        if get_class_name(hwnd) == "WorkerW" {
            (*out).push(hwnd);
        }
        1
    }

    // SystemParametersInfoW подключаем через raw FFI — в windows-sys он
    // сидит в другом feature-блоке, а нужен только для переприменения обоев
    extern "system" {
        fn SystemParametersInfoW(
            action: u32,
            uiparam: u32,
            pvparam: *mut core::ffi::c_void,
            winini: u32,
        ) -> i32;
    }

    /// На старте приложения: если в прошлой сессии процесс был УБИТ без
    /// открепления обоев (kill / краш / Ctrl+C в терминале), spawned WorkerW
    /// остается с «залитой» областью стола — чернота и застывший кадр обоев,
    /// на ВСЕХ мониторах сразу (WorkerW покрывает весь виртуальный экран).
    /// Пересобираем рабочий стол ПОЛНОСТЬЮ: 0x052C заставляет shell пройти
    /// по логике обоев заново, SPI переприменяет текущую картинку, repaint
    /// добивает перерисовку. На чистом столе это визуально незаметно.
    pub unsafe fn heal_stale_wallpaper() {
        let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
        if progman.is_null() {
            return;
        }
        let mut workerws: Vec<Hwnd> = Vec::new();
        EnumWindows(Some(enum_workerw_top), (&mut workerws as *mut Vec<Hwnd>) as LPARAM);
        if !workerws.is_empty() {
            eprintln!("[wallpaper] найден WorkerW от прошлой сессии — пересборка стола на старте");
            let mut res: usize = 0;
            SendMessageTimeoutW(progman, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut res);
            refresh_wallpaper_spi();
            repaint_desktop();
        }
    }

    /// Цели для встраивания — СТРОГО по схеме Lively:
    ///   1. spawned WorkerW — первый top-level WorkerW ПОСЛЕ окна-хозяина
    ///      слоя иконок (его создает 0x052C, он рисует поверхность обоев);
    ///   2. Progman — запасной вариант (окно встанет под слой иконок).
    /// ПЕРЕБИРАТЬ ВСЕ WorkerW ПОДРЯД НЕЛЬЗЯ: нижние WorkerW (другие мониторы,
    /// виртуальные столы, слайд-шоу) живы и принимают SetParent, но лежат
    /// ПОД картинкой обоев — встроенное туда окно становится НЕВИДИМЫМ.
    /// Именно это давало «обои просто исчезают» при включении режима.
    unsafe fn find_embed_targets() -> Vec<(Hwnd, &'static str, bool, Hwnd)> {
        let mut out: Vec<(Hwnd, &'static str, bool, Hwnd)> = Vec::new();
        let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
        let mut host: Hwnd = std::ptr::null_mut();
        if !progman.is_null()
            && !FindWindowExW(
                progman,
                std::ptr::null_mut(),
                wide("SHELLDLL_DefView").as_ptr(),
                std::ptr::null_mut(),
            )
            .is_null()
        {
            host = progman;
        } else {
            // Нестандартная структура: слой иконок живет в top-level WorkerW
            EnumWindows(Some(enum_defview_host), (&mut host as *mut Hwnd) as LPARAM);
        }
        // Кэш корней оболочки для быстрых проверок в хуках мыши/клавиатуры
        // и в проверке перекрытия (desktop_fully_covered)
        SHELL_ROOT_PROGMAN.store(progman as isize, Ordering::SeqCst);
        SHELL_ROOT_HOST.store(host as isize, Ordering::SeqCst);
        if !host.is_null() {
            let spawned = FindWindowExW(
                std::ptr::null_mut(),
                host,
                wide("WorkerW").as_ptr(),
                std::ptr::null_mut(),
            );
            if !spawned.is_null() && IsWindow(spawned) != 0 && shell_window_alive(spawned) {
                out.push((spawned, "WorkerW", false, host));
            }
        }
        if !progman.is_null() && shell_window_alive(progman) {
            out.push((progman, "Progman (под иконками)", true, host));
        }
        out
    }

    /// Встраиваем окно в рабочий стол. Сначала ОДИН раз за сессию шлём 0x052C
    /// в Progman (создание spawned WorkerW — как в Lively), затем пробуем
    /// цели строго по схеме: spawned WorkerW → Progman. Каждая попытка
    /// проверяется фактическим GetParent, при провале — откат и следующая цель.
    pub unsafe fn make_shell_child(hwnd: Hwnd, mx: i32, my: i32, mw: i32, mh: i32) -> bool {
        let mut targets = find_embed_targets();
        // spawned WorkerW создается 0x052C и живет до перезапуска explorer.
        // Шлём сообщение ТОЛЬКО если его ещё нет: повторная отправка может
        // пересоздать WorkerW (и уронить наше окно вместе с ним).
        if !targets.iter().any(|(_, _, p, _)| !*p) && !MSG_052C_SENT.swap(true, Ordering::SeqCst) {
            if let Some((progman, _, _, _)) = targets.iter().find(|(_, _, p, _)| *p).copied() {
                eprintln!("[wallpaper] spawned WorkerW нет — запрашиваю у shell (0x052C)");
                let mut res: usize = 0;
                SendMessageTimeoutW(progman, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut res);
                std::thread::sleep(std::time::Duration::from_millis(150));
                targets = find_embed_targets();
            }
        }

        for (cand, label, as_progman, _) in targets {
            if try_embed(hwnd, cand, label, as_progman, mx, my, mw, mh) {
                return true;
            }
        }
        false
    }

    /// Открепить окно от рабочего стола (выход из режима обоев / выход из app).
    /// hide=true — окно вот-вот будет уничтожено (штатный Выход): прячем его
    /// ДО открепления, чтобы окно 1280x800 не мелькнуло поверх всего экрана.
    pub unsafe fn detach_from_shell(hwnd: Hwnd, hide: bool, app: &tauri::AppHandle) {
        let was_child = CHILD_MODE.swap(false, Ordering::SeqCst);
        EMBED_PARENT.store(0, Ordering::SeqCst);
        let was_paused = RENDER_PAUSED.swap(false, Ordering::SeqCst);
        COVERED_TICKS.store(0, Ordering::SeqCst);
        if !hwnd.is_null() && IsWindow(hwnd) != 0 {
            if hide {
                ShowWindow(hwnd, SW_HIDE);
            }
            if was_child {
                // SetParent(child, NULL) тоже упирается в несовпадение
                // DPI-awareness потоков (та же os error 87) — тот же обход
                set_parent_any_dpi(hwnd, std::ptr::null_mut());
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
                let top = (style & !WS_CHILD) | WS_POPUP;
                SetWindowLongPtrW(hwnd, GWL_STYLE, top as isize);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                // Наверх (HWND_TOP) и в исходное место — unset доведет настройки
                SetWindowPos(hwnd, 0 as Hwnd, 100, 100, 1280, 800, SWP_NOACTIVATE);
                eprintln!("[wallpaper] окно откреплено от рабочего стола");
            }
        }
        // ПЕРЕСБОРКА РАБОЧЕГО СТОЛА: повторная отправка 0x052C заставляет
        // shell пройти по логике обоев заново — spawned WorkerW
        // пересоздается/перерисовывается. Без этого на месте откреплённых
        // обоев остается чернота или застывший кадр, а на втором мониторе —
        // «обои меняются сами». Безопасно: наше окно уже откреплено.
        if was_child {
            let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
            if !progman.is_null() {
                let mut res: usize = 0;
                SendMessageTimeoutW(progman, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut res);
            }
        }
        // ЧЕРНОТА ПОСЛЕ ЗАКРЫТИЯ ПРИЛОЖЕНИЯ: область стола, где жили обои,
        // shell перерисовывает лениво — форсируем перерисовку (как в Lively)
        repaint_desktop();
        // И переприменяем ТЕКУЩИЕ обои через SPI — полный перезапуск конвейера
        // обоев shell'а. Это финальная страховка от черноты и от «обои меняются
        // сами» после выхода: картинка стола гарантированно возвращается.
        // Слайд-шоу не ломается — explorer сам меняет обои через тот же SPI.
        refresh_wallpaper_spi();
        if was_paused {
            use tauri::Emitter;
            let _ = app.emit_to("main", "wp-occlusion", false);
        }
    }

    /// Принудительная перерисовка рабочего стола. Без неё после закрытия
    /// приложения на месте окна обоев остается чернота, пока сама оболочка
    /// чего-нибудь не перерисует. КРИТИЧНО: после 0x052C обои рисует spawned
    /// WorkerW, а НЕ Progman — поэтому перерисовываем ПРОГМАН И ВСЕ top-level
    /// WorkerW. Раньше обновляли только Progman — и на месте откреплённых
    /// обоев оставалась чернота до первого «естественного» redraw.
    pub unsafe fn repaint_desktop() {
        let mut targets: Vec<Hwnd> = Vec::new();
        let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
        if !progman.is_null() {
            targets.push(progman);
        }
        let mut workerws: Vec<Hwnd> = Vec::new();
        EnumWindows(Some(enum_workerw_top), (&mut workerws as *mut Vec<Hwnd>) as LPARAM);
        targets.extend(workerws);
        for w in targets {
            if w.is_null() || IsWindow(w) == 0 {
                continue;
            }
            InvalidateRect(w, std::ptr::null(), 1);
            UpdateWindow(w);
        }
        // NULL вместо hwnd = перерисовать ВСЕ окна системы
        InvalidateRect(std::ptr::null_mut(), std::ptr::null(), 1);
        RedrawWindow(
            GetDesktopWindow(),
            std::ptr::null(),
            std::ptr::null_mut(),
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
        eprintln!("[wallpaper] перерисовка рабочего стола запрошена");
    }

    /// Переприменить ТЕКУЩИЕ обои через SystemParametersInfo (SPI_SETDESKWALLPAPER
    /// с текущим файлом). После открепления обоев shell перерисовывает стол
    /// ЛЕНИВО: на месте окна остается чернота или старый кадр. SPI-переприменение
    /// перезапускает полный конвейер обоев — это же делает Lively при закрытии.
    /// Слайд-шоу не ломается: explorer сам переключает обои через тот же SPI
    /// по своему таймеру, наш вызов просто перерисовывает текущий кадр.
    pub unsafe fn refresh_wallpaper_spi() {
        const SPI_GETDESKWALLPAPER: u32 = 0x0073;
        // ВНИМАНИЕ: SPI_SETDESKWALLPAPER = 0x0014 (не 0x0015!). С неверной
        // константой SystemParametersInfoW молча падал — и «переприменение
        // обоев» никогда не работало: тёмные пятна (фон окна) и рамка после
        // закрытия оставались, пока пользователь не ставил обои руками.
        const SPI_SETDESKWALLPAPER: u32 = 0x0014;
        const SPIF_UPDATEINIFILE: u32 = 0x0001;
        const SPIF_SENDCHANGE: u32 = 0x0002;
        let mut buf = [0u16; 520];
        if SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            0,
        ) == 0
        {
            eprintln!("[wallpaper] SPI_GETDESKWALLPAPER не удался — пропускаю переприменение");
            return;
        }
        let ok = SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        );
        eprintln!(
            "[wallpaper] переприменение обоев через SPI: {}",
            if ok != 0 { "ok" } else { "не удалось" }
        );
    }

    // ---------- Пересылка ввода (как в Lively) ----------
    // Окно обоев лежит НИЖЕ слоя иконок, поэтому физический ввод достается
    // оболочке. Низкоуровневые хуки пересылают ввод в дочернее окно WebView2
    // ТОЛЬКО когда клик ушёл в рабочий стол. БЕЗ проверки "клик по иконке":
    // она требовала LVM_HITTEST в чужой процесс, что валило explorer.

    /// Ищем дочернее окно Chrome_WidgetWin_* внутри нашего окна
    unsafe extern "system" fn enum_webview_child(child: Hwnd, lparam: LPARAM) -> BOOL {
        let out = lparam as *mut (Hwnd, Hwnd);
        let cls = get_class_name(child);
        if cls.starts_with("Chrome_WidgetWin") && IsWindowVisible(child) != 0 {
            if (*out).0.is_null() {
                (*out).0 = child;
            }
            if cls == "Chrome_WidgetWin_1" && (*out).1.is_null() {
                (*out).1 = child;
            }
        }
        1 // продолжать перечисление
    }

    pub unsafe fn find_webview_child() -> Hwnd {
        let wall = WALL_HWND.load(Ordering::SeqCst) as Hwnd;
        if wall.is_null() {
            return std::ptr::null_mut();
        }
        let mut out: (Hwnd, Hwnd) = (std::ptr::null_mut(), std::ptr::null_mut());
        EnumChildWindows(
            wall,
            Some(enum_webview_child),
            (&mut out as *mut (Hwnd, Hwnd)) as LPARAM,
        );
        // Предпочитаем Chrome_WidgetWin_1 — он принимает ввод
        let found = if !out.1.is_null() { out.1 } else { out.0 };
        WEBVIEW_CHILD.store(found as isize, Ordering::SeqCst);
        found
    }

    unsafe fn target_webview() -> Hwnd {
        let cached = WEBVIEW_CHILD.load(Ordering::SeqCst) as Hwnd;
        if !cached.is_null() && IsWindow(cached) != 0 {
            return cached;
        }
        find_webview_child()
    }

    /// Курсор над рабочим столом (обои/иконки), а не над окном приложения?
    /// Сравнение классов на стеке БЕЗ аллокаций: хук вызывается на каждое
    /// движение мыши в системе, лишние аллокации дёргали курсор.
    const CLS_PROGMAN: [u16; 7] = [0x50, 0x72, 0x6F, 0x67, 0x6D, 0x61, 0x6E];
    const CLS_WORKERW: [u16; 7] = [0x57, 0x6F, 0x72, 0x6B, 0x65, 0x72, 0x57];

    unsafe fn over_desktop(w: Hwnd) -> bool {
        if w.is_null() {
            return false;
        }
        let root = GetAncestor(w, GA_ROOT);
        if root.is_null() {
            return false;
        }
        // Быстрый путь: сравнение HWND с кэшем (обновляется при встраивании).
        // GetClassNameW в чужой процесс на КАЖДОЕ движение мыши — лишняя
        // нагрузка, из-за неё дёргался курсор при перетаскивании окон.
        let progman = SHELL_ROOT_PROGMAN.load(Ordering::SeqCst) as Hwnd;
        if !progman.is_null() && root == progman {
            return true;
        }
        let host = SHELL_ROOT_HOST.load(Ordering::SeqCst) as Hwnd;
        if !host.is_null() && root == host {
            return true;
        }
        // Кэш еще пуст — редкий резервный путь по классу
        let mut buf = [0u16; 16];
        let n = GetClassNameW(root, buf.as_mut_ptr(), 16);
        n == 7 && (buf[..7] == CLS_PROGMAN || buf[..7] == CLS_WORKERW)
    }

    fn make_lparam(x: i32, y: i32) -> LPARAM {
        (((y as u16 as usize) << 16) | (x as u16 as usize)) as LPARAM
    }

    /// Точка (физические экранные координаты) внутри интерактивной зоны
    /// приложения? Зоны заполняются из JS (set_interactive_rects): окна
    /// clock/task manager/settings, всплывающие панели. Блокировка Mutex —
    /// только на клики/колесо (движения мимо), удержание микросекунды,
    /// в лимит таймаута LL-хука укладывается с запасом.
    fn point_in_interactive(pt: POINT) -> bool {
        match INTERACTIVE_RECTS.lock() {
            Ok(rects) => rects
                .iter()
                .any(|&(x1, y1, x2, y2)| pt.x >= x1 && pt.x <= x2 && pt.y >= y1 && pt.y <= y2),
            Err(_) => false,
        }
    }

    // ВАЖНО: никакой отправки LVM_HITTEST в чужой процесс! Указатель на
    // LVHITTESTINFO из НАШЕЙ памяти в процессе explorer невалиден — listview
    // читает мусорный адрес и ПАДАЕТ (explorer перезапускается, рабочий стол
    // чернеет на пару секунд, WorkerW умирает, обои пропадают). Классические
    // скрипты делают это внутри того же процесса — нам такой путь не подходит.
    //
    // КУРСОР (новая схема, без repost_cursor):
    // В index.html стоит `* { cursor: default !important; }` — Chromium
    // больше НИКОГДА не меняет курсор внутри нашего приложения (рука/захват/
    // текст/I-beam убиты). Слой иконок (SHELLDLL_DefView) ставит стрелку на
    // каждое движение — теперь они больше не «спорят»: и shell, и Chromium
    // ставят стрелку. Моргание «стрелка ↔ рука» исчезло само собой, без
    // подгонки WM_SETCURSOR.
    //
    // ВЫДЕЛЕНИЕ ИКОНОК ПОД КНОПКАМИ ПРИЛОЖЕНИЯ (съедение кликов):
    // Раньше WM_LBUTTONDOWN пересылался в target_webview, но САМО событие
    // уходило и в DefView (через CallNextHookEx) — иконка под кнопкой
    // выделялась синей рамкой. Теперь если клик попал в интерактивную зону
    // приложения — мы СЪЕДАЕМ WM_LBUTTONDOWN на LL-хуке (return 1 без
    // CallNextHookEx): DefView его не получает, иконка НЕ выделяется.
    // Аналогично съедается WM_LBUTTONUP если DOWN был наш — иначе DefView
    // получил бы «подвисший» UP без DOWN. Перетаскивание иконок вне зон
    // приложения по-прежнему работает (DOWN+UP проходят в DefView как есть).
    //
    // ДВИЖЕНИЯ мыши НЕ съедаем НИКОГДА: съеденный на LL-хуке WM_MOUSEMOVE
    // останавливает системный курсор над рабочим столом. shell получает
    // движение как обычно — иконки, панель задач и перетаскивание окон
    // работают.
    unsafe extern "system" fn mouse_hook(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if ncode >= 0 && WALLPAPER_ON.load(Ordering::SeqCst) && CHILD_MODE.load(Ordering::SeqCst) {
            let info = lparam as *const MSLLHOOKSTRUCT;
            if !info.is_null() {
                let pt = (*info).pt;
                let msg = wparam as u32;
                // Вне монитора с обоями делать нечего: выходим БЕЗ hit-test
                let mx = MON_X.load(Ordering::SeqCst) as i32;
                let my = MON_Y.load(Ordering::SeqCst) as i32;
                let mw = MON_W.load(Ordering::SeqCst) as i32;
                let mh = MON_H.load(Ordering::SeqCst) as i32;
                if mw > 0 && (pt.x < mx || pt.x >= mx + mw || pt.y < my || pt.y >= my + mh) {
                    return CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam);
                }
                let w = WindowFromPoint(pt);
                if !w.is_null() {
                    let mut pid: u32 = 0;
                    GetWindowThreadProcessId(w, &mut pid);
                    // Клик физически попал в НАШЕ окно (WebView2 получил его сам)
                    // — не дублируем. Чужие приложения (браузер и т.д.) не трогаем.
                    // Пересылаем ТОЛЬКО когда клик ушёл в окно рабочего стола.
                    if pid != GetCurrentProcessId() && over_desktop(w) {
                        let target = target_webview();
                        if !target.is_null() {
                            let mut cpt = pt;
                            ScreenToClient(target, &mut cpt);
                            let lp = make_lparam(cpt.x, cpt.y);
                            match msg {
                                WM_MOUSEMOVE => {
                                    // Троттлинг пересылки ~60 Гц: каждое пересланное
                                    // движение — hit-test и пересчет hover в Chromium.
                                    // САМО событие НЕ перехватываем (никаких return 1):
                                    // съеденный на LL-хуке WM_MOUSEMOVE останавливал
                                    // системный курсор над рабочим столом. shell
                                    // получает движение как обычно, курсор двигается
                                    // всегда. repost_cursor больше не нужен: в
                                    // index.html стоит `* { cursor: default !important; }`
                                    // — Chromium не меняет курсор, моргания нет.
                                    let now = now_ms();
                                    if now.saturating_sub(LAST_FWD_MS.load(Ordering::SeqCst)) >= 16 {
                                        LAST_FWD_MS.store(now, Ordering::SeqCst);
                                        PostMessageW(target, WM_MOUSEMOVE, 0, lp);
                                    }
                                }
                                WM_LBUTTONDOWN => {
                                    // Клик в интерактивной зоне приложения:
                                    // пересылаем в target_webview (Chromium получит
                                    // клик по кнопке/инпуту) и СЪЕДАЕМ системно
                                    // (return 1) — DefView его не получит, иконка
                                    // под кнопкой НЕ выделяется синей рамкой.
                                    // Клик ВНЕ зон идёт в DefView как есть
                                    // (CallNextHookEx) — иконки выделяются и
                                    // перетаскиваются как обычно.
                                    if point_in_interactive(pt) {
                                        PostMessageW(target, WM_MOUSEMOVE, 0, lp);
                                        PostMessageW(target, WM_LBUTTONDOWN, 0x0001, lp);
                                        LMB_IN_APP.store(true, Ordering::SeqCst);
                                        return 1;
                                    }
                                    LMB_IN_APP.store(false, Ordering::SeqCst);
                                }
                                WM_LBUTTONUP => {
                                    // DOWN был в нашем приложении (съеден):
                                    // отправляем UP в target_webview (Chromium
                                    // завершит drag/click) и съедаем системно —
                                    // DefView не получает «подвисший» UP без DOWN.
                                    // DOWN был в DefView (перетаскивание иконки):
                                    // UP пропускаем в DefView (завершит drag),
                                    // в target не шлём (Chromium drag не начинал).
                                    if LMB_IN_APP.swap(false, Ordering::SeqCst) {
                                        PostMessageW(target, WM_LBUTTONUP, 0, lp);
                                        return 1;
                                    }
                                }
                                WM_RBUTTONDOWN => {
                                    // ПКМ в интерактивной зоне приложения (окна,
                                    // пресеты, меню): пересылаем в target_webview
                                    // и СЪЕДАЕМ (return 1) — DefView не получает
                                    // пару DOWN/UP и НЕ открывает своё меню
                                    // «Вид/Сортировка» поверх приложения.
                                    // ПКМ по фону (вне зон): как раньше —
                                    // пересылаем в приложение (его контекстное
                                    // меню), событие НЕ съедаем: меню рабочего
                                    // стола остаётся доступным по ПКМ на столе.
                                    if point_in_interactive(pt) {
                                        PostMessageW(target, WM_MOUSEMOVE, 0, lp);
                                        PostMessageW(target, WM_RBUTTONDOWN, 0x0002, lp);
                                        RMB_IN_APP.store(true, Ordering::SeqCst);
                                        return 1;
                                    }
                                    RMB_IN_APP.store(false, Ordering::SeqCst);
                                    PostMessageW(target, WM_MOUSEMOVE, 0, lp);
                                    PostMessageW(target, WM_RBUTTONDOWN, 0x0002, lp);
                                }
                                WM_RBUTTONUP => {
                                    // DOWN был в приложении (съеден): UP тоже
                                    // съедаем и отправляем в webview — иначе
                                    // DefView получил бы «подвисший» UP и всё
                                    // равно открыл бы контекстное меню стола.
                                    if RMB_IN_APP.swap(false, Ordering::SeqCst) {
                                        PostMessageW(target, WM_RBUTTONUP, 0, lp);
                                        return 1;
                                    }
                                    PostMessageW(target, WM_RBUTTONUP, 0, lp);
                                }
                                WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                                    // У колесика lParam — ЭКРАННЫЕ координаты.
                                    // Колесо — тоже только внутри зон приложения:
                                    // вне зон прокручивается слой иконок (стол).
                                    if point_in_interactive(pt) {
                                        let delta = (((*info).mouseData >> 16) & 0xFFFF) as usize;
                                        PostMessageW(
                                            target,
                                            msg,
                                            delta << 16,
                                            make_lparam(pt.x, pt.y),
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam)
    }

    /// Активен ли сейчас рабочий стол (тогда пересылаем клавиатуру)
    unsafe fn foreground_is_shell() -> bool {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        if fg == GetShellWindow() {
            return true;
        }
        let root = GetAncestor(fg, GA_ROOT);
        if root.is_null() {
            return false;
        }
        let progman = SHELL_ROOT_PROGMAN.load(Ordering::SeqCst) as Hwnd;
        if !progman.is_null() && root == progman {
            return true;
        }
        let host = SHELL_ROOT_HOST.load(Ordering::SeqCst) as Hwnd;
        if !host.is_null() && root == host {
            return true;
        }
        let cls = get_class_name(root);
        cls == "Progman" || cls == "WorkerW"
    }

    unsafe extern "system" fn keyboard_hook(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if ncode >= 0 && WALLPAPER_ON.load(Ordering::SeqCst) && CHILD_MODE.load(Ordering::SeqCst) {
            let info = lparam as *const KBDLLHOOKSTRUCT;
            if !info.is_null() {
                let k = &*info;
                let injected = (k.flags & LLKHF_INJECTED) != 0;
                let alt = (k.flags & LLKHF_ALTDOWN) != 0;
                // VK_LWIN = 0x5B, VK_RWIN = 0x5C — Win-клавиши не пересылаем
                let is_win_key = k.vkCode == 0x5B || k.vkCode == 0x5C;
                // Пересылаем только когда пользователь на рабочем столе —
                // тогда буквы не дублируются в чужие приложения
                if !injected && !alt && !is_win_key && foreground_is_shell() {
                    let target = target_webview();
                    if !target.is_null() {
                        let scan = (k.scanCode & 0xFF) as usize;
                        let ext = if (k.flags & LLKHF_EXTENDED) != 0 {
                            1usize << 24
                        } else {
                            0
                        };
                        let msg = wparam as u32;
                        match msg {
                            WM_KEYDOWN => {
                                // СИМВОЛЫ — с раскладкой АКТИВНОГО окна: поток webview
                                // никогда не бывает foreground, его раскладка НЕ
                                // переключается вместе с системой — из-за этого в
                                // терминале язык «не менялся». Печатаемые символы
                                // шлём готовым WM_CHAR, всё остальное (Enter,
                                // Backspace, стрелки, Ctrl-комбо) — как WM_KEYDOWN.
                                let ctrl_down = GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000 != 0;
                                let mut sent_char = false;
                                if !ctrl_down {
                                    let mut fpid: u32 = 0;
                                    let fg = GetForegroundWindow();
                                    if !fg.is_null() {
                                        let ftid = GetWindowThreadProcessId(fg, &mut fpid);
                                        let hkl = GetKeyboardLayout(ftid);
                                        if !hkl.is_null() {
                                            let mut state = [0u8; 256];
                                            if GetAsyncKeyState(VK_SHIFT as i32) as u16 & 0x8000 != 0 {
                                                state[VK_SHIFT as usize] = 0x80;
                                            }
                                            if GetAsyncKeyState(VK_CAPITAL as i32) as u16 & 1 != 0 {
                                                state[VK_CAPITAL as usize] = 0x01;
                                            }
                                            let mut buf = [0u16; 8];
                                            let n = ToUnicodeEx(
                                                k.vkCode,
                                                k.scanCode & 0xFF,
                                                state.as_ptr(),
                                                buf.as_mut_ptr(),
                                                8,
                                                0,
                                                hkl,
                                            );
                                            if n >= 1 && buf[0] >= 0x20 && buf[0] != 0x7F {
                                                PostMessageW(
                                                    target,
                                                    WM_CHAR,
                                                    buf[0] as usize,
                                                    ((k.scanCode as usize & 0xFF) << 16) as LPARAM,
                                                );
                                                sent_char = true;
                                            }
                                        }
                                    }
                                }
                                if !sent_char {
                                    PostMessageW(
                                        target,
                                        WM_KEYDOWN,
                                        k.vkCode as usize,
                                        ((scan << 16) | ext) as LPARAM,
                                    );
                                }
                            }
                            WM_KEYUP => {
                                let lp = ((scan << 16) | ext | (1 << 30) | (1 << 31)) as LPARAM;
                                PostMessageW(target, WM_KEYUP, k.vkCode as usize, lp);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        CallNextHookEx(std::ptr::null_mut(), ncode, wparam, lparam)
    }

    /// Хуки ввода ставим один раз (лениво, при первом включении режима обоев).
    /// Пока режим выключен — хуки просто пробрасывают всё дальше.
    pub unsafe fn install_input_hooks() {
        static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);
        if HOOKS_INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(|| unsafe {
            let h = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), std::ptr::null_mut(), 0);
            eprintln!("[wallpaper] mouse hook: {}", !h.is_null());
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        std::thread::spawn(|| unsafe {
            let h = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), std::ptr::null_mut(), 0);
            eprintln!("[wallpaper] keyboard hook: {}", !h.is_null());
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
    }

    // ---------- Аварийная очистка при смерти консоли (Ctrl+C / закрытие терминала) ----------

    /// Экстренное открепление обоев БЕЗ Tauri: вызывается из
    /// SetConsoleCtrlHandler на системном потоке — есть секунды до убийства
    /// процесса. Прячет окно, открепляет от стола и заставляет shell
    /// пересобрать рабочий стол — без этого после Ctrl+C в терминале
    /// (`npm run tauri dev`) на месте обоев остается чернота и застывший
    /// кадр, на обоих мониторах.
    pub unsafe fn console_exit_cleanup() {
        let hwnd = WALL_HWND.load(Ordering::SeqCst) as Hwnd;
        if hwnd.is_null() || IsWindow(hwnd) == 0 {
            return;
        }
        eprintln!("[wallpaper] процесс убивается через консоль — аварийное открепление обоев");
        // 1. Спрятать: окно исчезает с экрана мгновенно
        ShowWindow(hwnd, SW_HIDE);
        // 2. Открепить от WorkerW/Progman (если было встроено)
        if CHILD_MODE.swap(false, Ordering::SeqCst) {
            set_parent_any_dpi(hwnd, std::ptr::null_mut());
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let top = (style & !WS_CHILD) | WS_POPUP;
            SetWindowLongPtrW(hwnd, GWL_STYLE, top as isize);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
        }
        // 3. Пересобрать стол: 0x052C + SPI-переприменение обоев + repaint
        let progman = FindWindowW(wide("Progman").as_ptr(), std::ptr::null());
        if !progman.is_null() {
            let mut res: usize = 0;
            SendMessageTimeoutW(progman, 0x052C, 0, 0, SMTO_ABORTIFHUNG, 1000, &mut res);
        }
        refresh_wallpaper_spi();
        repaint_desktop();
    }

    /// Ставим обработчик Ctrl+C / CTRL_BREAK / закрытия окна консоли.
    /// В dev-режиме (`npm run tauri dev`) приложение живет в консоли: без
    /// этого обработчика Ctrl+C убивал процесс мгновенно, и рабочий стол
    /// оставался с чернотой вместо обоев до перезапуска.
    pub unsafe fn install_console_ctrl_handler() {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        unsafe extern "system" fn console_handler(ctrl: u32) -> i32 {
            // 0 = CTRL_C_EVENT, 1 = CTRL_BREAK_EVENT, 2 = CTRL_CLOSE_EVENT,
            // 5 = CTRL_LOGOFF_EVENT, 6 = CTRL_SHUTDOWN_EVENT
            if ctrl <= 2 || ctrl == 5 || ctrl == 6 {
                unsafe {
                    console_exit_cleanup();
                }
            }
            // 0 (FALSE): пусть сработает стандартный обработчик — процесс завершится
            0
        }
        SetConsoleCtrlHandler(Some(console_handler), 1);
    }
}

#[tauri::command]
fn set_as_wallpaper(app: AppHandle, monitor_index: Option<usize>) -> Result<bool, String> {
    // Запоминаем монитор: «Скрыть» из режима обоев открепляет окно, а
    // «Показать» встраивает его обратно на ЭТОМ мониторе
    #[cfg(windows)]
    win::LAST_WALLPAPER_MONITOR
        .store(monitor_index.map(|m| m as isize).unwrap_or(-1), Ordering::SeqCst);

    let window = app.get_webview_window("main").ok_or("window not found")?;

    // Определить целевой монитор
    let monitors = window
        .available_monitors()
        .map_err(|e| format!("monitors: {}", e))?;
    if monitors.is_empty() {
        return Err("no monitors available".into());
    }
    let target = monitors
        .get(monitor_index.unwrap_or(0))
        .or_else(|| monitors.first())
        .ok_or("monitor not found")?;

    let mx = target.position().x;
    let my = target.position().y;
    let mw = target.size().width as i32;
    let mh = target.size().height as i32;
    eprintln!(
        "[wallpaper] target monitor: {}x{} at ({},{})",
        mw, mh, mx, my
    );

    // 1. Состояние Tauri держим согласованным (чтобы unset потом корректно вернул)
    window
        .set_decorations(false)
        .map_err(|e| format!("set_decorations: {}", e))?;
    window
        .set_skip_taskbar(true)
        .map_err(|e| format!("set_skip_taskbar: {}", e))?;
    window
        .set_resizable(false)
        .map_err(|e| format!("set_resizable: {}", e))?;
    window
        .set_minimizable(false)
        .map_err(|e| format!("set_minimizable: {}", e))?;
    window
        .set_maximizable(false)
        .map_err(|e| format!("set_maximizable: {}", e))?;

    // 2. Win32 — только на Windows. Сначала пробуем встроить окно в рабочий
    //    стол (WorkerW, режим Lively), иначе — fallback на дно z-order.
    #[cfg(windows)]
    {
        win::WALLPAPER_ON.store(true, Ordering::SeqCst);
        win::reset_embed_state();
        win::EMBED_PARENT.store(0, Ordering::SeqCst);
        // Убираем возможную черноту от прошлого прерванного сеанса обоев
        unsafe {
            win::repaint_desktop();
        }
        if let Ok(h) = window.hwnd() {
            let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
            win::WALL_HWND.store(h as isize, Ordering::SeqCst);
            unsafe {
                if !win::make_shell_child(h, mx, my, mw, mh) {
                    // Fallback: окно поверх обоев на дне z-order. mh - 1: окно
                    // ровно с монитор + фокус = Windows считает это
                    // «фуллскрин-видео» и сам прячет панель задач. Минус 1px
                    // отключает это.
                    // ВАЖНО: watchdog продолжит ретраить встраивание раз в 2с
                    // (RETRY_EMBED) — например, если shell был занят или среди
                    // WorkerW нашелся зомби. Без спама по оболочке.
                    win::CHILD_MODE.store(false, Ordering::SeqCst);
                    win::RETRY_EMBED.store(true, Ordering::SeqCst);
                    eprintln!("[wallpaper] встроиться в рабочий стол не удалось — fallback: дно z-order (буду пробовать встроиться ещё)");
                    win::apply_wallpaper_geometry(h, mx, my, mw, mh - 1);
                    win::send_to_bottom(h);
                } else {
                    win::RETRY_EMBED.store(false, Ordering::SeqCst);
                }
                // Пересылка ввода (мышь/клавиатура) через низкоуровневые хуки:
                // окно лежит ПОД слоем иконок, физический ввод туда не доходит
                win::install_input_hooks();
            }
        }

        // 3. Страховка: 2 раза в секунду мягко проверяем состояние окна
        // (только чтение — никаких постоянных SetWindowPos, они давали мерцание)
        // ПЕРЕУСТАНОВКА ТЕКУЩИХ ОБОЕВ: в момент встраивания shell «запекает»
        // в фон артефакты (тёмно-синий фон окна, рамка на втором мониторе).
        // Повторная установка ТЕКУЩЕЙ картинки их убирает — это проверено
        // пользователем. Второй проход через 2.5с — на случай, когда shell
        // досоздает spawned WorkerW позже.
        unsafe {
            win::refresh_wallpaper_spi();
        }
        std::thread::spawn(|| unsafe {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            win::refresh_wallpaper_spi();
        });
        if !win::WATCHDOG_RUNNING.swap(true, Ordering::SeqCst) {
            let app_handle = app.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                    if !win::WALLPAPER_ON.load(Ordering::SeqCst) {
                        win::WATCHDOG_RUNNING.store(false, Ordering::SeqCst);
                        break;
                    }
                    let app2 = app_handle.clone();
                    let _ = app_handle.run_on_main_thread(move || {
                        let Some(w) = app2.get_webview_window("main") else {
                            return;
                        };
                        let Ok(h) = w.hwnd() else { return };
                        let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
                        unsafe {
                            win::ensure_wallpaper_state(h, &app2);
                        }
                    });
                }
            });
        }
    }

    // Режим обоев сохраняем для восстановления после перезапуска ПК
    persist_wallpaper_mode(&app, true, monitor_index);

    let _ = window.show();
    // Сообщаем JS, что режим обоев включён (даже при авто-восстановлении на
    // старте — без этого __wpWallpaperMode оставался false, applyWallQuality
    // не звался и качество обоев не применялось: GPU молол на 60 FPS / 1x
    // независимо от выбранного eco/normal. Через кнопку «Установить как обои»
    // всё работало, т.к. JS сам звал applyWallQuality(true).)
    {
        use tauri::Emitter;
        let _ = app.emit("wp-wallpaper", true);
    }
    eprintln!("[wallpaper] окно переведено в режим обоев (встроено в рабочий стол, Win+D-proof)");
    Ok(true)
}

#[tauri::command]
fn unset_wallpaper(app: AppHandle) -> Result<bool, String> {
    #[cfg(windows)]
    {
        win::WALLPAPER_ON.store(false, Ordering::SeqCst);
        win::WATCHDOG_RUNNING.store(false, Ordering::SeqCst);
        win::RETRY_EMBED.store(false, Ordering::SeqCst);
    }

    let window = app.get_webview_window("main").ok_or("window not found")?;

    window
        .set_decorations(true)
        .map_err(|e| format!("set_decorations: {}", e))?;
    window
        .set_skip_taskbar(false)
        .map_err(|e| format!("set_skip_taskbar: {}", e))?;
    window
        .set_resizable(true)
        .map_err(|e| format!("set_resizable: {}", e))?;
    window
        .set_minimizable(true)
        .map_err(|e| format!("set_minimizable: {}", e))?;
    window
        .set_maximizable(true)
        .map_err(|e| format!("set_maximizable: {}", e))?;

    // Открепляем от рабочего стола (если был встроен) и возвращаем стиль
    #[cfg(windows)]
    if let Ok(h) = window.hwnd() {
        let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
        unsafe {
            win::detach_from_shell(h, false, &app);
            win::restore_window_style(h);
        }
        win::WALL_HWND.store(0, Ordering::SeqCst);
        win::EMBED_PARENT.store(0, Ordering::SeqCst);
    }

    window
        .set_size(tauri::Size::Physical(tauri::PhysicalSize {
            width: 1280,
            height: 800,
        }))
        .map_err(|e| format!("set_size: {}", e))?;
    window
        .set_position(tauri::Position::Physical(tauri::PhysicalPosition {
            x: 100,
            y: 100,
        }))
        .map_err(|e| format!("set_position: {}", e))?;
    window
        .set_focus()
        .map_err(|e| format!("set_focus: {}", e))?;

    // Режим обоев выключен — сбрасываем флаг восстановления
    persist_wallpaper_mode(&app, false, None);

    // Сообщаем JS, что режим обоев выключен — applyWallQuality(false)
    // вернёт 60 FPS / 1x (полный рендер окна приложения).
    {
        use tauri::Emitter;
        let _ = app.emit("wp-wallpaper", false);
    }
    eprintln!("[wallpaper] окно возвращено в обычный режим");
    Ok(true)
}

// ===== Автозапуск =====
#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    let autostart = app.autolaunch();
    if enabled {
        autostart.enable().map_err(|e| format!("enable: {}", e))?;
    } else {
        autostart.disable().map_err(|e| format!("disable: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
fn is_autostart_enabled(app: AppHandle) -> bool {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().unwrap_or(false)
}

// ===== Интерактивные зоны для пересылки кликов =====
// JS присылает прямоугольники окон приложения (clock/task manager/settings,
// всплывающие панели, контекстное меню) в CSS-пикселях относительно окна
// обоев + devicePixelRatio. Rust переводит их в физические экранные
// координаты (MON_X + css * dpr) — именно их проверяет low-level хук мыши:
// клик/колесо по зоне пересылается в webview, вне зоны — уходит рабочему
// столу (иконки двигаются без заеданий).
#[tauri::command]
fn set_interactive_rects(rects: Vec<f64>, dpr: f64) {
    #[cfg(windows)]
    {
        let mx = win::MON_X.load(Ordering::SeqCst) as f64;
        let my = win::MON_Y.load(Ordering::SeqCst) as f64;
        let scale = if dpr.is_finite() && dpr > 0.0 { dpr } else { 1.0 };
        let mut zones: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(rects.len() / 4);
        let mut i = 0;
        while i + 3 < rects.len() {
            let x1 = (mx + rects[i] * scale) as i32;
            let y1 = (my + rects[i + 1] * scale) as i32;
            let x2 = (mx + rects[i + 2] * scale) as i32;
            let y2 = (my + rects[i + 3] * scale) as i32;
            if x2 > x1 && y2 > y1 {
                zones.push((x1, y1, x2, y2));
            }
            i += 4;
        }
        *win::INTERACTIVE_RECTS.lock().unwrap() = zones;
    }
    #[cfg(not(windows))]
    let _ = (rects, dpr);
}

// ===== Точка входа =====

/// Пересоздание главного окна (после того как explorer его снёс вместе с
/// WorkerW — WS_CHILD умирает вместе с родителем). Приложение остаётся в трее.
/// Если режим обоев был включён — новое окно сразу встраивается обратно.
fn recreate_main_window(app: &tauri::AppHandle) {
    use tauri::Manager;
    if app.get_webview_window("main").is_some() {
        return; // уже есть
    }
    let cfg = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "main")
        .cloned();
    let Some(cfg) = cfg else {
        eprintln!("[wallpaper] не нашёл конфиг окна main — пересоздание невозможно");
        return;
    };
    let build = tauri::WebviewWindowBuilder::from_config(app, &cfg).and_then(|b| b.build());
    match build {
        Ok(w) => {
            eprintln!("[wallpaper] главное окно пересоздано (после перезапуска explorer)");
            let _ = w.show();
            // Если перед смертью окна пользователь спрятал его через трей —
            // пересозданное окно тоже прячем
            #[cfg(windows)]
            if win::HIDDEN_BY_USER.load(Ordering::SeqCst) {
                let _ = w.hide();
            }
            #[cfg(windows)]
            {
                let _ = w.set_decorations(false);
                let _ = w.set_skip_taskbar(true);
                let _ = w.set_resizable(false);
                let _ = w.set_minimizable(false);
                let _ = w.set_maximizable(false);
                if let Ok(h) = w.hwnd() {
                    let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
                    win::WALL_HWND.store(h as isize, Ordering::SeqCst);
                    unsafe {
                        win::install_hook(h);
                    }
                    let mx = win::MON_X.load(Ordering::SeqCst) as i32;
                    let my = win::MON_Y.load(Ordering::SeqCst) as i32;
                    let mw = win::MON_W.load(Ordering::SeqCst) as i32;
                    let mh = win::MON_H.load(Ordering::SeqCst) as i32;
                    if mw > 0 {
                        unsafe {
                            if !win::make_shell_child(h, mx, my, mw, mh) {
                                win::CHILD_MODE.store(false, Ordering::SeqCst);
                                win::RETRY_EMBED.store(true, Ordering::SeqCst);
                                win::apply_wallpaper_geometry(h, mx, my, mw, mh - 1);
                                win::send_to_bottom(h);
                            } else {
                                win::RETRY_EMBED.store(false, Ordering::SeqCst);
                            }
                        }
                    }
                }
            }
        }
        Err(e) => eprintln!("[wallpaper] пересоздание окна не удалось: {}", e),
    }
}

// ===== Трей: показать/скрыть окно. Используются и пунктом меню, и кликом
// по иконке, поэтому логика общая.
fn hide_main_window(app: &AppHandle) {
    #[cfg(windows)]
    {
        // РЕЖИМ ОБОЕВ + «Скрыть»: выходим из режима — окно открепляется от
        // стола, shell пересобирает слой обоев (стол становится обычным), окно
        // прячется в трей. При «Показать» RESTORE_WALLPAPER_ON_SHOW включает
        // обои обратно: окно снова встраивается в рабочий стол.
        if win::WALLPAPER_ON.load(Ordering::SeqCst) {
            win::RESTORE_WALLPAPER_ON_SHOW.store(true, Ordering::SeqCst);
            if let Some(window) = app.get_webview_window("main") {
                if let Ok(h) = window.hwnd() {
                    let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
                    unsafe {
                        // hide=true: ShowWindow(SW_HIDE) ДО открепления — окно
                        // не мелькает поверх стола в промежуточном кадре
                        win::detach_from_shell(h, true, app);
                        win::restore_window_style(h);
                    }
                    win::WALL_HWND.store(0, Ordering::SeqCst);
                    win::EMBED_PARENT.store(0, Ordering::SeqCst);
                }
            }
            win::WALLPAPER_ON.store(false, Ordering::SeqCst);
            win::WATCHDOG_RUNNING.store(false, Ordering::SeqCst);
            win::RETRY_EMBED.store(false, Ordering::SeqCst);
            win::HIDDEN_BY_USER.store(true, Ordering::SeqCst);
            win::RENDER_PAUSED.store(true, Ordering::SeqCst);
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.hide();
            }
            // Скрытое окно не жжет GPU: все JS-циклы стоят (__wpPaused)
            let _ = app.emit_to("main", "wp-occlusion", true);
            return;
        }
        // Обычный режим: прячем окно как есть. HIDDEN_BY_USER не дает сторожу
        // показать окно обратно, рендер ставится на паузу — GPU ~0.
        win::HIDDEN_BY_USER.store(true, Ordering::SeqCst);
        win::RENDER_PAUSED.store(true, Ordering::SeqCst);
    }
    #[cfg(not(windows))]
    let _ = app;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
        // Скрытое окно не должно жечь GPU: ставим рендер на паузу (на JS
        // останавливаются все циклы отрисовки через __wpPaused)
        let _ = app.emit_to("main", "wp-occlusion", true);
    }
}

/// The control center: a real second window that floats above both the normal
/// desktop window and the wallpaper-embedded window. It loads the same
/// index.html with #settings so it can reuse every background/preview helper
/// (instead of duplicating the whole background engine).
fn show_settings_window(app: &AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
        return;
    }
    let builder = tauri::WebviewWindowBuilder::new(
        app,
        "settings",
        tauri::WebviewUrl::App("index.html#settings".into()),
    )
    .title("windppaper · settings")
    .inner_size(1040.0, 720.0)
    .min_inner_size(820.0, 540.0)
    .decorations(false)
    .transparent(false)
    .resizable(true)
    .center();
    if let Err(e) = builder.build() {
        eprintln!("[settings] cannot create window: {}", e);
    }
}

#[tauri::command]
async fn open_settings_window(app: AppHandle) -> Result<(), String> {
    show_settings_window(&app);
    Ok(())
}

#[tauri::command]
fn close_settings_window(app: AppHandle) -> Result<(), String> {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.close();
    }
    Ok(())
}

#[tauri::command]
fn minimize_settings_window(app: AppHandle) -> Result<(), String> {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.minimize();
    }
    Ok(())
}

#[tauri::command]
fn toggle_settings_maximize(app: AppHandle) -> Result<bool, String> {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("settings") {
        let maximized = w.is_maximized().unwrap_or(false);
        if maximized {
            let _ = w.unmaximize();
        } else {
            let _ = w.maximize();
        }
        return Ok(!maximized);
    }
    Ok(false)
}

#[tauri::command]
fn start_settings_drag(app: AppHandle) -> Result<(), String> {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("settings") {
        w.start_dragging().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn get_wallpaper_mode() -> Result<bool, String> {
    #[cfg(windows)]
    {
        return Ok(win::WALLPAPER_ON.load(Ordering::SeqCst));
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

// Remember enough about the wallpaper state to put the desktop back exactly
// where it was after the layout editor closes.
static EDIT_WAS_WALLPAPER: AtomicBool = AtomicBool::new(false);
static EDIT_WALLPAPER_MONITOR: AtomicIsize = AtomicIsize::new(-1);

#[tauri::command]
fn enter_editor_mode(app: AppHandle) -> Result<bool, String> {
    use tauri::Emitter;
    let window = app
        .get_webview_window("main")
        .ok_or("main window not found")?;

    #[cfg(windows)]
    {
        let was = win::WALLPAPER_ON.load(Ordering::SeqCst);
        EDIT_WAS_WALLPAPER.store(was, Ordering::SeqCst);
        EDIT_WALLPAPER_MONITOR.store(win::LAST_WALLPAPER_MONITOR.load(Ordering::SeqCst), Ordering::SeqCst);
        if was {
            win::WALLPAPER_ON.store(false, Ordering::SeqCst);
            win::WATCHDOG_RUNNING.store(false, Ordering::SeqCst);
            win::RETRY_EMBED.store(false, Ordering::SeqCst);
            if let Ok(h) = window.hwnd() {
                let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
                unsafe {
                    win::detach_from_shell(h, false, &app);
                    win::restore_window_style(h);
                }
                win::WALL_HWND.store(0, Ordering::SeqCst);
                win::EMBED_PARENT.store(0, Ordering::SeqCst);
            }
        }
        win::RENDER_PAUSED.store(false, Ordering::SeqCst);
    }

    // Cover a whole monitor: the desktop icons live behind this window, so the
    // editor looks exactly like the desktop but with nothing clickable behind.
    let _ = window.set_decorations(false);
    let _ = window.set_skip_taskbar(true);
    let _ = window.set_resizable(false);
    let _ = window.set_maximizable(false);
    let _ = window.set_minimizable(false);
    // True fullscreen also hides the taskbar, so the editor shows the
    // wallpaper only — no desktop icons, no shell chrome.
    let _ = window.set_fullscreen(true);
    if let Ok(Some(mon)) = window.primary_monitor() {
        let p = mon.position();
        let s = mon.size();
        let _ = window.set_position(tauri::Position::Physical(tauri::PhysicalPosition {
            x: p.x,
            y: p.y,
        }));
        let _ = window.set_size(tauri::Size::Physical(tauri::PhysicalSize {
            width: s.width,
            height: s.height,
        }));
    }
    let _ = window.show();
    let _ = window.set_focus();
    // Hide (do not close) the control center while the layout editor is active.
    if let Some(settings) = app.get_webview_window("settings") {
        let _ = settings.hide();
    }
    let _ = app.emit("wp-edit-mode", serde_json::json!({ "active": true }));
    // The editor renders at full quality (like a normal window).
    let _ = app.emit("wp-wallpaper", false);
    Ok(true)
}

#[tauri::command]
fn exit_editor_mode(app: AppHandle) -> Result<bool, String> {
    use tauri::Emitter;
    let _ = app.emit("wp-edit-mode", serde_json::json!({ "active": false }));

    let window = app
        .get_webview_window("main")
        .ok_or("main window not found")?;
    let _ = window.set_fullscreen(false);

    let was_wallpaper = EDIT_WAS_WALLPAPER.swap(false, Ordering::SeqCst);
    let monitor = EDIT_WALLPAPER_MONITOR.swap(-1, Ordering::SeqCst);
    if was_wallpaper {
        let mon = if monitor >= 0 { Some(monitor as usize) } else { None };
        let result = set_as_wallpaper(app.clone(), mon);
        // Bring the control center back after the editor closes.
        show_settings_window(&app);
        return result.map(|_| true);
    }

    let _ = window.set_decorations(true);
    let _ = window.set_skip_taskbar(false);
    let _ = window.set_resizable(true);
    let _ = window.set_maximizable(true);
    let _ = window.set_minimizable(true);
    let _ = window.maximize();
    let _ = window.show();
    let _ = window.set_focus();
    show_settings_window(&app);
    Ok(true)
}

fn show_main_window(app: &AppHandle) {
    #[cfg(windows)]
    {
        // «Скрыть» из режима обоев: окно было откреплено и спрятано в трей.
        // «Показать» = показываем окно и сразу встраиваем обратно в рабочий
        // стол на том же мониторе (тот же путь, что у команды «Установить
        // как обои»).
        if win::RESTORE_WALLPAPER_ON_SHOW.swap(false, Ordering::SeqCst) {
            win::HIDDEN_BY_USER.store(false, Ordering::SeqCst);
            win::RENDER_PAUSED.store(false, Ordering::SeqCst);
            let mon = win::LAST_WALLPAPER_MONITOR.load(Ordering::SeqCst);
            let monitor = if mon < 0 { None } else { Some(mon as usize) };
            let _ = set_as_wallpaper(app.clone(), monitor);
            // Обои снова видны — снимаем паузу рендера
            let _ = app.emit_to("main", "wp-occlusion", false);
            return;
        }
        // В режиме обоев (не скрывался) показывать нечего: окно — часть стола
        if win::WALLPAPER_ON.load(Ordering::SeqCst) {
            return;
        }
        win::HIDDEN_BY_USER.store(false, Ordering::SeqCst);
    }
    #[cfg(not(windows))]
    let _ = app;
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = app.emit_to("main", "wp-occlusion", false);
        // Фокус забираем: окно — обычное приложение поверх стола
        let _ = window.set_focus();
    }
}

// ===== Named configs, export / import =====
fn config_dir_of(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?;
    std::fs::create_dir_all(&dir).ok();
    Ok(dir)
}
fn named_configs_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    let dir = config_dir_of(app)?.join("configs");
    std::fs::create_dir_all(&dir).ok();
    Ok(dir)
}
fn clean_cfg_name(name: &str) -> String {
    sanitize_bg_name(name)
}
fn read_json_file(path: &std::path::Path) -> Option<serde_json::Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
}
fn downloads_dir(app: &AppHandle) -> std::path::PathBuf {
    if let Ok(d) = app.path().download_dir() {
        if d.is_dir() {
            return d;
        }
    }
    if let Ok(h) = app.path().home_dir() {
        let d = h.join("Downloads");
        if d.is_dir() {
            return d;
        }
        return h;
    }
    config_dir_of(app).unwrap_or_else(|_| std::path::PathBuf::from("."))
}
fn unique_file_path(dir: &std::path::Path, stem: &str, ext: &str) -> std::path::PathBuf {
    let mut p = dir.join(format!("{}.{}", stem, ext));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{}-{}.{}", stem, i, ext));
        i += 1;
    }
    p
}
fn copy_dir_recursive(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
    if !src.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {}", dst.display(), e))?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if from.is_file() {
            std::fs::copy(&from, &to)
                .map_err(|e| format!("copy {}: {}", from.display(), e))?;
        }
    }
    Ok(())
}
fn zip_add_dir(
    zip: &mut zip::ZipWriter<std::fs::File>,
    _base: &std::path::Path,
    dir: &std::path::Path,
    prefix: &str,
) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", prefix.trim_end_matches('/'), name)
        };
        if path.is_dir() {
            zip_add_dir(zip, _base, &path, &rel)?;
        } else if path.is_file() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let text_like = matches!(
                ext.as_str(),
                "json" | "txt" | "html" | "htm" | "js" | "css" | "svg" | "xml" | "md"
            );
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(if text_like {
                    zip::CompressionMethod::Deflated
                } else {
                    zip::CompressionMethod::Stored
                });
            zip.start_file(rel, opts)
                .map_err(|e| format!("zip entry: {}", e))?;
            let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
            std::io::copy(&mut f, zip).map_err(|e| format!("zip write: {}", e))?;
        }
    }
    Ok(())
}

#[tauri::command]
fn list_named_configs(app: AppHandle) -> Result<Vec<String>, String> {
    let dir = named_configs_dir(&app)?;
    let mut names = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    names.push(stem.to_string());
                }
            }
        }
    }
    names.sort_by_key(|n| n.to_lowercase());
    Ok(names)
}

/// Save a named snapshot. `patch` carries the settings-window state; fields the
/// settings window does not own (desktop window positions) come from the
/// current settings.json, so a saved config restores the layout as well.
#[tauri::command]
fn save_named_config(app: AppHandle, name: String, patch: serde_json::Value) -> Result<String, String> {
    let clean = clean_cfg_name(&name);
    if clean.is_empty() {
        return Err("Config name is empty".into());
    }
    let cur_path = settings_path(&app);
    let mut state = read_json_file(&cur_path).unwrap_or_else(|| serde_json::json!({}));
    if let (Some(dst), Some(src)) = (state.as_object_mut(), patch.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let path = named_configs_dir(&app)?.join(format!("{}.json", clean));
    let pretty = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    std::fs::write(&path, pretty).map_err(|e| format!("write config: {}", e))?;
    Ok(clean)
}

#[tauri::command]
fn delete_named_config(app: AppHandle, name: String) -> Result<(), String> {
    let clean = clean_cfg_name(&name);
    let path = named_configs_dir(&app)?.join(format!("{}.json", clean));
    if path.is_file() {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
fn load_named_config(app: AppHandle, name: String) -> Result<serde_json::Value, String> {
    use tauri::Emitter;
    let clean = clean_cfg_name(&name);
    let path = named_configs_dir(&app)?.join(format!("{}.json", clean));
    let state = read_json_file(&path).ok_or_else(|| "Config not found".to_string())?;
    let pretty = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    std::fs::write(settings_path(&app), pretty).map_err(|e| e.to_string())?;
    let _ = app.emit(
        "wp-settings-changed",
        serde_json::json!({ "source": "config", "state": state }),
    );
    Ok(state)
}

/// Export a single config as a JSON file into Downloads. Returns the file path.
/// `name` = saved config to export; when `config` (current state) is passed the
/// current settings.json (including window positions) is merged in.
#[tauri::command]
fn export_config_json(
    app: AppHandle,
    name: Option<String>,
    config: Option<serde_json::Value>,
) -> Result<String, String> {
    let (file_stem, state) = if let Some(n) = name.clone() {
        let clean = clean_cfg_name(&n);
        let path = named_configs_dir(&app)?.join(format!("{}.json", clean));
        let mut s = read_json_file(&path).ok_or_else(|| "Config not found".to_string())?;
        if let Some(patch) = config.as_ref().and_then(|v| v.as_object()) {
            if let Some(dst) = s.as_object_mut() {
                for (k, v) in patch {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        (clean, s)
    } else {
        let cur_path = settings_path(&app);
        let mut s = read_json_file(&cur_path).unwrap_or_else(|| serde_json::json!({}));
        if let Some(patch) = config.as_ref().and_then(|v| v.as_object()) {
            if let Some(dst) = s.as_object_mut() {
                for (k, v) in patch {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        ("current".to_string(), s)
    };
    let dir = downloads_dir(&app);
    let path = unique_file_path(&dir, &format!("{}-windpaper-config", file_stem), "json");
    let pretty = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    std::fs::write(&path, pretty).map_err(|e| format!("write export: {}", e))?;
    Ok(path.to_string_lossy().to_string())
}

#[derive(serde::Serialize)]
struct ImportedState {
    path: String,
    state: serde_json::Value,
}

#[tauri::command]
async fn import_config_json(app: AppHandle) -> Result<Option<ImportedState>, String> {
    use tauri::Emitter;
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Load Windpaper config")
        .add_filter("Windpaper config (*.json)", &["json"])
        .pick_file()
        .await;
    let Some(file) = picked else { return Ok(None) };
    let src = file.path().to_path_buf();
    let state = read_json_file(&src).ok_or_else(|| "Not a valid config JSON".to_string())?;
    if !state.is_object() {
        return Err("Config file must contain a JSON object".into());
    }
    let pretty = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
    std::fs::write(settings_path(&app), pretty).map_err(|e| e.to_string())?;
    let _ = app.emit(
        "wp-settings-changed",
        serde_json::json!({ "source": "config", "state": state }),
    );
    Ok(Some(ImportedState {
        path: src.to_string_lossy().to_string(),
        state,
    }))
}

/// Full backup: all named configs, current settings, custom backgrounds and
/// imported Wallpaper Engine wallpapers packed into one ZIP in Downloads.
#[tauri::command]
async fn export_all_zip(app: AppHandle) -> Result<String, String> {
    let dir = downloads_dir(&app);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = unique_file_path(&dir, &format!("windpaper-backup-{}", now), "zip");
    let a = app.clone();
    let target = path.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let cfg = config_dir_of(&a)?;
        let file = std::fs::File::create(&target).map_err(|e| format!("create zip: {}", e))?;
        let mut zip = zip::ZipWriter::new(file);
        // current settings
        let sp = settings_path(&a);
        if sp.is_file() {
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zip.start_file("settings.json", opts).map_err(|e| e.to_string())?;
            let mut f = std::fs::File::open(&sp).map_err(|e| e.to_string())?;
            std::io::copy(&mut f, &mut zip).map_err(|e| e.to_string())?;
        }
        zip_add_dir(&mut zip, &cfg, &cfg.join("configs"), "configs")?;
        zip_add_dir(&mut zip, &cfg, &cfg.join("backgrounds"), "backgrounds")?;
        zip_add_dir(&mut zip, &cfg, &cfg.join("we-scenes"), "we-scenes")?;
        zip.finish().map_err(|e| format!("finish zip: {}", e))?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(path.to_string_lossy().to_string())
}

fn extract_zip_to(zip_path: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    let file = std::fs::File::open(zip_path).map_err(|e| format!("open zip: {}", e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("not a zip: {}", e))?;
    std::fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out = dest.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).ok();
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).ok();
            }
            let mut f = std::fs::File::create(&out).map_err(|e| e.to_string())?;
            std::io::copy(&mut entry, &mut f).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn find_dir_by_name(
    root: &std::path::Path,
    wanted: &str,
    depth: usize,
) -> Option<std::path::PathBuf> {
    if !root.is_dir() || depth == 0 {
        return None;
    }
    let rd = std::fs::read_dir(root).ok()?;
    let mut subdirs = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if e.file_name().to_string_lossy() == wanted {
                return Some(p);
            }
            subdirs.push(p);
        }
    }
    for d in subdirs {
        if let Some(found) = find_dir_by_name(&d, wanted, depth - 1) {
            return Some(found);
        }
    }
    None
}

fn rebase_imported_state(state: &mut serde_json::Value, cfg: &std::path::Path) {
    let bgs_root = cfg.join("backgrounds");
    let we_root = cfg.join("we-scenes");
    let mut dropped: Vec<String> = Vec::new();
    if let Some(arr) = state.get_mut("customBgs").and_then(|v| v.as_array_mut()) {
        for b in arr.iter_mut() {
            let kind = b.get("kind").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if kind == "we" {
                let old = b.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let folder = std::path::Path::new(&old)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let mut found = None;
                if !folder.is_empty() {
                    if let Some(p) = find_dir_by_name(&we_root, &folder, 3) {
                        found = Some(p);
                    } else if let Some(name) = b.get("name").and_then(|v| v.as_str()) {
                        if !name.is_empty() {
                            found = find_dir_by_name(&we_root, name, 3);
                        }
                    }
                }
                if let Some(p) = found {
                    if let Some(o) = b.as_object_mut() {
                        o.insert(
                            "path".into(),
                            serde_json::Value::String(p.to_string_lossy().to_string()),
                        );
                    }
                } else if let Some(name) = b.get("name").and_then(|v| v.as_str()) {
                    dropped.push(format!("custom:{}", name));
                }
            } else {
                let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let file = b.get("file").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let mut new_name: Option<String> = None;
                if !name.is_empty() && !file.is_empty() && bgs_root.join(&name).join(&file).is_file() {
                    new_name = Some(name.clone());
                } else if !file.is_empty() {
                    if let Ok(rd) = std::fs::read_dir(&bgs_root) {
                        for e in rd.flatten() {
                            if e.path().is_dir() && e.path().join(&file).is_file() {
                                new_name = Some(e.file_name().to_string_lossy().to_string());
                                break;
                            }
                        }
                    }
                }
                if let Some(nn) = new_name {
                    if let Some(o) = b.as_object_mut() {
                        o.insert("name".into(), serde_json::Value::String(nn));
                    }
                } else if !name.is_empty() {
                    dropped.push(format!("custom:{}", name));
                }
            }
        }
        arr.retain(|b| {
            let kind = b.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "we" {
                if let Some(p) = b.get("path").and_then(|v| v.as_str()) {
                    return std::path::Path::new(p).is_dir();
                }
                false
            } else {
                let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let file = b.get("file").and_then(|v| v.as_str()).unwrap_or("");
                !name.is_empty() && !file.is_empty() && bgs_root.join(name).join(file).is_file()
            }
        });
    }
    if let Some(mode) = state.get("bgMode").and_then(|v| v.as_str()).map(|s| s.to_string()) {
        if let Some(n) = mode.strip_prefix("custom:") {
            let still = state
                .get("customBgs")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter().any(|b| {
                        b.get("name").and_then(|v| v.as_str()) == Some(n)
                    })
                })
                .unwrap_or(false);
            if !still {
                state["bgMode"] = serde_json::json!("smoke");
            }
        }
    }
}

/// Import a full backup ZIP: copies wallpapers + configs into appdata, fixes
/// wallpaper paths, writes settings.json and returns the new state.
#[tauri::command]
async fn import_all_zip(app: AppHandle) -> Result<Option<ImportedState>, String> {
    use tauri::Emitter;
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Import Windpaper backup")
        .add_filter("Windpaper backup (*.zip)", &["zip"])
        .pick_file()
        .await;
    let Some(file) = picked else { return Ok(None) };
    let src = file.path().to_path_buf();
    let src_for_job = src.clone();
    let a = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let cfg = config_dir_of(&a)?;
        let tmp = cfg.join(".import-tmp");
        if tmp.exists() {
            let _ = std::fs::remove_dir_all(&tmp);
        }
        extract_zip_to(&src_for_job, &tmp)?;
        // The archive may have a single wrapping folder.
        let root = if tmp.join("settings.json").is_file() {
            tmp.clone()
        } else {
            let mut found = tmp.clone();
            if let Ok(rd) = std::fs::read_dir(&tmp) {
                for e in rd.flatten() {
                    if e.path().is_dir() && e.path().join("settings.json").is_file() {
                        found = e.path();
                        break;
                    }
                }
            }
            found
        };
        copy_dir_recursive(&root.join("backgrounds"), &cfg.join("backgrounds"))?;
        copy_dir_recursive(&root.join("we-scenes"), &cfg.join("we-scenes"))?;
        copy_dir_recursive(&root.join("configs"), &cfg.join("configs"))?;
        let mut state = read_json_file(&root.join("settings.json"))
            .ok_or_else(|| "Backup has no settings.json".to_string())?;
        rebase_imported_state(&mut state, &cfg);
        let pretty = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
        std::fs::write(settings_path(&a), pretty).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(state)
    })
    .await
    .map_err(|e| e.to_string())??;
    let _ = app.emit(
        "wp-settings-changed",
        serde_json::json!({ "source": "config", "state": result }),
    );
    Ok(Some(ImportedState {
        path: src.to_string_lossy().to_string(),
        state: result,
    }))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // === Один экземпляр приложения ===
    // Зомби-копии (например, пережили закрытие терминала с npm run dev)
    // продолжают держать СВОИ хуки ввода и своё окно: из-за двух хуков курсор
    // мигает стрелка/палец и дёргается при перетаскивании окон, а на экране
    // остаются лишние тёмные слои. Вторая копия сразу выходит с подсказкой.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "Local\\windppaper-single-instance"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if !m.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
            eprintln!("[app] another wireframe-desktop instance is already running — exiting.");
            eprintln!("[app] Close the old instance: tray → Quit, or task manager → windppaper.exe.");
            std::process::exit(0);
        }
        // Handle не закрываем: мьютекс живёт до конца процесса и отпускается сам.
        // Ctrl+C / закрытие терминала больше не оставляет черноту на столе:
        // перед смертью процесса обои открепляются и стол пересобирается.
        win::install_console_ctrl_handler();
    }

    use tauri::{
        menu::{Menu, MenuItem},
        tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .setup(|app| {
            // === Tray иконка ===
            let settings_item =
                MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
            let show_item = MenuItem::with_id(app, "show", "Show desktop", true, None::<&str>)?;
            let hide_item = MenuItem::with_id(app, "hide", "Hide", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu =
                Menu::with_items(app, &[&settings_item, &show_item, &hide_item, &quit_item])?;

            let _tray = TrayIconBuilder::with_id("main-tray")
                // Отдельная tight-иконка для трея: арт вписан в квадрат
                // целиком (без полей), иначе рядом с иконками других
                // программ в трее выглядит мелкой. 48px — источник,
                // Windows сам снижаёт до системного размера (16/20/24).
                .icon(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/tray.png"
                ))
                .expect("embedded ../icons/tray.png"))
                .tooltip("windppaper")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    match event.id().as_ref() {
                        "settings" => {
                            // Creating a webview from the event-loop thread
                            // would block the loop; do it on the async runtime.
                            let app = app.clone();
                            tauri::async_runtime::spawn(async move {
                                show_settings_window(&app);
                            });
                        }
                        "show" => {
                            show_main_window(app);
                        }
                        "hide" => {
                            hide_main_window(app);
                        }
                        "quit" => {
                            // Открепляем окно от стола ДО выхода, иначе на
                            // рабочем столе остается чернота (см. repaint_desktop)
                            #[cfg(windows)]
                            {
                                win::APP_QUITTING.store(true, Ordering::SeqCst);
                                win::WALLPAPER_ON.store(false, Ordering::SeqCst);
                                win::WATCHDOG_RUNNING.store(false, Ordering::SeqCst);
                                if let Some(w) = app.get_webview_window("main") {
                                    if let Ok(h) = w.hwnd() {
                                        let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
                                        unsafe {
                                            win::detach_from_shell(h, true, app);
                                        }
                                    }
                                }
                            }
                            // Wallpaper mode is the normal state now, so keep the
                            // saved monitor for the next launch (auto-start always
                            // embeds the app back into the desktop).
                            app.exit(0);
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            if window.is_visible().unwrap_or(false) {
                                hide_main_window(app);
                            } else {
                                show_main_window(app);
                            }
                        }
                    }
                })
                .build(app)?;

            // === Win32-хук: перехват Win+D/сворачивания для режима обоев ===
            // Ставится один раз на главном потоке до запуска event loop.
            // Пока режим обоев выключен — хук просто пробрасывает всё дальше.
            #[cfg(windows)]
            {
                if let Some(w) = app.get_webview_window("main") {
                    if let Ok(h) = w.hwnd() {
                        unsafe {
                            win::install_hook(h.0 as *mut core::ffi::c_void);
                        }
                    }
                }
                // Лечим черноту от УБИТОЙ прошлой сессии обоев (kill/краш/Ctrl+C
                // в терминале — тогда открепление не успело выполниться)
                unsafe {
                    win::heal_stale_wallpaper();
                }
            }

            // Wallpaper-first startup: the app always goes straight to the
            // desktop — no "set as wallpaper" button needed. The main window is
            // created hidden (tauri.conf.json) so nothing flashes on screen
            // while the WorkerW host is being prepared.
            let restore_app = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1200));
                let (_was_wallpaper, monitor) = saved_wallpaper_mode(&restore_app);
                eprintln!("[wallpaper] авто-запуск в режиме обоев");
                if let Err(e) = set_as_wallpaper(restore_app.clone(), monitor) {
                    // Never leave the user with an invisible app: if embedding
                    // fails, fall back to a normal window.
                    eprintln!("[wallpaper] авто-встраивание не удалось: {}", e);
                    if let Some(w) = restore_app.get_webview_window("main") {
                        let _ = w.show();
                    }
                }
            });

            // === Occlusion-сторож: работает ВСЕГДА, в любом режиме ===
            // Рабочий стол/окно полностью закрыты другим окном — рендер обоев
            // на паузу, GPU ~0. Раньше проверка жила только в watchdog режима
            // обоев — в обычном окне пауза не включалась вообще.
            #[cfg(windows)]
            {
                let oc_app = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        let app2 = oc_app.clone();
                        let _ = oc_app.run_on_main_thread(move || {
                            let Some(w) = app2.get_webview_window("main") else {
                                return;
                            };
                            let Ok(h) = w.hwnd() else { return };
                            let h: win::Hwnd = h.0 as *mut core::ffi::c_void;
                            unsafe {
                                win::apply_render_pause(h, &app2);
                            }
                        });
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            save_settings_patch,
            open_settings_window,
            close_settings_window,
            minimize_settings_window,
            toggle_settings_maximize,
            start_settings_drag,
            get_wallpaper_mode,
            enter_editor_mode,
            exit_editor_mode,
            term_start,
            term_write,
            term_kill,
            get_os_info,
            get_cwd,
            get_system_info,
            get_processes,
            get_bluetooth_devices,
            list_monitors,
            set_as_wallpaper,
            unset_wallpaper,
            set_autostart,
            is_autostart_enabled,
            set_interactive_rects,
            pick_background_file,
            add_custom_background,
            delete_custom_background,
            custom_bg_root,
            we_scene::pick_we_scene_folder,
            we_scene::pick_we_scene_zip,
            we_scene::import_we_scene,
            we_scene::we_scene_info,
            we_scene::delete_we_scene,
            we_scene::read_we_scene_pkg,
            we_scene::read_we_scene_project,
            we_scene::read_we_scene_preview,
            we_scene::we_scene_host_path,
            list_named_configs,
            save_named_config,
            delete_named_config,
            load_named_config,
            export_config_json,
            import_config_json,
            export_all_zip,
            import_all_zip,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            match &event {
                // Выход из-за того что закрылось ПОСЛЕДНЕЕ окно (code = None).
                // В режиме обоев это происходит когда explorer перезапускается и
                // снёс наше окно. НЕ умираем: остаёмся в трее и пересоздаём окно.
                tauri::RunEvent::ExitRequested { code, api, .. } => {
                    #[cfg(windows)]
                    {
                        if code.is_none() && win::WALLPAPER_ON.load(Ordering::SeqCst) {
                            api.prevent_exit();
                        } else if code.is_some() {
                            // Штатный выход: окно больше не пересоздаем
                            win::APP_QUITTING.store(true, Ordering::SeqCst);
                            win::WALLPAPER_ON.store(false, Ordering::SeqCst);
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = (code, api);
                }
                tauri::RunEvent::WindowEvent { label, event, .. } => {
                    #[cfg(windows)]
                    if label == "main" {
                        if let tauri::WindowEvent::Destroyed = event {
                            // При штатном выходе окно НЕ пересоздаем (иначе
                            // приложение не сможет закрыться)
                            if win::WALLPAPER_ON.load(Ordering::SeqCst)
                                && !win::APP_QUITTING.load(Ordering::SeqCst)
                            {
                                let app = app_handle.clone();
                                std::thread::spawn(move || {
                                    std::thread::sleep(std::time::Duration::from_millis(200));
                                    let app_for_closure = app.clone();
                                    let _ = app.run_on_main_thread(move || {
                                        recreate_main_window(&app_for_closure);
                                    });
                                });
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = (label, event);
                }
                // При выходе открепляем окно от рабочего стола и форсируем
                // перерисовку стола — иначе на месте обоев остается чернота
                tauri::RunEvent::Exit => {
                    #[cfg(windows)]
                    {
                        win::APP_QUITTING.store(true, Ordering::SeqCst);
                        win::WALLPAPER_ON.store(false, Ordering::SeqCst);
                        let mut hwnd: win::Hwnd = std::ptr::null_mut();
                        if let Some(w) = app_handle.get_webview_window("main") {
                            if let Ok(h) = w.hwnd() {
                                hwnd = h.0 as *mut core::ffi::c_void;
                            }
                        }
                        unsafe {
                            win::detach_from_shell(hwnd, true, app_handle);
                        }
                    }
                    #[cfg(not(windows))]
                    let _ = app_handle;
                }
                _ => {}
            }
        });
}
