import { useState } from "react";
import { wordsOf } from "@/components/workspace/settings/news";
import { appsApi, type Silence } from "@/lib/apps-api";
import { Line, Lines, Pick } from "../settings";
import { FOR, isOn, QUIETS } from "./alerts-model";
import { Part } from "./alerts-parts";
import type { Alerts } from "./alerts-read";
import type { Desk } from "./desk";
import { useNow } from "./parts";
import { AddForm, DAYS, Field, sayHours, type Day } from "./settings-parts";
import { dayAt } from "./words";

const KINDS = [["", "All of it"], ...QUIETS.map((k) => [k, wordsOf(k)] as const)] as const;
const low = (s: string) => s.replace(/^(To|Yester)/, (d) => d.toLowerCase());
const whenOf = (s: Silence) => (s.every ? `Every week, ${s.every.windows.map(sayHours).join(" and ")}` : `Until ${low(dayAt(s.until))}`);

/** When nobody is told: during a move, or at night. What goes wrong is still written down. */
export function Quiet({ desk, alerts: { quiet } }: { desk: Desk; alerts: Alerts }) {
  const { app, rights } = desk;
  const [long, last] = useState<number>(120);
  const [kind, about] = useState<string>("");
  const [[from, to], days] = useState<readonly [Day, Day]>(["sat", "sun"]);
  const now = useNow(30_000);
  const all = (quiet.value ?? []).filter((s) => s.until > now);
  if (!all.length && !rights.deploy) return null;
  const timezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const end = async (s: Silence) => {
    if (await app.act("loud", "Couldn't end it", () => appsApi.endSilence(app.id, app.name, s.id).then(() => true))) void quiet.again();
  };
  return (
    <Part item="quiet" title="Quiet" says={!all.length && "While you change something, nobody has to be told that it's down."}>
      {all.length > 0 && (
        <Lines>
          {all.map((s) => (
            <Line key={s.id}>
              <i className="ap-dot" data-tone={isOn(s, now) ? "starting" : undefined} />
              <b data-wide title={s.reason}>{s.reason}</b>
              <span data-wide title={s.alerts.map(wordsOf).join(", ")}>
                {whenOf(s)}
                {s.alerts.length > 0 && `, ${s.alerts.length === 1 ? wordsOf(s.alerts[0]).replace(/^[A-Z](?=[a-z])/, (c) => c.toLowerCase()) : `${s.alerts.length} kinds`}`}
              </span>
              <span className="ls-gap" />
              {rights.deploy && (
                <button type="button" className="ls-button" disabled={!!app.acting} onClick={() => void end(s)}>
                  End it
                </button>
              )}
            </Line>
          ))}
        </Lines>
      )}
      {rights.deploy && (
        <AddForm
          label="Keep it quiet"
          verb="Keep it quiet"
          under={long ? "Nobody is told until then. What goes wrong is still listed here." : `In ${timezone}. What goes wrong is still listed here.`}
          save={async (said) => {
            const every = long ? undefined : { windows: [{ from: `${from} ${said("from")}`, to: `${to} ${said("to")}` }], timezone };
            if (every && every.windows[0].from === every.windows[0].to) return "It ends when it begins";
            await appsApi.addSilence(app.id, app.name, { reason: said("reason"), ...(kind && { alerts: [kind] }), ...(every ? { every } : { until: Date.now() + long * 60_000 }) });
            void quiet.again();
          }}
        >
          <Field name="reason" says="Why, such as moving the database" wide autoFocus required maxLength={200} />
          <Pick label="For how long" value={long} options={FOR} onChange={last} />
          <Pick label="What about" value={kind} options={KINDS} onChange={about} />
          {!long && (
            <>
              <Pick label="From" value={from} options={DAYS} onChange={(d) => days([d, to])} />
              <Field name="from" says="From, at" type="time" defaultValue="02:00" required />
              <span>to</span>
              <Pick label="To" value={to} options={DAYS} onChange={(d) => days([from, d])} />
              <Field name="to" says="To, at" type="time" defaultValue="04:00" required />
            </>
          )}
        </AddForm>
      )}
    </Part>
  );
}
