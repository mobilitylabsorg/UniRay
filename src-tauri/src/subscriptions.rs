//! Fetching and updating subscriptions.

use std::collections::HashMap;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Manager};
use uniray_core::hwid;
use uniray_core::model::{new_id, Subscription};
use uniray_core::subscription::{self, Parsed};

use crate::app::{emit_state, App};
use crate::error::{CmdError, CmdResult};
use crate::logs::now_secs;

const AUTO_UPDATE_CHECK: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    /// Servers imported.
    pub added: usize,
    /// Entries that could not be imported, with the reason.
    pub errors: Vec<String>,
}

pub fn resolve_user_agent(token: &str) -> String {
    match token.trim() {
        "happ" | "happ:Android" | "happ_android" => "Happ/1.8.0 (Android 14; Mobile)".into(),
        "happ:ios" | "happ_ios" => "Happ/1.8.0 (iPhone; iOS 17.5)".into(),
        "happ:Windows" | "happ_windows" => "Happ/1.8.0 (Windows NT 10.0; Win64; x64)".into(),
        "incy" => "INCY/3.4.8/android Dalvik/2.1.0".into(),
        "v2rayng" | "v2rayNG" => "v2rayNG/1.9.5".into(),
        "v2raytun" => "v2raytun".into(),
        "throne" => "Throne/1.1.2".into(),
        "nekobox" => "v2ray;sing-box 1.13.0;NekoBox/Android/1.4.1 (Prefer ClashMeta Format)".into(),
        "karing" => "Karing/1.2.23.2606 platform/android;mihomo/1.19.28;clash-verge;FLClash;ClashMeta;v2ray;sing-box 1.13.0;NekoBox/Android/1.4.1 (Prefer ClashMeta Format);HiddifyNext".into(),
        "hiddify" => "Hiddify/2.0.0".into(),
        "sing-box" => "sing-box/1.13.0".into(),
        custom => custom.to_string(),
    }
}

/// Requests the subscription, identifying the device unless that is turned
/// off. A panel with Remnawave's HWID device limit answers 404 without it.
async fn fetch(app: &AppHandle, url: &str) -> CmdResult<Parsed> {
    let state = app.state::<App>();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(CmdError::new("invalidUrl", "a subscription URL must start with http:// or https://"));
    }
    let settings = state.store.lock().unwrap().data.settings.clone();
    let send_hwid = settings.send_hwid;
    let mut headers = hwid::request_headers(&state.device.lock().unwrap(), send_hwid);
    if !settings.user_agent.trim().is_empty() {
        let ua = resolve_user_agent(&settings.user_agent);
        for (name, value) in &mut headers {
            if *name == "user-agent" {
                *value = ua.clone();
            }
        }
    }
    let hwid_sent = headers.iter().any(|(name, _)| *name == "x-hwid");

    let mixed_port = state.connection.lock().unwrap().mixed_port;
    #[cfg(target_os = "macos")]
    if mixed_port.is_none() {
        // Other macOS clients can provide the system HTTP(S) proxy before
        // UniRay has any servers to connect to. Read it on each refresh.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(subscription_network_error)?;
        return request_subscription(&client, url, &headers, hwid_sent).await;
    }
    let direct = request_subscription(&state.http, url, &headers, hwid_sent).await;
    if let Err(err) = &direct {
        if err.code == "network" {
            if let Some(client) = mixed_port.and_then(|port| proxied_client(&settings, port)) {
                return request_subscription(&client, url, &headers, hwid_sent).await;
            }
        }
    }
    direct
}

fn subscription_network_error(err: reqwest::Error) -> CmdError {
    CmdError::network(describe(&err.without_url()))
}

async fn request_subscription(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, String)],
    hwid_sent: bool,
) -> CmdResult<Parsed> {
    let mut request = client.get(url);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let mut response = request.send().await.map_err(subscription_network_error)?;
    let status = response.status().as_u16();
    let response_headers: HashMap<String, String> = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (name.as_str().to_ascii_lowercase(), String::from_utf8_lossy(value.as_bytes()).into_owned())
        })
        .collect();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(subscription_network_error)? {
        if body.len() + chunk.len() > 16 * 1024 * 1024 {
            return Err(CmdError::new("invalidConfig", "subscription exceeds 16 MiB"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(subscription::parse_response(status, &response_headers, &String::from_utf8_lossy(&body), hwid_sent)?)
}

/// GETs a JSON document (the GitHub API's latest release), directly or,
/// failing that, through the VPN.
#[cfg(mobile)]
pub(crate) async fn get_json(app: &AppHandle, url: &str) -> CmdResult<serde_json::Value> {
    let state = app.state::<App>();
    let user_agent = format!("UniRay/{}", app.package_info().version);
    let request = |client: &reqwest::Client| {
        client
            .get(url)
            .header("user-agent", user_agent.as_str())
            .header("accept", "application/vnd.github+json")
            .send()
    };
    let response = match request(&state.http).await {
        Ok(response) => response,
        Err(direct_err) => {
            let mixed_port = state.connection.lock().unwrap().mixed_port;
            let settings = state.store.lock().unwrap().data.settings.clone();
            let proxied = match mixed_port.and_then(|port| proxied_client(&settings, port)) {
                Some(client) => request(&client).await.ok(),
                None => None,
            };
            proxied.ok_or_else(|| CmdError::network(describe(&direct_err)))?
        }
    };
    let response = response.error_for_status().map_err(|err| CmdError::network(describe(&err)))?;
    let body = response.bytes().await.map_err(|err| CmdError::network(describe(&err)))?;
    serde_json::from_slice(&body).map_err(|err| CmdError::network(err.to_string()))
}

fn proxied_client(settings: &uniray_core::model::Settings, mixed_port: u16) -> Option<reqwest::Client> {
    let proxy = reqwest::Proxy::all(crate::monitor::local_proxy_url(settings, mixed_port)).ok()?;
    reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(30))
        .build()
        .ok()
}

/// reqwest's own message stops at "error sending request"; the cause is in the
/// source chain.
pub(crate) fn describe(err: &reqwest::Error) -> String {
    let mut message = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        message = format!("{message}: {cause}");
        source = cause.source();
    }
    message
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest).to_owned()
}

/// Adds a subscription and imports its servers. Nothing is stored when the
/// first fetch fails.
pub async fn add(app: &AppHandle, url: &str) -> CmdResult<ImportReport> {
    let url = url.trim();
    let state = app.state::<App>();
    let existing = {
        let store = state.store.lock().unwrap();
        store.data.subscriptions.iter().find(|sub| sub.url == url).map(|sub| sub.id.clone())
    };
    if let Some(id) = existing {
        return update(app, &id).await;
    }

    let parsed = fetch(app, url).await?;
    let mut subscription = Subscription {
        id: new_id(),
        name: host_of(url),
        url: url.to_owned(),
        ..Default::default()
    };
    let report = ImportReport { added: parsed.servers.len(), errors: parsed.errors };
    parsed.meta.apply(&mut subscription, now_secs());
    let servers = subscription::reconcile(&[], parsed.servers, &subscription.id);
    state
        .update(|store| {
            store.data.subscriptions.push(subscription);
            store.data.servers.extend(servers);
        })
        .map_err(CmdError::io)?;
    emit_state(app);
    Ok(report)
}

/// Refetches a subscription and replaces its servers. On failure the servers
/// stay and the error is recorded on the subscription.
pub async fn update(app: &AppHandle, id: &str) -> CmdResult<ImportReport> {
    let state = app.state::<App>();
    let url = {
        let store = state.store.lock().unwrap();
        store.data.subscriptions.iter().find(|sub| sub.id == id).map(|sub| sub.url.clone())
    }
    .ok_or_else(|| CmdError::new("notFound", "no such subscription"))?;

    let outcome = fetch(app, &url).await;
    let result = state
        .update(|store| {
            let data = &mut store.data;
            let Some(subscription) = data.subscriptions.iter_mut().find(|sub| sub.id == id) else {
                return Err(CmdError::new("notFound", "the subscription was removed"));
            };
            match outcome {
                Ok(parsed) => {
                    let report = ImportReport { added: parsed.servers.len(), errors: parsed.errors };
                    parsed.meta.apply(subscription, now_secs());
                    // Replace the subscription's servers in place, keeping
                    // the position of the group in the list.
                    let of_subscription = |server: &uniray_core::model::Server| {
                        server.subscription_id.as_deref() == Some(id)
                    };
                    let position = data.servers.iter().position(of_subscription).unwrap_or(data.servers.len());
                    let (old, mut rest): (Vec<_>, Vec<_>) = data.servers.drain(..).partition(of_subscription);
                    let position = position.min(rest.len());
                    let new = subscription::reconcile(&old, parsed.servers, id);
                    rest.splice(position..position, new);
                    data.servers = rest;
                    Ok(report)
                }
                Err(err) => {
                    subscription.last_error = Some(err.message.clone());
                    Err(err)
                }
            }
        })
        .map_err(CmdError::io)?;
    emit_state(app);
    result
}

pub async fn remove(app: &AppHandle, id: &str) -> CmdResult<()> {
    app.state::<App>()
        .update(|store| {
            store.data.subscriptions.retain(|sub| sub.id != id);
            store.data.servers.retain(|server| server.subscription_id.as_deref() != Some(id));
        })
        .map_err(CmdError::io)?;
    emit_state(app);
    Ok(())
}
pub async fn update_all(app: &AppHandle) -> CmdResult<Vec<ImportReport>> {
    let ids: Vec<String> = {
        let state = app.state::<App>();
        let store = state.store.lock().unwrap();
        store.data.subscriptions.iter().map(|sub| sub.id.clone()).collect()
    };
    let mut reports = Vec::new();
    for id in ids {
        if let Ok(report) = update(app, &id).await {
            reports.push(report);
        }
    }
    Ok(reports)
}

/// Keeps subscriptions fresh in the background for as long as the app runs.
pub fn spawn_auto_update(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            let due: Vec<String> = {
                let state = app.state::<App>();
                let store = state.store.lock().unwrap();
                let now = now_secs();
                let user_interval = store.data.settings.auto_update_hours;
                if user_interval == 0 {
                    Vec::new()
                } else {
                    store
                        .data
                        .subscriptions
                        .iter()
                        .filter(|sub| {
                            let interval = sub.update_interval_hours.unwrap_or(user_interval);
                            sub.updated_at.is_none_or(|at| now - at >= i64::from(interval) * 3600)
                        })
                        .map(|sub| sub.id.clone())
                        .collect()
                }
            };
            for id in due {
                // Failures are recorded on the subscription and shown there.
                let _ = update(&app, &id).await;
            }
            tokio::time::sleep(AUTO_UPDATE_CHECK).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[tokio::test]
    async fn compressed_subscription_refresh_preserves_identity() {
        use base64::{engine::general_purpose::STANDARD, Engine};
        // gzip("socks://127.0.0.1:1080#office"). The server requires the
        // same device header on both the initial import and refresh.
        let gzip = STANDARD.decode("H4sIAAAAAAAC/yvOT84uttLXNzQy1zMAQkMrQwMLA+X8tLTM5FQAX4ocVR0AAAA=").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/sub", listener.local_addr().unwrap());
        let panel = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut conn, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let n = conn.read(&mut buffer).unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buffer[..n]);
                }
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                assert!(request.contains("x-hwid: test-device"));
                write!(conn, "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", gzip.len()).unwrap();
                conn.write_all(&gzip).unwrap();
            }
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let headers = [("x-hwid", "test-device".to_owned())];
        let first = request_subscription(&client, &url, &headers, true).await.unwrap();
        let second = request_subscription(&client, &url, &headers, true).await.unwrap();
        let updated = subscription::reconcile(&first.servers, second.servers, "test");
        assert_eq!(updated[0].name, "office");
        assert_eq!(updated[0].id, first.servers[0].id);
        panel.join().unwrap();
    }
}
