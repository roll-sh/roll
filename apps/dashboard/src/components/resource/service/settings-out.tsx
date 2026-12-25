import { useCallback, useEffect, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type Environment, type HeaderRule, type Hsts, type Snippet } from "@/lib/apps-api";
import { env as envPath } from "@/lib/apps-services";
import { callQuiet } from "@/lib/roll-api";
import { Folded, Line, Lines, Pick, Setting } from "../settings";
import { useServices } from "./settings-live";
import { AddForm, Field, Is, OneOf, Rules, Toggle, Unread } from "./settings-parts";
import type { Settings } from "./settings-save";
import { Elsewhere } from "./settings-share";
import { envName } from "./words";

type Props = { s: Settings };
const PATH = /^\/\S*$/;
const GOES = /^(\/\S*|https?:\/\/\S+)$/;
const YEAR = 31_536_000;

/** What somebody who opens it gets before the app is asked, or on top of its answer. */
export function Visitors({ s }: Props) {
  const { env, may, put, desk } = s;
  const others = useServices(desk);
  const own = may.deploy;
  const redirects = (env.redirects ?? "").split("\n").filter((l) => l.trim());
  const [headers, routes] = [env.headers ?? [], env.routes ?? []];
  const redirect = (all: string[], say: string) => put({ redirects: all.length ? all.join("\n") : null }, say);
  const head = (all: HeaderRule[], say: string) => put({ headers: all.length ? all : null }, say);
  return (
    <>
      <Setting name="Redirects" hint="Sends whoever opens one path to another, without asking the app." control={!own && !redirects.length && <Is>None</Is>}>
        {redirects.length > 0 && (
          <Lines>
            {redirects.map((l, i) => {
              const [from, to, how = "301", ...more] = l.trim().split(/\s+/);
              return (
                <Line key={i + l} remove={own ? () => redirect(redirects.filter((x) => x !== l), `${from} goes to the app again`) : undefined} label={`Remove the redirect from ${from}`}>
                  <code data-wide>{from}</code>
                  <span>to</span>
                  <code data-wide>{to}</code>
                  <span className="ls-gap" />
                  <span className="ls-less" title={[how, ...more].join(" ")}>
                    {/^30[18]/.test(how) ? "For good" : /^30[237]/.test(how) ? "For now" : [how, ...more].join(" ")}
                  </span>
                </Line>
              );
            })}
          </Lines>
        )}
        {own && <Redirect add={(line, from, to) => redirect([...redirects, line], `${from} goes to ${to}`)} all={redirects} />}
      </Setting>
      <Setting name="Headers" hint="Added to every answer, or only to those of one path." control={!own && !headers.length && <Is>None</Is>}>
        {headers.length > 0 && (
          <Lines>
            {headers.flatMap((r, i) =>
              Object.entries(r.set).map(([k, v]) => (
                <Line
                  key={i + k}
                  label={`Remove ${k}`}
                  remove={
                    own
                      ? () => {
                          const { [k]: _, ...set } = r.set;
                          head(headers.flatMap((x) => (x !== r ? [x] : Object.keys(set).length ? [{ ...r, set }] : [])), `${k} isn't sent any more`);
                        }
                      : undefined
                  }
                >
                  <code>{k}</code>
                  <code data-wide title={v}>
                    {v}
                  </code>
                  <span className="ls-gap" />
                  <span className="ls-less">
                    {r.path ?? "Everywhere"}
                    {r.replace && ", instead of the app's"}
                  </span>
                </Line>
              )),
            )}
          </Lines>
        )}
        {own && (
          <AddForm
            label="Add a header"
            save={(said) => {
              const [name, value, path] = [said("name"), said("value"), said("path")];
              if (!/^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/.test(name)) return "A name such as X-Frame-Options";
              if (!value) return "Say what it is";
              if (path && !PATH.test(path)) return "A path starts with /";
              const replace = !!said("replace");
              const at = headers.find((r) => (r.path ?? "") === path && !!r.replace === replace);
              const rule: HeaderRule = { ...(path && { path }), ...(replace && { replace }), set: { ...at?.set, [name]: value } };
              head(at ? headers.map((r) => (r === at ? rule : r)) : [...headers, rule], `${name} is sent`);
            }}
          >
            <Field name="name" says="X-Frame-Options" aria-label="Its name" autoFocus />
            <Field name="value" says="DENY" aria-label="What it is" />
            <Field name="path" says="Every path" aria-label="Only for this path" />
            <label className="ap-check">
              <input type="checkbox" name="replace" value="1" />
              Instead of the app's own
            </label>
          </AddForm>
        )}
      </Setting>
      {(others.length > 0 || routes.length > 0) && (
        <Setting name="Paths another app answers" hint="On the same domain, so one site can be made of several apps." control={!own && !routes.length && <Is>None</Is>}>
          {routes.length > 0 && (
            <Lines>
              {routes.map((r) => (
                <Line key={r.path} remove={own ? () => put({ routes: routes.length > 1 ? routes.filter((x) => x !== r) : null }, `${r.path} is answered here again`) : undefined} label={`Answer ${r.path} here`}>
                  <code data-wide>{r.path}</code>
                  <span className="ls-gap" />
                  <b>{r.service}</b>
                </Line>
              ))}
            </Lines>
          )}
          {own && others.length > 0 && <Route others={others} add={(path, service) => put({ routes: [...routes.filter((r) => r.path !== path), { path, service }] }, `${service} answers ${path}`)} />}
        </Setting>
      )}
      <Elsewhere s={s} />
      {own && (
        <Setting
          name="Cache"
          hint="Answers roll keeps, so the app isn't asked twice. A deploy empties it."
          control={
            <button type="button"
              className="ls-button"
              onClick={async () => {
                if (await confirmAction(`Empty ${envName(env.name)}'s cache? Every page is made again the next time somebody opens it.`, { action: "Empty it", danger: false })) s.act(() => appsApi.purgeCache(s.service.id, env.name, {}), "It's empty", `Empty ${envName(env.name)}'s cache`);
              }}
            >
              Empty it
            </button>
          }
        >
          <AddForm
            label="Only some paths or tags"
            verb="Empty them"
            save={(said) => {
              const all = said("what").split(/[\s,]+/).filter(Boolean);
              if (!all.length) return "A path such as /products/*, or a tag";
              const [paths, tags] = [all.filter((x) => x.startsWith("/")), all.filter((x) => !x.startsWith("/"))];
              s.act(() => appsApi.purgeCache(s.service.id, env.name, { ...(paths.length && { paths }), ...(tags.length && { tags }) }), "They're made again when somebody opens them", `Empty a part of ${envName(env.name)}'s cache`);
            }}
          >
            <Field name="what" says="/products/*" aria-label="Paths or tags" autoFocus wide />
          </AddForm>
        </Setting>
      )}
      <Secure s={s} />
      <Folded title="Pages and code of your own">
        <Written s={s} />
      </Folded>
    </>
  );
}

function Redirect({ add, all }: { all: string[]; add: (line: string, from: string, to: string) => void }) {
  const [how, set] = useState<"301" | "302">("301");
  return (
    <AddForm
      label="Add a redirect"
      under={how === "301" ? "Browsers and search engines remember it." : "Browsers ask again each time."}
      save={(said) => {
        const [from, to] = [said("from"), said("to")];
        if (!PATH.test(from)) return "The first one is a path here, as /old";
        if (!GOES.test(to)) return "The second one is a path or a whole address";
        if (all.some((l) => l.trim().split(/\s+/)[0] === from)) return `${from} goes somewhere already`;
        add(`${from} ${to} ${how}`, from, to);
      }}
    >
      <Field name="from" says="/old" aria-label="From" autoFocus />
      <span>to</span>
      <Field name="to" says="/new" aria-label="To" />
      <Pick label="For how long" value={how} options={[["301", "For good"], ["302", "For now"]]} onChange={set} />
    </AddForm>
  );
}
function Route({ others, add }: { others: string[]; add: (path: string, service: string) => void }) {
  const [to, set] = useState(others[0]);
  return (
    <AddForm
      label="Add a path"
      save={(said) => {
        if (!PATH.test(said("path"))) return "A path such as /api/*";
        add(said("path"), to);
      }}
    >
      <Field name="path" says="/api/*" aria-label="Path" autoFocus />
      <span>to</span>
      <Pick label="App" value={to} options={others.map((n) => [n, n] as const)} onChange={set} />
    </AddForm>
  );
}

const KEPT = [[86_400, "A day"], [30 * 86_400, "A month"], [YEAR, "A year"], [2 * YEAR, "Two years"]] as const;
/** What browsers are told about HTTPS, and what they send back about what was blocked. */
function Secure({ s: { env, may, put, desk } }: Props) {
  const own = { may: may.deploy };
  const { hsts } = env;
  const set = (to: Hsts | false | null, say?: string) => put({ hsts: to }, say, { was: { hsts: hsts === null ? false : (hsts ?? null) }, shown: { hsts: to === false ? null : (to ?? undefined) } });
  const now: Hsts = hsts ?? { max_age: 2 * YEAR };
  return (
    <Folded title="What browsers are told">
      <Toggle {...own} name="Only ever over HTTPS" hint="Browsers remember it, and don't try without." on={hsts !== null} set={(on) => set(on ? null : false)} />
      {hsts !== null && (
        <>
          <OneOf {...own} name="They remember it for" value={now.max_age} options={KEPT} set={(max_age) => set({ ...now, max_age })} />
          <Toggle {...own} name="Its subdomains too" on={!!now.include_subdomains} set={(on) => set({ ...now, include_subdomains: on || undefined, ...(!on && { preload: undefined }) })} />
          {now.include_subdomains && <Toggle {...own} name="Even the first time" hint="Lets browsers have it in their built-in list. Getting off that list takes months." on={!!now.preload} set={(on) => set({ ...now, preload: on || undefined })} />}
        </>
      )}
      <Toggle {...own} name="Hear what they blocked" hint={<>Browsers report what the app&apos;s own Content-Security-Policy stopped.{env.csp_reports && <button type="button" className="an-link an-after" onClick={() => desk.visit("numbers", { show: "blocked" })}>See them</button>}</>} on={!!env.csp_reports} set={(csp_reports) => put({ csp_reports })} />
    </Folded>
  );
}

type Page = "error" | "maintenance";
type Own = { pages: Partial<Record<Page, string | null>>; snippets: Snippet[] };
const PAGE_MOST = 64 * 1024;
const CODE_MOST = 16 * 1024;
const PAGES = [["error", "When it can't answer", "Instead of roll's page, when the app is down or takes too long."], ["maintenance", "While it's closed for work", "Instead of roll's page, when somebody turns that on."]] as const;
const bytes = (s: string) => new TextEncoder().encode(s).length;

/** What somebody wrote for it. Read when this is opened, and held nowhere but here. */
function Written({ s: { service, env, may, written } }: Props) {
  const [now, set] = useState<Own | "failed">();
  const path = envPath(service.id, env.name);
  const read = useCallback(() => callQuiet<Environment>(path).then((e) => set({ pages: e.pages ?? {}, snippets: e.snippets ?? [] }), () => set("failed")), [path]);
  useEffect(() => void read(), [read]);
  if (!now) return <Setting hint="One moment…" />;
  if (now === "failed") return <Unread name="Pages and code of your own" again={read} />;
  const page = (which: Page, html: string) => {
    if (bytes(html) > PAGE_MOST) throw new Error("64 KB is the most there is");
    const show = (x: { pages: Own["pages"] }) => set((n) => (typeof n === "object" ? { ...n, pages: { ...n.pages, ...x.pages } } : n));
    written(show, { pages: { [which]: html || null } }, { pages: { [which]: now.pages[which] ?? null } }, html ? "It's your page now" : "It's roll's page again");
  };
  const code = (all: Snippet[], say: string) => written(({ snippets }: { snippets: Snippet[] }) => set((n) => (typeof n === "object" ? { ...n, snippets } : n)), { snippets: all }, { snippets: now.snippets }, say);
  return (
    <>
      {PAGES.map(([which, name, hint]) => (
        <Rules key={which} name={name} hint={hint} may={may.deploy} value={now.pages[which] ?? ""} example="<h1>We'll be right back</h1>" save={(html) => page(which, html)} />
      ))}
      <Setting name="Code in every page" hint="For counting visits or a chat, without a deploy." control={!may.deploy && !now.snippets.length && <Is>None</Is>}>
        {now.snippets.length > 0 && (
          <Lines>
            {now.snippets.map((x, i) => (
              <Line key={i + x.html} remove={may.deploy ? () => code(now.snippets.filter((y) => y !== x), "It isn't in the pages any more") : undefined} label="Take it out">
                <code data-wide title={x.html}>
                  {x.html}
                </code>
                <span className="ls-gap" />
                <span className="ls-less">{x.at === "head" ? "In the head" : "At the end"}</span>
              </Line>
            ))}
          </Lines>
        )}
        {may.deploy && now.snippets.length < 5 && <Code add={(x) => code([...now.snippets, x], "It's in every page")} />}
      </Setting>
    </>
  );
}
function Code({ add }: { add: (x: Snippet) => void }) {
  const [at, set] = useState<Snippet["at"]>("head");
  return (
    <AddForm
      label="Add some"
      save={(said) => {
        const html = said("html");
        if (!html) return "Paste the code";
        if (bytes(html) > CODE_MOST) return "16 KB is the most there is";
        add({ at, html });
      }}
    >
      <textarea name="html" rows={3} aria-label="The code" placeholder={'<script src="https://…"></script>'} autoFocus autoComplete="off" spellCheck={false} />
      <Pick label="Where" value={at} options={[["head", "In the head"], ["body_end", "At the end of the page"]]} onChange={set} />
    </AddForm>
  );
}
