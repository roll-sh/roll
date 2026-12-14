import { codeApi, type Change } from "./code-api";
import type { RepoSuggestion } from "./previews-api";

/** The title (and message) of the change that adds a suggested `[preview]`. */
export const ADD_PREVIEW_TITLE = "Add a preview to roll.toml";

/** `roll.toml` with `section` added: the section alone when there's no file (or an empty one), else appended after it. */
export function withPreview(existing: string | null, section: string): string {
  const body = section.endsWith("\n") ? section : `${section}\n`;
  if (!existing?.trim()) return body;
  return `${existing.trimEnd()}\n\n${body}`;
}

/** A `[preview]` table or `[[preview.services]]` already in `text` (the suggestion was read before someone added one). */
export function hasPreview(text: string): boolean {
  return /^\s*(\[preview\]|\[\[preview\.services\]\])\s*(#.*)?$/m.test(text);
}

/**
 * Opens a change on the suggestion's repo that adds its `[preview]`, as the signed-in person,
 * through roll code (`POST …/changes` with `base` and `files`): `roll.toml` is read at the head
 * the suggestion was read at, and created when missing or appended to when it has no `[preview]`.
 */
export async function addPreview(s: RepoSuggestion, api = codeApi): Promise<Change> {
  if (!s.toml || !s.base) throw new Error(s.why);
  const file = await api.blob(s.repo, s.base, "roll.toml");
  const existing = file ? new TextDecoder().decode(file.bytes) : null;
  if (existing && hasPreview(existing)) throw new Error("its roll.toml has a [preview] already");
  return api.createChange(s.repo, {
    title: ADD_PREVIEW_TITLE,
    body: `roll previews suggested this from the repo's files: ${s.why}.`,
    base: s.base,
    message: ADD_PREVIEW_TITLE,
    files: { "roll.toml": { content: withPreview(existing, s.toml) } },
  });
}
