import { isValidElement, Suspense, useEffect, useState, type ReactNode } from "react";
import { X } from "lucide-react";
import type { Heard as Known } from "@/lib/known";
import { notOpen } from "@/lib/not-open";
import { ApiError, Unreachable } from "@/lib/roll-api";
import { onDemand } from "../on-demand";
import { unread } from "../workspace/trouble";
import { useOpenCard } from "./open";
import { Outline } from "./outline";
import { AskAdmins, OnlyRoll } from "./people";

/** One thing said in the middle of a place, with what to do about it. */
export function Say({ title, children, action }: { title: string; children?: ReactNode; action?: ReactNode }) {
  return (
    <div className="rp-say" role="status">
      <strong>{title}</strong>
      {children && <p>{children}</p>}
      {action}
    </div>
  );
}
export function Button({ children, ...rest }: React.ComponentProps<"button">) {
  return (
    <button type="button" {...rest} className={"rp-button " + (rest.className ?? "")}>
      {children}
    </button>
  );
}

/** The address names something that isn't here, and what's shown instead. Never says which it was. */
export function Lost({ children, clear }: { children: ReactNode; clear: () => void }) {
  return (
    <p className="rp-note" role="status">
      {children}
      <button type="button" aria-label="Close" onClick={clear}>
        <X />
      </button>
    </p>
  );
}

/** Its card is here and what it stood for isn't. */
export function Gone() {
  const { card, remove, close } = useOpenCard();
  // It may be there, and not for this person: then its card isn't theirs to clear away without a thought.
  const unseen = !card.over;
  const off = remove && (
    <Button
      onClick={() => {
        close();
        remove();
      }}
    >
      Take its card off
    </Button>
  );
  const says = (
    <Say title={unseen ? `You can't open ${card.name}` : `${card.name} was deleted`} action={(!unseen && off) || <Button onClick={close}>Back</Button>}>
      {unseen ? (
        <>
          It was deleted, or nobody has let you in yet. {!remove && <AskAdmins />}
        </>
      ) : (
        "It can't be brought back."
      )}
    </Say>
  );
  if (card.moved) return <Suspense><MovedRepo off={off} /></Suspense>;
  if (card.kind === "sqlite" || card.kind === "mysql") return <Suspense><GoneServerless off={off} fallback={says} /></Suspense>;
  return card.kind === "search" ? <Suspense><GoneSearch off={off} fallback={says} /></Suspense> : says;
}
const MovedRepo = onDemand(() => import("./repo/moved").then((m) => m.MovedRepo));
const GoneServerless = onDemand(() => import("./serverless/deleted").then((m) => m.GoneServerless));
/** Only where something failed: under it, once it's here. */
const Exact = onDemand(() => import("../workspace/exact").then((m) => m.Exact, () => () => null));
const GoneSearch = onDemand(() => import("../workspace/lost-card").then((m) => m.GoneSearch));

/** Its product isn't on here: what it stood for may well be there still, so the card stays. */
export function Off() {
  const { card, close } = useOpenCard();
  return (
    <Say title={`${card.name} is switched off`} action={<Button onClick={close}>Back</Button>}>
      {card.sub}, so nothing about it can be shown. That&apos;s for roll&apos;s own team to change.
    </Say>
  );
}

/** For now only roll's own admins get an answer about it, whatever somebody's role in the project is. */
export function Closed() {
  const { card, close } = useOpenCard();
  return (
    <Say title={`You can't open ${card.name}`} action={<Button onClick={close}>Back</Button>}>
      <OnlyRoll />
    </Say>
  );
}

/** What was heard, and until it is, or when it can't be, what stands there instead. */
export function Heard<T>({ of, what, children, waiting }: { of: Known<T>; /** As in "Couldn't read the tables". */ what: string; children: (value: T) => ReactNode; /** The shape of what comes. */ waiting?: ReactNode }) {
  if (of.value !== undefined) return children(of.value);
  if (of.error) return <Failed what={what} error={of.error} again={of.again} />;
  // It's the whole place, and comes in by itself.
  if (isValidElement(waiting) && waiting.type === Outline) return waiting;
  return <Wait>{waiting}</Wait>;
}

/** Nothing for a moment, since most answers are there by then. */
export function Wait({ children }: { children?: ReactNode }) {
  const [long, set] = useState(false);
  useEffect(() => {
    const id = setTimeout(() => set(true), 250);
    return () => clearTimeout(id);
  }, []);
  return (
    <div aria-busy="true" className="rp-wait">
      {long &&
        (children ?? (
          <>
            <i />
            <i />
            <i />
          </>
        ))}
    </div>
  );
}

export function Failed({ what, error, again }: { what: string; error: Error; again?: () => Promise<void> }) {
  const { card, project } = useOpenCard();
  const [asking, set] = useState(false);
  if (notOpen(error)) return <Say title={`You can't see ${what}`}><OnlyRoll /></Say>;
  const { says, exact } = unread(error);
  if (error instanceof ApiError && (error.status === 401 || error.status === 403))
    return (
      <Say title={`You can't see ${what}`}>
        {project.id && project.role ? `Your role in ${project.name} is ${project.role}. Its admins can change that.` : says}
      </Say>
    );
  const away = error instanceof Unreachable;
  // A database that had no time to answer.
  const busy = error instanceof ApiError && error.code === "busy";
  return (
    <Say
      title={away ? "Can't reach roll" : busy ? `${card.name} is busy` : `Couldn't read ${what}`}
      action={
        <>
          {again && (
            <Button
              disabled={asking}
              onClick={() => {
                set(true);
                void again().finally(() => set(false));
              }}
            >
              {asking ? "Trying…" : "Try again"}
            </Button>
          )}
          {!away && !busy && exact && <Suspense><Exact key={exact} text={exact} /></Suspense>}
        </>
      }
    >
      {away ? "Check your connection. This page tries again by itself." : busy ? "It didn't answer in time, or something has locked its tables." : says}
    </Say>
  );
}
