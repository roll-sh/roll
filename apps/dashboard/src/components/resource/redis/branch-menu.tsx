import { useState } from "react";
import { Check, ChevronDown, GitBranch } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import { refusal, type Refusal } from "../doing";
import { Refused } from "../settings";
import { Button, Say } from "../states";
import { awake, useRedis, why, type Db } from "./data";

/** Which database the page is about: the card's own, or one of its branches. */
export function BranchMenu() {
  const { all, db, pick } = useRedis();
  if (all.length < 2) return <strong className="rd-one">{db.name}</strong>;
  return (
    <Menu>
      <MenuTrigger className="rp-place rd-branch" aria-label={"Branch " + db.name}>
        <GitBranch />
        <span>{db.name}</span>
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="start" className="min-w-52">
        {all.map((d) => (
          <MenuItem key={d.id} onClick={() => pick(d)}>
            <GitBranch />
            <span className="truncate">{d.name}</span>
            {d.id === db.id ? <Check className="ml-auto" /> : !awake(d) && <small className="ml-auto pl-4 text-muted">Asleep</small>}
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}

/** What needs a database that sleeps. It only wakes when somebody says so. */
export function Asleep({ children }: { children: string }) {
  const { db, doing, wake } = useRedis();
  const now = doing[db.id];
  return (
    <Say
      title={now?.failed ? `Couldn't wake ${db.name}` : `${db.name} is asleep`}
      action={
        <Button data-main disabled={!!now?.says} onClick={() => void wake(db)}>
          {now?.says ?? (now?.failed ? "Try again" : `Wake ${db.name}`)}
        </Button>
      }
    >
      {now?.failed ?? children}
    </Say>
  );
}

/** A copy opens as its original does, and says so where it's made. */
export const Alike = ({ of }: { of: Db }) => (of.protected ? <p className="rd-quiet">Protected, like {of.name}</p> : null);

/** Names a branch where it's made. */
export function Naming({ from, says, done }: { from: string; says: string; done: () => void }) {
  const { create, draft, db } = useRedis();
  const [value, type] = useState("");
  const [making, make] = useState(false);
  const [no, say] = useState<Refusal>();
  const submit = async () => {
    const name = value.replace(/^-+|-+$/g, "");
    if (!name || making) return;
    make(true);
    say(undefined);
    const not = await create(name, draft ?? {});
    make(false);
    if (not) say(refusal(not, why(not), () => void submit()));
  };
  return (
    <form
      className="rd-naming"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        if (!making) done();
      }}
    >
      <input
        autoFocus
        aria-label="The branch's name"
        placeholder={`${from}-copy`}
        autoComplete="off"
        spellCheck={false}
        readOnly={making}
        value={value}
        onChange={(e) => {
          say(undefined);
          type(e.target.value.replace(/[^A-Za-z0-9_-]+/g, "-").slice(0, 63));
        }}
      />
      <Button data-main type="submit" disabled={!value || making}>
        {making ? "Making it" : "Make branch"}
      </Button>
      <button type="button" className="rp-place" disabled={making} onClick={done}>
        Cancel
      </button>
      <p className="rd-quiet">{says}</p>
      <Alike of={db} />
      {no && <Refused {...no} />}
    </form>
  );
}
