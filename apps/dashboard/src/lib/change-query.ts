/**
 * The pull request list's search box, read as GitHub's: words search titles, and qualifiers narrow
 * (`author:ana label:"needs review" review-requested:@me is:draft`). What roll code's list takes
 * (`GET …/changes`'s `q`, `author`, `label`, `review_requested`, `draft`); `@me` is whoever asks.
 */

export interface ChangeQuery {
  /** The words left: the title holds them. */
  q?: string;
  author?: string;
  label?: string;
  review_requested?: string;
  draft?: boolean;
}

// A qualifier's value is one word or a quoted phrase; `-is:draft` is GitHub's "not a draft".
const TOKEN = /(-?)([a-z-]+):(?:"([^"]*)"|(\S+))|"([^"]*)"|(\S+)/gi;

export function parseChangeQuery(text: string | undefined): ChangeQuery {
  const out: ChangeQuery = {};
  const words: string[] = [];
  for (const m of (text ?? "").matchAll(TOKEN)) {
    const [whole, not, key, quoted, bare, phrase, word] = m;
    if (word !== undefined || phrase !== undefined) {
      words.push(word ?? phrase);
      continue;
    }
    const value = (quoted ?? bare ?? "").trim();
    switch (key.toLowerCase()) {
      case "author":
        if (value) out.author = value;
        break;
      case "label":
        if (value) out.label = value;
        break;
      case "review-requested":
      case "review_requested":
        if (value) out.review_requested = value;
        break;
      case "is":
        if (value.toLowerCase() === "draft") out.draft = !not;
        // `is:pr` and `is:open` say what the page and its tabs already do.
        else if (!/^(pr|pull-request|open|closed|merged|landed)$/i.test(value)) words.push(whole);
        break;
      case "draft":
        if (/^(true|false)$/i.test(value)) out.draft = value.toLowerCase() === "true";
        else words.push(whole);
        break;
      default:
        // Not a qualifier the list knows: part of the title, as typed (`fix: login`).
        words.push(whole);
    }
  }
  const q = words.join(" ").trim();
  if (q) out.q = q;
  return out;
}

/** Whether a search names the viewer (`@me`): only their own session can answer it. */
export function namesViewer(text: string | undefined): boolean {
  const p = parseChangeQuery(text);
  return p.author?.toLowerCase() === "@me" || p.review_requested?.toLowerCase() === "@me";
}
