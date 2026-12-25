import { useMemo, type ReactNode } from "react";
import { Send } from "lucide-react";
import { UNCHECKED } from "@/lib/look";
import { ApiError } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { KindPage, PageProps } from "../page";
import { noRole } from "../people";
import { Gone, Heard, Say } from "../states";
import { Connect } from "./connect";
import { at, OpenStream, streamAhead, useGroups, useStream } from "./data";
import { Groups } from "./groups";
import { lookOf } from "./look";
import { Opened, useKeepsOpened } from "./opened";
import { Overview } from "./overview";
import { Settings } from "./settings";
import { Topics } from "./topics";
import "./flow.css";

function Page({ card, project }: PageProps) {
  const { asked, go } = usePageAddress();
  const heard = useStream(card.ref);
  const groups = useGroups(card.ref);
  const keeps = useKeepsOpened(at(card.ref));
  const stream = heard.value;
  const look = groups.value && lookOf(groups.value);
  const open = useMemo(() => (stream ? { id: card.ref, stream, heard, groups } : null), [card.ref, stream, heard, groups]);
  // For now only whoever runs this roll gets an answer.
  if (heard.error instanceof ApiError && (heard.error.status === 401 || heard.error.status === 403))
    return <ResourcePage state="Not open to you" tone="quiet" places={{ overview: <Say title="You can't open this stream">For now only the people who run this roll can open streams.{noRole(project)}</Say> }} />;
  if (heard.error instanceof ApiError && heard.error.status === 404) return <ResourcePage state="Deleted" tone="quiet" places={{}}><Gone /></ResourcePage>;
  const first = stream?.topic_list[0]?.name;
  const shown = (place: ReactNode) => <Heard of={heard} what="this stream">{() => place}</Heard>;
  return (
    <OpenStream value={open}>
      <ResourcePage
        where={stream?.bootstrap}
        state={look?.says ?? (!stream && heard.error ? "Can't be read" : stream && groups.error ? UNCHECKED : undefined)}
        tone={look?.tone ?? (!stream && heard.error ? "bad" : stream && groups.error ? "quiet" : undefined)}
        onState={look?.at && (() => go(look.at!))}
        main={stream && <Connect />}
        actions={first ? [{ id: "send", name: "Send a message", icon: Send, letter: "m", also: "produce publish", needs: "change", run: () => go({ place: "topics", item: (asked.place === "topics" && asked.item) || first, send: "1" }) }] : []}
        places={{
          overview: shown(<Overview />),
          topics: shown(<Topics />),
          groups: shown(<Groups />),
          ...((keeps ?? asked.place === "opened") && { opened: <Opened path={at(card.ref)} of={(item) => item.replace(/\/(\d+)(@(\d+))?$/, (_, p, __, o) => `, partition ${p}${o ? `, offset ${Number(o).toLocaleString("en-US")}` : ""}`)} /> }),
          settings: shown(<Settings />),
        }}
      />
    </OpenStream>
  );
}

export default { Page, before: streamAhead } satisfies KindPage;
