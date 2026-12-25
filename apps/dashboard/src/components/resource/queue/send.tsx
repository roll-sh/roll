import { useState } from "react";
import { Send as SendIcon } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { Switch } from "@/components/agents/ui/switch";
import { useKnown } from "@/lib/known";
import type { PublishResult } from "@/lib/queues-api";
import { call } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { Folded, Pick } from "../settings";
import { Button } from "../states";
import { Quiet, sendsForm, useDo } from "../stream/parts";
import { at, queueAt, useOpenHost } from "./data";
import { TableField, tableOf } from "./table";
import { isBase64, many } from "./words";

const types = ["application/json", "text/plain", "application/octet-stream", ""] as const;
const isJson = (s: string) => {
  try {
    JSON.parse(s);
    return true;
  } catch {
    return false;
  }
};

/** Sends one message to a queue, or through an exchange. `?send=1` opens it. */
export function Send({ queue, exchange }: { queue?: string; exchange?: string }) {
  const { asked, go } = usePageAddress();
  return (
    <Popover open={asked.send === "1"} onOpenChange={(open) => go({ send: open ? "1" : null }, true)}>
      <PopoverTrigger className="rp-button">
        <SendIcon />
        Send a message
      </PopoverTrigger>
      <PopoverPopup align="end" className="fl-pop">
        <Form queue={queue} exchange={exchange} />
      </PopoverPopup>
    </Popover>
  );
}
function Form({ queue, exchange = "" }: { queue?: string; exchange?: string }) {
  const { id, queues } = useOpenHost();
  const open = useKnown(queue ? queueAt(id, queue) : null, { every: 5000 });
  const [body, write] = useState("");
  const [key, name] = useState("");
  const [base64, encode] = useState(false);
  const [type, pick] = useState<string>();
  const [kept, keep] = useState(true);
  const [message, call_] = useState("");
  const [goes, expire] = useState("");
  const [headers, head] = useState("");
  const [sent, say] = useState("");
  const [lost, lose] = useState(false);
  const { busy, wrong, run } = useDo();
  const { table, wrong: not } = tableOf(headers);
  const garbled = base64 && !isBase64(body);
  const seconds = goes.trim() ? Number(goes.trim().replace(",", ".")) : 0;
  const odd = !(seconds >= 0);
  const kind = type ?? (base64 ? "application/octet-stream" : isJson(body) ? "application/json" : "text/plain");
  const send = () =>
    run("send", "It wasn't sent", async () => {
      say("");
      const { queues: n, routed } = await call<PublishResult>("POST", `${at(id)}/publish`, {
        exchange,
        routing_key: queue ?? key,
        body: base64 ? body.replace(/\s+/g, "") : body,
        body_encoding: base64 ? "base64" : "utf8",
        properties: {
          delivery_mode: kept ? 2 : 1,
          ...(kind && { content_type: kind }),
          ...(message && { message_id: message }),
          ...(seconds > 0 && { expiration: String(Math.round(seconds * 1000)) }),
          ...(Object.keys(table).length > 0 && { headers: table }),
        },
      });
      const to = n ?? Number(routed);
      lose(!queue && !to);
      say(queue ? "Sent" : to ? `Sent. It went to ${many(to, "queue")}` : `No queue takes that key from ${exchange}, so the message is gone`);
      void Promise.all([open.again(), queues.again()]);
    });
  return (
    <form
      onChange={() => say("")}
      // One without a body goes only by its button: Enter in a field below may come from somebody who isn't done.
      onKeyDown={(e) => e.key === "Enter" && !body && e.target instanceof HTMLInputElement && e.preventDefault()}
      onSubmit={(e) => {
        e.preventDefault();
        void send();
      }}
    >
      <label className="fl-field">
        <span>Message{queue ? "" : ` through ${exchange}`}</span>
        <textarea autoFocus value={body} onChange={(e) => write(e.target.value)} placeholder='{"order": "ord_1"}' spellCheck={false} onKeyDown={(e) => body && sendsForm(e)} aria-invalid={!!body && garbled} aria-describedby={body && garbled ? "fl-send-garbled" : undefined} />
        {body && garbled && (
          <small id="fl-send-garbled" data-bad="">
            This isn&apos;t base64
          </small>
        )}
      </label>
      {!queue && (
        <label className="fl-field">
          <span>Routing key</span>
          <input className="ls-text" value={key} onChange={(e) => name(e.target.value)} placeholder="order.paid" autoComplete="off" spellCheck={false} />
        </label>
      )}
      <Folded title="More">
        <div className="fl-fields">
          <div className="fl-switch">
            <span>Kept when the server restarts</span>
            <Switch checked={kept} onCheckedChange={keep} aria-label="Kept when the server restarts" />
          </div>
          <div className="fl-switch">
            <span>It&apos;s written as base64</span>
            <Switch checked={base64} onCheckedChange={encode} aria-label="It's written as base64" />
          </div>
          <div className="fl-switch">
            <span>Content type</span>
            <Pick plain label="Content type" value={kind} options={types.map((t) => [t, t || "None"] as const)} onChange={pick} />
          </div>
          <label className="fl-field">
            <span>Message id</span>
            <input className="ls-text" value={message} onChange={(e) => call_(e.target.value.trim())} placeholder="None" autoComplete="off" spellCheck={false} />
          </label>
          <div className="fl-field">
            <span>Dropped when nobody took it after</span>
            <label className="ls-amount">
              <input inputMode="decimal" aria-label="Dropped when nobody took it after" value={goes} onChange={(e) => expire(e.target.value)} placeholder="Never" autoComplete="off" aria-invalid={odd} aria-describedby={odd ? "fl-send-odd" : undefined} />
              <span>{seconds === 1 ? "second" : "seconds"}</span>
            </label>
            {odd && (
              <small id="fl-send-odd" data-bad="">
                A number of seconds, as 30
              </small>
            )}
          </div>
          <TableField name="Headers" value={headers} set={head} offers={[["x-delay: 5000", "Wait 5 seconds first"]]} placeholder="tenant: acme" />
        </div>
      </Folded>
      {wrong && <Quiet bad>{wrong}</Quiet>}
      {sent && !wrong && (
        <p className="fl-quiet" role="status" data-bad={lost ? "" : undefined}>
          {sent}.
        </p>
      )}
      <Button type="submit" data-main="" disabled={garbled || odd || !!not || !!busy}>
        {busy ? "Sending…" : body ? "Send" : "Send an empty one"}
      </Button>
    </form>
  );
}
