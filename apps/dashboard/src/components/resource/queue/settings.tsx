import { useSession } from "@/lib/accounts-session";
import { formatCount } from "@/lib/format-count";
import { setKnown, useKnown } from "@/lib/known";
import type { Overview } from "@/lib/queues-api";
import { call, formatBytes } from "@/lib/roll-api";
import { workspace } from "@/lib/workspace-store";
import { useOpenCard } from "../open";
import { CopyButton } from "../copy";
import { DeleteForGood, SettingsPage, useKept } from "../settings";
import { Fact, Openers, useMaker, useMay } from "../stream/parts";
import { Protected } from "../stream/protect";
import { AppsThatCan, KeysThatCan } from "../who-can";
import { all as root, at, loginAt, operators, useLogins, useOpenHost, useUsed, type Host } from "./data";
import { Logins } from "./logins";
import { Move } from "./move";
import { Usual, useUsual } from "./usual";
import { Rules } from "./rules";
import { dated, hostOpens, lengthOf, loginsGo, type HostAccess } from "./words";

export function Settings() {
  const { card, close, remove } = useOpenCard();
  const { id, host } = useOpenHost();
  const may = useMay();
  const session = useSession();
  /** Moving one here takes every host of the other server, so it's not a project's to do. */
  const moves = may.manage && !(session.status === "signed_in" && !session.user.admin);
  const kept = useKept();
  const logins = useLogins(host).value;
  return (
    <SettingsPage
      kept={kept}
      sections={[
        {
          id: "who",
          title: "Who can use it",
          children: (
            <>
              <Mark kept={kept} />
              <Openers kind="queues" others="its queues, who reads them and how much goes through" />
              <AppsThatCan />
              <KeysThatCan />
            </>
          ),
        },
        { id: "logins", title: "Logins", children: <Logins kept={kept} /> },
        { id: "rules", title: "Rules", children: <Rules kept={kept} /> },
        ...(moves ? [{ id: "move", title: "Move from RabbitMQ", children: <Move /> }] : []),
        { id: "about", title: "About", children: <About /> },
        ...(may.remove
          ? [
              {
                id: "delete",
                title: "Delete",
                last: true,
                children: (
                  <DeleteForGood
                    name={card.name}
                    what="queue host"
                    says={`${host.queues === 1 ? "Its queue goes" : host.queues ? `Its ${formatCount(host.queues)} queues go` : "It goes"}, with every message, exchange and rule. ${loginsGo(host.ref !== undefined, logins)}Apps that use it stop working.`}
                    done={async () => {
                      await call("DELETE", at(id));
                      close();
                      // Its card stands for nothing now. The canvas takes it off its own way where this person may.
                      if (remove) remove();
                      else workspace.forget("queue", card.ref);
                    }}
                  />
                ),
              },
            ]
          : []),
      ]}
    />
  );
}

function Mark({ kept }: { kept: ReturnType<typeof useKept> }) {
  const { id, host } = useOpenHost();
  const { again } = useLogins(host);
  const maker = useMaker();
  return (
    <Protected
      kept={kept}
      at={at(id)}
      on={host.protected}
      things={["login", "logins"]}
      does="open its messages, send any and change its queues"
      opens={(a: HostAccess) => hostOpens(a, (name) => loginAt(host, name), maker)}
      show={(on) => setKnown<Host>(at(id), (h) => ({ ...h, protected: on }))}
      again={again}
    />
  );
}

const limits: Record<string, string> = { "max-connections": "Connections at most", "max-queues": "Queues at most", "max-publish-rate": "Messages in at most, a second", "max-publish-bytes-rate": "Data in at most, a second" };
const usd = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 6 });
function About() {
  const { id, host } = useOpenHost();
  const server = useKnown<Overview | null>(`${root}/overview`, { every: 60_000, read: () => operators<Overview>(`${root}/overview`) }).value;
  const used = useUsed(host).value;
  const mine = useUsual();
  const price = used?.pricing;
  const rows: [string, string, boolean?][] = [
    ["Address", host.amqp_url.replace(/\/\/[^@/]*@/, "//"), true],
    ["Name", host.name],
    ...(host.description && !mine ? [["What it's for", host.description] as [string, string]] : []),
    ...(mine ? [] : [["New queues are", host.default_queue_type] as [string, string]]),
    ...Object.entries(host.limits).filter(([, v]) => v > 0).map(([k, v]): [string, string] => [limits[k] ?? k, k.includes("bytes") ? formatBytes(v) : formatCount(v)]),
    ...(used?.daily[0] ? [["Used since", dated(used.daily[0].day * 1000)] as [string, string]] : []),
    ...(price
      ? ([
          ["A million messages, in or out", usd.format(price.usd_per_million_messages)],
          ["A GB stored for a month", usd.format(price.usd_per_gb_month)],
          ["A connection for an hour", usd.format(price.usd_per_connection_hour)],
        ] as [string, string][])
      : []),
    ...(server
      ? ([
          ["Works like RabbitMQ", server.version],
          ["Server", server.node],
          ["It has been up for", lengthOf(server.uptime_s)],
          ["Messages are stored in", server.storage.backend === "s3" ? "Object storage" : server.storage.backend],
        ] as [string, string][])
      : []),
  ];
  return (
    <>
      {mine && <Usual />}
      <dl className="fl-facts fl-about">
        {rows.map(([name, v, copies]) => (
          <Fact key={name} name={name}>
            {copies ? <CopyButton plain className="fl-copy" label={v} text={v} /> : v}
          </Fact>
        ))}
      </dl>
    </>
  );
}
