import { useMemo, useState, type ReactNode } from "react";
import { Moon, Send } from "lucide-react";
import { setKnown } from "@/lib/known";
import { UNCHECKED } from "@/lib/look";
import type { VHost } from "@/lib/queues-api";
import { ApiError, call } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { KindPage, PageProps } from "../page";
import { noRole } from "../people";
import { Button, Gone, Heard, Lost, Say } from "../states";
import { Opened, useKeepsOpened } from "../stream/opened";
import { Connect } from "./connect";
import { Connections } from "./connections";
import { at, hostAhead, OpenHost, useHost, useQueues } from "./data";
import { Overview } from "./overview";
import { Queues } from "./queues";
import { Routing } from "./routing";
import { Settings } from "./settings";
import { lookOf } from "./look";
import { whyOf } from "./words";
import "../stream/flow.css";
import "./queue.css";

function Page({ card, project }: PageProps) {
  const { asked, go } = usePageAddress();
  const heard = useHost(card.ref);
  const keeps = useKeepsOpened(at(card.ref));
  const [woken, wake] = useState(false);
  const host = heard.value;
  const awake = !!host && (!host.sleeping || woken);
  const queues = useQueues(host ?? { ref: card.ref, name: card.name }, awake);
  const look = useMemo(() => (awake && queues.value ? lookOf(queues.value) : undefined), [awake, queues.value]);
  const open = useMemo(() => (host ? { id: card.ref, host, heard, queues, awake, wake: () => wake(true) } : null), [card.ref, host, heard, queues, awake]);
  const [wrong, say] = useState("");
  const sleep = async () => {
    say("");
    try {
      await call("POST", `${at(card.ref)}/suspend`);
      wake(false);
      setKnown<VHost>(at(card.ref), (h) => ({ ...h, sleeping: true, state: "sleeping", connections: 0, rates: { publish: 0, deliver: 0 } }));
    } catch (e) {
      say(e instanceof ApiError && e.status === 409 ? "It didn't go to sleep: apps are connected, or messages wait for their time. It sleeps by itself once nobody uses it." : `It didn't go to sleep. ${whyOf(e)}`);
    }
  };
  const first = (asked.place === "queues" && asked.item) || queues.value?.list.find((q) => !q.is_dlq)?.name;
  // For now only whoever runs this roll gets an answer.
  if (heard.error instanceof ApiError && (heard.error.status === 401 || heard.error.status === 403))
    return <ResourcePage state="Not open to you" tone="quiet" places={{ overview: <Say title="You can't open this queue host">For now only the people who run this roll can open queues.{noRole(project)}</Say> }} />;
  // What's on the card has a login in it: only where the host answers is the same all the time.
  const where = host ? new URL(host.amqp_url).host : (/^\w+:\/\/(?:[^@/]*@)?([^/]+)/.exec(card.sub ?? "")?.[1] ?? undefined);
  if (heard.error instanceof ApiError && heard.error.status === 404) return <ResourcePage where={where} state="Deleted" tone="quiet" places={{}}><Gone /></ResourcePage>;
  const shown = (place: ReactNode) => <Heard of={heard} what="this host">{() => place}</Heard>;
  /** What's in a host that sleeps is only asked for when somebody wants it: that wakes it. */
  const inside = (place: ReactNode) =>
    shown(
      awake ? (
        place
      ) : (
        <Say title={`${card.name} sleeps`} action={<Button onClick={() => wake(true)}>Wake it</Button>}>
          Nobody is connected. What&apos;s in it can be shown once it&apos;s awake.
        </Say>
      ),
    );
  return (
    <OpenHost value={open}>
      <ResourcePage
        where={where}
        state={look?.says ?? (host ? (!awake ? "Asleep" : queues.error ? UNCHECKED : "Running") : heard.error ? "Can't be read" : undefined)}
        tone={look?.tone ?? (host ? "quiet" : heard.error ? "bad" : undefined)}
        onState={look?.at && (() => go(look.at!))}
        main={host && <Connect />}
        notice={wrong && <Lost clear={() => say("")}>{wrong}</Lost>}
        actions={[
          ...(first ? [{ id: "send", name: "Send a message", icon: Send, letter: "m", also: "publish produce", needs: "change", run: () => go({ place: "queues", item: first, send: "1" }) } as const] : []),
          ...(host && !host.sleeping ? [{ id: "sleep", name: "Put to sleep", icon: Moon, also: "suspend stop pause", needs: "change", run: () => void sleep() } as const] : []),
        ]}
        places={{
          overview: shown(<Overview />),
          queues: inside(<Queues />),
          routing: inside(<Routing />),
          connections: shown(<Connections />),
          ...((keeps ?? asked.place === "opened") && { opened: <Opened path={at(card.ref)} of={(item) => item.replace(/@\d+$/, "")} /> }),
          settings: shown(<Settings />),
        }}
      />
    </OpenHost>
  );
}

export default { Page, before: hostAhead } satisfies KindPage;
