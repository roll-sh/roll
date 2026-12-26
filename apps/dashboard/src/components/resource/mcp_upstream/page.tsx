import { useEffect, useMemo, useState } from "react";
import { LogIn, LogOut, RefreshCw } from "lucide-react";
import { confirmAction } from "@/components/confirm-dialog";
import { connectLanding, gatewayApi, landingNotice, rowKey } from "@/lib/mcp-gateway-api";
import { mcpLogo } from "@/lib/mcp-logo";
import { standingOf } from "@/lib/mcp-upstreams";
import { useViewer } from "@/lib/viewer";
import { useProjectPeople } from "@/components/workspace/team";
import { searchOf, usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { Action, KindPage, PageProps } from "../page";
import { Button, Gone, Heard, Lost } from "../states";
import { pickedOf, useActions, useSignIn } from "./actions";
import { Calls, OneCall } from "./calls";
import { Connect } from "./connect";
import { OpenServer, serverAhead, setServer, useCalls, useConnections, useDetail, useLeft, useRows, useServer, type Server } from "./data";
import { First } from "./first";
import { Overview } from "./overview";
import { People } from "./people";
import { Settings } from "./settings";
import { Tool } from "./tool";
import { Tools } from "./tools";
import { leaving, undecided, whyOf } from "./words";
import "./mcp.css";

function Page({ card, project, can }: PageProps) {
  const ref = card.ref;
  const { asked, go } = usePageAddress();
  const server = useServer(ref);
  const up = server.value;
  const detail = useDetail(ref);
  const rows = useRows(up, detail.value);
  const calls = useCalls(up, asked.place === "calls" && asked.show === "kept");
  const connections = useConnections(up, can.manage);
  const people = useProjectPeople(project);
  // Its groups and its organisation come after its own members, and an organisation always has somebody in it.
  const sure = !!people.people && !people.unseen.length && !!people.groups && (!project.org || people.people.some((p) => p.ways.some((w) => w.from === "org")));
  const members = { ...people, sure };
  const { review, ...actions } = useActions(ref, card.name, { server, detail, rows });
  const signIn = useSignIn(ref);
  const [out, setOut] = useState<string>();

  // Back from its sign-in page: said once, and not a part of the address.
  const [landed, setLanded] = useState(() => connectLanding(searchOf(asked)));
  useEffect(() => {
    if (asked.mcp_connect) go({ mcp_connect: null, mcp_upstream: null }, true);
  }, [asked.mcp_connect, go]);

  const names = useMemo(() => new Map([...(connections.value ?? []), ...(people.people ?? [])].map((p) => [p.user, p.handle])), [connections.value, people.people]);
  const named = [up?.created_by, up?.reviewed_by, up?.hook?.set_by, ...(calls.value?.list ?? []).map((c) => c.who)];
  const left = useLeft(project.id, sure && named.some((u) => u?.startsWith("usr_") && !names.has(u)));
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? (viewer.user?.id ?? people.people?.find((m) => m.handle === viewer.handle)?.user) : undefined;
  const handleOf = (user: string | undefined) => (user ? (names.get(user) ?? left.get(user) ?? (sure ? "Somebody who left" : people.error || people.unseen.length ? "Somebody" : "")) : "The operator");
  const byOf = (by: string) => (by === me ? "you" : (names.get(by) ?? left.get(by) ?? (by === "operator" ? "the operator" : by.startsWith("usr_") ? (sure ? "somebody who left" : "somebody") : "a token")));
  const mine = up?.connection;
  const inside = !!mine && mine.state !== "reconnect";
  const silent = !!detail.value && !detail.value.reachable && (up?.auth === "shared" || inside);
  const is = up && standingOf(up, silent);
  const changed = rows.filter(undecided);
  const ready = up ? !!up.reviewed_at : !server.error;

  const signOut = async () => {
    if (!(await confirmAction(leaving(card.name), { action: "Sign out", danger: false }))) return;
    try {
      await gatewayApi.disconnect(ref);
      setOut(undefined);
      setServer(ref, (u) => ({ ...u, connection: null }));
      void detail.again();
      void connections.again();
    } catch (e) {
      setOut(`You're still signed in. ${whyOf(e)}`);
    }
  };
  const offered: Action[] = [
    { id: "again", name: `Ask ${card.name} again`, icon: RefreshCw, letter: "r", also: "refresh reload tools changed", run: () => void detail.again() },
    ...(mine ? [{ id: "out", name: `Sign out of ${card.name}`, icon: LogOut, also: "disconnect", run: () => void signOut() }] : []),
    ...(mine === null || mine?.state === "reconnect" ? [{ id: "in", name: `Sign in at ${card.name}`, icon: LogIn, also: "connect", shown: false, run: signIn.run }] : []),
  ];

  const open = pickedOf(rows, asked.tool);
  const call = asked.place === "calls" && asked.item && calls.value ? (calls.value.list.find((c) => c.id === asked.item) ?? null) : undefined;
  // An address says it to anybody: whether it's so is the server's to say.
  const lost = landed && (landed.outcome !== "connected" || inside) ? (
    <Lost clear={() => setLanded(null)}>{landed.outcome === "connected" ? `You're signed in at ${card.name}.${ready ? "" : " Now say what agents may do there."}` : landingNotice(landed).text}</Lost>
  ) : out || signIn.wrong ? (
    <Lost clear={() => (out ? setOut(undefined) : signIn.clear())}>{out ?? `You weren't signed in. ${signIn.wrong}`}</Lost>
  ) : open === null && detail.value ? (
    <Lost clear={() => go({ tool: null }, true)}>{`${card.name} has no such tool here.`}</Lost>
  ) : call === null ? (
    <Lost clear={() => go({ item: null }, true)}>This call isn&apos;t in the list any more.</Lost>
  ) : undefined;

  const value: Server | null = up
    ? { up, detail, rows, calls, connections, members, manages: can.manage, nameOf: (user) => (user && user === me ? "You" : handleOf(user)), faceOf: handleOf, byOf, signIn, ...actions }
    : null;
  const page = (
    <ResourcePage
      logo={up ? mcpLogo(up.origin) : undefined}
      where={up?.origin.replace(/^https?:\/\//, "")}
      state={is?.says}
      tone={is?.tone}
      note={changed.length ? `${changed.length} ${changed.length > 1 ? "tools" : "tool"} changed` : undefined}
      onState={changed.length ? () => (changed.length > 1 ? go({ place: "tools" }) : actions.open(changed[0])) : undefined}
      actions={up ? offered : []}
      main={
        up &&
        (ready || can.manage) &&
        (up.auth === "oauth" && mine !== undefined && !inside ? (
          <Button data-main="" disabled={signIn.busy} onClick={signIn.run}>
            {signIn.busy ? "Opening…" : mine ? "Sign in again" : "Sign in"}
          </Button>
        ) : (
          up.reviewed_at && <Connect />
        ))
      }
      notice={lost}
      beside={call ? <OneCall key={call.id} call={call} /> : open ? <Tool key={rowKey(open)} row={open} /> : undefined}
      places={{
        overview: (
          <Heard of={server} what="this MCP server">
            {(u) => (!u ? <Gone /> : u.reviewed_at ? <Overview /> : <First review={review} />)}
          </Heard>
        ),
        ...(ready && {
          tools: <Heard of={server} what="its tools">{(u) => (u ? <Tools /> : <Gone />)}</Heard>,
          calls: <Heard of={server} what="its calls">{(u) => (u ? <Calls /> : <Gone />)}</Heard>,
          people: <Heard of={server} what="who uses it">{(u) => (u ? <People /> : <Gone />)}</Heard>,
        }),
        settings: <Heard of={server} what="its settings">{(u) => (u ? <Settings /> : <Gone />)}</Heard>,
      }}
    />
  );
  return <OpenServer value={value}>{page}</OpenServer>;
}

export default { Page, before: serverAhead } satisfies KindPage;
