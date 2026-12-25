import { useEffect, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { appsApi, type UptimeCheckState } from "@/lib/apps-api";
import { Pick, Setting } from "../settings";
import { Button } from "../states";
import { alsoOf, asksOf, beatOf, every, NAME, nameFor, standsOf } from "./alerts-model";
import { Part, Row } from "./alerts-parts";
import type { Lists } from "./alerts-save";
import type { CheckSeen } from "./data";
import { Command } from "./deploy";
import type { Desk } from "./desk";
import { At, useNow } from "./parts";
import { AddForm, Count, Either, Field, OneOf, Rules, Text, Unread, useWait } from "./settings-parts";
import { dayAt, envName, sentence } from "./words";

const often = (steps: readonly number[]) => steps.map((s) => [s, sentence(every(s))] as const);
const ASKED = often([30, 60, 300, 900, 3600]);
/** A browser takes a while to start, so it's asked less often. */
const OPENED = often([300, 900, 1800, 3600]);
const REPORTS = often([300, 900, 3600, 21_600, 86_400, 604_800]);
const wrongPath = (v: string) => (v.startsWith("/") ? undefined : "It starts with /");

/** What roll asks it again and again, to hear when it stops answering. */
export function Checks({ desk, lists }: { desk: Desk; lists: Lists }) {
  const { app, rights } = desk;
  const env = app.env.value!;
  const run = app.service.value!.run;
  const now = useNow(30_000);
  const [s, set] = useState(60);
  const all = env.checks ?? [];
  const states = env.check_states ?? [];
  const state = (name: string) => states.find((x) => x.name === name);
  if (env.ephemeral)
    return states.length ? (
      <Part item="checks" title="Checks" says="Production's checks that open a page ran here once.">
        <ul className="ap-ran">
          {states.map((x) => (
            <Row key={x.name} desk={desk} item={`check.${x.name}`} name={x.name} says={x.last_at ? dayAt(x.last_at) : "Didn't run for this version yet"} stands={standsOf(x, now)}>
              <Went desk={desk} s={x} browser />
            </Row>
          ))}
        </ul>
      </Part>
    ) : null;
  const tcp = !!env.tcp;
  if (!tcp && !env.url && !all.length) return null;
  const names = all.map((c) => c.name);
  return (
    <Part item="checks" title="Checks" says={!all.length && `roll can ask it all the time, and tell you when it stops ${tcp ? "taking connections" : "answering"}.`}>
      <ul className="ap-ran">
        {all.map((c) => (
          <Row key={c.name} desk={desk} item={`check.${c.name}`} name={c.name} says={`${asksOf(c)}, ${every(c.every_s ?? 60)}`} stands={standsOf(state(c.name), now)}>
            <Went desk={desk} s={state(c.name)} browser={c.browser} />
            <Check desk={desk} lists={lists} c={c} />
          </Row>
        ))}
      </ul>
      {rights.deploy && all.length < 5 && (
        <AddForm
          label="Add a check"
          verb="Check it"
          under={`Two bad answers in a row, and somebody is told.${run.min_instances ? "" : " Each check wakes it, so it never sleeps for long."}`}
          save={async (said) => {
            const path = tcp ? undefined : said("path") || "/";
            const no = path && wrongPath(path);
            if (no) return no;
            await lists.addCheck({ name: nameFor(path ?? "port", names), ...(path ? { path } : { tcp }), every_s: s });
          }}
        >
          {!tcp && <Field name="path" says="/health" wide autoFocus />}
          <Pick label="How often" value={s} options={ASKED} onChange={set} />
        </AddForm>
      )}
    </Part>
  );
}

/** What came of it the last time, with what the page looked like when that failed. */
function Went({ desk, s, browser }: { desk: Desk; s: UptimeCheckState | undefined; browser?: boolean }) {
  if (!s) return null;
  const why = s.error ?? s.over_budget;
  const m = s.metrics;
  return (
    <>
      {why && <p className="al-why">{sentence(why).replace(/([^.!?])$/, "$1.")}</p>}
      {m && (
        <p className="ap-line">
          <span>First byte after {m.ttfb_ms} ms</span>
          <span>Shown after {m.lcp_ms} ms</span>
          <span>{m.requests} requests, {m.kb.toLocaleString("en-US")} KB</span>
        </p>
      )}
      {browser && s.failure_at && <Failure key={s.failure_at} desk={desk} name={s.name} at={s.failure_at} />}
    </>
  );
}
function Failure({ desk: { app }, name, at }: { desk: Desk; name: string; at: number }) {
  const [src, set] = useState<string>();
  const { busy, no, run } = useWait();
  useEffect(() => () => void (src && URL.revokeObjectURL(src)), [src]);
  const get = async (which: "screenshot" | "trace") => URL.createObjectURL(await appsApi.checkFailure(app.id, app.name, name, which));
  const download = async () => {
    const href = await get("trace");
    Object.assign(document.createElement("a"), { href, download: `${name}-trace.zip` }).click();
    setTimeout(() => URL.revokeObjectURL(href), 10_000);
  };
  return (
    <figure className="al-shot">
      {src && <img src={src} alt={`The page when ${name} failed`} />}
      <figcaption>
        <span>
          Failed <At ms={at}>{dayAt(at).replace(/^(To|Yester)day/, (d) => d.toLowerCase())}</At>
        </span>
        {!src && (
          <Button aria-busy={busy} onClick={() => void run(async () => set(await get("screenshot")))}>
            {busy ? "One moment…" : "See the page then"}
          </Button>
        )}
        <Button onClick={() => void run(download)} title="Opens on trace.playwright.dev">
          Download its trace
        </Button>
      </figcaption>
      {no && <p className="ap-wrong" role="alert">{no.why}</p>}
    </figure>
  );
}

type OneProps = { desk: Desk; lists: Lists; c: CheckSeen };
/** All there's to say about one, each part changed where it stands. */
function Check({ desk, lists, c }: OneProps) {
  const { app, rights } = desk;
  const env = app.env.value!;
  const may = rights.deploy;
  const change = (to: Parameters<Lists["changeCheck"]>[1]) => lists.changeCheck(c.name, to);
  const hosts = env.domains.filter((d) => d.kind === "custom" && d.status === "active").map((d) => d.hostname);
  const also = alsoOf(c);
  const web = !c.tcp;
  return (
    <div>
      {web && <Text name="Path" may={may} value={c.path} none="/" wrong={wrongPath} save={(path) => change({ path: path ?? "/" })} />}
      <OneOf name="How often" may={may} value={c.every_s ?? 60} options={c.browser ? OPENED : ASKED} set={(every_s) => change({ every_s })} />
      {web && !c.browser && (
        <>
          <Text name="The answer has" may={may} words value={c.contains} none="Anything" save={(contains) => change({ contains })} />
          <Count name="Its status" may={may} value={c.status} unit="" none="Any 2xx or 3xx" least={100} most={599} set={(status) => change({ status })} />
          <Either name="Asked from" hint={c.from === "public" ? "As a visitor: the domain and its certificate have to work too." : undefined} may={may} value={c.from ?? "roll"} options={[["roll", "Inside roll"], ["public", "The internet"]]} set={(from) => change(from === "public" ? { from } : { from: null, host: null })} />
          {c.from === "public" && hosts.length > 0 && <OneOf name="At" may={may} value={c.host ?? ""} options={[["", "Its own address"], ...hosts.map((h) => [h, h] as const)]} set={(host) => change({ host: host || null })} />}
        </>
      )}
      {c.tcp && <Text name="It says" may={may} words value={c.contains} none="Anything" save={(contains) => change({ contains })} />}
      {!c.browser && <Count name="Slow after" may={may} value={c.slow_ms} unit="ms" none="Never" least={50} most={60_000} set={(slow_ms) => change({ slow_ms })} />}
      <Count name="No answer after" may={may} value={c.timeout_s} unit="seconds" none={c.browser ? "60" : "10"} most={c.browser ? 120 : 60} set={(timeout_s) => change({ timeout_s })} />
      <OneOf name="Somebody is told after" may={may} value={c.fail_after ?? 2} options={[[1, "One bad answer"], [2, "2 in a row"], [3, "3 in a row"], [4, "4 in a row"], [5, "5 in a row"]]} set={(fail_after) => change({ fail_after })} />
      {also.length > 0 && (
        <Setting name="It also">
          <ul className="al-also">
            {also.map((x) => (
              <li key={x}>{x}</li>
            ))}
          </ul>
        </Setting>
      )}
      {web && <Script desk={desk} c={c} change={change} />}
      {may && (
        <Setting
          control={
            <button type="button" className="ls-button" onClick={() => void lists.removeCheck(c.name)}>
              Stop checking it
            </button>
          }
        />
      )}
    </div>
  );
}

const EXAMPLE = 'await page.getByRole("link", { name: "Sign in" }).click();\nawait page.getByLabel("Email").fill("test@example.com");';
/** What a browser does on it. Somebody may have typed a password into it, so it's read once it's asked for. */
function Script({ desk: { app, rights }, c, change }: Omit<OneProps, "lists"> & { change: (to: Parameters<Lists["changeCheck"]>[1]) => void }) {
  const [said, set] = useState<string | Error>();
  const { busy, run } = useWait();
  const may = rights.deploy && rights.values;
  if (!c.browser && !may) return null;
  const read = () =>
    run(async () => {
      set(c.browser ? await appsApi.environment(app.id, app.name).then((e) => e.checks?.find((x) => x.name === c.name)?.browser ?? "", (e: Error) => e) : "");
    });
  if (said instanceof Error) return <Unread name="In a browser" again={() => void read()} />;
  if (said === undefined)
    return (
      <Setting
        name="In a browser"
        hint={c.browser ? "A script goes through the page as somebody would." : "Open the page and go through it as somebody would, with a Playwright script."}
        control={
          rights.values && (
            <button type="button" className="ls-button" aria-busy={busy} onClick={() => void read()}>
              {c.browser ? "See the script" : "Write one"}
            </button>
          )
        }
      />
    );
  const save = (text: string) => {
    // What only a plain request has goes with it: the server takes one or the other.
    if (text) change({ browser: text, every_s: Math.max(300, c.every_s ?? 300), timeout_s: c.browser ? (c.timeout_s ?? 60) : 60, from: null, host: null, method: null, headers: null, body: null, status: null, contains: null, slow_ms: null, assert: null });
    else change({ browser: null, budgets: null, timeout_s: null });
    set(text);
  };
  return <Rules name="In a browser" hint={c.browser ? "It fails when a line does." : "The page is open already. It fails when a line does, and it's checked every 5 minutes at most."} may={may} value={said} example={EXAMPLE} save={save} />;
}

/** What runs somewhere else and says so each time. Silent for too long, somebody is told. */
export function Beats({ desk, lists }: { desk: Desk; lists: Lists }) {
  const { app, rights } = desk;
  const env = app.env.value!;
  const now = useNow(30_000);
  const [s, set] = useState(86_400);
  const all = env.heartbeats ?? [];
  // Its address is the app's own, and a preview goes when its branch does.
  if (!all.length && (!env.url || env.ephemeral)) return null;
  const may = rights.deploy && rights.values;
  if (!all.length && !may) return null;
  return (
    <Part item="heartbeats" title="Jobs that report here" says={!all.length && "A backup or a job on another machine can say each time that it ran. When it doesn't, you hear about it."}>
      <ul className="ap-ran">
        {all.map((b) => (
          <Row key={b.name} desk={desk} item={`beat.${b.name}`} name={b.name} says={`Expected ${every(b.every_s)}`} stands={beatOf(env.heartbeat_states?.find((x) => x.name === b.name), now)}>
            <Address desk={desk} lists={lists} name={b.name} />
            <div>
              <OneOf name="It reports" may={rights.deploy} value={b.every_s} options={REPORTS} set={(every_s) => lists.changeBeat(b.name, { every_s })} />
              <Count name="It may be late by" may={rights.deploy} value={Math.round((b.grace_s ?? 300) / 6) / 10} unit="minutes" most={1440} set={(n) => (n === null ? undefined : lists.changeBeat(b.name, { grace_s: n * 60 }))} />
              {rights.deploy && (
                <Setting
                  control={
                    <button
                      type="button"
                      className="ls-button"
                      onClick={async () => {
                        if (await confirmAction(`Stop expecting ${b.name}? Its address goes with it, so the job can't report there any more.`, { danger: true })) await lists.removeBeat(b.name);
                      }}
                    >
                      Stop expecting it
                    </button>
                  }
                />
              )}
            </div>
          </Row>
        ))}
      </ul>
      {may && all.length < 10 && (
        <AddForm
          label="Add a job"
          under="It gets an address of its own to report to."
          save={async (said) => {
            const name = said("name").toLowerCase().replace(/[\s_]+/g, "-");
            if (!NAME.test(name)) return "Letters, numbers and -, up to 32";
            if (all.some((b) => b.name === name)) return "There's one called that already";
            await lists.addBeat({ name, every_s: s });
            desk.go({ item: `beat.${name}` });
          }}
        >
          <Field name="name" says="nightly-backup" autoFocus required maxLength={32} />
          <Pick label="How often it runs" value={s} options={REPORTS} onChange={set} />
        </AddForm>
      )}
    </Part>
  );
}
/** Only the server's answer to making it has it, and it isn't kept anywhere. */
function Address({ desk: { app, rights }, lists, name }: { desk: Desk; lists: Lists; name: string }) {
  const { busy, no, run } = useWait();
  const url = lists.urls[name];
  if (url)
    return (
      <div className="al-address">
        <p>Run this when the job is done. The address is shown only now.</p>
        <Command>{`curl -fsS ${url}`}</Command>
      </div>
    );
  return (
    <div className="ap-line">
      <span>Its address was shown when it was made.</span>
      {rights.deploy && rights.values && (
        <Button
          aria-busy={busy}
          onClick={async () => {
            if (await confirmAction(`Make a new address for ${name}? The one the job reports to in ${envName(app.name)} stops working at once.`, { action: "Make a new one", danger: true })) await run(() => lists.renewBeat(name));
          }}
        >
          {busy ? "One moment…" : "Make a new one"}
        </Button>
      )}
      {no && <span className="ap-wrong" role="alert">{no.why}</span>}
    </div>
  );
}
