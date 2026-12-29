/**
 * How roll code writes its ids and messages short: page titles (route `head`s, which load with every
 * page) and the code pages alike. Its own file, so a title doesn't load the code client.
 */

export function shortId(id: string | null | undefined) {
  if (!id) return "—";
  const hex = id.replace(/^cs_/, "");
  return `cs_${hex.slice(0, 12)}`;
}

export function shortGit(sha: string | null | undefined) {
  return sha ? sha.slice(0, 7) : "—";
}

/** What a commit's author is called: their roll handle where the address is a roll person's, else what git wrote. */
export function authorName(by: { name: string; handle?: string }) {
  return by.handle ?? by.name;
}

export function firstLine(message: string) {
  const i = message.indexOf("\n");
  return (i === -1 ? message : message.slice(0, i)).trim();
}
