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
