import { useState } from "react";
import { Globe, KeyRound } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { useKnown } from "@/lib/known";
import { quickstart, readOrigin, usageSeries, type Quickstart } from "@/lib/search-browser";
import { searchApi, type BrowserKey, type BrowserKeyUsage, type BrowserRefusal, type BrowserUsageWindow, type NewBrowserKey } from "@/lib/search-api";
import { CopyButton } from "../copy";
import { AddLine, Amount, Choice, Folded, Line, Lines, Pick, Setting } from "../settings";
import { pathOf, useSearch } from "./data";
import { useOnce } from "./once";
import { AddForm, day, EXPIRES, Input, Is, namesIn, Row, ShownOnce, useSave, useWait, type Kept } from "./settings-parts";
import { useShownOnce } from "../here";

const MOST_ORIGINS = 32;
/** What the server lets them have together when a cluster says nothing. */
const TOGETHER = 6000;
const EACH = { key: 600, visitor: 60 };

/** A site's own pages searching it, with no server of theirs in between. */
export function WebPages({ kept }: { kept: Kept }) {
  const { cluster: c, can } = useSearch();
  const save = useSave(kept);
  const origins = c.cors?.allow_origin ?? [];
  const set = (to: string[], say: string) => void save({ cors: to.length ? { ...c.cors, allow_origin: to } : null }, say);
  // A browser asks first without saying who it is: only a host name of its own tells which cluster it means.
  const named = c.host.startsWith(`${c.name}.`);
  const most = (n: number | null) => {
    const to = n && Math.min(100_000, Math.max(1, Math.round(n)));
    void save({ browser_per_minute: to }, to ? `${to.toLocaleString("en-US")} a minute at most` : "The usual limit");
  };
  return (
    <>
      <Setting
        name="Sites that may search it"
        hint={
          !named
            ? "Not here: this server has one address for all its clusters, and a browser can't say which one it means."
            : origins.length
              ? `Their pages can ask it from a visitor's browser. Any other site is refused.${c.ip_allowlist.length ? " Only visitors from the networks above get that far." : ""}`
              : "A site's pages can ask it from a visitor's browser, with no server in between. Name the site, and give it a key."
        }
        control={!can.manage && !origins.length && <Is>None</Is>}
      >
        {(origins.length > 0 || (can.manage && named)) && (
          <Lines>
            {origins.map((o) => (
              <Line key={o} label={`Take ${o} out`} remove={can.manage ? () => set(origins.filter((x) => x !== o), `${o} can't search it any more`) : undefined}>
                <Globe />
                <code data-wide title={o}>
                  {o}
                </code>
                <span className="ls-gap" />
                {o === "*" && <span>Every site</span>}
              </Line>
            ))}
            {can.manage && named && origins.length < MOST_ORIGINS && (
              <AddLine
                hint="https://shop.example.com"
                check={(v) => {
                  const it = readOrigin(v);
                  if ("error" in it) return /regular expression|regex\/ is/.test(it.error) ? "That pattern can't be read." : "Write it as https://shop.example.com, without a path. * is every site, /pattern/ those that fit.";
                  if (origins.includes(it.origin)) return "It's here already.";
                }}
                add={(v) => {
                  const it = readOrigin(v);
                  if ("origin" in it) set([...origins, it.origin], `${it.origin} can search it`);
                }}
              >
                Add a site
              </AddLine>
            )}
          </Lines>
        )}
      </Setting>
      {c.flavor === "opensearch" ? <Setting name="Keys for pages" hint="OpenSearch has none: its clients sign in with a name and a password, and those don't belong in a page." /> : <PageKeys key={c.id} />}
      {c.flavor === "elasticsearch" && (
        <Setting
          name="All pages together"
          hint="How much they may ask in a minute. Visitors are told to wait beyond that, so a busy site can't slow down everything else."
          control={can.manage ? <Amount label="Requests a minute from all pages" value={c.browser_per_minute ?? null} unit="a minute" none={TOGETHER.toLocaleString("en-US")} onChange={most} /> : <Is>{`${(c.browser_per_minute ?? TOGETHER).toLocaleString("en-US")} a minute`}</Is>}
        />
      )}
    </>
  );
}

const reaches = (k: Pick<BrowserKey, "indices" | "application">) => k.application ?? k.indices?.join(", ") ?? "";

function PageKeys() {
  const { cluster: c, can } = useSearch();
  const asleep = c.status.state === "asleep";
  // Asking wakes it, so of one that sleeps it's what's known already until somebody presses.
  const { value: keys, error, again } = useKnown<BrowserKey[]>(`${pathOf(c.id)}/browser-keys`, {
    still: asleep,
    read: async () => {
      if ((await searchApi.get(c.id)).status.state !== "loaded") throw new Error("It fell asleep.");
      return (await searchApi.browserKeys(c.id)).keys;
    },
  });
  const [woken, wake] = useState<BrowserKey[]>();
  const [made, keep] = useShownOnce<NewBrowserKey>("the new key");
  const [secret, sign] = useShownOnce<{ of: string; value: string }>("the new signing secret");
  const { busy, run, no } = useWait();
  const all = asleep ? (woken ?? keys) : keys;
  const read = async () => wake((await searchApi.browserKeys(c.id)).keys);
  const after = () => (asleep ? read() : again());
  return (
    <Setting
      name="Keys for pages"
      hint="Safe to put in a page: one only searches what you name, at a limited pace."
      control={
        !all &&
        asleep && (
          <button type="button" className="ls-button" disabled={!!busy} onClick={() => void run("read", read)}>
            {busy ? "Waking it" : "Wake it and show them"}
          </button>
        )
      }
    >
      {all ? (
        <Lines>
          {all.map((k) => (
            <PageKey
              key={k.id}
              of={k}
              busy={busy === k.id}
              revoke={async () => {
                if (await confirmAction(`Revoke ${k.name ?? k.id}? Pages that use it can't search from the next request on. It can't be brought back.`, { action: "Revoke", danger: true })) await run(k.id, async () => (await searchApi.revokeBrowserKey(c.id, k.id), await after()));
              }}
              rotate={async () => {
                if (await confirmAction(`Give ${k.name ?? k.id} a new signing secret? Keys your server made with the old one stop working at once.`, { action: "New secret", danger: false })) await run(k.id, async () => sign({ of: k.name ?? k.id, value: (await searchApi.rotateBrowserKeySecret(c.id, k.id)).signing_secret }));
              }}
            />
          ))}
          {!all.length && (
            <Line>
              <span>No page has one yet</span>
            </Line>
          )}
        </Lines>
      ) : asleep ? null : (
        <Lines>
          <Line>
            <span>{error ? "Couldn't read them" : "Looking…"}</span>
            {!!error && (
              <button type="button" className="ls-button" data-quiet onClick={() => void again()}>
                Try again
              </button>
            )}
          </Line>
        </Lines>
      )}
      {secret && <ShownOnce title={`${secret.of} has a new signing secret`} says="For your server, never for a page. Copy it now, roll can't show it again." all={[{ name: "Secret", value: secret.value }]} done={() => sign(undefined)} />}
      {made && <Made of={made} done={() => keep(undefined)} />}
      {can.manage && can.contents && !made && <NewPageKey made={(k) => (keep(k, { name: `The key ${k.name ?? k.id}`, end: () => searchApi.revokeBrowserKey(c.id, k.id).then(after) }), void after())} />}
      {no}
    </Setting>
  );
}

function PageKey({ of: k, busy, revoke, rotate }: { of: BrowserKey; busy: boolean; revoke: () => void; rotate: () => void }) {
  const { can } = useSearch();
  const [open, show] = useState(false);
  const n = k.usage_24h?.requests ?? 0;
  const refused = (k.usage_24h?.throttled ?? 0) + (k.usage_24h?.refused ?? 0);
  return (
    <>
      <Line label={`Revoke ${k.name ?? k.id}`} remove={can.manage && !busy ? revoke : undefined}>
        <KeyRound />
        <b data-wide title={k.id}>
          {k.name ?? k.id}
        </b>
        <span data-wide title={reaches(k)}>
          {reaches(k)}
        </span>
        <span className="ls-gap" />
        <button type="button" className="ls-button" data-quiet aria-expanded={open} onClick={() => show(!open)}>
          {busy ? "One moment" : n ? `${formatCount(n)} in 24 hours` : "Not used today"}
          {!!refused && <span className="se-until">{`${formatCount(refused)} refused`}</span>}
        </button>
      </Line>
      {open && (
        <li className="se-about">
          <Used of={k} />
          <dl>
            <dt>Pace</dt>
            <dd>{k.rate_limit ? `${k.rate_limit.per_minute.toLocaleString("en-US")} a minute${k.rate_limit.per_ip_per_minute ? `, ${k.rate_limit.per_ip_per_minute.toLocaleString("en-US")} for each visitor` : ""}` : "No limit of its own"}</dd>
            {k.filter && (
              <>
                <dt>Only finds</dt>
                <dd>
                  {can.contents ? <code>{JSON.stringify(k.filter)}</code> : "What fits its filter"}
                </dd>
              </>
            )}
            <dt>Works</dt>
            <dd>{k.expires_at ? `Until ${day(k.expires_at)}` : "Until it's revoked"}</dd>
            {k.derivable && (
              <>
                <dt>Your server</dt>
                <dd>
                  Makes narrower keys from it{k.secret_rotated_at ? `, with a secret from ${day(k.secret_rotated_at)}` : ""}
                  {can.manage && can.contents && (
                    <button type="button" className="ls-button" data-quiet onClick={rotate}>
                      New secret
                    </button>
                  )}
                </dd>
              </>
            )}
          </dl>
        </li>
      )}
    </>
  );
}

const WHY: Record<BrowserRefusal, string> = {
  key_rate: "Past the key's pace",
  address_rate: "Past a visitor's pace",
  user_rate: "Past a customer's pace",
  concurrency: "Too many at once",
  cluster_ceiling: "Past the pace of all pages",
  origin: "From a site that isn't on the list",
  policy: "Asked for more than it may",
  body_too_large: "Too large",
  invalid_key: "The key had run out",
};
/** How much it was used, and what was refused and why. */
function Used({ of: k }: { of: BrowserKey }) {
  const { cluster: c } = useSearch();
  const [window, look] = useState<BrowserUsageWindow>("24h");
  const [now, , waiting] = useOnce<BrowserKeyUsage>(`${k.id} ${window}`, () => searchApi.browserKeyUsage(c.id, k.id, window));
  const lines = now && usageSeries(now);
  const most = lines && Math.max(1, ...lines.requests);
  const path = lines?.requests.map((v, i) => `${i ? "L" : "M"}${((i / Math.max(1, lines.requests.length - 1)) * 600).toFixed(1)} ${(47 - (v / most!) * 45).toFixed(1)}`).join("");
  return (
    <>
      <header>
        <span>{now ? `${formatCount(now.totals.requests)} ${now.totals.requests === 1 ? "request" : "requests"}` : ""}</span>
        <Choice label="How far back" value={window} options={[["24h", "24 hours"], ["14d", "14 days"]]} onChange={look} />
      </header>
      {lines ? (
        <svg viewBox="0 0 600 48" preserveAspectRatio="none" role="img" aria-label={`Requests over ${window === "24h" ? "24 hours" : "14 days"}`}>
          <path d={path} vectorEffect="non-scaling-stroke" />
        </svg>
      ) : (
        waiting
      )}
      {!!(lines?.reasons.length || now?.totals.origins.length || now?.totals.users.length) && (
        <ul>
          {lines!.reasons.map((r) => (
            <li key={r.reason}>
              <span>{WHY[r.reason]}</span>
              <b>{formatCount(r.count)} refused</b>
            </li>
          ))}
          {now!.totals.origins.map((o) => (
            <li key={o.origin}>
              <code>{o.origin}</code>
              <b>{formatCount(o.refused)} refused</b>
            </li>
          ))}
          {now!.totals.users.map((u) => (
            <li key={u.user}>
              <code>{u.user}</code>
              <b>{`${formatCount(u.requests)}${u.throttled ? `, ${formatCount(u.throttled)} refused` : ""}`}</b>
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

const WAYS = [["instantsearch", "InstantSearch"], ["search-ui", "Search UI"], ["search-application", "Its own client"]] as const satisfies readonly (readonly [Quickstart, string])[];
/** A key just made, and the page's code with it in. */
function Made({ of: k, done }: { of: NewBrowserKey; done: () => void }) {
  const { cluster: c } = useSearch();
  // An application's key runs only its own search, which the other two don't send.
  const ways = k.application ? WAYS.slice(2) : WAYS.slice(0, 2);
  const [way, take] = useState<Quickstart>(ways[0][0]);
  const target = k.application ?? k.indices?.[0] ?? "products";
  return (
    <ShownOnce title={`${k.name ?? "The key"} is made`} all={[{ name: "Key", value: k.api_key }, ...(k.signing_secret ? [{ name: "Secret, for your server only", value: k.signing_secret }] : [])]} done={done}>
      <div className="se-code">
        <header>
          {ways.length > 1 ? <Choice label="With" value={way} options={ways} onChange={take} /> : <span>In the page</span>}
          <CopyButton className="ls-button" label="Copy with the key" secret={async () => quickstart(way, c.url, target, k.api_key)} />
        </header>
        <pre tabIndex={0}>{quickstart(way, c.url, target)}</pre>
      </div>
    </ShownOnce>
  );
}

function NewPageKey({ made }: { made: (k: NewBrowserKey) => void }) {
  const { cluster: c } = useSearch();
  const [on, look] = useState<"indexes" | "application">("application");
  const [expires, until] = useState(0);
  const [derives, derive] = useState<"no" | "yes">("no");
  return (
    <AddForm
      label="Make a key for a page"
      verb="Make the key"
      busy="Making it"
      under="Anyone who opens the page can read it. It never writes, and never sees more than this."
      send={async (said) => {
        const on_ = namesIn(said("target"));
        if (!said("name")) return "Say what it's for, as the site's name.";
        if (!on_.length) return on === "indexes" ? "Name the indexes it may search." : "Name the search application.";
        let filter: Record<string, unknown> | undefined;
        const typed = said("filter");
        if (typed) {
          try {
            filter = JSON.parse(typed);
          } catch {
            return 'The filter isn\'t JSON. Write one query, as {"term": {"public": true}}.';
          }
        }
        const pace = (field: string) => Math.max(0, Math.round(Number(said(field)))) || undefined;
        made(
          await searchApi.createBrowserKey(c.id, {
            name: said("name"),
            ...(on === "indexes" ? { indices: on_ } : { application: on_[0] }),
            filter,
            expires_in_s: expires || undefined,
            rate_limit: { per_minute: pace("minute"), per_ip_per_minute: pace("visitor") },
            derivable: derives === "yes" || undefined,
          }),
        );
      }}
    >
      <Row name="For">
        <Input name="name" label="What it's for" placeholder="shop.example.com" maxLength={200} autoFocus data-words="" />
      </Row>
      <Row name="It searches">
        <Pick label="What it searches" value={on} options={[["application", "A search application"], ["indexes", "Indexes"]] as const} onChange={look} />
        <Input name="target" label={on === "indexes" ? "Which indexes" : "Which application"} placeholder={on === "indexes" ? "products, help" : "products-search"} />
      </Row>
      <Row name="How long">
        <Pick label="How long it works" value={expires} options={EXPIRES} onChange={until} />
      </Row>
      <Folded title="Pace, a filter, keys for each customer">
        <Row name="Pace">
          <Input name="minute" label="Requests a minute" type="number" min={1} defaultValue={EACH.key} />
          <span>a minute, and</span>
          <Input name="visitor" label="Requests a minute for each visitor" type="number" min={1} defaultValue={EACH.visitor} />
          <span>for each visitor</span>
        </Row>
        <Row name="Only finds">
          <Input name="filter" label="A query everything it finds has to fit" placeholder={'Everything, or {"term": {"public": true}}'} />
        </Row>
        <Row name="Your server makes narrower ones from it">
          <Choice label="Your server makes narrower ones from it" value={derives} options={[["no", "No"], ["yes", "Yes"]]} onChange={derive} />
        </Row>
      </Folded>
    </AddForm>
  );
}
