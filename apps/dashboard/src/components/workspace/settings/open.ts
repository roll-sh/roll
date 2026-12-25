import { askedOf, searchOf, type Address } from "../../resource/address";

/** `?place=settings` with no card is the project's own. */
export const asksSettings = (search: string) => {
  const { card, place } = askedOf(search);
  return !card && place === "settings";
};
/** Over whichever of the project's pages is open. What a card's page showed goes, and the filters of the logs stay. */
export function openSettings(address: Address, item?: string) {
  const asked = askedOf(address.get());
  address.visit({ href: address.path + searchOf({ ...(asked.card ? {} : asked), place: "settings", item }) });
}
export function closeSettings(address: Address) {
  const { place: _, item: __, ...rest } = askedOf(address.get());
  address.visit({ href: address.path + searchOf(rest) });
}
/** The link to a section, from anywhere. */
export const settingsHref = (project: string, item?: string) => `/dashboard/projects/${encodeURIComponent(project)}${searchOf({ place: "settings", item })}`;
