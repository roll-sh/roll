/**
 * Whether a search names the viewer (`@me` as an author, assignee or requested reviewer): only
 * their own session can answer it. Apart from `change-query.ts` because the list routes' entry
 * stubs ask it on every page (their `ssr`), and the whole parser would weigh on every first load.
 * A negated qualifier (`-author:@me`) is words there, so it names no one.
 */
const NAMES = /(?:^|\s)(author|assignee|review[-_]requested):(?:"\s*@me\s*"|@me)(?=\s|$)/i;

export function namesViewer(text: string | undefined): boolean {
  return NAMES.test(text ?? "");
}
