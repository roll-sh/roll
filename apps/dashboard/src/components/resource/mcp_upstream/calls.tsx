import { useState } from "react";
import { Eye, X } from "lucide-react";
import { gatewayApi, recordedText, sensitiveCounts, type RecordedContent } from "@/lib/mcp-gateway-api";
import { usePageAddress } from "../address";
import { Beside } from "../beside";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { useHere } from "../here";
import { Who } from "../repo/line";
import { listed } from "../repo/words";
import { Button, Heard, Say } from "../states";
import { useOpenServer, type Call } from "./data";
import { CallRow } from "./overview";
import { Ways } from "./connect";
import { dated, wentOf, whenExactly, whyFailed, whyOf } from "./words";

/** Who called what, and how it went. What a call sent and got is only read when somebody asks for that one. */
export function Calls() {
  const { up, calls, manages, nameOf } = useOpenServer();
  const { asked, go } = usePageAddress();
  const only = asked.show === "failed";
  // What was kept while keeping was on, and is there until its time is over.
  const before = !up.recording && asked.show === "kept";
  const chips = [
    ["of", asked.of],
    ["by", asked.by && nameOf(asked.by)],
  ] as const;
  return (
    <div className="mu">
      <div className="mu-top">
        <h2>{before ? "Calls kept before" : !calls.value ? "Calls" : calls.value.own ? "Your calls" : "Everybody's calls"}</h2>
        <div className="mu-filters">
          {chips.map(
            ([key, says]) =>
              says && (
                <button key={key} className="mu-chip" aria-label={`Show every call, not only ${says}`} onClick={() => go({ [key]: null, item: null })}>
                  {says}
                  <X />
                </button>
              ),
          )}
          <button className="rp-place" aria-pressed={!only && !before} onClick={() => go({ show: null, item: null })}>
            All
          </button>
          <button className="rp-place" aria-pressed={only} onClick={() => go({ show: "failed", item: null })}>
            Failed
          </button>
          {before && (
            <button className="rp-place" aria-pressed>
              Kept before
            </button>
          )}
        </div>
      </div>
      <Heard of={calls} what="its calls">
        {({ list, own, recorded }) => {
          const some = list.filter((c) => (!only || c.how !== "answered") && (!asked.of || c.name === asked.of) && (!asked.by || c.who === asked.by));
          return (
            <>
              {some.length ? (
                <ul className="mu-calls">
                  {some.map((c) => (
                    <CallRow key={c.id} call={c} />
                  ))}
                </ul>
              ) : list.length ? (
                <p className="mu-quiet mu-none">{only ? "None of these failed." : "None like that."}</p>
              ) : before ? (
                <p className="mu-quiet mu-none">None of them is left.</p>
              ) : (
                <div className="mu-start">
                  <Say title="No calls yet">Connect an agent, and what it calls shows up here.</Say>
                  <Ways />
                </div>
              )}
              <footer className="mu-foot">
                <span>
                  {up.recording
                    ? `Kept for ${up.recording.retention_days} days, since ${dated(up.recording.set_at)}. Calls over a limit or without a sign-in aren't listed.`
                    : before
                      ? "Nothing more is kept. Each of these goes when its time is over."
                      : `${own ? "Only your own calls are here" : "These are everybody's, since you run this roll"}${recorded ? "" : ", from the audit log"}. ${manages ? (own ? "Everybody's can be kept, with what they send and get." : "They can be kept with what they send and get.") : ""}`}
                </span>
                {manages && (
                  <button className="rp-place" onClick={() => go({ place: "settings" })}>
                    {up.recording ? "Change it" : "Keep them"}
                  </button>
                )}
              </footer>
            </>
          );
        }}
      </Heard>
    </div>
  );
}

export function OneCall({ call }: { call: Call }) {
  const { up, rows, open, manages, nameOf, faceOf } = useOpenServer();
  const { card } = useOpenCard();
  const { go } = usePageAddress();
  const tool = rows.find((r) => r.kind === (call.record?.kind ?? "tool") && r.name === call.name);
  const who = nameOf(call.who);
  const times = call.record?.times ?? 0;
  const found = sensitiveCounts(call.record?.sensitive);
  const why = whyFailed(call.outcome, card.name);
  const said = call.outcome === "tool_error" || call.outcome === "upstream_error";
  return (
    <Beside title={<span className="mu-mono">{call.name}</span>} label={call.name} close={() => go({ item: null })}>
      <div className="mu-tool">
        <dl className="mu-facts">
          <div>
            <dt>By</dt>
            <dd>
              {who && <Who name={faceOf(call.who)} size={18} />}
              {who}
            </dd>
          </div>
          {call.via && (
            <div>
              <dt>With</dt>
              <dd>{call.via}</dd>
            </div>
          )}
          {!!call.record?.approved_by?.length && (
            <div>
              <dt>Allowed by</dt>
              <dd>{listed(call.record.approved_by.map((by) => nameOf(by === "operator" ? undefined : by)))}</dd>
            </div>
          )}
          <div>
            <dt>{times > 1 ? "Last at" : "At"}</dt>
            <dd>{whenExactly(call.at)}</dd>
          </div>
          {times > 1 && (
            <div>
              <dt>Times</dt>
              <dd>
                {times.toLocaleString("en-US")}, since {whenExactly(call.record!.first_at!)}
              </dd>
            </div>
          )}
          <div>
            <dt>Result</dt>
            <dd data-how={call.how}>{wentOf(call.outcome, card.name)}</dd>
          </div>
          {call.how !== "refused" && (
            <div>
              <dt>Took</dt>
              <dd>{Math.round(call.ms).toLocaleString("en-US")} ms</dd>
            </div>
          )}
          {found && (
            <div>
              <dt>Held</dt>
              <dd>{found}</dd>
            </div>
          )}
          {call.record && (
            <div>
              <dt>Kept until</dt>
              <dd>{dated(call.record.expires_at)}</dd>
            </div>
          )}
        </dl>
        {why && <p className="mu-quiet">{why}</p>}
        {tool && (
          <button className="rp-place mu-leads" onClick={() => open(tool)}>
            Open the tool
          </button>
        )}
        {!call.record ? (
          <p className="mu-quiet">
            What it sent and got isn&apos;t kept. {manages && "Settings, Privacy turns that on."}
          </p>
        ) : times ? (
          <p className="mu-quiet">It was stopped here, so nothing was sent to {card.name}.</p>
        ) : up.auth === "oauth" ? (
          <p className="mu-quiet">It was made with a person&apos;s own sign-in, so what it sent and got is nobody else&apos;s and isn&apos;t kept.{said && ` ${card.name}'s words aren't either.`}</p>
        ) : (
          <Content record={call.record.id} cut={call.record.cut_bytes} />
        )}
      </div>
    </Beside>
  );
}

/** What it sent and got: asked for here, kept nowhere else, and gone with this. */
function Content({ record, cut }: { record: string; cut: number }) {
  const { up } = useOpenServer();
  const { can } = useOpenCard();
  const [state, set] = useState<{ busy?: boolean; wrong?: string; has?: RecordedContent["content"] }>({});
  const here = useHere(() => set({}));
  if (!can.contents)
    return (
      <p className="mu-quiet">
        Only admins open what a call sent and got. <AskAdmins />
      </p>
    );
  if (state.has)
    return (
      <>
        <h3>Sent</h3>
        <pre className="mu-held">{recordedText(state.has.arguments)}</pre>
        <h3>Got</h3>
        <pre className="mu-held">{recordedText(state.has.answer)}</pre>
        {cut > 0 && <p className="mu-quiet">It was longer. The rest wasn&apos;t kept.</p>}
        <p className="mu-quiet">The audit log says that you opened this.</p>
      </>
    );
  const show = async () => {
    set({ busy: true });
    try {
      const { content } = await gatewayApi.recording(up.id, record);
      if (here()) set({ has: content });
    } catch (e) {
      if (here()) set({ wrong: whyOf(e) });
    }
  };
  return (
    <div className="mu-decide">
      <Button disabled={state.busy} onClick={() => void show()}>
        <Eye />
        {state.busy ? "Opening…" : "Show what it sent and got"}
      </Button>
      <p className="mu-quiet" role={state.wrong ? "alert" : undefined} data-bad={state.wrong ? "" : undefined}>
        {state.wrong ?? "The audit log says who opens it."}
      </p>
    </div>
  );
}
