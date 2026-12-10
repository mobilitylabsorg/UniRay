//! Advanced node settings: proxy chains and per-rule target servers.
//!
//! Everything here is behind `Settings::advanced_nodes`; with it off the
//! callers never ask for a [`Plan`] and the config is what it always was.
//!
//! A **chain** is `me -> hop -> ... -> server`: the server's outbound dials
//! through the hop's by Xray's `streamSettings.sockopt.dialerProxy`. Only a
//! single Xray outbound ([`ServerSource::Outbound`]) can be a link of a chain:
//! a provider's JSON config has its own outbounds and routing, and the
//! WireGuard/AmneziaWG/Naive servers run on the engine, which cannot dial
//! through an Xray outbound. Those are refused, not faked.
//!
//! A **target** is the server a `Proxy` rule or category sends traffic to
//! instead of the main one. A target that is gone, or cannot be an Xray
//! outbound, or whose chain is broken, falls back to the main server.

use std::collections::HashMap;
use std::net::IpAddr;

use serde_json::Value;

use crate::config::{apply_outbound_dpi_tweaks, TAG_FRAGMENT, TAG_PROXY};
use crate::error::{Error, Result};
use crate::model::{RouteAction, Server, ServerSource, Settings};

/// The longest chain: hops before the server.
pub const MAX_HOPS: usize = 4;

/// Prefix of the tags of the other servers' outbounds.
pub const TAG_NODE: &str = "node";

/// What a connection to one main server needs besides it.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Outbounds of the hops and of the target servers, hops before whatever
    /// dials through them.
    pub outbounds: Vec<Value>,
    /// The outbound the main server dials through, when it is chained.
    pub main_dialer: Option<String>,
    /// Server id -> outbound tag, for the servers rules may go through. The
    /// main server is among them as `proxy` when a rule names it.
    pub targets: HashMap<String, String>,
    /// Tags of the target servers' outbounds: their counters are proxied
    /// traffic too (the hops' are the same bytes, wrapped, and do not count).
    pub proxy_tags: Vec<String>,
    /// DNS matchers of the domains the core itself connects to, which the
    /// direct DNS resolves.
    pub server_domains: Vec<String>,
    /// Some outbound dials through the `fragment` one.
    pub uses_fragment: bool,
}

fn loop_error(path: &[&str]) -> Error {
    Error::InvalidConfig(format!("proxy chain loop: {}", path.join(" -> ")))
}

fn not_chainable(server: &Server) -> Error {
    Error::InvalidConfig(format!(
        "{}: only a plain Xray server can be part of a proxy chain (not a JSON config, WireGuard, AmneziaWG or Naive)",
        server.name
    ))
}

/// The servers `server` is reached through, then `server` itself: the first is
/// the one this machine connects to. A `detour` naming a server that is gone
/// ends the chain there.
pub fn chain<'a>(server: &'a Server, servers: &'a [Server]) -> Result<Vec<&'a Server>> {
    let mut links = vec![server];
    let mut current = server;
    while let Some(id) = current.detour.as_deref() {
        let Some(next) = servers.iter().find(|other| other.id == id) else { break };
        if links.iter().any(|seen| seen.id == next.id) {
            let mut path: Vec<&str> = links.iter().map(|link| link.name.as_str()).collect();
            path.push(next.name.as_str());
            return Err(loop_error(&path));
        }
        if !links.iter().all(|link| link.source.is_outbound()) || !next.source.is_outbound() {
            return Err(not_chainable(if next.source.is_outbound() { current } else { next }));
        }
        links.push(next);
        if links.len() > MAX_HOPS + 1 {
            return Err(Error::InvalidConfig(format!("proxy chain of {} is longer than {MAX_HOPS} hops", server.name)));
        }
        current = next;
    }
    links.reverse();
    Ok(links)
}

/// Whether `id` may be reached through `detour` (`None` clears it): the check
/// the edit makes before saving. Errors say why not.
pub fn validate_detour(servers: &[Server], id: &str, detour: Option<&str>) -> Result<()> {
    let Some(detour) = detour else { return Ok(()) };
    let server = servers.iter().find(|server| server.id == id).ok_or_else(|| Error::InvalidConfig("no such server".into()))?;
    if detour == id {
        return Err(loop_error(&[&server.name, &server.name]));
    }
    let hop = servers.iter().find(|other| other.id == detour).ok_or_else(|| Error::InvalidConfig("the chain's server does not exist".into()))?;
    // The chain as it would be with the new detour.
    let mut candidate = server.clone();
    candidate.detour = Some(detour.to_owned());
    let others: Vec<Server> = servers.iter().filter(|other| other.id != id).cloned().collect();
    let mut with_server = others;
    with_server.push(candidate.clone());
    if !server.source.is_outbound() {
        return Err(not_chainable(server));
    }
    if !hop.source.is_outbound() {
        return Err(not_chainable(hop));
    }
    chain(&candidate, &with_server).map(drop)
}

/// The ids of the servers the connection to `main` depends on: its hops and
/// the servers its rules go through. A change to any other server does not
/// touch the running config.
pub fn dependencies(main: &Server, servers: &[Server], settings: &Settings) -> Vec<String> {
    let mut ids = vec![main.id.clone()];
    if !settings.advanced_nodes {
        return ids;
    }
    let mut add = |server: &Server| {
        if let Ok(links) = chain(server, servers) {
            ids.extend(links.iter().map(|link| link.id.clone()));
        }
    };
    add(main);
    for id in wanted_targets(settings) {
        if let Some(server) = servers.iter().find(|server| server.id == id) {
            add(server);
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// The chains of the connection to `main` as text, `"A → B"` (the first hop
/// first), one per chained server: its own and those its rules go through.
/// Empty without Advanced node settings or without a chain.
pub fn chain_labels(main: &Server, servers: &[Server], settings: &Settings) -> Vec<String> {
    if !settings.advanced_nodes {
        return Vec::new();
    }
    let mut labels: Vec<String> = Vec::new();
    let mut targets = vec![main];
    targets.extend(wanted_targets(settings).iter().filter_map(|id| servers.iter().find(|server| &server.id == id)));
    for server in targets {
        let Ok(links) = chain(server, servers) else { continue };
        if links.len() > 1 {
            let label = links.iter().map(|link| link.name.as_str()).collect::<Vec<_>>().join(" → ");
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
    }
    labels
}

/// The servers the rules and categories name, in the order they are read.
fn wanted_targets(settings: &Settings) -> Vec<String> {
    let routes = settings.routes();
    let targets = &settings.route_targets;
    let categories = [(routes.local, &targets.local), (routes.ru, &targets.ru), (routes.global, &targets.global)];
    let mut wanted: Vec<String> = settings
        .custom_rules
        .iter()
        .filter(|rule| rule.enabled && rule.action == crate::model::RuleAction::Proxy)
        .filter_map(|rule| rule.target.clone())
        .collect();
    wanted.extend(categories.into_iter().filter(|(action, _)| *action == RouteAction::Proxy).filter_map(|(_, target)| target.clone()));
    wanted
}

/// One link of a chain as an outbound: `dialer` is the outbound it dials
/// through; without one it goes out directly, through the TLS fragmenter when
/// that is on. A domain address of such a first link is resolved by the core,
/// through the direct DNS: returned as the matcher.
pub fn hop_outbound(server: &Server, tag: &str, dialer: Option<&str>, settings: &Settings) -> Option<(Value, Option<String>, bool)> {
    let ServerSource::Outbound(source) = &server.source else { return None };
    let mut outbound = source.clone();
    outbound["tag"] = tag.into();
    let mut domain = None;
    let mut fragment = false;
    match dialer {
        Some(dialer) => outbound["streamSettings"]["sockopt"]["dialerProxy"] = dialer.into(),
        None => {
            if let Some(address) = outbound["settings"]["address"].as_str().filter(|address| address.parse::<IpAddr>().is_err()) {
                domain = Some(format!("full:{address}"));
                let strategy = if settings.ipv6 { "UseIP" } else { "UseIPv4" };
                outbound["streamSettings"]["sockopt"]["domainStrategy"] = strategy.into();
            }
            if settings.tls_fragment {
                outbound["streamSettings"]["sockopt"]["dialerProxy"] = TAG_FRAGMENT.into();
                fragment = true;
            }
        }
    }
    apply_outbound_dpi_tweaks(&mut outbound, settings);
    Some((outbound, domain, fragment))
}

struct Builder<'a> {
    main: &'a Server,
    servers: &'a [Server],
    settings: &'a Settings,
    plan: Plan,
    emitted: HashMap<String, String>,
}

impl Builder<'_> {
    /// The tag of `server`'s outbound, emitting it and its hops first. The
    /// chain must be valid (see [`chain`]).
    fn emit(&mut self, server: &Server) -> Result<String> {
        if server.id == self.main.id {
            return Ok(TAG_PROXY.into());
        }
        if let Some(tag) = self.emitted.get(&server.id) {
            return Ok(tag.clone());
        }
        let dialer = match server.detour.as_deref().and_then(|id| self.servers.iter().find(|other| other.id == id)) {
            Some(hop) => Some(self.emit(hop)?),
            None => None,
        };
        let tag = format!("{TAG_NODE}-{}", self.emitted.len() + 1);
        let (outbound, domain, fragment) =
            hop_outbound(server, &tag, dialer.as_deref(), self.settings).ok_or_else(|| not_chainable(server))?;
        self.plan.outbounds.push(outbound);
        self.plan.server_domains.extend(domain.filter(|domain| !self.plan.server_domains.contains(domain)));
        self.plan.uses_fragment |= fragment;
        self.emitted.insert(server.id.clone(), tag.clone());
        Ok(tag)
    }
}

/// What `main` needs for its chain and for the servers the rules name.
/// Errors only for the main server's own chain (a loop, a link that cannot be
/// chained): those are refused so that the user sees why, rather than
/// connecting without the chain they asked for.
pub fn plan(main: &Server, servers: &[Server], settings: &Settings) -> Result<Plan> {
    let mut builder = Builder { main, servers, settings, plan: Plan::default(), emitted: HashMap::new() };
    let links = chain(main, servers)?;
    // The hops before the main server, which dials through the last of them.
    if let Some((_, hops)) = links.split_last() {
        if let Some(last) = hops.last() {
            builder.plan.main_dialer = Some(builder.emit(last)?);
        }
    }
    for id in wanted_targets(settings) {
        if builder.plan.targets.contains_key(&id) {
            continue;
        }
        if id == main.id {
            builder.plan.targets.insert(id, TAG_PROXY.into());
            continue;
        }
        let Some(server) = servers.iter().find(|server| server.id == id) else { continue };
        // A target that cannot be used falls back to the main server.
        if !server.source.is_outbound() || chain(server, servers).is_err() {
            continue;
        }
        // Emitting is all-or-nothing only per server; a failure part way leaves
        // harmless unused hop outbounds, and the target unresolved.
        if let Ok(tag) = builder.emit(server) {
            builder.plan.proxy_tags.push(tag.clone());
            builder.plan.targets.insert(id, tag);
        }
    }
    Ok(builder.plan)
}

/// What the node editor changes. A field left out is kept.
#[derive(serde::Deserialize, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Edit {
    pub name: Option<String>,
    pub address: Option<String>,
    pub port: Option<u16>,
    /// The whole Xray outbound (without `tag`), for what the fields above do
    /// not cover: credentials, transport, TLS.
    pub outbound: Option<Value>,
}

/// Where an outbound keeps its endpoint, in any of the layouts Xray accepts.
fn endpoint_slot(outbound: &mut Value) -> Option<&mut Value> {
    let settings = outbound.get_mut("settings")?;
    let slot = ["", "/vnext/0", "/servers/0"].into_iter().find(|path| {
        let slot = if path.is_empty() { Some(&*settings) } else { settings.pointer(path) };
        slot.is_some_and(|slot| slot.get("address").is_some())
    })?;
    if slot.is_empty() { Some(settings) } else { settings.pointer_mut(slot) }
}

/// Edits a server of the user's own. One that a subscription brought is
/// overwritten at the next update, so it is refused: clone it first
/// ([`clone_to_manual`]). The display fields are made again from the result.
pub fn apply_edit(server: &mut Server, edit: Edit) -> Result<()> {
    if server.subscription_id.is_some() {
        return Err(Error::InvalidConfig("this server belongs to a subscription and would be overwritten by its next update; clone it to your own servers first".into()));
    }
    if let Some(name) = edit.name.as_deref().map(str::trim) {
        if name.is_empty() {
            return Err(Error::InvalidConfig("the name must not be empty".into()));
        }
        server.name = name.to_owned();
    }
    let wants_outbound = edit.outbound.is_some() || edit.address.is_some() || edit.port.is_some();
    if !wants_outbound {
        return Ok(());
    }
    let ServerSource::Outbound(current) = &mut server.source else {
        return Err(Error::InvalidConfig("only the name of a JSON config, WireGuard, AmneziaWG or Naive server can be edited here".into()));
    };
    let mut outbound = match edit.outbound {
        Some(Value::Object(mut object)) => {
            object.remove("tag");
            Value::Object(object)
        }
        Some(_) => return Err(Error::InvalidConfig("the outbound must be a JSON object".into())),
        None => current.clone(),
    };
    if outbound["protocol"].as_str().is_none_or(|protocol| protocol.trim().is_empty()) {
        return Err(Error::InvalidConfig("the outbound has no protocol".into()));
    }
    if let Some(address) = edit.address.as_deref().map(str::trim) {
        if address.is_empty() {
            return Err(Error::InvalidConfig("the address must not be empty".into()));
        }
        let slot = endpoint_slot(&mut outbound).ok_or_else(|| Error::InvalidConfig("the outbound has no address".into()))?;
        slot["address"] = address.into();
    }
    if let Some(port) = edit.port {
        if port == 0 {
            return Err(Error::InvalidConfig("the port must be between 1 and 65535".into()));
        }
        let slot = endpoint_slot(&mut outbound).ok_or_else(|| Error::InvalidConfig("the outbound has no port".into()))?;
        slot["port"] = port.into();
    }
    let (address, port) = crate::config::outbound_endpoint(&outbound)
        .ok_or_else(|| Error::InvalidConfig("the outbound has no address and port".into()))?;
    server.protocol = outbound["protocol"].as_str().unwrap_or_default().to_owned();
    server.address = address;
    server.port = port;
    let stream = &outbound["streamSettings"];
    server.transport = stream["method"].as_str().or_else(|| stream["network"].as_str()).unwrap_or("raw").to_owned();
    server.security = stream["security"].as_str().unwrap_or("none").to_owned();
    // The link no longer describes the server.
    server.link = None;
    server.delay_ms = None;
    *current = outbound;
    Ok(())
}

/// A copy of any server as one of the user's own, which an update of the
/// subscription does not touch.
pub fn clone_to_manual(server: &Server, name: String) -> Server {
    Server { id: crate::model::new_id(), name, subscription_id: None, delay_ms: None, ..server.clone() }
}

#[cfg(test)]
mod tests;
