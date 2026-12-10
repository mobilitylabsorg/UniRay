//! macOS: the small panel under the menu bar icon. A click on the icon opens
//! it: the mascot, the state, the main switch and the work networks' switches
//! (src/views/PanelView.vue). It closes when it loses the focus; the menu
//! with everything else stays on the right click.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, Rect, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

pub const LABEL: &str = "panel";
const WIDTH: f64 = 300.0;
const HEIGHT: f64 = 360.0;
/// Between the menu bar and the panel.
const GAP: f64 = 6.0;

/// When the panel was last shown, and when losing the focus last hid it.
static SHOWN: Mutex<Option<Instant>> = Mutex::new(None);
static HIDDEN: Mutex<Option<Instant>> = Mutex::new(None);

fn within(mark: &Mutex<Option<Instant>>, span: Duration) -> bool {
    mark.lock().unwrap().is_some_and(|at| at.elapsed() < span)
}

/// The panel lost the focus: it goes away. Not right after it was shown: the
/// focus can pass through something else on its way to a new window.
pub fn on_blur(window: &tauri::Window) {
    if within(&SHOWN, Duration::from_millis(250)) {
        return;
    }
    let _ = window.hide();
    *HIDDEN.lock().unwrap() = Some(Instant::now());
}

fn window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    if let Some(window) = app.get_webview_window(LABEL) {
        return Ok(window);
    }
    WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App("index.html#/panel".into()))
        .title("UniRay")
        .inner_size(WIDTH, HEIGHT)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .build()
}

/// Opens the panel under the icon at `icon`, or closes it when it is open.
pub fn toggle(app: &AppHandle, icon: Rect) {
    let window = match window(app) {
        Ok(window) => window,
        Err(err) => {
            eprintln!("uniray: no menu bar panel: {err}");
            crate::tray::show_main_window(app);
            return;
        }
    };
    if window.is_visible().unwrap_or(false) {
        let _ = window.hide();
        return;
    }
    // The press on the icon took the focus away and hid the panel; its
    // release must not open it again.
    if within(&HIDDEN, Duration::from_millis(400)) {
        return;
    }
    place(&window, icon);
    *SHOWN.lock().unwrap() = Some(Instant::now());
    let _ = window.show();
    let _ = window.set_focus();
}

/// Under the icon, centred on it, inside the screen the icon is on.
fn place(window: &WebviewWindow, icon: Rect) {
    let scale = window.scale_factor().unwrap_or(1.0);
    let position: PhysicalPosition<f64> = icon.position.to_physical(scale);
    let size: PhysicalSize<f64> = icon.size.to_physical(scale);
    let outer = window.outer_size().map(|size| size.width as f64).unwrap_or(WIDTH * scale);
    let mut x = position.x + size.width / 2.0 - outer / 2.0;
    let y = position.y + size.height + GAP * scale;
    if let Ok(Some(monitor)) = window.available_monitors().map(|monitors| {
        monitors.into_iter().find(|monitor| {
            let (left, width) = (monitor.position().x as f64, monitor.size().width as f64);
            position.x >= left && position.x < left + width
        })
    }) {
        let (left, width) = (monitor.position().x as f64, monitor.size().width as f64);
        x = x.clamp(left + GAP * scale, (left + width - outer - GAP * scale).max(left));
    }
    let _ = window.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
}

/// The panel is as tall as what it shows (a network more, a network less).
#[tauri::command]
pub fn panel_height(window: WebviewWindow, height: f64) {
    if window.label() == LABEL {
        let _ = window.set_size(tauri::LogicalSize::new(WIDTH, height.clamp(160.0, 640.0)));
    }
}

/// "Open UniRay" in the panel: the main window, the panel away.
#[tauri::command]
pub fn panel_open_main(app: AppHandle) {
    if let Some(panel) = app.get_webview_window(LABEL) {
        let _ = panel.hide();
    }
    crate::tray::show_main_window(&app);
}
