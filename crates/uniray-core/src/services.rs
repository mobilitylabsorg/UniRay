//! Catalog of well-known services and games for the `Custom` routing profile.
//!
//! Each entry is a list of Xray matchers (`geosite:`/`domain:` and
//! `geoip:`/CIDR). The user picks an action per `id`; the frontend keeps the
//! display names and categories (`src/lib/services.ts`) and must list the same
//! ids.
//!
//! The order matters: a rule that matches first wins, so a narrow service goes
//! before the broad one that contains its addresses (`gemini` and `youtube`
//! before `google`). A narrow service is marked `within` its broad one: when
//! the user picks an action for the broad one and leaves the narrow one "as
//! the mode", the narrow one is pinned to what the mode does with it, the
//! proxy, or the broad rule would swallow it (Google blocked would block
//! YouTube too).

use std::collections::BTreeMap;

use crate::model::ServiceAction;

pub struct Service {
    pub id: &'static str,
    pub domains: &'static [&'static str],
    pub ips: &'static [&'static str],
    /// The id of the broad service whose addresses include this one's.
    pub within: Option<&'static str>,
}

const fn service(id: &'static str, domains: &'static [&'static str], ips: &'static [&'static str]) -> Service {
    Service { id, domains, ips, within: None }
}

const fn inside(
    parent: &'static str,
    id: &'static str,
    domains: &'static [&'static str],
    ips: &'static [&'static str],
) -> Service {
    Service { id, domains, ips, within: Some(parent) }
}

pub static CATALOG: &[Service] = &[
    // Video
    inside("google", "youtube", &["geosite:youtube"], &[]),
    service("netflix", &["geosite:netflix"], &["geoip:netflix"]),
    service("tiktok", &["geosite:tiktok"], &[]),
    service("disney", &["geosite:disney"], &[]),
    service("twitch", &["geosite:twitch"], &[]),
    // Anime. The geo database has no anime lists but bilibili, so the sites
    // are named by their domains: they then work without the database too.
    service("crunchyroll", &["domain:crunchyroll.com", "domain:vrv.co"], &[]),
    service("hidive", &["domain:hidive.com"], &[]),
    service(
        "bilibili",
        &["geosite:bilibili", "domain:bilibili.com", "domain:bilibili.tv", "domain:hdslb.com", "domain:biliapi.net"],
        &[],
    ),
    service("myanimelist", &["domain:myanimelist.net"], &[]),
    service("anilist", &["domain:anilist.co"], &[]),
    service("anilibria", &["domain:anilibria.tv", "domain:aniliberty.top"], &[]),
    service("shikimori", &["domain:shikimori.one", "domain:shikimori.me"], &[]),
    service("jutsu", &["domain:jut.su"], &[]),
    service("animego", &["domain:animego.org"], &[]),
    // Social
    service("telegram", &["geosite:telegram"], &["geoip:telegram"]),
    service("twitter", &["geosite:twitter"], &["geoip:twitter"]),
    service("instagram", &["geosite:instagram"], &[]),
    service("discord", &["geosite:discord"], &[]),
    // AI
    service("openai", &["geosite:openai"], &[]),
    service(
        "anthropic",
        &["geosite:anthropic", "domain:claude.ai", "domain:claude.com", "domain:anthropic.com"],
        &[],
    ),
    inside("google", "gemini", &["geosite:google-gemini"], &[]),
    // Tools
    service("github", &["geosite:github"], &[]),
    service("spotify", &["geosite:spotify"], &[]),
    service("google", &["geosite:google"], &[]),
    // Game launchers
    service("steam", &["geosite:steam"], &[]),
    service("epic", &["geosite:epicgames"], &[]),
    service("riot", &["geosite:riot"], &[]),
    service("ubisoft", &["geosite:ubisoft"], &[]),
    service("ea", &["geosite:ea"], &[]),
    service(
        "battlenet",
        &[
            "geosite:blizzard",
            "geosite:activision-blizzard",
            "domain:battle.net",
            "domain:callofduty.com",
            "domain:demonware.net",
        ],
        &[],
    ),
    service("bungie", &["domain:bungie.net", "domain:bungie.com"], &[]),
    service("blitz", &["domain:blitz.gg", "domain:iesdev.com"], &[]),
    // 18+. The sites one by one first, then the whole category: a site left
    // "as the routes decide" follows the category's choice.
    service("pornhub", &["domain:pornhub.com", "domain:pornhub.org", "domain:phncdn.com"], &[]),
    service("xvideos", &["domain:xvideos.com", "domain:xvideos-cdn.com", "domain:xnxx.com", "domain:xnxx-cdn.com"], &[]),
    service("xhamster", &["domain:xhamster.com", "domain:xhamster.desi", "domain:xhcdn.com"], &[]),
    service("onlyfans", &["domain:onlyfans.com"], &[]),
    service("chaturbate", &["domain:chaturbate.com"], &[]),
    service("stripchat", &["domain:stripchat.com", "domain:strpst.com"], &[]),
    service("adultall", &["geosite:category-porn"], &[]),
];

fn action_of(routes: &BTreeMap<String, ServiceAction>, id: &str) -> ServiceAction {
    routes.get(id).copied().unwrap_or_default()
}

/// The services that get a rule, in catalog order: those the user gave an
/// action, and those pinned to the proxy because the broad service containing
/// them was given one (see the module docs).
pub fn chosen(routes: &BTreeMap<String, ServiceAction>) -> impl Iterator<Item = (&'static Service, ServiceAction)> + '_ {
    CATALOG.iter().filter_map(move |service| {
        let own = action_of(routes, service.id);
        if own != ServiceAction::Default {
            return Some((service, own));
        }
        match service.within {
            Some(parent) if action_of(routes, parent) != ServiceAction::Default => Some((service, ServiceAction::Proxy)),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn ids_are_unique_and_plain() {
        let mut seen = HashSet::new();
        for service in CATALOG {
            assert!(seen.insert(service.id), "duplicate id {}", service.id);
            assert!(service.id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{}", service.id);
            assert!(!service.domains.is_empty() || !service.ips.is_empty(), "{} matches nothing", service.id);
        }
    }

    #[test]
    fn matchers_have_a_known_prefix() {
        for service in CATALOG {
            for domain in service.domains {
                assert!(domain.starts_with("geosite:") || domain.starts_with("domain:"), "{domain}");
            }
            for ip in service.ips {
                assert!(ip.starts_with("geoip:") || ip.contains('/'), "{ip}");
            }
        }
    }

    #[test]
    fn narrow_services_precede_google() {
        let position = |id| CATALOG.iter().position(|service| service.id == id).unwrap();
        assert!(position("youtube") < position("google"));
        assert!(position("gemini") < position("google"));
    }

    #[test]
    fn broad_choice_pins_the_narrow_services_to_the_proxy() {
        let routes = BTreeMap::from([("google".to_owned(), ServiceAction::Block)]);
        let picked: Vec<_> = chosen(&routes).map(|(service, action)| (service.id, action)).collect();
        assert_eq!(
            picked,
            [("youtube", ServiceAction::Proxy), ("gemini", ServiceAction::Proxy), ("google", ServiceAction::Block)]
        );

        // The narrow service's own choice wins, and without a choice for google nothing is pinned.
        let routes = BTreeMap::from([("google".to_owned(), ServiceAction::Block), ("youtube".to_owned(), ServiceAction::Direct)]);
        assert_eq!(chosen(&routes).next().map(|(service, action)| (service.id, action)), Some(("youtube", ServiceAction::Direct)));
        assert_eq!(chosen(&BTreeMap::new()).count(), 0);
    }

    #[test]
    fn within_names_a_catalog_service_listed_after_it() {
        for (index, service) in CATALOG.iter().enumerate() {
            if let Some(parent) = service.within {
                let parent_index = CATALOG.iter().position(|other| other.id == parent).expect("parent exists");
                assert!(index < parent_index, "{} must precede {parent}", service.id);
            }
        }
    }

    #[test]
    fn chosen_skips_default_and_unknown() {
        let routes = BTreeMap::from([
            ("steam".to_owned(), ServiceAction::Direct),
            ("telegram".to_owned(), ServiceAction::Default),
            ("no-such-service".to_owned(), ServiceAction::Block),
        ]);
        let ids: Vec<_> = chosen(&routes).map(|(service, _)| service.id).collect();
        assert_eq!(ids, ["steam"]);
    }
}
