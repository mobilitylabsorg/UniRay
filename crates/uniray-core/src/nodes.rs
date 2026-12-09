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

#[cfg(test)]
mod tests;
