import { useEffect, useRef, useState } from "react";
import { still } from "../../building/ticker";
import { FOCUS } from "../../nav-panels";
import { useByItself, useScript } from "../../secrets-page/script";
import { MAIN, Part } from "../kit";

type Way = { name: string; speaks: string; code: string };
const HOST = "shop.mq.us-east-1.roll.sh";

/** Ways to put a job in the queue `orders` (docs/queues/http-api.md, docs/queues/README.md; a doorbell's topic is bound to the queue). */
const IN: readonly Way[] = [
  { name: "Your server", speaks: "AMQP, as with RabbitMQ", code: `const queue = await amqp.connect(process.env.AMQP_URL);
const channel = await queue.createChannel();

channel.sendToQueue("orders", Buffer.from("blue socks"));` },
  { name: "A web request", speaks: "HTTP", code: `curl -u "$LOGIN" \\
  https://${HOST}/v1/vhosts/shop/queues/orders/messages \\
  -d '{"body": "blue socks"}'` },
  { name: "A doorbell", speaks: "MQTT", code: `# once, so that what it says lands in the queue
roll queues bind amq.topic orders -k orders --vhost shop

mosquitto_pub --tls-use-os-certs -p 8883 \\
  -h ${HOST} \\
  -u shop:shop -P "$PASSWORD" -t orders -m "blue socks"` },
  { name: "An older program", speaks: "STOMP", code: `at = [("${HOST}", 61614)]
conn = stomp.Connection(at, vhost="shop")
conn.set_ssl(at)
conn.connect("shop", password, wait=True)

conn.send("/amq/queue/orders", "blue socks")` },
];

/** Ways to take one out. */
const OUT: readonly Way[] = [
  { name: "Your server", speaks: "AMQP, as with RabbitMQ", code: `channel.consume("orders", async (job) => {
  await pack(job.content.toString());
  channel.ack(job);
});` },
  { name: "A web request", speaks: "HTTP", code: `curl -u "$LOGIN" \\
  https://${HOST}/v1/vhosts/shop/queues/orders/receive \\
  -d '{"max": 1, "wait_ms": 20000}'

# when it's done, tell …/orders/ack its receipt` },
  { name: "Your website", speaks: "roll calls it", code: `curl -u "$LOGIN" -X PUT \\
  https://${HOST}/v1/vhosts/shop/webhooks/pack \\
  -d '{"queue": "orders", "url": "https://example.com/pack"}'` },
  { name: "An older program", speaks: "STOMP", code: `conn.subscribe("/amq/queue/orders", id="1", ack="client-individual")

# in your listener
conn.ack(frame.headers["ack"])` },
];

function Side({ label, of, at, pick }: { label: string; of: readonly Way[]; at: number; pick: (i: number) => void }) {
  return (
    <div className="pl-qu-side">
      <h3>{label}</h3>
      <div role="group" aria-label={label}>
        {of.map(({ name, speaks }, i) => (
          <button key={name} type="button" aria-pressed={i === at} onClick={() => pick(i)} className={FOCUS}>
            <b>{name}</b>
            <span>{speaks}</span>
          </button>
        ))}
      </div>
      <pre key={at} className="rise">{of[at].code}</pre>
    </div>
  );
}

/** Four ways in and four ways out of one queue, any with any. */
export function Ways() {
  const scene = useRef<HTMLDivElement>(null);
  const [from, setFrom] = useState(2);
  const [to, setTo] = useState(0);
  const [sent, setSent] = useState(0);
  const [there, setThere] = useState(false);
  const script = useScript();
  const send = () => {
    setSent((n) => n + 1);
    setThere(false);
    script.start(async (wait) => {
      await wait(1150);
      setThere(true);
    });
  };
  const pick = (set: (i: number) => void) => (i: number) => {
    set(i);
    if (still()) return;
    script.stop();
    setThere(false);
    setSent(0);
  };
  useByItself(scene, 1000, send);
  // Where nothing moves, one has been through already.
  useEffect(() => {
    if (!still()) return;
    setSent(1);
    setThere(true);
  }, []);

  return (
    <Part at="middle" title="Put it in one way. Take it out another." lede="It works like RabbitMQ, so code you have for that only needs a new address. Devices and plain web requests can use the same queue.">
      <div ref={scene}>
        <div className="pl-qu-pipe">
          <button type="button" onClick={send} className={MAIN}>Send some socks</button>
          <div aria-hidden className="pl-qu-line">{sent > 0 && <i key={sent} data-there={there || undefined}>blue socks</i>}</div>
          <p aria-live="polite" data-there={there || undefined}>{there ? <><b>blue socks</b> {to === 2 ? "sent to your website" : "taken out"}</> : sent ? "On its way" : "Nothing in it"}</p>
        </div>
        <div className="pl-qu-sides">
          <Side label="In" of={IN} at={from} pick={pick(setFrom)} />
          <Side label="Out" of={OUT} at={to} pick={pick(setTo)} />
        </div>
      </div>
    </Part>
  );
}
