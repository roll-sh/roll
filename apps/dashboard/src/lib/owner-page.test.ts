import { describe, expect, it } from "vitest";
import type { Repo } from "./code-api";
import { filterQuery, filterRepos, ownerTabs, pickTab, readFilter } from "./owner-page";

const repo = (name: string, o: { visibility?: "public" | "private"; mirror?: boolean; lang?: string; updated?: number; merges?: number; description?: string } = {}) =>
  ({
    name,
    full_name: `acme/${name}`,
    description: o.description ?? null,
    visibility: o.visibility ?? "public",
    remote: o.mirror ? { host: "github", url: "https://github.com/acme/" + name } : null,
    languages: o.lang ? { [o.lang]: 100 } : {},
    updated_at: o.updated ?? 0,
    stats: { merges_today: o.merges ?? 0, changesets: 0 },
  }) as unknown as Repo;

describe("an owner's page", () => {
  it("gives each viewer their tabs, and Overview for a tab they don't have", () => {
    const reader = { member: false, manager: false };
    expect(ownerTabs({ kind: "user" }, reader)).toEqual(["overview", "repositories", "stars"]);
    expect(ownerTabs({ kind: "org" }, reader)).toEqual(["overview", "repositories"]);
    expect(ownerTabs({ kind: "org" }, { member: true, manager: false })).toEqual(["overview", "repositories", "projects", "people"]);
    const tabs = ownerTabs({ kind: "org" }, { member: true, manager: true });
    expect(tabs).toEqual(["overview", "repositories", "projects", "people", "settings"]);
    expect(pickTab("settings", ownerTabs({ kind: "org" }, reader))).toBe("overview");
    expect(pickTab("settings", tabs)).toBe("settings");
  });

  it("filters repositories by search, language and type, sorts them, and keeps the filter in the URL", () => {
    const repos = [
      repo("web", { lang: "TypeScript", updated: 3, merges: 1, description: "The site" }),
      repo("api", { lang: "Rust", updated: 5, merges: 9 }),
      repo("vault", { lang: "Rust", visibility: "private", updated: 1 }),
      repo("linux", { lang: "C", mirror: true, updated: 4 }),
    ];
    const names = (search: Record<string, string>) => filterRepos(repos, readFilter(search)).map((r) => r.name);
    expect(names({})).toEqual(["api", "linux", "web", "vault"]);
    expect(names({ q: "SITE" })).toEqual(["web"]);
    expect(names({ language: "Rust" })).toEqual(["api", "vault"]);
    expect(names({ type: "private" })).toEqual(["vault"]);
    expect(names({ type: "mirrors" })).toEqual(["linux"]);
    expect(names({ sort: "name" })).toEqual(["api", "linux", "vault", "web"]);
    expect(names({ sort: "merges", type: "public" })).toEqual(["api", "web", "linux"]);
    // Unknown values fall back to the defaults, which the URL leaves out.
    expect(readFilter({ type: "forks", sort: "size" })).toEqual({ q: "", language: "", type: "all", sort: "updated" });
    expect(filterQuery(readFilter({ q: " api ", language: "Rust", sort: "name" }))).toBe("?tab=repositories&q=api&language=Rust&sort=name");
  });
});
