import { Fragment, useState } from "react";
import { Eye, EyeOff, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import type { VHost, VHostCredentials } from "@/lib/queues-api";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { Folded } from "../settings";
import { Make } from "../stream/connect";
import { useMay } from "../stream/parts";
import { dropLogin, newLogin, useLogins, useOpenHost } from "./data";
import { Usual, useUsual } from "./usual";
import { whyOf } from "./words";
import { useShownOnce } from "../here";

const tools = ["address", "node", "python", "go", "env", "mqtt", "stomp", "stream", "http", "management"] as const;
type Tool = (typeof tools)[number];
const NAME: Record<Tool, string> = { address: "Address", node: "Node.js", python: "Python", go: "Go", env: ".env", mqtt: "MQTT", stomp: "STOMP", stream: "Streams", http: "HTTP", management: "Management" };
type With = VHostCredentials | null | undefined;

/** The address with the login's place in it, or the login itself. */
export function urlOf(host: Pick<VHost, "amqp_url">, login: With, shown = true) {
  if (!login) return host.amqp_url.replace(/^(\w+:\/\/)[^@/]*@/, "$1LOGIN:PASSWORD@");
  const url = login.urls.amqps ?? login.urls.amqp ?? "";
  return shown ? url : url.replaceAll(login.password, "•".repeat(12));
}
const other = (urls: VHostCredentials["urls"], tool: Tool) => urls[tool as keyof typeof urls];
/** What each tool takes. */
export function written(tool: Tool, host: Pick<VHost, "amqp_url">, login: With, shown = true): string {
  const url = urlOf(host, login, shown);
  switch (tool) {
    case "address":
      return url;
    case "node":
      return `import amqp from "amqplib";\n\nconst connection = await amqp.connect("${url}");\nconst channel = await connection.createConfirmChannel();\nawait channel.assertQueue("my-queue", { durable: true });\nchannel.sendToQueue("my-queue", Buffer.from("hello"), { persistent: true });\nawait channel.waitForConfirms();`;
    case "python":
      return `import pika\n\nconnection = pika.BlockingConnection(pika.URLParameters("${url}"))\nchannel = connection.channel()\nchannel.queue_declare("my-queue", durable=True)\nchannel.basic_publish("", "my-queue", b"hello")`;
    case "go":
      return `conn, err := amqp.Dial("${url}")\nif err != nil {\n\tlog.Fatal(err)\n}\nch, err := conn.Channel()`;
    case "env":
      return `AMQP_URL=${url}`;
    default: {
      const u = login && other(login.urls, tool);
      return u ? (shown ? u : u.replaceAll(login.password, "•".repeat(12))) : "";
    }
  }
}

/** The host's address as each tool wants it, with a login that's made here. Its password is in this component only, and gone with it. */
function Inside({ first }: { first?: Tool }) {
  const { host } = useOpenHost();
  const may = useMay();
  const [tool, pick] = useState<Tool>(first ?? "address");
  const [login, set] = useShownOnce<NonNullable<With>>("the new password");
  const [shown, show] = useState(false);
  useCovered(shown, () => show(false));
  const offered = tools.filter((t, i) => i < 5 || !login || other(login.urls, t));
  const whole = written(tool, host, login);
  return (
    <>
      <div className="fl-tools" role="group" aria-label="Tool">
        {offered.map((t, i) => (
          <Fragment key={t}>
            {/* What an app is written in, and under it the other ways to talk to it. */}
            {i === 5 && <i />}
            <button className="rp-place" aria-pressed={t === tool} onClick={() => pick(t)}>
              {NAME[t]}
            </button>
          </Fragment>
        ))}
      </div>
      <div className="fl-code">
        {whole ? <pre>{written(tool, host, login, shown)}</pre> : <pre data-none="">The address for {NAME[tool]} comes with a login.</pre>}
        <div>
          {login && (
            <button className="rp-place" onClick={() => show(!shown)}>
              {shown ? <EyeOff /> : <Eye />}
              {shown ? "Hide password" : "Show password"}
            </button>
          )}
          {whole && (login ? <CopyButton secret={async () => whole} /> : <CopyButton text={whole} />)}
        </div>
      </div>
      <div className="fl-key">
        {login ? (
          <p className="fl-quiet">The login {login.user} is in it. Its password is shown only now, so copy it before you close this.</p>
        ) : may.keys ? (
          <NewLogin made={(login) => set(login, { name: `The login ${login.user}`, end: () => dropLogin(host, login.user) })} />
        ) : (
          may.known && (
            <p className="fl-quiet">
              An app signs in with a login, and admins make those. <AskAdmins />
            </p>
          )
        )}
      </div>
    </>
  );
}

function NewLogin({ made }: { made: (login: VHostCredentials) => void }) {
  const { host } = useOpenHost();
  const logins = useLogins(host);
  const [wrong, say] = useState("");
  const make = async (name: string) => {
    say("");
    try {
      made(await newLogin(host, name));
    } catch (e) {
      say(`No login was made. ${whyOf(e)}`);
    }
  };
  return <Make what="login" says="An app signs in with a login. Its password is shown once, here." taken={(logins.value?.list ?? []).map((u) => u.name)} check={(name) => (/\s/.test(name) ? "Without spaces" : undefined)} make={make} wrong={wrong} />;
}

export function Connect() {
  const { card } = useOpenCard();
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10}>
        <div className="fl-connect">
          <header>
            <PopoverTitle render={<h2 />}>Connect to {card.name}</PopoverTitle>
            <PopoverClose className="rp-place" aria-label="Close">
              <X />
            </PopoverClose>
          </header>
          <Inside />
        </div>
      </PopoverPopup>
    </Popover>
  );
}

/** There's no queue yet, so connecting is what the page is about. */
export function First() {
  const { card } = useOpenCard();
  const mine = useUsual();
  return (
    <section className="fl-first" aria-label="Connect">
      <h2>Send {card.name} its first message</h2>
      <Inside first="node" />
      <p className="fl-waiting" role="status">
        <i />
        Waiting for the first queue. An app that connects makes the ones it needs
      </p>
      {mine && (
        <Folded title="What it's for, and the usual kind of queue">
          <Usual />
        </Folded>
      )}
    </section>
  );
}
