import { useCallback, useEffect, useState } from "react";
import { ArrowUpRight, X } from "lucide-react";
import type { Domain } from "@/lib/apps-api";
import { saving, setKnown, useKnown } from "@/lib/known";
import { toDo as asking } from "@/lib/reauth";
import { confirmAction } from "../../confirm-dialog";
import { AddButton, Setting } from "../../resource/settings";
import { Records } from "../../resource/service/dns-records";
import { recordsOf, toDo, waitsFor, zoneOf } from "../../resource/service/domain-records";
import { Field, InPlace, Unread } from "../../resource/service/settings-parts";
import { sentence } from "../../resource/service/words";
import { CopyText, orNone, type Of } from "./parts";

/** One that's called so, with `*.` before it or without. */
const NAME = /^(?=.{1,253}$)(\*\.)?([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/;
/** Pasted out of an address bar, it's still the same name. */
export const hostIn = (text: string) => text.trim().toLowerCase().replace(/^https?:\/\//, "").replace(/[/?#].*$/, "").replace(/\.$/, "");
const LOOK = 15_000;

type OwnDomainProps = {
  kept: Of["kept"];
  /** Where it's read. */
  path: string;
  api: { read: () => Promise<Domain>; set: (host: string) => Promise<Domain>; verify: () => Promise<Domain>; remove: () => Promise<unknown> };
  /** May add one and look for its DNS. */
  may: boolean;
  /** May take it away. */
  takes: boolean;
  name: string;
  /** What it's good for, before there's one. */
  hint: string;
  example: string;
  /** All names under it, so it starts with `*.`. */
  wild?: boolean;
  /** Said once it works. */
  works: string;
  /** What stops when a working one is removed. */
  loses: string;
};
/** A domain of theirs for something of the project's: the records it needs, and whether they're there. */
export function OwnDomain({ kept, path, api, may, takes, name, hint, example, wild, works, loses }: OwnDomainProps) {
  const heard = useKnown<Domain | null>(path, { read: () => api.read().catch(orNone) });
  const [typing, type] = useState<boolean>();
  const [looking, look] = useState<"now" | "failed">();
  const d = heard.value;
  const waits = !!d && (d.status !== "active" || d.tls === "pending");
  const verify = useCallback(async () => {
    look("now");
    try {
      const now = await api.verify();
      setKnown<Domain | null>(path, (was) => was && now);
      look(undefined);
    } catch {
      look("failed");
    }
    // Its functions only name the project, which `path` does too.
  }, [path]);
  const looks = waits && may;
  useEffect(() => {
    if (!looks) return;
    void verify();
    const timer = setInterval(() => document.visibilityState === "visible" && void verify(), LOOK);
    return () => clearInterval(timer);
  }, [looks, verify]);
  if (d === undefined) return heard.error ? <Unread name={name} again={() => void heard.again()} /> : <Setting name={name} />;
  if (!d)
    return (
      may && (
        <Setting name={name} hint={hint}>
          {typing ? (
            <InPlace
              close={() => type(false)}
              save={async (said) => {
                const host = hostIn(said("host"));
                if (!NAME.test(host) || host.startsWith("*.") !== !!wild) return `A name as ${example}`;
                const now = await saving(path, () => asking(`Add ${host}`, () => api.set(host)));
                setKnown<Domain | null>(path, () => now);
              }}
            >
              <Field name="host" says={example} aria-label={name} wide autoFocus required inputMode="url" autoCapitalize="off" />
            </InPlace>
          ) : (
            <AddButton autoFocus={typing === false} onClick={() => type(true)}>
              Add a domain
            </AddButton>
          )}
        </Setting>
      )
    );
  const { records, rest } = recordsOf(d);
  const active = d.status === "active";
  const unseen = active && records.some((r) => r.state !== "found");
  const remove = async () => {
    if (!(await confirmAction(`Remove ${d.hostname}? ${active ? loses : "roll stops looking for it, and added again it has other records."}`, { action: "Remove", danger: true }))) return;
    type(false);
    void kept.save(
      async () => {
        await saving(path, () => asking(`Remove ${d.hostname}`, api.remove));
        setKnown<Domain | null>(path, () => null);
      },
      { say: `${d.hostname} is removed` },
    );
  };
  return (
    <Setting
      name={name}
      hint={!active || unseen ? `${waitsFor(records)}.` : d.tls === "pending" ? "Found. Its certificate takes a minute or two." : d.tls === "failed" ? sentence(d.tls_error ?? "It couldn't get a certificate.") : works}
      control={
        <>
          <CopyText text={d.hostname} />
          {active && !wild && (
            <a className="ls-button ps-open" href={`${d.tls === "issued" ? "https" : "http"}://${d.hostname}`} target="_blank" rel="noreferrer">
              Open
              <ArrowUpRight />
            </a>
          )}
          {takes && (
            <button type="button" className="ls-remove" aria-label={`Remove ${d.hostname}`} title={`Remove ${d.hostname}`} onClick={() => void remove()}>
              <X />
            </button>
          )}
        </>
      }
    >
      {(!active || unseen) && (
        <div className="ps-dns">
          <p>
            Where {zoneOf(d.hostname)}'s DNS is, {toDo(records)}.
          </p>
          <Records of={records} />
          {rest && <p data-wrong>{sentence(rest)}</p>}
          {may && (
            <div>
              <span>{looking === "now" ? "Looking…" : looking === "failed" ? "Couldn't look just now. It tries again." : "roll looks every 15 seconds while this is open."}</span>
              <button type="button" className="ls-button" aria-busy={looking === "now"} onClick={() => looking === "now" || void verify()}>
                Look now
              </button>
            </div>
          )}
        </div>
      )}
    </Setting>
  );
}
