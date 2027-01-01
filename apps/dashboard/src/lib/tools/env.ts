/** What's wrong in a `.env`, and the `.env.example` that can be committed. Nothing here ever repeats a value back. */
import { readDotenv, type DotenvEntry } from "@/lib/dotenv";
import { looksSecret } from "@/lib/secret-names";

export interface Finding {
  line: number;
  /** `bad` breaks it, `leak` is a live key or one that ships to browsers, `warn` is read differently by different tools. */
  level: "bad" | "leak" | "warn" | "note";
  text: string;
}
export interface EnvCheck {
  findings: Finding[];
  /** Keys in the order they stand, once each. */
  keys: string[];
  /** In the example and not here. */
  missing: string[];
  /** Here and not in the example. */
  extra: string[];
}

/** Keys a service gives out, by how they start. Test keys are left out where the service marks them. */
const LIVE: readonly (readonly [RegExp, string])[] = [
  [/^(sk|rk)_live_\w{8,}/, "a live Stripe key"],
  [/^whsec_[\w+/=]{16,}/, "a Stripe webhook secret"],
  [/^(AKIA|ASIA)[0-9A-Z]{16}$/, "an AWS access key id"],
  [/^(ghp|gho|ghu|ghs|ghr)_\w{20,}|^github_pat_\w{20,}/, "a GitHub token"],
  [/^glpat-[\w-]{16,}/, "a GitLab token"],
  [/^sk-ant-[\w-]{16,}/, "an Anthropic key"],
  [/^sk-(proj-|svcacct-)?[\w-]{20,}/, "an OpenAI key"],
  [/^xox[abeoprs]-[\w-]{10,}|^xapp-[\w-]{10,}/, "a Slack token"],
  [/^AIza[\w-]{30,}/, "a Google API key"],
  [/^SG\.[\w-]{16,}\.[\w-]{16,}/, "a SendGrid key"],
  [/^npm_\w{30,}/, "an npm token"],
  [/^rl[a-z]{1,2}_\w{16,}/, "a roll token"],
  [/-----BEGIN [A-Z ]*PRIVATE KEY-----/, "a private key"],
];
const LOGIN = /^([a-z][\w+.-]*:\/\/[^\s:@/]*):([^\s@/]+)@([^\s/:?]+)/i;
const LOCAL = /^(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\]|host\.docker\.internal|db|postgres|redis|mysql)$/i;
const PUBLIC = /^(NEXT_PUBLIC_|VITE_|REACT_APP_|EXPO_PUBLIC_|NUXT_PUBLIC_|PUBLIC_|GATSBY_)/;
const STANDIN = /^(change[-_ ]?me|replace[-_ ]?me|your[-_ ].*|todo|x{3,}|<.*>|\.{3}|example|placeholder)$/i;

function live(value: string): string | null {
  for (const [starts, what] of LIVE) if (starts.test(value)) return what;
  const login = LOGIN.exec(value);
  return login && !LOCAL.test(login[3]!) ? "a login with its password in it" : null;
}

export function checkEnv(text: string, example = ""): EnvCheck {
  const lines = text.split("\n").map((l) => l.replace(/\r$/, ""));
  const read = readDotenv(text);
  const findings: Finding[] = [];
  const add = (line: number, level: Finding["level"], t: string) => findings.push({ line, level, text: t });
  const seen = new Map<string, DotenvEntry>();
  /** There, on a line that can’t be read: broken, and not missing as well. */
  const broken = new Set<string>();

  if (text.includes("\r\n")) add(1, "warn", "The lines end the Windows way. A shell keeps the extra character as part of every value. Save the file with LF.");
  for (const e of read) {
    const raw = lines[e.line - 1]!;
    if ("error" in e) {
      broken.add(/^\s*(?:export\s+)?([\w.-]+)\s*=/.exec(raw)?.[1] ?? "");
      add(e.line, "bad", /quote/.test(e.error) && /clos|end/.test(e.error) ? "This quote is never closed, so the value has no end." : e.error[0]!.toUpperCase() + e.error.slice(1).replace(/\.?$/, "."));
      continue;
    }
    const { key, value, line } = e;
    const before = seen.get(key);
    if (before) add(line, "bad", `${key} is already set on line ${before.line}. Most readers keep this one and drop the first.`);
    seen.set(key, before ?? e);

    const written = raw.slice(e.from);
    const quote = /^["']/.exec(written)?.[0];
    if (/^(export )?\s*[\w]+\s+=|=[ \t]+\S/.test(raw)) add(line, "warn", "There’s a space beside the =. A shell and docker --env-file both refuse it.");
    if (/^[“”‘’]/.test(value)) add(line, "bad", "These are curly quotes, so they become part of the value. Type straight ones.");
    if (!quote && value) {
      if (/\s/.test(value)) add(line, "warn", "The value has a space and no quotes. A shell takes the second word for a command.");
      if (value.includes("#")) add(line, "warn", "The value has a # and no quotes. Node’s dotenv cuts it off there.");
      if (/[ \t]$/.test(raw) && !/\s#/.test(written)) add(line, "warn", "There’s a space after the value. Some readers keep it.");
    }
    if (quote !== "'" && /\$(\{|[A-Za-z_(])/.test(value)) add(line, "warn", "A $ followed by a letter is read as another variable by Docker Compose and shells. Single quotes keep it as it is.");

    const what = live(value);
    if (PUBLIC.test(key) && (what || (looksSecret(key) && !/PUBLISHABLE|PUBLIC_KEY$|ANON|SITE_KEY/.test(key) && value.length >= 16))) add(line, "leak", `${PUBLIC.exec(key)![0]}… goes into the page’s own code, where anyone can read it. ${what ? `And this is ${what}.` : "This looks like a secret."}`);
    else if (what) add(line, "leak", `This is ${what}. If the file was ever committed or sent to someone, make a new one.`);
    else if (!value) add(line, "note", "Empty. The app gets an empty text here, which isn’t the same as not set.");
    else if (STANDIN.test(value)) add(line, "note", "Still the stand-in from an example.");
  }
  const keys = [...seen.keys()];
  const wanted = [...new Set(readDotenv(example).flatMap((e) => ("key" in e ? [e.key] : [])))];
  const order = { bad: 0, leak: 1, warn: 2, note: 3 };
  findings.sort((a, b) => a.line - b.line || order[a.level] - order[b.level]);
  return { findings, keys, missing: wanted.filter((k) => !seen.has(k) && !broken.has(k)), extra: wanted.length ? keys.filter((k) => !wanted.includes(k)) : [] };
}

/** Values anybody may read: numbers, switches, the names of environments, and addresses on this machine. */
const HARMLESS = /^(-?\d{1,5}(\.\d+)?|true|false|yes|no|on|off|development|production|staging|test|local|debug|info|warn|error|trace|(https?|redis|postgres(ql)?|mysql):\/\/(localhost|127\.0\.0\.1)(:\d+)?(\/[\w/-]*)?)$/i;
const PRIVATE = /PIN|OTP|SALT|AUTH|_SID|ACCOUNT|CREDENTIAL|CODE$/;

function shown(key: string, value: string): string {
  return HARMLESS.test(value) && !looksSecret(key) && !PRIVATE.test(key.toUpperCase()) ? value : "";
}

/** The file with every value that could matter taken out: comments, order and blank lines stay. */
export function exampleOf(text: string): string {
  const lines = text.split("\n").map((l) => l.replace(/\r$/, ""));
  const read = readDotenv(text);
  const at = new Map(read.map((e) => [e.line, e]));
  const done = new Set<string>();
  const out: string[] = [];
  for (let i = 0; i < lines.length; i++) {
    const e = at.get(i + 1);
    if (!e) {
      const line = lines[i]!.trim();
      // A switched-off line can hold a key as live as the others, and a comment can quote one.
      const off = /^#+\s*(?:export\s+)?([A-Za-z_]\w*)\s*=/.exec(line);
      if (off) out.push(`# ${off[1]}=`);
      else if (!line.startsWith("#") || !line.split(/[\s"'`=,;()]+/).some((w) => live(w) !== null)) out.push(line);
      continue;
    }
    if ("error" in e) continue;
    i = e.endLine - 1;
    if (done.has(e.key)) continue;
    done.add(e.key);
    out.push(`${e.key}=${shown(e.key, e.value)}`);
  }
  return `${out.join("\n").replace(/\n{3,}/g, "\n\n").trim()}\n`;
}

/** A file with most of what goes wrong in it. Its keys are made up, and put together here so that no scanner takes them for real ones. */
export const EXAMPLE_ENV = `# The shop
NODE_ENV=production
PORT=3000
DATABASE_URL=postgres://shop:hunter2@db.example.com:5432/shop

STRIPE_SECRET_KEY=${["sk", "live", "51NotARealKeyJustAnExample0"].join("_")}
NEXT_PUBLIC_MAIL_TOKEN=7f3a9c51e0b24d68
SHOP_NAME=Harbor Books
SESSION_SECRET="
WELCOME = Hello
ADMIN_PASSWORD=blue#whale42
PORT=8080
SENTRY_DSN=
`;
export const EXAMPLE_ENV_EXAMPLE = `NODE_ENV=
PORT=3000
DATABASE_URL=
STRIPE_SECRET_KEY=
STRIPE_WEBHOOK_SECRET=
SESSION_SECRET=
REDIS_URL=
`;
