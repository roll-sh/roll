import { useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { formatFirewall, parseFirewall, type FirewallRule } from "@/lib/apps-api";
import { Folded, Line, Lines, Pick, Setting } from "../settings";
import { network, ruleOf, WHOM, wrongIn } from "./access";
import { AddForm, Count, Field, Is, Rules } from "./settings-parts";
import type { Settings } from "./settings-save";
import { envName, stamp } from "./words";

type Props = { s: Settings };
const MOST = 50;
const HOUR = 3_600_000;
/** The least and the most the server takes. */
const MINUTES = [5, 1440] as const;

/** Who's kept out before the app is asked. */
export function Firewall({ s }: Props) {
  const { env, service, may } = s;
  const http = !service.run.tcp && !service.run.udp;
  if (service.run.public === false) return <Setting name="Nothing to keep out" hint="It has no address of its own. Only the project's other apps reach it." />;
  return (
    <>
      <Networks s={s} />
      {http && <RulesOf s={s} />}
      <Count
        may={may.deploy}
        name="Limit for each visitor"
        hint="Past it they're told to wait. It's counted by address, so people behind one office share it."
        value={env.rate_limit?.per_minute}
        unit="a minute"
        none="No limit"
        most={100_000}
        set={(n, say) => s.put({ rate_limit: n ? { per_minute: n, ...(env.rate_limit?.burst && { burst: env.rate_limit.burst }) } : null }, say)}
      />
      {!!env.rate_limit && (
        <Count may={may.deploy} name="At once" hint="How many of those may come together, as a page with many pictures does." value={env.rate_limit.burst ?? undefined} unit="at once" none="All of them" most={100_000} set={(n, say) => s.put({ rate_limit: { per_minute: env.rate_limit!.per_minute, ...(n && { burst: n }) } }, say)} />
      )}
      {http && <Attack s={s} />}
    </>
  );
}

/** Everybody else is turned away, so without any there's no such list. */
function Networks({ s: { env, may, put } }: Props) {
  const all = env.allow_ips ?? [];
  const set = (to: typeof all, say: string) => put({ allow_ips: to.length ? to : null }, say);
  return (
    <Setting name="Only from these networks" hint={all.length ? `Nobody else reaches ${envName(env.name)}. It's asked before anything else.` : "An office or a VPN, for one. Without any, people can come from everywhere."} control={!may.deploy && !all.length && <Is>From everywhere</Is>}>
      {all.length > 0 && (
        <Lines>
          {all.map((n) => (
            <Line
              key={n.cidr}
              label={`Take ${n.description || n.cidr} out`}
              remove={
                may.deploy
                  ? async () => {
                      if (all.length === 1 && !(await confirmAction(`Take the last one out? People can come to ${envName(env.name)} from everywhere then.`, { action: "Take it out", danger: true }))) return;
                      void set(all.filter((x) => x !== n), all.length === 1 ? "It's open from everywhere" : `${n.description || n.cidr} doesn't get in any more`);
                    }
                  : undefined
              }
            >
              <code>{n.cidr}</code>
              <span className="ls-gap" />
              <span data-wide>{n.description}</span>
            </Line>
          ))}
        </Lines>
      )}
      {may.deploy && all.length < 100 && (
        <AddForm
          label="Add a network"
          under={all.length ? undefined : "From then on nobody else gets in."}
          save={(said) => {
            const cidr = said("cidr");
            if (!network(cidr)) return "An address such as 203.0.113.7, or a network such as 203.0.113.0/24";
            if (all.some((x) => x.cidr.replace(/\/(32|128)$/, "") === cidr.replace(/\/(32|128)$/, ""))) return "It's here already";
            void set([...all, { cidr, ...(said("name") && { description: said("name") }) }], `${said("name") || cidr} gets in`);
          }}
        >
          <Field name="cidr" says="203.0.113.0/24" aria-label="Address or network" autoFocus />
          <Field name="name" says="Whose it is" />
        </AddForm>
      )}
    </Setting>
  );
}

function RulesOf({ s: { env, may, put } }: Props) {
  const all = env.firewall ?? [];
  const hits = env.firewall_hits ?? [];
  // Hits are counted by place in the list, so they aren't any rule's once it changes.
  const set = (firewall: FirewallRule[], say: string) => put({ firewall: firewall.length ? firewall : null }, say, { was: { firewall: all.length ? all : null }, shown: { firewall: firewall.length ? firewall : undefined, firewall_hits: undefined } });
  const text = formatFirewall(all);
  return (
    <Setting name="Rules" hint={all.length > 1 ? "The first one that fits decides." : "Turns away what nobody asked for, before it wakes the app."} control={!may.deploy && !all.length && <Is>None</Is>}>
      {all.length > 0 && (
        <Lines>
          {all.map((r, i) => {
            const { does, path, whom } = ruleOf(r);
            return (
              <Line key={i + JSON.stringify(r)} remove={may.deploy ? () => set(all.filter((x) => x !== r), "The rule is gone") : undefined} label={`Remove the rule: ${[does, path, whom].filter(Boolean).join(" ")}`}>
                <p className="ap-rule">
                  <b>{does}</b>
                  {path && <code>{path}</code>}
                  {whom && <span>{whom}</span>}
                </p>
                {hits[i] !== undefined && <span>{hits[i].toLocaleString("en-US")} in 24 hours</span>}
              </Line>
            );
          })}
        </Lines>
      )}
      {may.deploy && all.length < MOST && <AddRule add={(r) => set(r.action === "allow" ? [r, ...all] : [...all, r], "The rule is in force")} />}
      {(may.deploy || all.length > 0) && (
        <Folded title="As text">
          <Rules
            may={may.deploy}
            name=""
            hint="One a line, for what the list above has no field for: a method, a header, a cookie, another order."
            value={text}
            example={"deny /admin/*\nlimit 10 /login method=POST\nchallenge /* bots=ai"}
            save={(typed) => {
              const no = typed.split("\n").map((l) => l.trim()).filter((l) => l && !l.startsWith("#")).map(wrongIn).find(Boolean);
              if (no) throw new Error(no);
              const rules = parseFirewall(typed);
              if (rules.length > MOST) throw new Error(`${MOST} rules are the most there is`);
              void set(rules, rules.length ? "These are the rules now" : "There are no rules any more");
            }}
          />
        </Folded>
      )}
    </Setting>
  );
}

type Whom = (typeof WHOM)[number][0];
const DO = [["deny", "Turn away"], ["challenge", "Check"], ["limit", "Slow down"], ["allow", "Let in"], ["log", "Only count"]] as const satisfies readonly (readonly [FirewallRule["action"], string])[];
const MEANS: Record<FirewallRule["action"], string> = {
  deny: "They get a 403.",
  challenge: "Their browser proves it's one, once an hour. Scripts can't.",
  limit: "Past that they're told to wait.",
  allow: "It goes to the top, so the rules under it don't reach them.",
  log: "They still get in. You see how many there are.",
};
function AddRule({ add }: { add: (r: FirewallRule) => void }) {
  const [does, set] = useState<FirewallRule["action"]>("deny");
  const [whom, who] = useState<Whom>("");
  return (
    <AddForm
      label="Add a rule"
      under={MEANS[does]}
      save={(said) => {
        const [path, ip, most] = [said("path"), said("ip"), Number(said("most"))];
        if (path && !/^\/[^*\s]*\*?$/.test(path)) return "A path starts with /, as /admin/*, with * only at its end";
        if (whom === "ip" && !network(ip)) return "An address such as 203.0.113.7, or a network such as 203.0.113.0/24";
        if (!path && !whom) return does === "limit" ? 'Say which path, or whom. For everything there\'s "Limit for each visitor" below' : "Say which path, or whom";
        add({
          action: does,
          ...(does === "limit" && { per_minute: Math.min(100_000, Math.max(1, Math.round(most) || 60)) }),
          ...(path && { path }),
          ...(whom === "ip" ? { ips: [ip] } : whom === "attacks" ? { attacks: ["scanners", "traversal", "sqli", "xss", "rce"] as const } : whom ? { bots: [whom] } : {}),
        } as FirewallRule);
      }}
    >
      <Pick label="What happens" value={does} options={DO} onChange={set} />
      <Pick label="Whom" value={whom} options={WHOM} onChange={who} />
      {whom === "ip" && <Field name="ip" says="203.0.113.7" aria-label="Which address" autoFocus />}
      <span>on</span>
      <Field name="path" says="Every path, or /admin/*" aria-label="Path" />
      {does === "limit" && (
        <>
          <span>past</span>
          <Field name="most" says="How many a minute" type="number" min={1} max={100_000} defaultValue={60} required />
          <span>a minute</span>
        </>
      )}
    </AddForm>
  );
}

/** For when too much comes at once: every browser shows it's one before the app is asked. */
function Attack({ s: { env, may, put } }: Props) {
  const until = env.challenge_until && env.challenge_until > Date.now() ? env.challenge_until : undefined;
  const by = env.attack_mode;
  const set = (to: number | null, say: string) => put({ challenge_until: to }, say, { was: { challenge_until: env.challenge_until ?? null }, shown: { challenge_until: to ?? undefined } });
  return (
    <>
      <Setting
        name="Check everybody"
        hint={until ? `Until ${stamp(until)} every browser proves it's one before it gets in. Search engines pass.` : "For when too many come at once. Every browser proves it's one before it gets in, and search engines pass. Scripts and other apps don't."}
        control={
          may.deploy ? (
            until ? (
              <button type="button" className="ls-button" onClick={() => set(null, "People get in as before")}>
                End it
              </button>
            ) : (
              <button type="button" className="ls-button" onClick={() => set(Date.now() + HOUR, "Everybody is checked for an hour")}>
                Start, for an hour
              </button>
            )
          ) : (
            <Is>{until ? `Until ${stamp(until)}` : "Off"}</Is>
          )
        }
      />
      <Count
        may={may.deploy}
        name="Start it by itself"
        hint="Once this many requests come in one minute."
        value={by?.per_minute}
        unit="a minute"
        none="Never"
        least={10}
        most={10_000_000}
        set={(n, say) => put({ attack_mode: n ? { per_minute: n, minutes: by?.minutes ?? 60 } : null }, say)}
      />
      {by && <Count may={may.deploy} name="For how long" hint="It ends by itself after that." value={by.minutes} unit="minutes" none="60 minutes" least={MINUTES[0]} most={MINUTES[1]} set={(n, say) => put({ attack_mode: { per_minute: by.per_minute, minutes: n ?? 60 } }, say)} />}
    </>
  );
}
