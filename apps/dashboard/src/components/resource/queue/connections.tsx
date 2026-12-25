import { useMemo, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { setKnown } from "@/lib/known";
import { call, formatBytes } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Button, Heard, Say } from "../states";
import { Fact, Find, NotYours, Quiet, Split, upper, useDo, useMay, useWide, type Row } from "../stream/parts";
import { Back } from "../stream/topics";
import { connectionAt, connectionsPath, useChannels, useConnections, useOpenHost, type Client } from "./data";
import { many, nameOfClient, since, whenExactly } from "./words";

export function Connections() {
  const { host } = useOpenHost();
  const heard = useConnections(host);
  return <Heard of={heard} what="who is connected">{(list) => <List list={list} />}</Heard>;
}

function List({ list }: { list: readonly Client[] }) {
  const { asked } = usePageAddress();
  const { host } = useOpenHost();
  const wide = useWide();
  const [term, find] = useState("");
  const word = term.trim().toLowerCase();
  const rows = useMemo(
    () =>
      list
        .map((c): Row => ({ id: String(c.id), name: nameOfClient(c), under: [c.connection_name && c.user ? `as ${c.user}` : "", c.client ?? c.protocol].filter(Boolean).join(", "), end: since(c.connected_at_ms) }))
        .filter((r, i) => `${r.name} ${r.under} ${list[i].peer ?? ""}`.toLowerCase().includes(word))
        .sort((a, b) => String(a.name).localeCompare(String(b.name), "en", { numeric: true })),
    [list, word],
  );
  const open = asked.item ?? (wide ? rows[0]?.id : undefined);
  const it = list.find((c) => String(c.id) === open);
  if (!list.length && !open) return <Say title="Nobody is connected">{host.sleeping ? "It sleeps until an app connects." : "An app that connects shows up here at once."}</Say>;
  const limit = host.limits["max-connections"];
  return (
    <Split
      what="Connections"
      rows={rows}
      at={open}
      head={
        <>
          <Find value={term} set={find} label={`Find in ${many(list.length, "connection")}`} />
          {limit > 0 && <Quiet>{formatCount(limit)} at most</Quiet>}
        </>
      }
      none={<Quiet>Nobody connected has that in it.</Quiet>}
    >
      {open && (it ? <One key={open} c={it} /> : <Quiet>This one isn&apos;t connected any more.</Quiet>)}
    </Split>
  );
}

function One({ c }: { c: Client }) {
  const { host } = useOpenHost();
  const { go } = usePageAddress();
  const may = useMay();
  const heard = useChannels(host);
  const { busy, wrong, run } = useDo();
  const channels = heard.value?.filter((h) => h.connection === c.id) ?? [];
  const sum = (get: (h: (typeof channels)[number]) => number) => channels.reduce((n, h) => n + get(h), 0);
  const name = nameOfClient(c);
  const known = c.peer !== undefined;
  const close = async () => {
    if (!(await confirmAction(`Disconnect ${name}? What it was working on goes back to its queue. Most apps connect again by themselves.`, { action: "Disconnect it", danger: true }))) return;
    void run("close", "It's still connected", async () => {
      await call("DELETE", connectionAt(host, c.id));
      go({ item: null }, true);
      setKnown<Client[]>(connectionsPath(host), (l) => l.filter((o) => o.id !== c.id));
    });
  };
  return (
    <>
      <Back>All connections</Back>
      <header className="fl-one-head">
        <h2>{name}</h2>
        {may.manage && (
          <Button disabled={!!busy} onClick={() => void close()}>
            {busy ? "Disconnecting…" : "Disconnect"}
          </Button>
        )}
      </header>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      <dl className="fl-figures">
        <Fact name="Connected">{upper(since(c.connected_at_ms))}</Fact>
        <Fact name="Readers">{heard.value ? formatCount(sum((h) => h.consumers)).replace(/^0$/, "None") : "…"}</Fact>
        <Fact name="Works on">{heard.value ? many(sum((h) => h.unacked), "message") : "…"}</Fact>
      </dl>
      <section>
        <dl className="fl-facts">
          {known && (
            <>
              <Fact name="Login">{c.user ?? "One of several hosts"}</Fact>
              <Fact name="From">
                <code>{c.peer}</code>
              </Fact>
              <Fact name="Library">{c.client ?? "It doesn't say"}</Fact>
            </>
          )}
          <Fact name="Speaks">{c.protocol}</Fact>
          <Fact name="Encrypted">{c.tls ? "Yes" : "No"}</Fact>
          <Fact name="Since">{whenExactly(c.connected_at_ms)}</Fact>
          <Fact name="Sent here">{formatBytes(c.recv_oct)}</Fact>
          <Fact name="Got from here">{formatBytes(c.send_oct)}</Fact>
        </dl>
        {!known && <NotYours>see which app this is</NotYours>}
      </section>
      {channels.length > 0 && (
        <section>
          <div className="fl-title">
            <h3>Channels</h3>
          </div>
          <div className="fl-table">
            <table>
              <thead>
                <tr>
                  {["", "Readers", "At a time", "Works on", "Checks that it arrived"].map((h) => (
                    <th key={h}>{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {channels.map((h) => (
                  <tr key={h.id}>
                    <td>{h.number}</td>
                    <td>{h.consumers || "None"}</td>
                    <td>{h.prefetch || "Any number"}</td>
                    <td>{h.unacked}</td>
                    <td>{h.confirm ? "Yes" : h.transactional ? "By transactions" : "No"}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      )}
    </>
  );
}
