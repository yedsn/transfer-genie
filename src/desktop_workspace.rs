use super::{db, AppState};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct EditorGeometry {
    pinned: bool,
    x: Option<i32>,
    y: Option<i32>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Clone, Serialize)]
pub(crate) struct EditorSession {
    tab: Value,
    geometry: EditorGeometry,
    ready: bool,
    active: bool,
    settings: Value,
}

#[derive(Default)]
pub(crate) struct DesktopEditors(Mutex<HashMap<String, EditorSession>>);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorEvent<T> {
    label: String,
    tab_id: String,
    payload: T,
}

fn message<T>(label: &str, editor: &EditorSession, payload: T) -> EditorEvent<T> {
    EditorEvent { label: label.to_string(), tab_id: editor.tab["id"].as_str().unwrap_or_default().to_string(), payload }
}

fn geometry(window: &WebviewWindow) -> tauri::Result<EditorGeometry> {
    let position = window.outer_position()?;
    let size = window.inner_size()?;
    Ok(EditorGeometry {
        pinned: window.is_always_on_top()?,
        x: Some(position.x), y: Some(position.y), width: Some(size.width), height: Some(size.height),
    })
}

fn position_editor(window: &WebviewWindow, main: &WebviewWindow, requested: &EditorGeometry) -> tauri::Result<()> {
    let monitor = match (requested.x, requested.y) {
        (Some(x), Some(y)) => window.monitor_from_point(f64::from(x), f64::from(y))?,
        _ => None,
    }.or(main.current_monitor()?).or(main.primary_monitor()?);
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let size = window.inner_size()?;
        let width = requested.width.unwrap_or(size.width).min(area.size.width);
        let height = requested.height.unwrap_or(size.height).min(area.size.height);
        let x = requested.x.unwrap_or(area.position.x + 36)
            .clamp(area.position.x, area.position.x + (area.size.width - width) as i32);
        let y = requested.y.unwrap_or(area.position.y + 36)
            .clamp(area.position.y, area.position.y + (area.size.height - height) as i32);
        window.set_size(PhysicalSize::new(width, height))?;
        window.set_position(PhysicalPosition::new(x, y))?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn open_desktop_editor(
    main: WebviewWindow,
    app: AppHandle,
    editors: State<'_, DesktopEditors>,
    tab: Value,
    initial_geometry: EditorGeometry,
    settings: Value,
) -> Result<String, String> {
    require_main(&main)?;
    let tab_id = tab["id"].as_str().filter(|id| !id.is_empty()).ok_or("缺少草稿标识")?;
    let label = format!("draft-{}", uuid::Uuid::new_v4());
    {
        let mut sessions = editors.0.lock().unwrap();
        if sessions.values().any(|entry| entry.tab["id"].as_str() == Some(tab_id)) {
            return Err("此草稿已有独立窗口".into());
        }
        sessions.insert(label.clone(), EditorSession { tab: tab.clone(), geometry: initial_geometry.clone(), ready: false, active: false, settings });
    }
    let result = async {
        let window = WebviewWindowBuilder::new(&app, &label, WebviewUrl::App("draft-editor.html".into()))
            .title(tab["title"].as_str().unwrap_or("Transfer Genie"))
            .inner_size(560.0, 420.0)
            .min_inner_size(300.0, 220.0)
            .decorations(false)
            .visible(false)
            .always_on_top(initial_geometry.pinned)
            .build().map_err(|error| error.to_string())?;
        position_editor(&window, &main, &initial_geometry).map_err(|error| error.to_string())?;
        let source = window.clone();
        window.on_window_event(move |event| {
            let app = source.app_handle();
            let editors = app.state::<DesktopEditors>();
            let notification = {
                let mut sessions = editors.0.lock().unwrap();
                if matches!(event, WindowEvent::Destroyed) {
                    sessions.remove(source.label()).filter(|editor| editor.active)
                        .map(|editor| ("desktop-editor-lost", message(source.label(), &editor, serde_json::Value::Null)))
                } else if let Some(editor) = sessions.get(source.label()).filter(|editor| editor.active) {
                    match event {
                        WindowEvent::CloseRequested { api, .. } => {
                            api.prevent_close();
                            let _ = source.emit("desktop-editor-close-requested", ());
                            None
                        }
                        WindowEvent::Moved(_) | WindowEvent::Resized(_) => geometry_of(&source)
                            .map(|value| ("desktop-editor-geometry", message(source.label(), editor, value))),
                        _ => None,
                    }
                } else { None }
            };
            if let Some((event, data)) = notification {
                let _ = app.emit_to("main", event, data);
            }
        });
        for _ in 0..160 {
            if editors.0.lock().unwrap().get(&label).is_some_and(|entry| entry.ready) {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        Err("独立编辑器加载超时".into())
    }.await;
    if let Err(error) = result {
        editors.0.lock().unwrap().remove(&label);
        if let Some(window) = app.get_webview_window(&label) { let _ = window.destroy(); }
        return Err(error);
    }
    Ok(label)
}

fn geometry_of(window: &WebviewWindow) -> Option<Value> {
    geometry(window).ok().and_then(|geometry| serde_json::to_value(geometry).ok())
}

#[tauri::command]
pub(crate) fn read_desktop_editor(window: WebviewWindow, editors: State<'_, DesktopEditors>) -> Result<EditorSession, String> {
    editors.0.lock().unwrap().get(window.label()).cloned().ok_or_else(|| "独立编辑器已关闭".into())
}

#[tauri::command]
pub(crate) fn ready_desktop_editor(window: WebviewWindow, editors: State<'_, DesktopEditors>) -> Result<(), String> {
    let mut sessions = editors.0.lock().unwrap();
    sessions.get_mut(window.label()).ok_or("独立编辑器已关闭")?.ready = true;
    Ok(())
}

#[tauri::command]
pub(crate) async fn activate_desktop_editor(main: WebviewWindow, app: AppHandle, editors: State<'_, DesktopEditors>, label: String, tab: Value) -> Result<EditorGeometry, String> {
    require_main(&main)?;
    let window = app.get_webview_window(&label).ok_or("独立编辑器已关闭")?;
    let geometry = geometry(&window).map_err(|error| error.to_string())?;
    {
        let mut sessions = editors.0.lock().unwrap();
        let editor = sessions.get_mut(&label).filter(|editor| editor.ready && !editor.active && editor.tab["id"] == tab["id"])
            .ok_or("独立编辑器状态已变化")?;
        editor.active = true;
        editor.tab = tab.clone();
    }
    window.emit("desktop-editor-activate", tab).map_err(|error| error.to_string())?;
    window.show().map_err(|error| error.to_string())?;
    let _ = window.set_focus();
    Ok(geometry)
}

#[tauri::command]
pub(crate) async fn close_desktop_editor(main: WebviewWindow, app: AppHandle, editors: State<'_, DesktopEditors>, label: String) -> Result<(), String> {
    require_main(&main)?;
    if editors.0.lock().unwrap().remove(&label).is_some() {
        if let Some(window) = app.get_webview_window(&label) { window.destroy().map_err(|error| error.to_string())?; }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn pin_desktop_editor(window: WebviewWindow, editors: State<'_, DesktopEditors>, pinned: bool) -> Result<EditorGeometry, String> {
    let editor = read_desktop_editor(window.clone(), editors)?;
    if !editor.active { return Err("草稿尚未就绪".into()); }
    window.set_always_on_top(pinned).map_err(|error| error.to_string())?;
    let actual = geometry(&window).map_err(|error| error.to_string())?;
    let _ = window.app_handle().emit_to("main", "desktop-editor-geometry", message(window.label(), &editor, actual.clone()));
    Ok(actual)
}

#[tauri::command]
pub(crate) async fn desktop_editor_action(window: WebviewWindow, editors: State<'_, DesktopEditors>, action: String, payload: Value) -> Result<(), String> {
    let editor = read_desktop_editor(window.clone(), editors)?;
    if !editor.active || !matches!(action.as_str(), "edit" | "return" | "preview" | "send") { return Err("草稿操作不可用".into()); }
    window.app_handle().emit_to("main", "desktop-editor-action", message(window.label(), &editor, serde_json::json!({"action": action, "data": payload})))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn acknowledge_desktop_editor(main: WebviewWindow, app: AppHandle, editors: State<'_, DesktopEditors>, label: String, payload: Value) -> Result<(), String> {
    require_main(&main)?;
    if !editors.0.lock().unwrap().get(&label).is_some_and(|editor| editor.active) { return Err("独立编辑器已关闭".into()); }
    app.emit_to(&label, "desktop-editor-ack", payload).map_err(|error| error.to_string())
}

#[tauri::command]
pub(crate) fn move_desktop_editor(window: WebviewWindow, editors: State<'_, DesktopEditors>) -> Result<(), String> {
    if !read_desktop_editor(window.clone(), editors)?.active { return Err("草稿尚未就绪".into()); }
    window.start_dragging().map_err(|error| error.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspacePointer {
    x: f64,
    y: f64,
    outside_main: bool,
    on_main: bool,
    client_x: f64,
    client_y: f64,
    pressed: bool,
    cancelled: bool,
}

#[cfg(target_os = "macos")]
fn pointer_buttons() -> (bool, bool) {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }
    // CombinedSessionState, left mouse button and Escape.
    unsafe { (CGEventSourceButtonState(0, 0), CGEventSourceKeyState(0, 53)) }
}

#[cfg(target_os = "windows")]
fn pointer_buttons() -> (bool, bool) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
    unsafe { (GetAsyncKeyState(i32::from(VK_LBUTTON)) < 0, GetAsyncKeyState(i32::from(VK_ESCAPE)) < 0) }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn pointer_buttons() -> (bool, bool) { (false, true) }

#[tauri::command]
pub(crate) async fn desktop_workspace_pointer(window: WebviewWindow, app: AppHandle, editors: State<'_, DesktopEditors>) -> Result<WorkspacePointer, String> {
    if window.label() != "main" && !read_desktop_editor(window.clone(), editors)?.active {
        return Err("独立编辑器已关闭".into());
    }
    let main = app.get_webview_window("main").ok_or("主窗口不可用")?;
    let pointer = main.cursor_position().map_err(|error| error.to_string())?;
    let outer = main.outer_position().map_err(|error| error.to_string())?;
    let size = main.outer_size().map_err(|error| error.to_string())?;
    let inner = main.inner_position().map_err(|error| error.to_string())?;
    let inner_size = main.inner_size().map_err(|error| error.to_string())?;
    let scale = main.scale_factor().map_err(|error| error.to_string())?;
    let offset_x = pointer.x - f64::from(inner.x);
    let offset_y = pointer.y - f64::from(inner.y);
    let outside_main = pointer.x < f64::from(outer.x) || pointer.y < f64::from(outer.y)
        || pointer.x >= f64::from(outer.x) + f64::from(size.width)
        || pointer.y >= f64::from(outer.y) + f64::from(size.height);
    let on_main = main.is_visible().unwrap_or(false) && !main.is_minimized().unwrap_or(true)
        && offset_x >= 0.0 && offset_y >= 0.0
        && offset_x < f64::from(inner_size.width) && offset_y < f64::from(inner_size.height)
        && main_is_under_pointer(&main, pointer);
    let (pressed, cancelled) = pointer_buttons();
    Ok(WorkspacePointer { x: pointer.x, y: pointer.y, outside_main, on_main, client_x: offset_x / scale, client_y: offset_y / scale, pressed, cancelled })
}

#[cfg(target_os = "windows")]
fn main_is_under_pointer(main: &WebviewWindow, pointer: PhysicalPosition<f64>) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};
    let Ok(main_hwnd) = main.hwnd() else { return false; };
    let hit = unsafe { WindowFromPoint(POINT { x: pointer.x as i32, y: pointer.y as i32 }) };
    !hit.is_null() && unsafe { GetAncestor(hit, GA_ROOT) } == main_hwnd.0
}

#[cfg(not(target_os = "windows"))]
fn main_is_under_pointer(_main: &WebviewWindow, _pointer: PhysicalPosition<f64>) -> bool { true }

#[derive(Serialize)]
pub(crate) struct WorkspaceSnapshot {
    revision: u32,
    snapshot: String,
}

fn require_main(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("仅主窗口可以访问工作区快照".into());
    }
    Ok(())
}

fn validate_snapshot(snapshot: &str) -> Result<(), String> {
    let parsed: Value = serde_json::from_str(snapshot).map_err(|error| error.to_string())?;
    let invalid = || "工作区快照格式不正确".to_string();
    let panes = parsed["panes"].as_array().ok_or_else(invalid)?;
    let mut ids = HashSet::new();
    let mut insert_tab = |tab: &Value| {
        let id = tab["id"].as_str().filter(|id| !id.is_empty()).ok_or_else(invalid)?;
        if ids.insert(id.to_owned()) {
            Ok(())
        } else {
            Err("工作区包含重复草稿".to_string())
        }
    };
    for pane in panes {
        for tab in pane["tabs"].as_array().ok_or_else(invalid)? {
            insert_tab(tab)?;
        }
    }
    if let Some(detached) = parsed.get("detachedTabs") {
        for entry in detached.as_array().ok_or_else(invalid)? {
            insert_tab(&entry["tab"])?;
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn get_desktop_workspace(
    window: WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Option<WorkspaceSnapshot>, String> {
    require_main(&window)?;
    db::get_desktop_workspace(&state.db_path)
        .map(|row| row.map(|(revision, snapshot)| WorkspaceSnapshot { revision, snapshot }))
        .map_err(|error| format!("读取工作区失败：{error}"))
}

#[tauri::command]
pub(crate) fn save_desktop_workspace(
    window: WebviewWindow,
    state: State<'_, AppState>,
    revision: u32,
    snapshot: String,
) -> Result<u32, String> {
    require_main(&window)?;
    validate_snapshot(&snapshot)?;
    let next_revision = revision.checked_add(1).ok_or("工作区版本超限")?;
    if !db::save_desktop_workspace(&state.db_path, revision, &snapshot)
        .map_err(|error| format!("保存工作区失败：{error}"))?
    {
        return Err("工作区已更新，请重新加载".into());
    }
    Ok(next_revision)
}
