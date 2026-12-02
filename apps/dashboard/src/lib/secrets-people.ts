/**
 * Who an actor is, by name: roll secrets' answers name people by `usr_…` and tokens by
 * `token:<id>` (docs/secrets.md, "Audit"). The names come from what the dashboard already reads
 * elsewhere: the project's members (`GET /v1/workspace/projects/{id}/members`, the Members tab),
 * roll's accounts for an admin (`GET /v1/accounts/users`), the signed-in person, and the project's
 * tokens. The id stays in the label's title.
 */

export type Person = { id: string; name: string; email?: string };

/** Everyone the dashboard can name in one project. */
export type Directory = { people: Map<string, Person>; tokens: Map<string, string> };

type Named = { id: string; name?: string; handle?: string; email?: string };

/**
 * The directory from the project's members, roll's accounts (an admin's; empty otherwise), the
 * project's tokens and the signed-in person. An account's name wins over a member's handle.
 */
export function directory(members: { user: string; handle: string; email?: string }[], users: Named[], tokens: { id: string; name: string }[], me?: Named): Directory {
  const people = new Map<string, Person>();
  const put = (p: Named) => {
    // A name beats a handle, whichever list says it first.
    const name = p.name || people.get(p.id)?.name || p.handle || p.id;
    people.set(p.id, { id: p.id, name, email: p.email ?? people.get(p.id)?.email });
  };
  for (const u of users) put(u);
  for (const m of members) put({ id: m.user, handle: m.handle, email: m.email });
  if (me) put(me);
  return { people, tokens: new Map(tokens.map((t) => [`token:${t.id}`, t.name])) };
}

/** An actor as a person reads it: a name (`you` for the caller), and the id behind it as the title. */
export function actorLabel(who: string, dir: Directory | null, me?: string): { text: string; title: string } {
  if (who === "operator") return { text: "operator", title: "roll's operator token, or an admin's session before it named its person" };
  const person = dir?.people.get(who);
  if (person) return { text: who === me ? `${person.name} (you)` : person.name, title: [person.email, who].filter(Boolean).join(" · ") };
  const token = dir?.tokens.get(who);
  if (token) return { text: `token ${token}`, title: who };
  if (who.startsWith("usr_")) return { text: who, title: `${who}: not a member of this project now` };
  return { text: who, title: who };
}
