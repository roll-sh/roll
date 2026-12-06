import type { IpRule } from "./apps-api";

/**
 * An allow list as typed, one network per line with an optional description after it. Its own
 * module: search's cluster settings read one too, without apps' whole client.
 */
export function parseAllowList(text: string): IpRule[] {
  return text
    .split("\n")
    .map((l) => l.trim())
    .filter(Boolean)
    .map((l) => {
      const [cidr, ...rest] = l.split(/\s+/);
      const description = rest.join(" ").replace(/^#\s*/, "");
      return description ? { cidr, description } : { cidr };
    });
}
