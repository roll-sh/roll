import { ChevronRight } from "lucide-react";
import { useEffect, useState } from "react";
import {
  gatewayApi, newUpstream, type ProjectService, type Upstream, type UpstreamAuth,
} from "@/lib/mcp-gateway-api";
import { KNOWN_SERVERS, knownServer } from "@/lib/mcp-catalogue";
import { Select } from "../agents/ui/select";
import { btn, ErrorNote, input, primary } from "../ui";

const said = (e: unknown) => (e instanceof Error ? e.message : String(e));

function Field({ label, hint, hintId, named, children }: { label: string; hint?: React.ReactNode; hintId?: string; /** The control has its own name (a `Select`). */ named?: boolean; children: React.ReactNode }) {
  const Box = named ? "div" : "label";
  return (
    <Box className="block min-w-0 space-y-1">
      <span className="block text-[12px] text-subtle">{label}</span>
      {children}
      {hint && <span id={hintId} className="block text-[12px] text-subtle">{hint}</span>}
    </Box>
  );
}

/** Where an upstream is registered: a workspace project (`prj_…`), or the whole deployment (`null`). */
export interface UpstreamHome {
  id: string | null;
  name: string;
}

const DEPLOYMENT: UpstreamHome = { id: null, name: "The whole deployment" };

/** What a new upstream's form starts with: a server roll knows (`lib/mcp-catalogue.ts`), or a name and an address. */
export type UpstreamStart = { known?: string; name?: string; url?: string };

/**
 * Registering an upstream (the operator's, or a project admin's in their project): its name, its
 * URL, where it's at home, and whose credential a call carries. A shared credential's value is
 * write-only: it's sent once, kept sealed, and never answered again, so the form forgets it as
 * soon as it's sent. `homes` are where the caller may register one, the first picked to start.
 * "Start from" fills the fields in from a server roll knows (`lib/mcp-catalogue.ts`); each stays
 * editable, nothing is sent before Add, and it's reviewed like any other. In a project, the server
 * may instead be one of its roll apps services, reached privately (no URL; shared alone).
 */
export function RegisterUpstream({ homes = [DEPLOYMENT], start, popup = false, onMade, onCancel }: { homes?: UpstreamHome[]; /** What it's filled in with: a server roll knows, or a name and an address. */ start?: UpstreamStart; /** In the canvas's popup, which has its own header and close. */ popup?: boolean; onMade: (u: Upstream) => Promise<void>; onCancel: () => void }) {
  const [home, setHome] = useState<string | null>(homes[0]?.id ?? null);
  const began = knownServer(start?.known ?? "");
  const [name, setName] = useState(began?.id ?? start?.name ?? "");
  const [url, setUrl] = useState(began?.url ?? start?.url ?? "");
  const [auth, setAuth] = useState<UpstreamAuth>(began?.auth ?? "shared");
  const [header, setHeader] = useState("Authorization");
  const [scheme, setScheme] = useState("Bearer");
  const [custom, setCustom] = useState(false);
  const [value, setValue] = useState("");
  const [issuer, setIssuer] = useState("");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [scopes, setScopes] = useState("");
  const [own, setOwn] = useState(began?.client === "operator");
  // Where it is: a URL, or one of the project's roll apps services (reached privately).
  const [source, setSource] = useState<"url" | "service">("url");
  const [service, setService] = useState("");
  const [path, setPath] = useState("/mcp");
  const [services, setServices] = useState<ProjectService[] | null>(null);
  const [servicesError, setServicesError] = useState<string | null>(null);
  const onService = source === "service" && !!home;
  useEffect(() => {
    if (!onService || !home) return;
    let live = true;
    setServices(null);
    setServicesError(null);
    // The project's web services, as the gateway lists them for its admin.
    gatewayApi.services(home).then(
      (web) => {
        if (!live) return;
        setServices(web);
        setService((now) => (web.some((s) => s.id === now) ? now : (web[0]?.id ?? "")));
      },
      (e: unknown) => {
        if (!live) return;
        setServices([]);
        setServicesError(said(e));
      },
    );
    return () => {
      live = false;
    };
  }, [onService, home]);
  const [from, setFrom] = useState(began?.id ?? "");
  const known = knownServer(from);
  const startFrom = (id: string) => {
    setFrom(id);
    const k = knownServer(id);
    if (!k) return;
    setName(k.id);
    setUrl(k.url);
    setAuth(k.auth);
    setOwn(k.client === "operator");
  };
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const nameOk = /^[a-z0-9-]{1,32}$/.test(name.trim());
  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const where = onService ? { service, path } : {};
      const made = await gatewayApi.register({ ...newUpstream({ name, url, auth: onService ? "shared" : auth, header, scheme, value, issuer, clientId, clientSecret, scopes, ...where }), ...(home ? { project: home } : {}) });
      setValue("");
      setClientSecret("");
      await onMade(made);
    } catch (e) {
      setError(said(e));
    } finally {
      setBusy(false);
    }
  };
  const mono = `${popup ? popupInput : input} w-full font-mono text-[12.5px]`;
  const pick = "h-9";
  const ready = nameOk && (onService ? !!service : !!url.trim());
  return (
    <form
      className={popup ? "flex min-h-0 flex-1 flex-col" : "rise border-b border-line bg-panel-2 px-5 py-4"}
      onKeyDown={(e) => !popup && e.key === "Escape" && !busy && onCancel()}
      onSubmit={(e) => {
        e.preventDefault();
        if (ready && !busy) void submit();
      }}
    >
      <div className={popup ? "min-h-0 flex-1 space-y-4 overflow-y-auto px-4 pt-2 pb-4 [scrollbar-width:none]" : "max-w-xl space-y-4"}>
        {!popup && (homes.length > 1 || home) && (
          <Field named label="Project" hint="Its members reach it as their roles there allow, and its admins review it.">
            {homes.length > 1 ? (
              <Select label="Project" value={home ?? OWN} onChange={(id) => setHome(id === OWN ? null : id)} options={homes.map((h) => ({ value: h.id ?? OWN, label: h.name }))} className={pick} />
            ) : (
              <span className="block text-[13px] text-fg">{homes[0]!.name}</span>
            )}
          </Field>
        )}
        {home && (
          <Choice
            label="Where it is"
            name="upstream-source"
            value={source}
            onChange={setSource}
            options={[
              ["url", "A URL", null],
              ["service", "A service in this project", "Reached privately: it needs no public address."],
            ]}
          />
        )}
        {!onService && (
          <Field
            named
            label="Start from"
            hint={
              known && (
                <>
                  {known.about}{" "}
                  <a href={known.docs} target="_blank" rel="noreferrer" className="text-accent hover:underline">
                    {known.name}&apos;s MCP docs
                  </a>
                </>
              )
            }
          >
            <Select label="Start from" value={from || OWN} onChange={(id) => startFrom(id === OWN ? "" : id)} options={[{ value: OWN, label: "My own server" }, ...KNOWN_SERVERS.map((k) => ({ value: k.id, label: k.name }))]} className={pick} />
          </Field>
        )}
        {onService ? (
          <div className="flex gap-3">
            <div className="min-w-0 flex-1">
              <Field
                named
                label="Service"
                hint={
                  servicesError ? (
                    <span className="text-danger">The project&apos;s services didn&apos;t load: {servicesError}</span>
                  ) : (
                    services?.length === 0 && "This project has no web service yet: deploy the server on roll apps first."
                  )
                }
              >
                <Select label="Service" value={service || null} onChange={setService} disabled={!services?.length} placeholder={services ? "None" : "Loading…"} options={(services ?? []).map((s) => ({ value: s.id, label: s.name }))} className={pick} />
              </Field>
            </div>
            <div className="w-32 shrink-0">
              <Field label="Path">
                <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="/mcp" className={mono} spellCheck={false} autoComplete="off" />
              </Field>
            </div>
          </div>
        ) : (
          <Field label="URL">
            <input value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://mcp.example.com/mcp" className={mono} spellCheck={false} autoComplete="off" inputMode="url" autoFocus={popup} />
          </Field>
        )}
        <Field label="Name" hint={name.trim() && !nameOk ? <span className="text-danger">Lowercase letters, digits and -, up to 32.</span> : <>Agents see its tools as <span className="font-mono">{name.trim() || "github"}__search</span></>}>
          <input value={name} onChange={(e) => setName(e.target.value)} placeholder="github" className={mono} spellCheck={false} autoComplete="off" autoFocus={!popup} />
        </Field>
        {!onService && (
          <Choice
            label="Signs in with"
            name="upstream-auth"
            value={auth}
            onChange={setAuth}
            options={[
              ["shared", "One shared credential", home ? "The same for every member who reaches it." : "The same for every caller. Its tools are for the operator's tokens."],
              ["oauth", "Each person's own sign-in", "Everyone connects their own account there. roll holds no credential."],
            ]}
          />
        )}
        {auth === "shared" || onService ? (
          <>
            <Field label="Value" hint={!custom && <>Kept sealed, never shown again. Empty if it takes none.</>}>
              <input type="password" value={value} onChange={(e) => setValue(e.target.value)} placeholder="API key or token" className={mono} spellCheck={false} autoComplete="new-password" />
            </Field>
            <Fold open={custom} onToggle={() => setCustom((o) => !o)}>
              Sent as <span className="font-mono">{`${header || "Authorization"}: ${scheme ? `${scheme} ` : ""}…`}</span>
            </Fold>
            {custom && (
              <div className="grid grid-cols-2 gap-3">
                <Field label="Header">
                  <input value={header} onChange={(e) => setHeader(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                </Field>
                <Field label="Scheme" hint="Empty sends the value alone.">
                  <input value={scheme} onChange={(e) => setScheme(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                </Field>
              </div>
            )}
          </>
        ) : (
          <>
            <Fold open={own} onToggle={() => setOwn((o) => !o)}>
              Use an app I registered there
            </Fold>
            {own && (
              <>
                <p className="text-[12px] leading-relaxed text-pretty text-muted">
                  {known?.client === "operator" ? `${known.name} doesn't let roll register itself: register an app for roll at ${known.name}, then enter its client ID and secret.` : "Only when its sign-in needs a client registered by hand. Otherwise roll registers itself."}
                </p>
                <div className="grid grid-cols-2 gap-3">
                  <Field label="Client ID">
                    <input value={clientId} onChange={(e) => setClientId(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                  </Field>
                  <Field label="Client secret" hint="Kept sealed, never shown again.">
                    <input type="password" value={clientSecret} onChange={(e) => setClientSecret(e.target.value)} className={mono} spellCheck={false} autoComplete="new-password" />
                  </Field>
                  <Field label="Issuer" hint="Holds it to this sign-in server.">
                    <input value={issuer} onChange={(e) => setIssuer(e.target.value)} placeholder="https://auth.example.com" className={mono} spellCheck={false} autoComplete="off" />
                  </Field>
                  <Field label="Scopes" hint="Separated by single spaces.">
                    <input value={scopes} onChange={(e) => setScopes(e.target.value)} className={mono} spellCheck={false} autoComplete="off" />
                  </Field>
                </div>
              </>
            )}
          </>
        )}
        <ErrorNote error={error} />
      </div>
      <div className={popup ? "flex shrink-0 items-center gap-3 border-t border-line py-2.5 pr-3 pl-4" : "mt-4 flex items-center gap-2"}>
        {popup && <span className="mr-auto min-w-0 text-[12px] leading-snug text-muted">Next, you pick the tools agents get.</span>}
        <button type="submit" disabled={busy || !ready} className={popup ? "flex h-8 shrink-0 items-center rounded-lg bg-fg px-3 text-[12.5px] font-medium text-bg transition-opacity duration-150 hover:opacity-90 disabled:opacity-50" : primary}>
          {busy ? <span className="shimmer">Adding…</span> : "Add server"}
        </button>
        {!popup && (
          <>
            <button type="button" onClick={onCancel} className={btn}>
              Cancel
            </button>
            <span className="text-[12px] text-subtle">Next, you pick the tools agents get.</span>
          </>
        )}
      </div>
    </form>
  );
}

/** A select's row that stands for no value (an empty one shows as its placeholder). */
const OWN = "-";

/** The canvas's popups' field, as a repository's and a new resource's are. */
const popupInput = "h-9 rounded-lg border border-line-2 bg-canvas px-2.5 outline-none placeholder:text-subtle focus:border-accent/60";

/** One of two, side by side, and a line about the one that's picked. */
function Choice<T extends string>({ label, name, value, onChange, options }: { label: string; name: string; value: T; onChange: (v: T) => void; options: [value: T, label: string, what: string | null][] }) {
  const what = options.find(([id]) => id === value)?.[2];
  return (
    <fieldset className="min-w-0">
      <legend className="mb-1 text-[12px] text-subtle">{label}</legend>
      <div className="flex rounded-lg border border-line-2 bg-canvas p-0.5">
        {options.map(([id, text]) => (
          <label
            key={id}
            className={`relative flex min-h-7 flex-1 cursor-pointer items-center justify-center rounded-md px-2 py-1 text-center text-[12px] leading-tight transition-colors duration-150 has-focus-visible:outline-2 has-focus-visible:outline-accent ${value === id ? "bg-raised text-fg inset-shadow-highlight" : "text-muted hover:text-fg"}`}
          >
            <input type="radio" name={name} checked={value === id} onChange={() => onChange(id)} className="absolute inset-0 cursor-pointer opacity-0" />
            {text}
          </label>
        ))}
      </div>
      {what && <p className="mt-1 text-[12px] text-subtle">{what}</p>}
    </fieldset>
  );
}

/** What most never need, one click away. */
function Fold({ open, onToggle, children }: { open: boolean; onToggle: () => void; children: React.ReactNode }) {
  return (
    <button type="button" onClick={onToggle} aria-expanded={open} className="-mt-1 flex items-center gap-1 text-[12px] text-muted transition-colors duration-150 hover:text-fg">
      <ChevronRight className={`size-3.5 transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
      <span>{children}</span>
    </button>
  );
}
