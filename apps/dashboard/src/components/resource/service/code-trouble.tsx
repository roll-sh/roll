import { useEffect } from "react";
import { Button } from "../states";
import { buildError, printedError, type Held, type Spot } from "./code-model";
import type { Deploy } from "./data";
import type { Desk } from "./desk";
import { useLines } from "./log-data";
import { ago, sentence } from "./words";

const none = {};
/** As long as an error is worth saying beside the code. Later it's in Logs. */
const RECENT = 3_600_000;
const START = 60_000;

/** What's wrong with these files as they were deployed: they didn't build, or what's live prints errors. */
export function Trouble(props: { desk: Desk; held: Held; mine: Deploy; jump: (to: Spot) => void; found: (at: Spot | undefined) => void }) {
  return props.mine.status === "failed" ? <Unbuilt {...props} /> : props.mine.status === "active" ? <Printing {...props} /> : null;
}
type Props = Parameters<typeof Trouble>[0];

function Unbuilt({ desk, held, mine, ...rest }: Props) {
  const { app } = desk;
  const { lines } = useLines({ id: app.id, env: app.name, kind: "build", deploy: mine.id, narrow: none });
  const said = lines && buildError(lines, held.base);
  return (
    <Say title="It didn't go live." why={said?.why ?? mine.error ?? undefined} at={said?.at} {...rest} log={() => desk.visit("logs", { show: "build", item: mine.id })} logs="Its build log">
      {app.env.value?.active && "The version before still answers."}
    </Say>
  );
}

function Printing({ desk, held, mine, ...rest }: Props) {
  const { app } = desk;
  const { lines } = useLines({ id: app.id, env: app.name, kind: "output", deploy: mine.id, narrow: none });
  const said = lines && printedError(lines, held.base);
  if (!said?.t || (Date.now() - said.t > RECENT && said.t > (mine.finished_at ?? 0) + START)) return null;
  return (
    <Say title={`It printed an error ${ago(said.t)}.`} why={said.why} at={said.at} {...rest} log={() => desk.visit("logs", { show: null, item: mine.id })} logs="All logs" />
  );
}

function Say({ title, why, at, jump, found, log, logs, children }: { found: (at: Spot | undefined) => void; title: string; why?: string; at?: Spot; jump: (to: Spot) => void; log: () => void; logs: string; children?: React.ReactNode }) {
  const [path, line] = [at?.path, at?.line];
  useEffect(() => {
    if (path && line) found({ path, line });
    return () => found(undefined);
  }, [path, line, found]);
  return (
    <div className="fn-failed" role="alert">
      <p>
        <strong>{title}</strong> {why && sentence(why).replace(/([^.!?])$/, "$1.")} {children}
      </p>
      {at && (
        <Button onClick={() => jump(at)}>
          Go to {at.path}, line {at.line}
        </Button>
      )}
      <Button onClick={log}>{logs}</Button>
    </div>
  );
}
