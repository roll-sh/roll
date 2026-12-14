/**
 * A changeset's message as text, web addresses and `#N` references (GitHub's commit page): a
 * message isn't Markdown, so only these two become links.
 */
export type MessagePart = { text: string } | { url: string } | { ref: number };

/** `#N` not in a word (`a#1`, `C#1`, `&#1` stay text): the repo's pull request or issue N. */
export const REF = /(?<![\w&/#])#(\d{1,7})\b/;

const PART = new RegExp(`(https?://[^\\s<>"'\`]+)|${REF.source}`, "g");

/** Where an address in prose ends: not at a closing mark of the sentence around it. */
function trimUrl(url: string): string {
  let end = url.length;
  for (;;) {
    const c = url[end - 1];
    if (/[.,;:!?'"*_\]]/.test(c)) end--;
    // A `)` is the address's own only when it closes a `(` in it (Wikipedia's addresses).
    else if (c === ")" && count(url.slice(0, end), "(") < count(url.slice(0, end), ")")) end--;
    else break;
  }
  return url.slice(0, end);
}

const count = (s: string, c: string) => s.split(c).length - 1;

export function messageParts(text: string): MessagePart[] {
  const out: MessagePart[] = [];
  let last = 0;
  PART.lastIndex = 0;
  for (let m = PART.exec(text); m; m = PART.exec(text)) {
    const url = m[1] ? trimUrl(m[1]) : null;
    if (url !== null && !/^https?:\/\/[^/]/.test(url)) continue;
    if (m.index > last) out.push({ text: text.slice(last, m.index) });
    if (url !== null) {
      out.push({ url });
      last = m.index + url.length;
      // What the trim left goes back to the text (and may hold a reference).
      PART.lastIndex = last;
    } else {
      out.push({ ref: Number(m[2]) });
      last = m.index + m[0].length;
    }
  }
  if (last < text.length) out.push({ text: text.slice(last) });
  return out;
}
