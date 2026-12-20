//! The services and games the web UI offers, on top of the core's catalog
//! (`uniray_core::services`), which holds the actual domains and is shared
//! with the desktop app. This adds what the UI shows: names and categories
//! (the desktop keeps the same in `src/lib/services.ts`).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};
use uniray_core::model::{new_id, Rule, RuleAction, RuleKind, ServiceAction};
use uniray_core::services::{self, Service};

/// `(id, name, category)`. An empty name is the category's own entry, which
/// the page names in its language.
const INFO: &[(&str, &str, &str)] = &[
    ("youtube", "YouTube", "video"),
    ("netflix", "Netflix", "video"),
    ("tiktok", "TikTok", "video"),
    ("disney", "Disney+", "video"),
    ("twitch", "Twitch", "video"),
    ("crunchyroll", "Crunchyroll", "anime"),
    ("hidive", "HIDIVE", "anime"),
    ("bilibili", "Bilibili", "anime"),
    ("myanimelist", "MyAnimeList", "anime"),
    ("anilist", "AniList", "anime"),
    ("anilibria", "AniLibria / AniLiberty", "anime"),
    ("shikimori", "Shikimori", "anime"),
    ("jutsu", "Jut.su", "anime"),
    ("animego", "AnimeGO", "anime"),
    ("telegram", "Telegram", "social"),
    ("twitter", "X (Twitter)", "social"),
    ("instagram", "Instagram", "social"),
    ("discord", "Discord", "social"),
    ("openai", "OpenAI / ChatGPT", "ai"),
    ("anthropic", "Anthropic / Claude", "ai"),
    ("gemini", "Google Gemini", "ai"),
    ("github", "GitHub", "tools"),
    ("spotify", "Spotify", "tools"),
    ("google", "Google", "tools"),
    ("steam", "Steam", "game"),
    ("epic", "Epic Games", "game"),
    ("riot", "Riot Games", "game"),
    ("ubisoft", "Ubisoft Connect", "game"),
    ("ea", "EA app", "game"),
    ("battlenet", "Battle.net", "game"),
    ("bungie", "Bungie", "game"),
    ("blitz", "Blitz.gg", "game"),
    ("pornhub", "Pornhub", "adult"),
    ("xvideos", "XVideos / XNXX", "adult"),
    ("xhamster", "xHamster", "adult"),
    ("onlyfans", "OnlyFans", "adult"),
    ("chaturbate", "Chaturbate", "adult"),
    ("stripchat", "Stripchat", "adult"),
    ("adultall", "", "adult"),
];

/// Which of Xray's geo databases are installed. The gateway image has none
/// (it would not fit a small router), so the catalog entries made of
/// `geosite:` and `geoip:` matchers need them put in place first.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Geo {
    pub site: bool,
    pub ip: bool,
}

impl Geo {
    /// Where Xray looks: `XRAY_LOCATION_ASSET`, else next to the binary.
    pub fn dir(xray: &Path, asset_dir: Option<&Path>) -> Option<std::path::PathBuf> {
        asset_dir.map(Path::to_path_buf).or_else(|| xray.parent().map(Path::to_path_buf))
    }

    pub fn detect(xray: &Path, asset_dir: Option<&Path>) -> Self {
        let dir = Self::dir(xray, asset_dir);
        let has = |name: &str| dir.as_ref().is_some_and(|dir| dir.join(name).is_file());
        Self { site: has("geosite.dat"), ip: has("geoip.dat") }
    }

    fn domains(self, service: &Service) -> Vec<&'static str> {
        service.domains.iter().copied().filter(|matcher| self.site || !matcher.starts_with("geosite:")).collect()
    }

    fn ips(self, service: &Service) -> Vec<&'static str> {
        service.ips.iter().copied().filter(|matcher| self.ip || !matcher.starts_with("geoip:")).collect()
    }

    /// Whether anything of the service can be matched.
    pub fn usable(self, service: &Service) -> bool {
        !self.domains(service).is_empty() || !self.ips(service).is_empty()
    }
}

/// The rules the chosen services stand for, in catalog order. A service needs
/// no more than a list of matchers, so each matcher is a rule of its own.
pub fn rules(choices: &BTreeMap<String, ServiceAction>, geo: Geo) -> Vec<Rule> {
    let mut rules = Vec::new();
    for (service, action) in services::chosen(choices) {
        let action = match action {
            ServiceAction::Direct => RuleAction::Direct,
            ServiceAction::Block => RuleAction::Block,
            ServiceAction::Proxy | ServiceAction::Default => RuleAction::Proxy,
        };
        let rule = |kind, value: &str| Rule { id: new_id(), kind, value: value.to_owned(), action, enabled: true, target: None };
        rules.extend(geo.domains(service).into_iter().map(|value| rule(RuleKind::Domain, value)));
        rules.extend(geo.ips(service).into_iter().map(|value| rule(RuleKind::Ip, value)));
    }
    rules
}

pub fn view(choices: &BTreeMap<String, ServiceAction>, geo: Geo) -> Vec<Value> {
    INFO.iter()
        .map(|(id, name, category)| {
            let service = services::CATALOG.iter().find(|service| service.id == *id);
            let action = choices.get(*id).copied().unwrap_or_default();
            json!({
                "id": id,
                "name": name,
                "category": category,
                "action": action,
                "usable": service.is_some_and(|service| geo.usable(service)),
                "within": service.and_then(|service| service.within),
            })
        })
        .collect()
}

pub fn known(id: &str) -> bool {
    services::CATALOG.iter().any(|service| service.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_names_cover_the_catalog() {
        let ids: Vec<_> = INFO.iter().map(|(id, ..)| *id).collect();
        let mut catalog: Vec<_> = services::CATALOG.iter().map(|service| service.id).collect();
        let mut listed = ids.clone();
        catalog.sort_unstable();
        listed.sort_unstable();
        assert_eq!(listed, catalog);
    }

    #[test]
    fn without_geo_data_only_plain_domains_remain() {
        let choices = BTreeMap::from([("anthropic".to_owned(), ServiceAction::Direct), ("steam".to_owned(), ServiceAction::Block)]);
        let none = Geo::default();
        let values: Vec<_> = rules(&choices, none).into_iter().map(|rule| rule.value).collect();
        assert_eq!(values, ["domain:claude.ai", "domain:claude.com", "domain:anthropic.com"]);
        let full = Geo { site: true, ip: true };
        assert!(rules(&choices, full).iter().any(|rule| rule.value == "geosite:steam" && rule.action == RuleAction::Block));
        let steam = services::CATALOG.iter().find(|service| service.id == "steam").unwrap();
        assert!(!none.usable(steam) && full.usable(steam));
    }

    #[test]
    fn google_pins_youtube_to_the_proxy() {
        let choices = BTreeMap::from([("google".to_owned(), ServiceAction::Block)]);
        let rules = rules(&choices, Geo { site: true, ip: true });
        assert_eq!(rules[0].value, "geosite:youtube");
        assert_eq!(rules[0].action, RuleAction::Proxy);
        assert_eq!(rules.last().unwrap().action, RuleAction::Block);
    }
}
