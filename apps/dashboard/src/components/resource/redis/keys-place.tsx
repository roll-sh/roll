import { useCallback, useEffect, useRef, useState } from "react";
import { ArrowLeft, Plus, Search } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "@/components/agents/ui/menu";
import type { RedisKey } from "@/lib/redis-api";
import { AskAdmins } from "../people";
import { Button, Say, Wait } from "../states";
import { Asleep, BranchMenu } from "./branch-menu";
import { awake, keysOf, markOf, useRedis, why } from "./data";
import { FillLines, rowsOf, useFill, type Row } from "./fill";
import { NewKey, OpenKey } from "./key";
import { bytes, counted, kindOf, kindsOf, leaves, patternOf, startsWith, types } from "./words";

type Search = { match: string; type: string };
type Listed = Search & { keys: readonly RedisKey[]; cursor: string | null; busy?: boolean; failed?: string };

/** Some of the keys, once somebody asks for them. */
function useListed(id: string) {
  const [listed, set] = useState<Listed | null>(null);
  /** An answer to an older question isn't shown over a newer one. */
  const turn = useRef(0);
  const ask = useCallback(
    async (what: Search, from?: Listed) => {
      const mine = ++turn.current;
      set({ ...what, keys: from?.keys ?? [], cursor: from?.cursor ?? null, busy: true });
      try {
        const page = await keysOf(id, { ...what, cursor: from?.cursor ?? "0" });
        if (mine !== turn.current) return;
        // A scan may name a key twice.
        const had = new Set(from?.keys.map((k) => k.key));
        set({ ...what, keys: [...(from?.keys ?? []), ...page.keys.filter((k) => !had.has(k.key) && had.add(k.key))], cursor: page.cursor });
      } catch (e) {
        if (mine === turn.current) set({ ...what, keys: from?.keys ?? [], cursor: from?.cursor ?? null, failed: why(e) });
      }
    },
    [id],
  );
  const close = useCallback(() => {
    turn.current++;
    set(null);
  }, []);
  const change = useCallback((key: string, to: RedisKey | null) => set((was) => was && { ...was, keys: to && !was.keys.some((k) => k.key === key) ? [to, ...was.keys] : was.keys.flatMap((k) => (k.key === key ? (to ? [to] : []) : [k])) }), []);
  return { listed, ask, close, change };
}

export function Keys() {
  const { db } = useRedis();
  return <In key={db.id} />;
}

function NotTheirs() {
  const { db } = useRedis();
  return (
    <Say title={db.protected ? "Only admins can list its keys here" : "Your role can't list its keys"}>
      <AskAdmins environment={markOf(db)} />
    </Say>
  );
}
function In() {
  const { db, can, looking } = useRedis();
  const up = awake(db);
  const fill = useFill();
  const { listed, ask, close, change } = useListed(db.id);
  const [typed, type] = useState("");
  const [kind, only] = useState("");
  const [open, show] = useState<string>();
  const [making, make] = useState(false);

  // Somebody pressed a group on the overview.
  const heard = useRef<typeof looking>(null);
  useEffect(() => {
    if (!looking || heard.current === looking || !can.contents) return;
    heard.current = looking;
    type(looking.match);
    only("");
    show(undefined);
    void ask({ match: looking.match, type: "" });
  }, [looking, can.contents, ask]);

  const back = () => {
    close();
    type("");
    only("");
    show(undefined);
  };
  const list = (match: string, of = kind) => {
    show(undefined);
    void ask({ match, type: of });
  };
  const pick = (r: Row) => {
    const match = r.is === "start" ? startsWith(r.name) : "";
    const of = r.is === "type" ? r.name : "";
    type(match);
    only(of);
    list(match, of);
  };
  const key = listed?.keys.find((k) => k.key === open);
  return (
    <div className="rd-place">
      <div className="rd-bar">
        <BranchMenu />
        {up && can.contents && (
          <>
            <form
              className="rd-search"
              role="search"
              onSubmit={(e) => {
                e.preventDefault();
                list(patternOf(typed.trim()));
              }}
            >
              <Search />
              <input aria-label="Find keys" placeholder="Find keys, as cart:*" autoComplete="off" spellCheck={false} value={typed} onChange={(e) => type(e.target.value)} />
            </form>
            <Menu>
              <MenuTrigger className="rp-place" data-on={!!kind}>
                {kind ? kindsOf(kind) : "Any type"}
              </MenuTrigger>
              <MenuPopup align="start">
                {["", ...types].map((t) => (
                  <MenuItem
                    key={t}
                    onClick={() => {
                      only(t);
                      list(patternOf(typed.trim()), t);
                    }}
                  >
                    {t ? kindsOf(t) : "Any type"}
                  </MenuItem>
                ))}
              </MenuPopup>
            </Menu>
            {can.change && (
              <button
                className="rp-place rd-end"
                onClick={() => {
                  show(undefined);
                  make(true);
                }}
              >
                <Plus />
                New key
              </button>
            )}
          </>
        )}
      </div>
      {!up && !can.contents ? (
        <NotTheirs />
      ) : !up ? (
        <Asleep>Looking at its keys wakes it.</Asleep>
      ) : (
        <div className="rd-split">
          <div className="rd-list">
            {listed ? (
              <>
                <header>
                  {fill.value !== null && (
                    <button className="rp-place" onClick={back}>
                      <ArrowLeft />
                      What fills it
                    </button>
                  )}
                  <span role="status">{listed.busy && !listed.keys.length ? "Looking" : `${counted(listed.keys.length, "key")}${listed.cursor ? ", and there may be more" : ""}`}</span>
                </header>
                {listed.keys.length > 0 && (
                  <div className="rd-rows" role="list">
                    {listed.keys.map((k) => (
                      <button
                        key={k.key}
                        role="listitem"
                        aria-current={k.key === open || undefined}
                        disabled={k.binary}
                        title={k.binary ? "Its name isn't text, so it can't be opened here" : undefined}
                        onClick={() => {
                          make(false);
                          show(k.key === open ? undefined : k.key);
                        }}
                      >
                        <code>{k.key}</code>
                        <span>{kindOf(k.type)}</span>
                        <span>{!k.binary && leaves(k.ttl_ms)}</span>
                        <strong>{!k.binary && bytes(k.bytes)}</strong>
                      </button>
                    ))}
                  </div>
                )}
                {listed.failed && (
                  <p className="rd-wrong" role="alert">
                    {listed.failed}
                  </p>
                )}
                {!listed.keys.length && !listed.busy && !listed.failed && !listed.cursor && <Say title={listed.match || listed.type ? "No such key" : "No keys in it"}>{listed.match ? "None of its keys has a name like that." : listed.type ? "There's nothing of this type in it." : "They show here once something writes to it."}</Say>}
                {(listed.cursor || listed.failed) && (
                  <Button className="rd-more" disabled={listed.busy} onClick={() => void ask({ match: listed.match, type: listed.type }, listed)}>
                    {listed.busy ? "Looking" : listed.failed ? "Try again" : "Look for more"}
                  </Button>
                )}
              </>
            ) : fill.value ? (
              fill.value.keys ? (
                <>
                  <header>
                    <h2>
                      What fills it <span>{counted(fill.value.keys, "key")}</span>
                    </h2>
                    {can.contents && <Button onClick={() => list("", "")}>List all keys</Button>}
                  </header>
                  <FillLines rows={rowsOf(fill.value)} open={can.contents ? pick : undefined} />
                  <p className="rd-quiet">
                    {fill.value.looked_at < fill.value.keys && `Worked out from ${counted(fill.value.looked_at, "key")}. `}
                    {!can.contents && (
                      <>
                        {db.protected ? "Only admins can list its keys here." : "Your role can't list its keys."} <AskAdmins environment={markOf(db)} />
                      </>
                    )}
                  </p>
                </>
              ) : (
                <Say title="No keys in it">{can.contents && can.change ? "Make one here, or connect something that does." : "They show here once something writes to it."}</Say>
              )
            ) : fill.failed ? (
              <Say title="Couldn't count its keys" action={<Button onClick={() => void fill.again()}>Try again</Button>}>
                {fill.failed}
              </Say>
            ) : fill.value === null ? (
              can.contents ? (
                <Say title="Its keys" action={<Button onClick={() => list("", "")}>List keys</Button>}>
                  Find some by name, or list them all.
                </Say>
              ) : (
                <NotTheirs />
              )
            ) : (
              <Wait />
            )}
          </div>
          {making ? (
            <NewKey
              close={() => make(false)}
              made={(k) => {
                make(false);
                change(k.key, k);
                if (!listed) void ask({ match: startsWith(k.key).slice(0, -1), type: "" });
                show(k.key);
                void fill.again();
              }}
            />
          ) : (
            key && (
              <OpenKey
                key={key.key}
                of={key}
                close={() => show(undefined)}
                changed={(to) => {
                  change(key.key, to);
                  if (!to) show(undefined);
                }}
              />
            )
          )}
        </div>
      )}
    </div>
  );
}
