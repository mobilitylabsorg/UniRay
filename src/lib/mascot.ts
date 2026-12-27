import type { Mascot, Status, Theme } from "./api";

/** What a mascot can be drawn as. */
export type MascotKind = Exclude<Mascot, "auto">;
export type MascotState = "offline" | "connecting" | "connected";

export const MASCOT_CHOICES: MascotKind[] = ["none", "cyber", "chibi"];

/** The choice as the screen shows it: "auto" is the cyber girl in the anime
 * theme and none in the others; anything else is the user's choice. Their
 * own mascot without a picture (`hasCustom`) is as "auto". */
export function resolveMascot(setting: Mascot | undefined, theme: Theme | undefined, hasCustom = false): MascotKind {
  if (setting === "custom" && hasCustom) return setting;
  if (setting === "none" || setting === "cyber" || setting === "chibi" || setting === "zebra") return setting;
  if (theme === "zebra") return "zebra";
  return theme === "anime" ? "cyber" : "none";
}

/** Connecting, reconnecting and switching are one look; an error is the offline one. */
export function mascotState(status: Status, hasError: boolean): MascotState {
  if (hasError) return "offline";
  if (status === "connected") return "connected";
  return status === "connecting" || status === "disconnecting" ? "connecting" : "offline";
}
