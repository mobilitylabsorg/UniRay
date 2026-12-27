mod app;
mod commands;
mod core;
mod corp;
mod deeplink;
mod edition;
mod device;
mod error;
mod failover;
mod handoff;
mod logs;
mod mascot;
#[cfg(desktop)]
mod logfile;
mod monitor;
#[cfg(target_os = "macos")]
mod panel;
mod pins;
mod network;
#[cfg(desktop)]
mod owner;
mod nodes;
mod processes;
mod state;
mod stats;
mod subscriptions;
#[cfg(desktop)]
mod sysproxy;
#[cfg(desktop)]
mod tray;
#[cfg(desktop)]
mod uplink;
#[cfg(desktop)]
mod mcp;
mod updater;

use tauri::Manager;
#[cfg(desktop)]
use tauri::RunEvent;

use crate::app::{App, Paths};
use crate::state::Store;

/// A window restored larger than the screen's usable area (a maximized one,
/// a screen that got smaller) would have its bottom under the Dock or the
/// taskbar: it is shrunk and moved to fit inside it.
#[cfg(desktop)]
fn fit_to_screen(window: &tauri::WebviewWindow) {
    let (Ok(Some(monitor)), Ok(size), Ok(position)) = (window.current_monitor(), window.outer_size(), window.outer_position()) else {
        return;
    };
    let area = monitor.work_area();
    let width = size.width.min(area.size.width);
    let height = size.height.min(area.size.height);
    let x = position.x.clamp(area.position.x, area.position.x + (area.size.width - width) as i32);
    let y = position.y.clamp(area.position.y, area.position.y + (area.size.height - height) as i32);
    if (width, height) != (size.width, size.height) {
        // set_size takes the size of the content: the frame and the title bar
        // come on top of it.
        let inner = window.inner_size().unwrap_or(size);
        let frame = (size.width.saturating_sub(inner.width), size.height.saturating_sub(inner.height));
        let _ = window.set_size(tauri::PhysicalSize::new(width.saturating_sub(frame.0), height.saturating_sub(frame.1)));
    }
    if (x, y) != (position.x, position.y) {
        let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// The window's content gets this size, in logical pixels, and the window is
/// kept on the screen: the UI widens it for the pages that want the room and
/// narrows it back for the connection screen (src/lib/windowFit.ts).
#[tauri::command]
fn resize_window(window: tauri::WebviewWindow, width: f64, height: f64) {
    #[cfg(desktop)]
    {
        if window.is_maximized().unwrap_or(false) || window.is_fullscreen().unwrap_or(false) {
            return;
        }
        let _ = window.set_size(tauri::LogicalSize::new(width.clamp(360.0, 4096.0), height.clamp(560.0, 4096.0)));
        fit_to_screen(&window);
    }
    #[cfg(not(desktop))]
    let _ = (window, width, height);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut builder = tauri::Builder::default();
    #[cfg(desktop)]
    {
        // A second launch brings the running instance forward instead of
        // fighting it over the ports and the system proxy; with its
        // `deep-link` feature it hands a uniray:// link it was started with
        // (Windows, Linux) to the running one.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_main_window(app);
        }));
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }
    #[cfg(mobile)]
    {
        builder = builder.plugin(core::plugin());
    }
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_deep_link::init())
        .setup(|app| {
            let handle = app.handle().clone();
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            #[cfg(desktop)]
            logfile::init(&data_dir.join("logs"));

            let mut store = Store::load(data_dir.join("state.json"));
            edition::restrict(&mut store.data.settings);
            // Proxy mode with the Kill Switch (an old state file) would fail at the connect.
            let switched_to_tun = store.data.settings.enforce_kill_switch_mode(cfg!(any(target_os = "macos", windows)));
            if switched_to_tun {
                eprintln!("uniray: the Kill Switch needs TUN mode: the mode is switched to TUN");
                let _ = store.save();
            }
            let device = device::detect(&mut store, &app.package_info().version.to_string());
            #[cfg(desktop)]
            let mixed_port = store.data.settings.mixed_port;
            #[cfg(all(desktop, unix))]
            let stale_run_dir = data_dir.join("run");
            let paths = Paths {
                run_dir: data_dir.join("run"),
                #[cfg(desktop)]
                assets: app.path().resolve("resources", tauri::path::BaseDirectory::Resource)?,
                #[cfg(desktop)]
                xray: sidecar("uniray-xray")?,
                #[cfg(desktop)]
                helper: sidecar("uniray-helper")?,
                #[cfg(desktop)]
                engine: sidecar("uniray-engine")?,
                #[cfg(desktop)]
                naive: sidecar("uniray-naive")?,
                #[cfg(desktop)]
                ovpn: sidecar("uniray-ovpn")?,
                #[cfg(desktop)]
                cp: sidecar("uniray-cp")?,
            };
            app.manage(App::new(store, device, paths));
            if switched_to_tun {
                // No window listens yet: the frontend takes it at its start.
                app.state::<App>().pending_notices.lock().unwrap().push("killSwitchTun".into());
            }
            app.manage(updater::Updates::default());
            updater::spawn_checks(handle.clone());
            deeplink::install(&handle);

            #[cfg(desktop)]
            {
                if let Some(window) = app.get_webview_window("main") {
                    fit_to_screen(&window);
                }
                app.manage(mcp::Mcp::default());
                mcp::apply(&handle);
                if let Err(err) = tray::create(&handle) {
                    eprintln!("uniray: no tray icon: {err}");
                }
                sysproxy::init(&data_dir);
                tauri::async_runtime::spawn(sysproxy::reset_if_stale(mixed_port));
                // A core the last run left behind (the app was killed) would
                // go on proxying and hold the port.
                #[cfg(unix)]
                tauri::async_runtime::spawn(async move { core::reap_stale_core(&stale_run_dir).await });
                #[cfg(unix)]
                spawn_signal_quit(handle.clone());
            }
            #[cfg(desktop)]
            subscriptions::spawn_auto_update(handle);
            #[cfg(mobile)]
            tauri::async_runtime::spawn(async move {
                // Subscription requests carry the device's HWID, so learn it first.
                core::init_device(&handle).await;
                subscriptions::spawn_auto_update(handle);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // The menu bar panel (macOS) is a window too: it goes away when
            // something else is clicked, and it is not "the window is shown".
            #[cfg(target_os = "macos")]
            if window.label() == panel::LABEL {
                if let tauri::WindowEvent::Focused(false) = event {
                    panel::on_blur(window);
                }
                return;
            }
            if let tauri::WindowEvent::Focused(focused) = event {
                window.app_handle().state::<App>().visible.store(*focused, std::sync::atomic::Ordering::Relaxed);
            }
            // Closing the window keeps the connection up; quitting is explicit
            // (tray menu or the button in settings).
            #[cfg(desktop)]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            resize_window,
            #[cfg(target_os = "macos")]
            panel::panel_height,
            #[cfg(target_os = "macos")]
            panel::panel_open_main,
            commands::get_state,
            deeplink::take_deep_links,
            commands::import,
            commands::delete_servers,
            commands::select_server,
            nodes::update_server,
            nodes::clone_server,
            nodes::set_server_detour,
            commands::add_subscription,
            commands::update_subscription,
            commands::update_all_subscriptions,
            commands::delete_subscription,
            commands::save_settings,
            commands::set_kill_switch,
            corp::corp_import,
            corp::corp_checkpoint,
            corp::corp_save,
            corp::corp_delete,
            corp::corp_switch,
            corp::corp_with_vpn,
            corp::corp_otp_code,
            corp::corp_otp_answer,
            corp::corp_reconnect,
            commands::connect,
            commands::disconnect,
            commands::take_notices,
            commands::test_delays,
            commands::cancel_delay_test,
            commands::check_connection,
            commands::list_apps,
            commands::system_colors,
            commands::privilege_state,
            commands::request_shizuku,
            commands::set_keep_awake,
            commands::handoff_start,
            commands::handoff_stop,
            commands::get_logs,
            commands::clear_logs,
            commands::export_backup,
            commands::import_backup,
            mascot::custom_mascot,
            mascot::set_custom_mascot,
            commands::probe_service,
            processes::list_processes,
            commands::speed_test_download,
            commands::speed_test_upload,
            commands::speed_test_multistream_download,
            commands::speed_test_multistream_upload,
            commands::speed_test_probe_latency,
            commands::get_underlying_network,
            commands::run_dpi_probe,
            commands::apply_dpi_fixes,
            commands::quit,
            updater::update_status,
            updater::update_check,
            updater::update_install,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            // On desktop, stop the core and restore the system proxy before
            // leaving. On mobile the VPN service outlives the activity.
            #[cfg(desktop)]
            if let RunEvent::Exit = event {
                tauri::async_runtime::block_on(core::disconnect(app));
            }
            // The window is only hidden when closed. On macOS a click on the
            // Dock icon, or opening the app again, comes as Reopen: without
            // this the hidden window has no way back but the tray.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event {
                tray::show_main_window(app);
            }
            #[cfg(mobile)]
            let _ = (app, event);
        });
}

/// SIGTERM, SIGINT and SIGHUP (logout, `kill`, a terminal closed) quit the way
/// the tray's Quit does: `exit` ends in RunEvent::Exit, which stops the core and
/// restores the system proxy. Without it the proxy stayed on a dead port until
/// the next launch. The startup restore (sysproxy::reset_if_stale) remains for
/// SIGKILL and crashes. A second signal during the cleanup ends the process at
/// once, so a stuck teardown cannot make the app unkillable.
#[cfg(all(desktop, unix))]
fn spawn_signal_quit(app: tauri::AppHandle) {
    use tokio::signal::unix::{signal, SignalKind};
    tauri::async_runtime::spawn(async move {
        let (Ok(mut term), Ok(mut int), Ok(mut hup)) =
            (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup()))
        else {
            eprintln!("uniray: cannot listen for termination signals");
            return;
        };
        for attempt in 0..2 {
            tokio::select! { _ = term.recv() => {}, _ = int.recv() => {}, _ = hup.recv() => {} }
            if attempt == 0 {
                eprintln!("uniray: terminating signal, cleaning up");
                app.exit(0);
            } else {
                std::process::exit(1);
            }
        }
    });
}

/// Path of a bundled sidecar binary: it sits next to the app executable.
#[cfg(desktop)]
fn sidecar(name: &str) -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().ok_or_else(|| std::io::Error::other("the executable has no parent directory"))?;
    Ok(dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}
