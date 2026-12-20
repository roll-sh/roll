import { useEffect, useState } from "react";
import { appsApi, type EgressIps } from "@/lib/apps-api";
import { CopyButton, useCopy } from "../ui";

/**
 * The addresses a service's outbound connections leave from (docs/apps/README.md, "Outbound
 * IPs"), to paste into a partner's or a database's allowlist: copyable, with whether they stay.
 * None named: the server's setting that would name them. A closed environment's go through its
 * egress proxy, from the same addresses.
 */
export function OutboundIps({ ips, stable, proxy = false }: { ips: string[]; stable: boolean; proxy?: boolean }) {
  const { copied, copy } = useCopy();
  if (!ips.length) {
    return (
      <p className="text-[12px] text-muted">
        Outbound IPs: not configured on this server (<span className="font-mono">ROLL_APPS_EGRESS_IPS</span>)
      </p>
    );
  }
  return (
    <p className="flex flex-wrap items-center gap-x-2 text-[12px] text-muted">
      <span>Outbound IPs</span>
      <span className="font-mono text-fg">{ips.join(", ")}</span>
      <CopyButton id="egress-ips" text={ips.join("\n")} copied={copied} onCopy={copy} label="Copy outbound IPs" />
      <span>
        {stable ? "stable" : "may change"}
        {proxy && " · through its egress proxy"}
      </span>
    </p>
  );
}

/** The deployment's list (`GET /v1/apps/egress-ips`), for a service's settings. */
export function OutboundIpsSetting() {
  const [got, setGot] = useState<EgressIps | null>(null);
  useEffect(() => {
    let live = true;
    appsApi.egressIps().then(
      (v) => live && setGot(v),
      () => {},
    );
    return () => {
      live = false;
    };
  }, []);
  if (!got) return null;
  return <OutboundIps ips={got.ips.map((i) => i.address)} stable={got.stable} />;
}
