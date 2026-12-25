import { appsApi, type EnvironmentPut, type Heartbeat, type UptimeCheck } from "@/lib/apps-api";
import { env as envPath } from "@/lib/apps-services";
import { saving } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { bareCheck } from "./data";
import { refusal } from "../doing";
import { useShownOnce } from "../here";
import type { Desk } from "./desk";
import { hearing } from "./settings-save";
import { refusalOf } from "./words";

type Beat = Pick<Heartbeat, "name" | "every_s" | "grace_s">;
const beatOnly = ({ name, every_s, grace_s }: Beat): Beat => ({ name, every_s, grace_s });
/** `was` with one by that name as `to`, or without it. A new one is the last. */
function turned<T extends { name: string }>(was: readonly T[], called: string, to: T | undefined): T[] {
  if (!to) return was.filter((x) => x.name !== called);
  return was.some((x) => x.name === called) ? was.map((x) => (x.name === called ? to : x)) : [...was, to];
}
const NONE: Readonly<Record<string, string>> = {};
const orNone = <T,>(all: T[]) => (all.length ? all : null);

/**
 * Its checks and heartbeats. The server takes each list as a whole, so one is put into what's there by
 * then: what somebody else changed stays. The page has no values of them (`bareCheck`), so each is read
 * right before it's changed, and how it was goes nowhere but into Undo.
 */
export function useLists({ app }: Desk) {
  const { id, name, show } = app;
  const env = app.env.value!;
  /** Where each new heartbeat reports to. Said once, so only while this place is open. */
  const [urls = NONE, setUrls] = useShownOnce<Readonly<Record<string, string>>>("its address");
  const send = (what: string, put: () => Promise<EnvironmentPut>, renewed?: string) =>
    saving(envPath(id, name), () => toDo(what, async () => appsApi.putEnvironment(id, name, await put()))).then((now) => {
      show({ checks: now.checks?.map(bareCheck), check_states: now.check_states, heartbeats: now.heartbeats, heartbeat_states: now.heartbeat_states });
      const made = Object.keys(now.heartbeat_urls ?? {});
      if (made.length)
        setUrls((all) => ({ ...all, ...now.heartbeat_urls }), renewed ? { name: `The heartbeat ${renewed}`, did: "has a new address, made", works: "The old one doesn't work any more, so make another one." } : {
          name: `The heartbeat ${made.join(", ")}`,
          unseen: "the address it reports to",
          end: async () => {
            for (const one of made) await putBeat(one, () => undefined);
          },
        });
      void app.again();
      return now;
    });

  /** Changes one check, or puts it there, or takes it away. Answers with how it was. */
  const putCheck = async (called: string, change: (was: UptimeCheck | undefined) => UptimeCheck | undefined) => {
    let was: UptimeCheck | undefined;
    await send(`Change the check ${called}`, async () => {
      const all = (await appsApi.environment(id, name)).checks ?? [];
      was = all.find((c) => c.name === called);
      return { checks: orNone(turned(all, called, change(was))) };
    });
    return was;
  };
  const putBeat = async (called: string, change: (was: Beat | undefined) => Beat | undefined, renews?: boolean) => {
    let was: Beat | undefined;
    await send(`Change the heartbeat ${called}`, async () => {
      const all = ((await appsApi.environment(id, name)).heartbeats ?? []).map(beatOnly);
      was = all.find((b) => b.name === called);
      return { heartbeats: orNone(turned(all, called, change(was))) };
    }, renews ? called : undefined);
    return was;
  };
  const undo = (run: () => Promise<unknown>) => ({ label: "Undo", run: () => void run().catch((e) => noticeFailed("Couldn't put it back", e)) });

  return {
    urls,
    addCheck: async (c: UptimeCheck) => {
      await putCheck(c.name, () => c);
      showNotice({ text: `${c.name} is checked from now on`, action: undo(() => putCheck(c.name, () => undefined)) });
    },
    /** Shown at once. Refused, the field that was changed says why. */
    changeCheck: function changeCheck(called: string, to: { [K in keyof UptimeCheck]?: UptimeCheck[K] | null }) {
      const hear = hearing();
      const before = env.checks;
      const over = <T extends object>(c: T) => Object.fromEntries(Object.entries({ ...c, ...to }).filter(([, v]) => v !== null && v !== undefined)) as T;
      const { headers: _headers, body: _body, browser: _browser, ...seen } = to;
      show({ checks: before?.map((c) => (c.name === called ? (Object.fromEntries(Object.entries({ ...c, ...seen }).filter(([, v]) => v !== null && v !== undefined)) as typeof c) : c)) });
      putCheck(called, (c) => {
        if (!c) throw new Error("Somebody took it away meanwhile");
        return over(c);
      }).then(
        (c) => showNotice({ text: "Saved", action: undo(() => putCheck(called, () => c)) }),
        (e) => {
          show({ checks: before });
          if (!hear?.(refusal(e, `Not saved. ${refusalOf(e).replace(/([^.!?])$/, "$1.")}`, () => changeCheck(called, to)))) noticeFailed("Couldn't change it", e);
        },
      );
    },
    removeCheck: (called: string) =>
      putCheck(called, () => undefined).then(
        (was) => showNotice({ text: `${called} isn't checked any more`, action: was && undo(() => putCheck(called, () => was)) }),
        (e) => noticeFailed("Couldn't take it away", e),
      ),
    addBeat: async (b: Beat) => {
      await putBeat(b.name, () => b);
    },
    changeBeat: (called: string, to: Partial<Beat>) => {
      const hear = hearing();
      const before = env.heartbeats;
      show({ heartbeats: before?.map((b) => (b.name === called ? { ...b, ...to } : b)) });
      putBeat(called, (b) => {
        if (!b) throw new Error("Somebody took it away meanwhile");
        return { ...b, ...to };
      }).then(
        (b) => showNotice({ text: "Saved", action: undo(() => putBeat(called, () => b)) }),
        (e) => {
          show({ heartbeats: before });
          if (!hear?.(refusal(e, `Not saved. ${refusalOf(e).replace(/([^.!?])$/, "$1.")}`, () => {}))) noticeFailed("Couldn't change it", e);
        },
      );
    },
    /** Its address goes with it, so there's no way back to the same one. */
    removeBeat: (called: string) =>
      putBeat(called, () => undefined).then(
        () => showNotice({ text: `${called} isn't expected any more` }),
        (e) => noticeFailed("Couldn't take it away", e),
      ),
    /** The same one under a new address: the old one answers nothing from then on. */
    renewBeat: async (called: string) => {
      const was = await putBeat(called, () => undefined);
      // It isn't in the list any more by now, so nothing there could say it.
      if (was) await putBeat(called, () => was, true).catch((e) => noticeFailed(`${called} lost its address and has to be added again`, e));
    },
  };
}
export type Lists = ReturnType<typeof useLists>;
