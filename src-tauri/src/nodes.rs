//! Commands of "Advanced node settings": editing a server, cloning one to the
//! user's own, wiring a proxy chain. See `uniray_core::nodes`.
//!
//! A change reconnects a live connection only when the changed server is
//! part of it: its own, a hop of its chain, or a server its rules go through.

use tauri::{AppHandle, Manager};
use uniray_core::model::Server;
use uniray_core::nodes::{self, Edit};

use crate::app::{emit_state, App};
use crate::core;
use crate::error::{CmdError, CmdResult};

/// The ids a live connection depends on, `None` when not connected.
pub(crate) fn live_dependencies(app: &AppHandle) -> Option<Vec<String>> {
    let state = app.state::<App>();
    let active = {
        let connection = state.connection.lock().unwrap();
        if connection.status != core::Status::Connected {
            return None;
        }
        connection.server_id.clone()?
    };
    let store = state.store.lock().unwrap();
    let server = store.data.servers.iter().find(|server| server.id == active)?;
    Some(nodes::dependencies(server, &store.data.servers, &store.data.settings))
}

fn require_advanced(app: &AppHandle) -> CmdResult<()> {
    if app.state::<App>().store.lock().unwrap().data.settings.advanced_nodes {
        Ok(())
    } else {
        Err(CmdError::new("advancedNodesOff", "turn on Advanced node settings first"))
    }
}

/// Reconnects when `id` was or is part of the live connection.
async fn apply(app: &AppHandle, id: &str, before: Option<Vec<String>>) -> CmdResult<()> {
    let after = live_dependencies(app);
    if before.iter().chain(after.iter()).any(|ids| ids.iter().any(|dep| dep == id)) {
        core::reconnect_if_connected(app).await?;
    }
    Ok(())
}

fn not_found() -> CmdError {
    CmdError::new("notFound", "no such server")
}

/// Edits a server of the user's own.
#[tauri::command]
pub async fn update_server(app: AppHandle, id: String, edit: Edit) -> CmdResult<()> {
    require_advanced(&app)?;
    let before = live_dependencies(&app);
    let state = app.state::<App>();
    state
        .update(|store| {
            let server = store.data.servers.iter_mut().find(|server| server.id == id).ok_or_else(not_found)?;
            // An edit that fails leaves the server as it was.
            let mut edited = server.clone();
            nodes::apply_edit(&mut edited, edit)?;
            *server = edited;
            Ok::<(), CmdError>(())
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    apply(&app, &id, before).await
}

/// Makes a copy of a server among the user's own; returns its id.
#[tauri::command]
pub async fn clone_server(app: AppHandle, id: String, name: String) -> CmdResult<String> {
    require_advanced(&app)?;
    let state = app.state::<App>();
    let copy = state
        .update(|store| {
            let position = store.data.servers.iter().position(|server| server.id == id).ok_or_else(not_found)?;
            let copy: Server = nodes::clone_to_manual(&store.data.servers[position], name.trim().to_owned());
            let new_id = copy.id.clone();
            // Next to the original in the list; a subscription's group is
            // contiguous, so the copy goes after the group's last server.
            let group = store.data.servers[position].subscription_id.clone();
            let at = match group {
                Some(group) => store.data.servers.iter().rposition(|server| server.subscription_id.as_deref() == Some(group.as_str())).unwrap_or(position),
                None => position,
            };
            store.data.servers.insert(at + 1, copy);
            Ok::<String, CmdError>(new_id)
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    Ok(copy)
}

/// Sets the server this one is reached through, or clears it. A loop, a
/// server that does not exist and one Xray cannot chain are refused.
#[tauri::command]
pub async fn set_server_detour(app: AppHandle, id: String, detour: Option<String>) -> CmdResult<()> {
    require_advanced(&app)?;
    let before = live_dependencies(&app);
    let state = app.state::<App>();
    state
        .update(|store| {
            nodes::validate_detour(&store.data.servers, &id, detour.as_deref())?;
            let server = store.data.servers.iter_mut().find(|server| server.id == id).ok_or_else(not_found)?;
            server.detour = detour;
            Ok::<(), CmdError>(())
        })
        .map_err(CmdError::io)??;
    emit_state(&app);
    apply(&app, &id, before).await
}
