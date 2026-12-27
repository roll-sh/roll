import { useState } from "react";
import { Check, Copy } from "lucide-react";
import { apiHost } from "@/lib/agents-load";
import { sourceOf } from "@/lib/own-stars";
import { ROLL_API } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import { useCopied } from "../top-row";
import { Button } from "../states";
import { useTasks } from "./data";
import { To } from "./overview";

/** What code sets as ROLL_TASKS_URL. */
export const addressOf = (base: string) => `${ROLL_API}${base.replace(/\/v1\/tasks$/, "")}`;
export const whereOf = (base: string) => apiHost() + base;

const ways = {
  Function: `import { createFunction, serve } from "@roll/tasks";

const welcome = createFunction({ id: "welcome", trigger: { event: "user.created" } }, async ({ event, step }) => {
  await step.run("send-mail", () => sendMail(event.data.email));
});

const handler = serve({ appId: "my-app", functions: [welcome] });
export { handler as GET, handler as POST };`,
  Event: `import { Tasks } from "@roll/tasks";

await new Tasks().events.send({ name: "user.created", data: { id: 42 } });`,
  Message: `import { Tasks } from "@roll/tasks";

await new Tasks().publish({ url: "https://example.com/hook", body: { id: 42 }, delay: "10m" });`,
  "Any language": `curl $ROLL_TASKS_URL/v1/tasks/publish \\
  -H "Authorization: Bearer $ROLL_TASKS_TOKEN" -H "Content-Type: application/json" \\
  -d '{"url": "https://example.com/hook", "body": {"id": 42}, "delay": "10m"}'

# Or send any body on as it is. What it asks for goes in headers.
curl $ROLL_TASKS_URL/v1/tasks/publish/https://example.com/hook \\
  -H "Authorization: Bearer $ROLL_TASKS_TOKEN" -H "Roll-Delay: 10m" -H "Roll-Retries: 3" \\
  -d 'anything'`,
};
type Way = keyof typeof ways;
export function Ways({ of = Object.keys(ways) as Way[] }: { of?: readonly Way[] }) {
  const { base } = useTasks();
  const { can } = useOpenCard();
  const [way, pick] = useState<Way>(of[0]);
  const [copied, copy] = useCopied();
  const note = way === "Any language" ? "#" : "//";
  const code = `${note} ROLL_TASKS_URL=${addressOf(base)}\n${note} ROLL_TASKS_TOKEN=an API key ${can.manage && can.contents ? "from Settings" : "an admin makes in Settings"}\n${way === "Any language" ? "" : `// Not published yet, install it from ${sourceOf("packages/tasks")}\n`}${ways[way]}`;
  return (
    <div className="tk-ways">
      {of.length > 1 && (
        <div role="group" aria-label="What to start with">
          {of.map((w) => (
            <button key={w} className="rp-place" aria-pressed={w === way} onClick={() => pick(w)}>
              {w}
            </button>
          ))}
        </div>
      )}
      <div className="tk-code">
        <pre>{code}</pre>
        <Button onClick={() => copy(code)}>
          {copied ? <Check /> : <Copy />}
          {copied ? "Copied" : "Copy"}
        </Button>
      </div>
    </div>
  );
}

/** Nothing has ever run here, and nothing is there that could. */
export function First() {
  return (
    <div className="tk">
      <div className="tk-first">
        <h2>Write the first function</h2>
        <p className="tk-quiet">Its steps are tried again on their own when they fail, and go on where they stopped.</p>
        <Ways />
        <p className="tk-quiet">
          Then <To change={{ place: "settings" }}>add the app</To> it&apos;s in, by its address. Events and messages work without one.
        </p>
      </div>
    </div>
  );
}
