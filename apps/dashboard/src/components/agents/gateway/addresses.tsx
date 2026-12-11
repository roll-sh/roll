/** The addresses other machines reach the gateway at, on networks they share with its computer (docs/code/gateway.md). */

import { Plus, X } from "lucide-react";
import { useMemo, useState } from "react";
import { GATEWAY_PORT, type GatewayUrl } from "@/lib/agents-api";
import { checkUrl, isIPv4, isIPv6, listenError, URL_LABELS, urlFor } from "@/lib/agents-gateway";
import { field, Note } from "../settings-ui";
import { cn, Select } from "../ui";
import { iconBtn, Labeled, Problem, smallBtn } from "./shared";

interface Address extends GatewayUrl {
  /** The IP the gateway listens on for it (the address itself when it's one). */
  listen?: string;
}

/**
 * The addresses machines reach the gateway at, labelled. An IP literal is listened on as it is; a
 * name (a tailnet name) needs the IP it stands for, which the gateway listens on.
 */
export function Addresses({ addresses, onChange, hostName, port = GATEWAY_PORT }: { addresses: Address[]; onChange: (a: Address[]) => void; hostName: string; port?: number }) {
  const [label, setLabel] = useState<string>(URL_LABELS[0]);
  const [address, setAddress] = useState("");
  const [ip, setIp] = useState("");
  const [problem, setProblem] = useState<string | null>(null);
  const literal = isIPv4(address.trim()) || isIPv6(address.trim());
  const add = () => {
    const a = address.trim();
    if (!a) return;
    const url = urlFor(a, port);
    const bad = checkUrl(url, "the address");
    if (bad) return setProblem(bad);
    const listen = literal ? a : ip.trim();
    if (!listen) return setProblem(`Add the IP address ${a} stands for on ${hostName}: the gateway listens on addresses, not names.`);
    const why = listenError(listen);
    if (why) return setProblem(why);
    if (addresses.some((x) => x.url === url)) return setProblem("That address is there already.");
    setProblem(null);
    onChange([...addresses, { label, url, listen }]);
    setAddress("");
    setIp("");
  };
  const LABELS = useMemo(() => URL_LABELS.map((l) => ({ value: l as string, label: l })), []);
  return (
    <Labeled label={`How other machines reach ${hostName}`} hint={`${hostName} itself uses its loopback address. Others need an address of ${hostName} on a network they share: Tailscale, your LAN, or the Docker bridge for sandboxes on it. It's listened on, port ${port}, nowhere else.`}>
      {addresses.length > 0 && (
        <ul className="divide-y divide-line overflow-hidden rounded-lg border border-line-2" aria-label="Addresses">
          {addresses.map((a) => (
            <li key={a.url} className="flex items-center gap-2 px-2.5 py-1.5 text-[12.5px]">
              <Note>{a.label}</Note>
              <span className="min-w-0 flex-1 truncate font-mono text-[12px]">{a.url}</span>
              {a.listen && a.url !== urlFor(a.listen, port) && <span className="font-mono text-[11px] text-subtle">listens on {a.listen}</span>}
              <button type="button" onClick={() => onChange(addresses.filter((x) => x.url !== a.url))} className={iconBtn} aria-label={`Remove ${a.url}`}>
                <X className="size-3.5" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <Select label="Network" className="w-40" value={label} onChange={setLabel} options={LABELS} />
        <input aria-label="Address" value={address} onChange={(e) => setAddress(e.target.value)} onKeyDown={(e) => e.key === "Enter" && (e.preventDefault(), add())} placeholder={`${hostName.toLowerCase().replace(/[^a-z0-9-]+/g, "-")}.tailnet.ts.net or an IP`} spellCheck={false} className={cn(field, "min-w-48 flex-1 font-mono text-[12px]")} />
        {!literal && address.trim() && (
          <input aria-label="Its IP address" value={ip} onChange={(e) => setIp(e.target.value)} placeholder="its IP on that network" spellCheck={false} className={cn(field, "w-40 font-mono text-[12px]")} />
        )}
        <button type="button" disabled={!address.trim()} onClick={add} className={smallBtn}>
          <Plus className="size-3.5" /> Add
        </button>
      </div>
      {problem && <Problem>{problem}</Problem>}
    </Labeled>
  );
}

export type { Address };
