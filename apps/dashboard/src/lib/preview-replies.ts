/**
 * A reply to a preview's note, as a review body: "**Reply on the preview** · `<the note's review
 * id>`", a blank line, then the reply (`roll_previews::notes::parse_reply` and code-control's
 * `review::preview_note` read it back, so the shape is a contract).
 */
const REPLY = "**Reply on the preview** · ";
const NOTE = "**Feedback on the preview** · ";

/** A reply's review body: the note it answers (its review id), then the reply. */
export function replyBody(note: string, text: string): string {
  return `${REPLY}\`${note}\`\n\n${text.trim().slice(0, 2000)}`;
}

/** The note a review replies to, and the reply, if it is one. */
export function replyOf(body: string): { note: string; text: string } | undefined {
  const at = body.indexOf("\n\n");
  if (at < 0 || !body.startsWith(REPLY)) return undefined;
  const id = body.slice(REPLY.length, at).match(/^`([A-Za-z0-9_-]{1,64})`$/)?.[1];
  const text = body.slice(at + 2).trim();
  return id && text ? { note: id, text } : undefined;
}

/** A note's own words, the paragraph after its "where" line, cut to `max` characters on a word, or
 * none when the body isn't a note. */
export function noteWords(body: string, max = 60): string | undefined {
  if (!body.startsWith(NOTE)) return undefined;
  const words = body.split("\n\n")[1]?.replace(/\s+/g, " ").trim();
  if (!words) return undefined;
  if (words.length <= max) return words;
  const cut = words.slice(0, max);
  return `${cut.slice(0, cut.lastIndexOf(" ") > max / 2 ? cut.lastIndexOf(" ") : max)}…`;
}
