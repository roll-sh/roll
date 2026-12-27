import { X } from "lucide-react";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { mcpCommand } from "@/lib/ci";
import { useDraft } from "@/lib/drafts";
import { dropPassword, useNewPassword } from "@/lib/new-password";
import { ROLL_API } from "@/lib/roll-api";
import { CopyButton } from "../copy";
import { useOpenCard } from "../open";
import { AskAdmins } from "../people";
import { UsedBy } from "../used-by";
import { BranchMenu } from "./branch-menu";
import { markOf, usePage } from "./data";
import { Making, Once, useMade } from "./logins";

/** For an agent: roll's own MCP server, narrowed to this product's tools. It signs in to roll as whoever approves it, and needs nothing of the database's. */
export const agentUrl = (product: string) => `${ROLL_API.replace(/\/+$/, "")}/v1/mcp?toolsets=${product}`;

function Agent() {
  const { product, db } = usePage();
  const url = agentUrl(product.kind);
  const say = `Use the roll ${product.kind} database ${db.name} (${db.id}).`;
  return (
    <div className="rd-code sv-code">
      <pre tabIndex={0}>{mcpCommand(url, null)}</pre>
      <div>
        <p>Claude Code opens the browser once, for you to approve it.</p>
        <CopyButton label="Copy" text={mcpCommand(url, null)} />
      </div>
      <dl className="sv-says">
        <div>
          <dt>Any other client</dt>
          <dd>{url}</dd>
          <CopyButton what="Copy the address" text={url} />
        </div>
        <div>
          <dt>Then tell it</dt>
          <dd>{say}</dd>
          <CopyButton what="Copy what to tell it" text={say} />
        </div>
      </dl>
    </div>
  );
}

/** The variables an app or an agent's own code reads. What signs in is there once, right after it was made. */
function Env() {
  const { product, db, can } = usePage();
  const { logins, env } = product;
  // The one the database came with, for whoever just made it.
  const came = useNewPassword(db.id);
  const [made, keep, drop] = useMade(db);
  const now = made ? { user: made.user, secret: made.secret } : came ? { user: product.user?.(db), secret: came } : undefined;
  return (
    <div className="rd-code sv-code">
      {now ? (
        <Once key={now.secret} secret={now.secret} written={(secret) => env(db, { user: now.user, secret })} close={made ? drop : () => dropPassword(db.id)} />
      ) : (
        <>
          <pre tabIndex={0}>{env(db, { user: product.user?.(db), secret: `<${logins.secret}>` })}</pre>
          <div>
            {can.contents ? (
              <Making key={db.id} db={db} made={keep} first={product.user ? "web" : "app"} />
            ) : (
              <p>
                {`Only admins can make a ${logins.one}. `}
                <AskAdmins environment={markOf(db)} />
              </p>
            )}
          </div>
        </>
      )}
    </div>
  );
}

function Ways({ first }: { first?: boolean }) {
  const { product, db } = usePage();
  const { card } = useOpenCard();
  // What somebody chose is what they want the next time.
  const [chosen, pick] = useDraft<string>(`connect:${card.ref}`, () => "agent");
  const tools = product.tools(db);
  const code = tools.find((t) => t.id === chosen);
  return (
    <>
      <div className="rd-tools" role="group" aria-label="What connects">
        {[{ id: "agent", name: "Agent" }, { id: "env", name: ".env" }, ...tools].map((t) => (
          <button key={t.id} type="button" className="rp-place" aria-pressed={t.id === chosen} onClick={() => pick(t.id)}>
            {t.name}
          </button>
        ))}
      </div>
      {chosen === "agent" ? (
        <Agent />
      ) : code ? (
        <div className="rd-code sv-code" data-first={first}>
          <pre tabIndex={0}>{code.code}</pre>
          <div>
            <p>
              It reads the variables in{" "}
              <button type="button" className="pg-follow" onClick={() => pick("env")}>
                .env
              </button>
            </p>
            <CopyButton of={`${db.id} ${code.id}`} text={code.code} />
          </div>
        </div>
      ) : (
        <Env />
      )}
    </>
  );
}

export function Connect() {
  const { db } = usePage();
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
  const { db } = usePage();
  const { usedBy } = useOpenCard();
  return (
    <section className="rd-first" aria-label="Connect">
      <h2>Connect to {db.name}</h2>
      <Ways first />
      <p role="status">
        <i />
        Waiting for the first query
      </p>
      {usedBy.length > 0 && (
        <p>
          <UsedBy one="has its address" all="have its address" />
        </p>
      )}
    </section>
  );
}

/** The same on a page that's in use, under its chart. */
export const Connecting = () => (
  <section className="sv-connecting" aria-label="Connect">
    <h2>Connect</h2>
    <Ways />
  </section>
);
