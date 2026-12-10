import type { RouteAction, Routes, RoutingPreset } from "./api";

type Template = Exclude<RoutingPreset, "custom">;

/** The templates, in the order they are listed. */
export const TEMPLATES: Template[] = ["global", "bypassLan", "bypassRu"];

/** What each template fills the three choices with. Mirrors `RoutingPreset::routes` in uniray-core. */
export const TEMPLATE_ROUTES: Record<Template, Routes> = {
  global: { local: "proxy", ru: "proxy", global: "proxy" },
  bypassLan: { local: "direct", ru: "proxy", global: "proxy" },
  bypassRu: { local: "direct", ru: "direct", global: "proxy" },
};

export const ROUTE_ACTIONS: RouteAction[] = ["direct", "proxy", "block"];

/** What the routing does now: the template's choices, or the custom ones. */
export function effectiveRoutes(preset: RoutingPreset, custom: Routes): Routes {
  return preset === "custom" ? custom : (TEMPLATE_ROUTES[preset] ?? custom);
}

/** The template these choices are, "custom" if none or if a service has a
 * choice of its own (only the custom profile has services). */
export function presetOf(routes: Routes, services = false): RoutingPreset {
  if (services) return "custom";
  return (
    TEMPLATES.find((id) => {
      const template = TEMPLATE_ROUTES[id];
      return template.local === routes.local && template.ru === routes.ru && template.global === routes.global;
    }) ?? "custom"
  );
}

export const DEFAULT_ROUTES: Routes = { local: "direct", ru: "proxy", global: "proxy" };
