import { useLayoutEffect, useState } from "react";
import { Eye, EyeOff, X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { usePageAddress } from "../address";
import { AskAdmins } from "../people";
import { CopyButton } from "../copy";
import { useCovered } from "../covered";
import { useStill } from "../here";
import { BranchMenu } from "./branch-menu";
import { accessOf, addressOf, markOf, useRedis, why, type Access } from "./data";
import { dropOf, limitOf } from "./words";

/** How each tool wants it. */
const TOOLS = {
  url: ["URL", (a) => a.url],
  cli: ["redis-cli", (a) => `redis-cli -u '${a.url}'`],
  node: ["Node.js", (a) => `import { createClient } from "redis";\n\nconst redis = await createClient({ url: "${a.url}" }).connect();\nawait redis.set("greeting", "hello");`],
  ioredis: ["ioredis", (a) => `import Redis from "ioredis";\n\nconst redis = new Redis("${a.url}");\nawait redis.set("greeting", "hello");`],
  python: ["Python", (a) => `import redis\n\nr = redis.from_url("${a.url}")\nr.set("greeting", "hello")`],
  go: ["Go", (a) => `opt, err := redis.ParseURL("${a.url}")\nif err != nil {\n\tpanic(err)\n}\nrdb := redis.NewClient(opt)`],
  http: ["HTTP", (a) => `curl ${a.rest}/set/greeting/hello \\\n  -H 'Authorization: Bearer ${a.token}'`],
  upstash: ["@upstash/redis", (a) => `import { Redis } from "@upstash/redis";\n\nconst redis = new Redis({\n  url: "${a.rest}",\n  token: "${a.token}",\n});`],
  // The last two are the names `Redis.fromEnv()` reads.
  env: [".env", (a) => `REDIS_URL="${a.url}"\nUPSTASH_REDIS_REST_URL="${a.rest}"\nUPSTASH_REDIS_REST_TOKEN="${a.token}"`],
} satisfies Record<string, readonly [string, (a: Access) => string]>;
type Tool = keyof typeof TOOLS;
const tools = Object.keys(TOOLS) as Tool[];
const DOTS = "••••••••";

function Ways({ first }: { first?: boolean }) {
  const { db, can } = useRedis();
  const [tool, pick] = useState<Tool>("url");
  const [shown, show] = useState<Access>();
  const [asking, ask] = useState(false);
  const [failed, fail] = useState("");
  const still = useStill(db.id);
  // An answer for the branch they chose before isn't this one's address.
  const here = () => still(db.id);
  useCovered(shown, () => show(undefined));
  useLayoutEffect(() => {
    show(undefined);
    fail("");
  }, [db.id]);
  const written = TOOLS[tool][1];
  const covered: Access = { url: `${db.rest_url.startsWith("https") ? "rediss" : "redis"}://default:${DOTS}@${addressOf(db)}`, rest: db.rest_url, token: DOTS };
  return (
    <>
      <div className="rd-tools" role="group" aria-label="Tool">
        {tools.map((t) => (
          <button key={t} className="rp-place" aria-pressed={t === tool} onClick={() => pick(t)}>
            {TOOLS[t][0]}
          </button>
        ))}
      </div>
      <div className="rd-code" data-first={first}>
        <pre>{written(shown ?? covered)}</pre>
        <div>
          {can.contents ? (
            <>
              {failed && <p role="alert">{failed}</p>}
              <button
                className="rp-place"
                disabled={asking}
                onClick={async () => {
                  if (shown) return show(undefined);
                  ask(true);
                  await accessOf(db.id).then((a) => here() && (show(a), fail("")), (e) => here() && fail(why(e)));
                  ask(false);
                }}
              >
                {shown ? <EyeOff /> : <Eye />}
                {shown ? "Hide password" : "Show password"}
              </button>
              <CopyButton of={`${db.id} ${tool}`} secret={() => accessOf(db.id).then((a) => (here() && fail(""), written(a)))} refused={fail} />
            </>
          ) : (
            <small>
              Only admins can get its password. <AskAdmins environment={markOf(db)} />
            </small>
          )}
        </div>
      </div>
    </>
  );
}

export function Connect() {
  const { db } = useRedis();
  return (
    <Popover>
      <PopoverTrigger className="rp-button" data-main="">
        Connect
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={10}>
        <div className="rd-connect">
          <header>
            <PopoverTitle render={<h2 />}>Connect to {db.name}</PopoverTitle>
            <BranchMenu />
            <PopoverClose className="rp-place" aria-label="Close">
              <X />
            </PopoverClose>
          </header>
          <Ways />
        </div>
      </PopoverPopup>
    </Popover>
  );
}

/** Nobody has used it yet, so connecting is what the page is about. */
export function First() {
  const { db, can } = useRedis();
  const { go } = usePageAddress();
  const { drop } = dropOf(db.eviction_policy);
  return (
    <section className="rd-first" aria-label="Connect">
      <h2>Connect to {db.name}</h2>
      <Ways first />
      <p role="status">
        <i />
        Waiting for the first command
      </p>
      {/* Making it asked for neither. */}
      <p>
        {`It holds up to ${limitOf(db.max_memory_mb)}. When that's full, ${drop === "no" ? "writes are refused" : "keys are dropped"}.`}
        {can.change && (
          <button className="rp-place" onClick={() => go({ place: "settings", item: "memory" })}>
            Change it in Settings
          </button>
        )}
      </p>
    </section>
  );
}
