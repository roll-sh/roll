import { useDeferredValue, useEffect, useState } from "react";
import { Plus } from "lucide-react";
import { useKnown } from "@/lib/known";
import type { Ca, PublicCert, SshCa, TransitKey } from "@/lib/secrets-api";
import { usePageAddress } from "../address";
import { Outline } from "../outline";
import { AskAdmins } from "../people";
import { Unread } from "../values";
import { CaForm, CaOpened } from "./cert-ca";
import { PublicForm, PublicOpened } from "./cert-public";
import { SshForm, SshOpened } from "./cert-ssh";
import { TransitForm, TransitOpened } from "./cert-transit";
import { caLine, keyLine, ordering, sorts, sshLine, webLine, type Kept, type Line, type Sort } from "./certs";
import { Empty } from "./empty";
import { marks } from "./certs-form";
import { pathOf, read } from "./data";
import { Firsts, Title } from "./line";
import { Row } from "./machines";
import { MarkOf } from "./marks";
import type { Room } from "./several";
import { Find } from "./syncs-place";
import { Raw } from "./raw";
import { places } from "./words";

/** Names, dates and what each is for, from roll's own records: every member may read them, and none is written in Activity. */
export function useKept(project: string) {
  const at = pathOf(project);
  const heard = useKnown<Kept>(`${at}#kept`, {
    every: 30_000,
    read: async () => {
      const [web, ca, ssh, key] = await Promise.all([read<PublicCert[]>(`${at}/public-certs`), read<Ca[]>(`${at}/cas`), read<SshCa[]>(`${at}/ssh-cas`), read<TransitKey[]>(`${at}/transit`)]);
      return { web, ca, ssh, key };
    },
  });
  // One that's being made is there within a minute or two.
  const soon = !!heard.value?.web.some(ordering);
  const { again } = heard;
  useEffect(() => {
    if (!soon) return;
    const id = setInterval(() => document.visibilityState === "visible" && void again(), 3000);
    return () => clearInterval(id);
  }, [soon, again]);
  return heard;
}

/** What roll keeps a private key for: certificates, authorities that sign them, SSH logins and encryption keys. */
export function Certs({ of, project, can }: Room) {
  const room = { of, project, can };
  const { asked, go } = usePageAddress();
  const heard = useKept(project.id);
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).toLowerCase();
  // Where one stood when it was first seen: one that's put right doesn't jump away from under the hand.
  const [stood] = useState(() => new Map<string, number>());
  const adding = can.manage && asked.item?.match(/^new(?:-(web|ca|ssh|key))?$/);
  if (!heard.value) return heard.error ? <div className="sk-log sk-let"><Unread what="keys and certificates" error={heard.error} again={heard.again} /></div> : <Outline />;
  const kept = heard.value;
  const again = heard.again;
  if (adding) {
    const back = () => go({ item: adding[1] ? "new" : null }, true);
    const done = (id: string) => (void again(), go({ item: id }, true));
    const form = { web: () => <PublicForm project={project.id} back={back} done={done} />, ca: () => <CaForm room={room} back={back} done={done} />, ssh: () => <SshForm room={room} back={back} done={done} />, key: () => <TransitForm project={project.id} back={back} done={done} /> }[adding[1] as Sort];
    return form ? <div className="sk-log sk-let sk-syncs">{form()}</div> : <Which pick={(s) => go({ item: `new-${s}` })} close={back} />;
  }
  const where = (slugs?: string[]) => (slugs ? places(slugs.map((s) => ({ name: of.envs.find((e) => e.slug === s)?.name ?? s })), of.envs.length) : "Everywhere");
  /** What only Health knows of one. */
  const about = (x: { id: string; name: string }) => [...of.bad, ...of.rest].filter((t) => t.cert && (t.cert.item === x.id || t.cert.item === x.name));
  const lines: Line[] = [...kept.web.map(webLine), ...kept.ca.map((c) => caLine(c, where(c.environments))), ...kept.ssh.map((c) => sshLine(c, where(c.environments))), ...kept.key.map((k) => keyLine(k, about(k).some((t) => t.issue === "rotation_failing")))];
  const rank = (l: Line) => {
    if (!stood.has(l.id)) stood.set(l.id, l.bad ? 0 : l.says ? 1 : 2);
    return stood.get(l.id)!;
  };
  const list = lines.filter((l) => typed.split(/\s+/).every((q) => `${l.name} ${l.small} ${l.where} ${sorts.find((s) => s.id === l.sort)!.also}`.toLowerCase().includes(q))).sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name, undefined, { numeric: true }));
  // A finding knows its name only.
  const opened = lines.find((l) => l.id === asked.item) ?? lines.find((l) => l.name === asked.item);
  const add = (
    <button className="sk-button sk-outline" onClick={() => go({ item: "new" })}>
      <Plus />
      New certificate or key
    </button>
  );
  /** About something of an authority, not the authority itself. */
  const inIt = (t: { issue: string }) => ["certificate_expiring", "renewal_ending", "renewal_ended"].includes(t.issue);
  const inside = (l: Line) => {
    const by = <T extends { id: string }>(all: T[]) => all.find((x) => x.id === l.id)!;
    if (l.sort === "web") return <PublicOpened room={room} x={by(kept.web)} again={again} />;
    const said = about(l).filter((t) => (l.sort === "key") === (t.issue === "rotation_failing") && t.issue !== "revoke_failing");
    const found = said.map((t) => (
      <div className="sk-stopped" key={t.issue + t.key}>
        <p>
          {inIt(t) && <b>{t.key} </b>}
          {inIt(t) ? t.cert!.says.replace(/^[EH]/, (c) => c.toLowerCase()) : t.cert!.says}.
        </p>
        {t.issue === "rotation_failing" ? <Raw text={t.first.detail} /> : t.issue === "ca_public_domain" ? <p>Make one for a domain of your own, and move to that.</p> : t.issue === "ca_key_unopened" ? <p>Renew it with a new key, and sign those again.</p> : null}
      </div>
    ));
    if (l.sort === "ca") return <>{found}<CaOpened room={room} x={by(kept.ca)} again={again} /></>;
    if (l.sort === "ssh") return <SshOpened room={room} x={by(kept.ssh)} again={again} />;
    return <>{found}<TransitOpened room={room} x={by(kept.key)} again={again} /></>;
  };
  return (
    <div className="sk-log sk-let sk-syncs">
      {lines.length > 0 && (
        <Firsts>
          {lines.length > 6 && <Find value={query} set={setQuery} label="Find a key or certificate" />}
          {can.manage && add}
        </Firsts>
      )}
      {!lines.length && (
        <Empty
          says="No keys or certificates yet"
          more={
            <>
              roll can get certificates and renew them, sign your own, and encrypt for your app. {!can.manage && <>Only an admin can add one. <AskAdmins /></>}
            </>
          }
        >
          {can.manage && add}
        </Empty>
      )}
      {sorts.map(({ id, title }) => {
        const these = list.filter((l) => l.sort === id);
        return (
          these.length > 0 && (
            <section key={id}>
              <h2>{title}</h2>
              {these.map((l) => (
                <Row key={l.id} open={opened?.id === l.id} toggle={() => go({ item: opened?.id === l.id ? null : l.id }, true)} mark={<MarkOf mark={marks[l.sort]} />} name={l.name} says={l.says} bad={l.bad} small={l.small} where={l.where} last={l.last}>
                  {inside(l)}
                </Row>
              ))}
            </section>
          )
        );
      })}
      {typed && lines.length > 0 && !list.length && <p className="sk-none">Nothing by that name</p>}
    </div>
  );
}

/** The four there are, each with what it's for: their names alone don't say it. */
function Which({ pick, close }: { pick: (s: Sort) => void; close: () => void }) {
  return (
    <div
      className="sk-log sk-let sk-to sk-four"
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <Title>New</Title>
      <section>
        <div>
          {sorts.map((s, i) => (
            <button key={s.id} autoFocus={!i} onClick={() => pick(s.id)}>
              <MarkOf mark={marks[s.id]} size={18} />
              <span>
                {s.name}
                <small>{s.does}</small>
              </span>
            </button>
          ))}
        </div>
      </section>
    </div>
  );
}
