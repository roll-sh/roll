import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { searchApi } from "@/lib/search-api";
import type { AlertRule } from "@/lib/search-alerts";
import { AskAdmins } from "../people";
import { Line, Lines, Pick, Setting } from "../settings";
import { arrived, inWords, OVER, valueOf, WATCHED } from "./alerts";
import { markOf, moment, pathOf, useSearch } from "./data";
import { AddForm, Input, Row, ShownOnce, useWait } from "./settings-parts";
import { useShownOnce } from "../here";

const MOST = 20;
const whereTo = (r: AlertRule) => r.targets.map((t) => (t.type === "webhook" ? t.url.replace(/^https?:\/\//, "") : `${t.type === "slack" ? "Slack" : "Discord"} ${t.channel}`)).join(", ");
const secret = () => [...crypto.getRandomValues(new Uint8Array(16))].map((b) => b.toString(16).padStart(2, "0")).join("");

/** Rules roll looks at every minute, also while it sleeps, and whom each of them tells. */
export function Alerts() {
  const { cluster: c, can } = useSearch();
  const { value, error, again } = useKnown<{ rules: AlertRule[] }>(`${pathOf(c.id)}/alerts`, { every: 60_000 });
  const [made, keep] = useShownOnce<string>("its signing secret");
  const [sent, tell] = useState<{ rule: string; says: string; bad?: boolean }>();
  const { busy, run, no } = useWait();
  const rules = value?.rules;
  const test = (r: AlertRule) =>
    run(r.id, async () => {
      tell(undefined);
      const { queued } = await searchApi.testAlert(c.id, r.id);
      // It's sent at once, by itself.
      for (let i = 0; i < 5; i++) {
        await new Promise((done) => setTimeout(done, 1000));
        const mine = (await searchApi.alertDeliveries(c.id, r.id)).deliveries.filter((d) => queued.includes(d.id));
        const [one] = [...mine].sort((a, b) => Number(!!b.last_error) - Number(!!a.last_error));
        tell({ rule: r.id, ...arrived(one) });
        if (mine.every((d) => d.status !== "pending" || d.last_error)) break;
      }
    });
  return (
    <Setting name="Tell somebody when" hint="Looked at every minute, also while it sleeps. A message goes out when it begins and when it's over.">
      {(!rules || !!rules.length) && (
        <Lines>
          {!rules && (
            <Line>
              <span>{error ? "Couldn't read which" : "Looking…"}</span>
              {!!error && (
                <button type="button" className="ls-button" data-quiet onClick={() => void again()}>
                  Try again
                </button>
              )}
            </Line>
          )}
          {rules?.flatMap((r) => [
            <Line
              key={r.id}
              label={`Stop telling when: ${inWords(r)}`}
              remove={
                can.manage
                  ? async () => {
                      if (await confirmAction(`Stop telling ${whereTo(r)} about this? ${inWords(r)}.`, { action: "Stop", danger: true })) await run("remove", async () => (await searchApi.deleteAlert(c.id, r.id), await again()));
                    }
                  : undefined
              }
            >
              <b className="se-alert" title={r.name || undefined}>{inWords(r)}</b>
              <span data-wide title={whereTo(r)}>
                {[whereTo(r), r.name].filter(Boolean).join(" · ")}
              </span>
              <span className="ls-gap" />
              {r.state === "firing" ? (
                <span className="se-bad">{`Since ${moment(r.since)}${r.value === null ? "" : `, ${valueOf(r.metric, r.value)}`}`}</span>
              ) : r.state === "maker_lost" ? (
                <span className="se-bad" title={r.reason ?? undefined}>
                  Stopped: who made it can&apos;t read this any more
                </span>
              ) : (
                <span>{r.value === null ? "" : `${valueOf(r.metric, r.value)} now`}</span>
              )}
              {can.change && (
                <button type="button" className="ls-button" data-quiet disabled={!!busy} onClick={() => void test(r)}>
                  {busy === r.id ? "Sending" : "Send a test"}
                </button>
              )}
            </Line>,
            sent?.rule === r.id && (
              <Line key={r.id + " sent"}>
                <span role="status" className="se-sent" data-bad={sent.bad || undefined}>
                  {sent.says}
                </span>
              </Line>
            ),
          ])}
        </Lines>
      )}
      {made && <ShownOnce title="It's looked at from now on" says="Each message is signed with this, so the other end can check it's from roll. Copy it now, roll can't show it again." all={[{ name: "Secret", value: made }]} done={() => keep(undefined)} />}
      {can.change && rules && rules.length < MOST && <Add added={async (s, r) => (keep(s || undefined, { name: `The alert ${r.name || inWords(r)}`, unseen: "its signing secret", end: () => searchApi.deleteAlert(c.id, r.id).then(again) }), void (await again()))} />}
      {!can.change && rules && !rules.length && (
        <p className="ls-under">
          <span>
            Nobody is told anything yet. <AskAdmins environment={markOf(c)} />
          </span>
        </p>
      )}
      {no}
    </Setting>
  );
}

function Add({ added }: { added: (secret: string, rule: AlertRule) => Promise<void> }) {
  const { cluster: c } = useSearch();
  const [id, watch] = useState("p99_ms");
  const [over, within] = useState<string>("5m");
  const w = WATCHED.find((w) => w.id === id)!;
  // Of a limit there's only a part where there is one.
  const all = WATCHED.filter((w) => w.of !== "spend_cap_pct" || c.spend_cap_usd);
  return (
    <AddForm
        label="Tell somebody"
        verb="Tell them"
        busy="Saving it"
        under={
          <>
            It gets a signed message at this address. For a Slack or Discord channel: <code>roll search alerts create</code>
          </>
        }
        send={async (said) => {
          const n = Number(said("n").replace(",", "."));
          if (!(n > 0)) return "Say how much, as a number above 0.";
          const url = said("url");
          if (!/^https:\/\/\S+$/.test(url)) return "Write the address with https:// in front.";
          const s = secret();
          let rule: AlertRule;
          try {
            rule = await searchApi.createAlert(c.id, { name: said("name") || undefined, metric: w.of, op: w.op, threshold: n, window: w.over ? over : undefined, targets: [{ type: "webhook", url, secret: s }] });
          } catch (e) {
            if (/private address/.test(String((e as Error)?.message))) return "That address is inside a private network. Alerts only go to public ones.";
            throw e;
          }
          await added(s, rule);
        }}
      >
        <Row name="When">
          <Pick label="When" value={id} options={all.map((w) => [w.id, w.name] as const)} onChange={watch} />
          <Input key={id} name="n" type="number" min={0} step="any" label={w.name} defaultValue={w.usual} />
          <span>{w.unit}</span>
          {w.over && <Pick label="In how long" value={over} options={OVER} onChange={within} />}
        </Row>
        <Row name="Tell">
          <Input name="url" label="Address" placeholder="https://hooks.example.com/roll" autoFocus />
        </Row>
        <Row name="Called">
          <Input name="name" label="What it's called" placeholder="If you want to" maxLength={100} data-words="" />
        </Row>
      </AddForm>
  );
}
