// The ready services and game launchers of the routes' custom profile.
// The ids are the keys of `Settings.serviceRoutes` and must match the catalog
// in `crates/uniray-core/src/services.rs`, which holds the actual domains.

export type ServiceCategory = "video" | "social" | "ai" | "tools" | "game" | "adult" | "anime";

export interface ServiceInfo {
  id: string;
  name: string;
  category: ServiceCategory;
}

export const SERVICE_CATEGORIES: ServiceCategory[] = ["video", "anime", "social", "ai", "tools", "game", "adult"];

export const SERVICES: ServiceInfo[] = [
  { id: "youtube", name: "YouTube", category: "video" },
  { id: "netflix", name: "Netflix", category: "video" },
  { id: "tiktok", name: "TikTok", category: "video" },
  { id: "disney", name: "Disney+", category: "video" },
  { id: "twitch", name: "Twitch", category: "video" },
  { id: "crunchyroll", name: "Crunchyroll", category: "anime" },
  { id: "hidive", name: "HIDIVE", category: "anime" },
  { id: "bilibili", name: "Bilibili", category: "anime" },
  { id: "myanimelist", name: "MyAnimeList", category: "anime" },
  { id: "anilist", name: "AniList", category: "anime" },
  { id: "anilibria", name: "AniLibria / AniLiberty", category: "anime" },
  { id: "shikimori", name: "Shikimori", category: "anime" },
  { id: "jutsu", name: "Jut.su", category: "anime" },
  { id: "animego", name: "AnimeGO", category: "anime" },
  { id: "telegram", name: "Telegram", category: "social" },
  { id: "twitter", name: "X (Twitter)", category: "social" },
  { id: "instagram", name: "Instagram", category: "social" },
  { id: "discord", name: "Discord", category: "social" },
  { id: "openai", name: "OpenAI / ChatGPT", category: "ai" },
  { id: "anthropic", name: "Anthropic / Claude", category: "ai" },
  { id: "gemini", name: "Google Gemini", category: "ai" },
  { id: "github", name: "GitHub", category: "tools" },
  { id: "spotify", name: "Spotify", category: "tools" },
  { id: "google", name: "Google", category: "tools" },
  { id: "steam", name: "Steam", category: "game" },
  { id: "epic", name: "Epic Games", category: "game" },
  { id: "riot", name: "Riot Games", category: "game" },
  { id: "ubisoft", name: "Ubisoft Connect", category: "game" },
  { id: "ea", name: "EA app", category: "game" },
  { id: "battlenet", name: "Battle.net", category: "game" },
  { id: "bungie", name: "Bungie", category: "game" },
  { id: "blitz", name: "Blitz.gg", category: "game" },
  { id: "pornhub", name: "Pornhub", category: "adult" },
  { id: "xvideos", name: "XVideos / XNXX", category: "adult" },
  { id: "xhamster", name: "xHamster", category: "adult" },
  { id: "onlyfans", name: "OnlyFans", category: "adult" },
  { id: "chaturbate", name: "Chaturbate", category: "adult" },
  { id: "stripchat", name: "Stripchat", category: "adult" },
  { id: "adultall", name: "", category: "adult" },
];

/** The services that have a choice of their own. */
export function chosenServices(routes: Record<string, string> | undefined): string[] {
  return SERVICES.filter((service) => (routes?.[service.id] ?? "default") !== "default").map((service) => service.id);
}
