import { showNotice } from "@/lib/notice";
import { parseDotenv } from "@/lib/secrets-dotenv";

export type Given = { key: string; value: string; comment: string; sensitive?: boolean };
const NAME = /^[A-Za-z_][A-Za-z0-9_]{0,255}$/;
const bare = (v: unknown) => (typeof v === "string" ? v : v === null || v === undefined ? "" : typeof v === "number" || typeof v === "boolean" ? String(v) : undefined);

/** Why it can't be a name. Never what it was: a line that isn't one can be the rest of a value. */
const noName = (key: string) => (!key ? "there's no name before the =" : /\s/.test(key) ? "a name can't have a space in it" : /^\d/.test(key) ? "a name can't start with a digit" : key.length > 256 ? "a name can't be longer than 256 letters" : "a name can only have letters, digits and _");
/** The reader's `line 5: expected KEY=value`, as somebody would say it. */
function sentence(error: string, lines: readonly string[]) {
  const [, n, why] = /^line (\d+): (.*)$/.exec(error) ?? [];
  if (!n) return "Something in it can't be read";
  if (why.startsWith("expected")) return `Line ${n} has no =`;
  if (why.startsWith("a key")) return `Line ${n}: ${noName(lines[+n - 1].trimStart().replace(/^export /, "").split("=")[0].trim())}`;
  if (why.startsWith("a value is at most")) return `Line ${n}: longer than 64 KB`;
  if (why.startsWith("only a comment")) return `Line ${n}: something comes after the closing quote`;
  if (why.endsWith("isn't closed")) return `Line ${n}: the quote isn't closed`;
  return `Line ${n} can't be read`;
}

/** A .env, or the JSON Doppler and Infisical write, read as the server reads it (`from_json` in crates/roll-secrets/src/dotenv.rs). `wrong` is what's left out, a sentence each. */
export function read(text: string): { given: Given[]; wrong: string[] } {
  const t = text.trim();
  if (t.startsWith("{") || t.startsWith("[")) {
    try {
      const json: unknown = JSON.parse(t);
      const rows: [unknown, unknown, unknown?, unknown?][] = Array.isArray(json) ? json.map((x) => [x?.key, x?.value, x?.comment, x?.sensitive]) : Object.entries(json as object);
      const given = new Map<string, Given>();
      const wrong: string[] = [];
      for (const [n, [key, v, comment, sensitive]] of rows.entries()) {
        const value = bare(v);
        if (typeof key !== "string" || !NAME.test(key)) wrong.push(`Number ${n + 1}: ${noName(typeof key === "string" ? key : "").replace(" before the =", "")}`);
        else if (value === undefined) wrong.push(`${key} isn't a single value`);
        else given.set(key, { key, value, comment: typeof comment === "string" ? comment : "", sensitive: sensitive === true });
      }
      return { given: [...given.values()], wrong };
    } catch {
      // It isn't JSON, so it's read as lines.
    }
  }
  const { entries, errors } = parseDotenv(text);
  const lines = text.split("\n");
  return { given: entries, wrong: errors.map((e) => sentence(e, lines)) };
}

/** A file's text, unless it's too big to be one. */
export async function open(file: File | undefined, take: (text: string) => void) {
  if (!file) return;
  if (file.size > 4 * 1024 * 1024) return showNotice({ text: `${file.name} is too big to be a .env`, error: true });
  take(await file.text());
}

/** One line of a .env, quoted so every reader gives back the same value. */
export const dotenvLine = (key: string, value: string) =>
  `${key}=${/^[\w./:@%+,=-]*$/.test(value) ? value : value.includes("'") || value.includes("\r") ? `"${value.replace(/[\\"$`]/g, "\\$&").replace(/\r/g, "\\r")}"` : `'${value}'`}`;
