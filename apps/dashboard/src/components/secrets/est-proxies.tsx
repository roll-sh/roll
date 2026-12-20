import { Check, Copy, Plus } from "lucide-react";
import { useState } from "react";
import type { Ca, EstProxy, NewEstProxyKey } from "@/lib/secrets-api";
import { copySecret } from "@/lib/clipboard";
import { useSecrets } from "./secrets-page";
import { ago, button, dangerButton, ErrorNote, errorText, field, ghost, primary } from "./ui";

/**
 * The TLS proxies a CA's EST trusts to pass on a device's certificate (docs/secrets.md, "Behind
 * your own TLS proxy"): listed, added (an HMAC proxy; its secret shown once) and removed. An
 * address proxy is the CLI's and the API's (`--from`): it only works where nothing is in front of
 * rolld.
 */
export function EstProxies({ ca, proxies, onChange }: { ca: Ca; proxies: EstProxy[]; onChange: () => void }) {
  const { api } = useSecrets();
  const [adding, setAdding] = useState(false);
  const [label, setLabel] = useState("");
  const [header, setHeader] = useState<"pem" | "xfcc">("pem");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [made, setMade] = useState<NewEstProxyKey | null>(null);
  const [confirm, setConfirm] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const add = async () => {
    setBusy(true);
    try {
      setMade(await api.addEstProxy(ca.id, { label: label.trim() || undefined, header }));
      setAdding(false);
      setLabel("");
      onChange();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  const remove = (p: EstProxy) =>
    api.removeEstProxy(ca.id, p.id).then(
      () => (setConfirm(null), onChange()),
      (e) => (setConfirm(null), setError(errorText(e))),
    );
  return (
    <div className="space-y-2">
      <ErrorNote error={error} onDismiss={() => setError(null)} />
      <p className="text-[11px] font-medium text-subtle">TLS proxies: yours, ending devices&apos; mutual TLS and passing their certificates on</p>
      {proxies.length > 0 && (
        <div className="divide-y divide-line rounded-lg border border-line">
          {proxies.map((p) => (
            <div key={p.id} className="flex flex-wrap items-center gap-x-3 gap-y-0.5 px-2.5 py-1.5 text-[11.5px]">
              <span className="font-mono text-fg">{p.id}</span>
              {p.label && <span className="text-muted">{p.label}</span>}
              <span className="font-mono text-[11px] text-subtle">{p.addresses ? `from ${p.addresses.join(", ")}` : "signed with its secret"}</span>
              {!!p.too_wide?.length && (
                <span className="text-danger" title="An address proxy is one host per address now: anything else in a range could pass a device's certificate header as the proxy">
                  {p.too_wide.join(", ")} match nothing: add it again with single hosts
                </span>
              )}
              <span className="font-mono text-[11px] text-subtle">{p.header === "xfcc" ? "X-Forwarded-Client-Cert" : "Roll-EST-Client-Cert"}</span>
              <span className="ml-auto text-subtle">added {ago(p.created_at)}</span>
              {confirm === p.id ? (
                <span className="flex gap-1">
                  <button className={dangerButton} onClick={() => void remove(p)}>
                    Remove
                  </button>
                  <button className={ghost} onClick={() => setConfirm(null)}>
                    Keep
                  </button>
                </span>
              ) : (
                <button className={`${ghost} h-6`} onClick={() => setConfirm(p.id)} title="Its next request is refused">
                  Remove
                </button>
              )}
            </div>
          ))}
        </div>
      )}
      {made ? (
        <div className="space-y-2 rounded-lg border border-line-2 p-2.5 text-[11.5px]">
          <p className="text-muted">Copy the secret now: it isn&apos;t shown again. The proxy signs each request with it in {made.proof_header}, and passes the device&apos;s certificate in {made.cert_header}.</p>
          {[
            ["Proxy", made.id],
            ["Secret", made.secret ?? ""],
          ].map(([what, value]) => (
            <div key={what} className="flex items-center gap-2">
              <span className="w-16 text-subtle">{what}</span>
              <span className="min-w-0 truncate font-mono text-fg">{value}</span>
              {what === "Secret" && (
                <button
                  className={ghost}
                  aria-label="Copy the secret"
                  title="Copy the secret"
                  onClick={() => {
                    void copySecret(value).catch(() => {});
                    setCopied(true);
                    setTimeout(() => setCopied(false), 1200);
                  }}
                >
                  {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
                </button>
              )}
            </div>
          ))}
          <button className={ghost} onClick={() => setMade(null)}>
            Done
          </button>
        </div>
      ) : adding ? (
        <form
          className="flex flex-wrap items-end gap-2 rounded-lg border border-line-2 p-2.5"
          onSubmit={(e) => {
            e.preventDefault();
            if (!busy) void add();
          }}
        >
          <label className="w-36">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Label</span>
            <input autoFocus value={label} onChange={(e) => setLabel(e.target.value)} placeholder="edge-nginx" className={`${field} text-[12px]`} />
          </label>
          <label className="w-52">
            <span className="mb-1 block text-[11px] font-medium text-subtle">Certificate header</span>
            <select value={header} onChange={(e) => setHeader(e.target.value === "xfcc" ? "xfcc" : "pem")} className={`${field} text-[12px]`}>
              <option value="pem">Roll-EST-Client-Cert (nginx)</option>
              <option value="xfcc">X-Forwarded-Client-Cert (Envoy)</option>
            </select>
          </label>
          <button type="submit" className={primary} disabled={busy}>
            Add
          </button>
          <button type="button" className={ghost} onClick={() => setAdding(false)}>
            Cancel
          </button>
        </form>
      ) : (
        <button className={button} onClick={() => setAdding(true)}>
          <Plus className="size-3.5" /> New proxy
        </button>
      )}
    </div>
  );
}
