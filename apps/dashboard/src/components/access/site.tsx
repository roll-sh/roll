import { ExternalLink } from "lucide-react";
import { useEffect, useState } from "react";
import { accessApi, catalogFor, type Catalog, type Me, type OAuthClient } from "@/lib/access-api";
import { useSession } from "@/lib/accounts-api";
import { authorizationUrl, siteCode, siteOf } from "@/lib/consent";
import { ROLL_API } from "@/lib/roll-api";
import { CopyButton, input, Panel, useCopy } from "../ui";
import { AllowForm } from "./allow-form";
import { About, askingOf, NotRolls } from "./consent";
import { AppTile, ConsentStage } from "./consent-frame";
import { Pick } from "./how-much";
import { AccessShell } from "./shell";

/** What a site may start its consent screen from, in the words that screen uses. The person can always allow less. */
const ASKS: { id: string; label: string }[] = [
  { id: "read-only", label: "Read only" },
  { id: "agent", label: "Read and write" },
  { id: "project", label: "One project" },
  { id: "development", label: "Development only" },
  { id: "previews", label: "Previews only" },
  { id: "full", label: "Full access" },
];

/** A challenge for "Try it": nobody holds its verifier, so its code opens nothing. */
const TRY_CHALLENGE = "roll-only-shows-what-people-see-with-this-1";

/**
 * `/dashboard/access/site`: let a website connect to roll. There's nothing to make or save: the
 * site's address is its client ID, and its name and icon are its own. This page only shows what
 * people will see and the code that does it.
 */
export function ConnectSite() {
  const [text, setText] = useState("");
  const [scope, setScope] = useState("agent");
  const site = siteOf(text);
  const [client, setClient] = useState<OAuthClient | null>(null);
  const [error, setError] = useState<string | null>(null);
  // roll reads the site a moment after the typing stops.
  useEffect(() => {
    setError(null);
    if (!site) return setClient(null);
    let live = true;
    const t = setTimeout(() => {
      accessApi.client(site).then(
        (c) => live && setClient(c),
        (e) => live && (setClient(null), setError(e instanceof Error ? e.message : String(e))),
      );
    }, 500);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [site]);
  const read = client && client.id === site ? client : null;
  const host = site ? new URL(site).host : "your-site.com";
  const shown: OAuthClient = read ?? { id: site ?? "https://your-site.com", name: site ? host : "Your site", redirect_uris: [], created_at: 0, last_used_at: null, site: true };
  const callback = `${shown.id}/api/roll/callback`;
  // This dashboard's own address, once in a browser (the server renders before it knows).
  const [roll, setRoll] = useState("https://roll.sh");
  useEffect(() => setRoll(window.location.origin), []);
  const code = siteCode({ site: shown.id, scope, roll, api: ROLL_API });
  const { copied, copy } = useCopy();
  return (
    <AccessShell tab="site">
      <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,26rem)] xl:gap-8">
        <div className="min-w-0 space-y-5">
          <div>
            <h1 className="text-2xl font-semibold tracking-[-0.04em]">Let people connect roll to your site</h1>
            <p className="mt-1.5 max-w-xl text-[13px] leading-relaxed text-muted">There&apos;s no app to make and no secret to keep. Your address is your ID, and people see the name and icon your site already has.</p>
          </div>
          <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_12rem]">
            <label className="block min-w-0">
              <span className="mb-1.5 block text-[12px] text-subtle">Your site</span>
              <input value={text} onChange={(e) => setText(e.target.value)} placeholder="northwind.dev" autoFocus spellCheck={false} autoCapitalize="none" inputMode="url" className={`${input} h-9 w-full`} />
            </label>
            <div>
              <span aria-hidden className="mb-1.5 block text-[12px] text-subtle">
                It asks for
              </span>
              <Pick label="It asks for" value={scope} onChange={setScope}>
                {ASKS.map((a) => (
                  <option key={a.id} value={a.id}>
                    {a.label}
                  </option>
                ))}
              </Pick>
            </div>
          </div>
          {text.trim() !== "" && (
            <div className="flex min-h-10 items-center gap-3 text-[12.5px] leading-relaxed">
              {!site ? (
                <p className="text-muted">Write just the address, like northwind.dev or http://localhost:3000.</p>
              ) : error ? (
                <p role="alert" className="text-danger">
                  {error}
                </p>
              ) : !read ? (
                <p className="shimmer">Reading {host}…</p>
              ) : (
                <>
                  <AppTile asking={askingOf(read)} className="size-10 rounded-[11px] text-[16px]" />
                  <p className="text-muted">
                    <span className="block text-[13px] font-medium text-fg">{read.name}</span>
                    {read.name === host || !read.logo ? (
                      <>
                        Change it on your site with <code className="font-mono text-[11.5px]">og:site_name</code> and <code className="font-mono text-[11.5px]">apple-touch-icon</code>.
                      </>
                    ) : (
                      "From your site. Change it there and it changes here."
                    )}
                  </p>
                </>
              )}
            </div>
          )}
          <Panel
            title="Add this to your site"
            aside={<CopyButton id="code" text={code} copied={copied} onCopy={copy} label="Copy the code" />}
          >
            <pre className="max-h-[17rem] overflow-auto px-5 py-4 font-mono text-[11.5px] leading-[1.65] text-muted">{code}</pre>
          </Panel>
          <p className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12.5px] text-muted">
            <span>
              Then link a button to <code className="font-mono text-[12px] text-fg">/api/roll/connect</code>.
            </span>
            {read && (
              <a
                href={authorizationUrl(roll, { site: read.id, callback, scope }, "try", TRY_CHALLENGE)}
                target="_blank"
                rel="noreferrer"
                className="flex items-center gap-1 text-accent hover:underline"
              >
                Open the page people see <ExternalLink className="size-3.5" />
              </a>
            )}
          </p>
        </div>
        <aside className="min-w-0 lg:sticky lg:top-4">
          <Preview client={shown} scope={scope} callback={callback} />
        </aside>
      </div>
    </AccessShell>
  );
}

/** The consent screen as the site's people get it. */
function Preview({ client, scope, callback }: { client: OAuthClient; scope: string; callback: string }) {
  const [loaded, setLoaded] = useState<{ me: Me; catalog: Catalog } | null>(null);
  const session = useSession();
  useEffect(() => {
    Promise.all([accessApi.me(), accessApi.catalog()]).then(
      ([me, catalog]) => setLoaded({ me, catalog: catalogFor(catalog, me) }),
      () => {},
    );
  }, []);
  const email = session.status === "signed_in" ? session.user.email : "ada@acme.com";
  return (
    <figure className="overflow-hidden rounded-xl border border-line bg-bg">
      <figcaption className="border-b border-line px-4 py-2.5 text-[12px] text-subtle">What people see</figcaption>
      <div inert className="relative isolate min-h-[30rem] overflow-hidden">
        {loaded && (
          <div style={{ zoom: 0.72 }}>
            <ConsentStage still className="px-5 pt-9 pb-9">
              <AllowForm
                key={scope}
                me={loaded.me}
                catalog={loaded.catalog}
                clientName={client.name}
                scope={scope}
                head={{ title: `Connect ${client.name} to roll`, sub: `It will act as you, ${email}, and only do what you allow.`, asking: askingOf(client) }}
                notice={<NotRolls client={client} />}
                foot={<About client={client} redirect={callback} />}
                onAllow={async () => {}}
                onDeny={() => {}}
              />
            </ConsentStage>
          </div>
        )}
      </div>
    </figure>
  );
}
