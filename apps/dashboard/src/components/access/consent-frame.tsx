import { HorizonMark, RollLogo } from "@roll/brand";
import { LoaderCircle, LucideProvider } from "lucide-react";
import { createContext, useContext, useLayoutEffect, useState, type ReactNode } from "react";
import { requestSignIn } from "@/lib/code-token";
import { AnimatedHeight } from "../agents/animated-height";
import { SignIn } from "../code/sign-in";
import { Link } from "../link";
import { useMarkState } from "../mark-state";
import { ReauthDialog } from "../reauth-dialog";
import { SignInCrew, type CrewStep } from "../signin-crew";
import type { Loaded } from "./consent-load";

/** What asks: its name and, when roll has one, its picture. roll's own CLI shows roll's mark. */
export interface Asking {
  name: string;
  logo?: string | null;
  roll?: boolean;
}

export interface HeadProps {
  title: string;
  sub?: string;
  step?: CrewStep;
  asking?: Asking | null;
  /** The whole rules builder is open: the card takes the room it needs. */
  wide?: boolean;
}

const SetHead = createContext<(h: HeadProps) => void>(() => {});

/** What the page says above its card now. The page stays put while its state changes under it. */
export function Head(h: HeadProps) {
  const set = useContext(SetHead);
  useLayoutEffect(() => set(h), [h.title, h.sub, h.step, h.wide, h.asking?.name, h.asking?.logo, h.asking?.roll]); // eslint-disable-line react-hooks/exhaustive-deps
  return null;
}

/** `/oauth/authorize` and `/oauth/device`: the sign-in page's look, with what asks among the bots. */
export function ConsentPage({ children }: { children: ReactNode }) {
  const { state } = useMarkState();
  return (
    <LucideProvider strokeWidth={1.5}>
      <main className="relative isolate min-h-svh overflow-hidden bg-bg">
        <Link href="/" aria-label="roll home" className="absolute top-6 left-5 z-10 sm:left-10 md:top-8 md:left-[clamp(2.5rem,5vw,6rem)]">
          <RollLogo state={state} size={20} />
        </Link>
        <div className="absolute top-5 right-5 z-10 sm:right-10 md:top-7">
          <SignIn />
        </div>
        <ConsentStage className="px-4 pt-[4.5rem] pb-5 md:pb-8 md:pt-[clamp(1.75rem,16svh-5rem,9rem)]">{children}</ConsentStage>
      </main>
      {/* Allow can take a recent proof that it's them: these pages have no shell around them to ask for it. */}
      <ReauthDialog />
    </LucideProvider>
  );
}

/** The headline, the bots with what asks between them, and the card: the page's middle, and the
 *  preview an app's maker sees (`still`: its headline fits the preview and changes as it's typed). */
export function ConsentStage({ className = "", still = false, children }: { className?: string; still?: boolean; children: ReactNode }) {
  const [head, setHead] = useState<HeadProps>({ title: "" });
  const { state } = useMarkState();
  const { title, sub, step = "start", asking, wide } = head;
  return (
    <SetHead.Provider value={setHead}>
      <div className={`mx-auto w-full transition-[max-width] duration-200 ease-out motion-reduce:transition-none ${wide ? "max-w-[54rem]" : "max-w-[30rem]"} ${className}`}>
        <div key={still ? "" : title} className={`${still ? "" : "arrive"} mb-5 text-center`}>
          <h1 className={`${still ? "text-[2rem]" : "text-[clamp(1.875rem,3.2vw,2.625rem)] md:-mx-24"} leading-[1.06] font-semibold tracking-[-0.045em] text-balance [overflow-wrap:anywhere]`}>{title || " "}</h1>
          <p className="mt-2.5 text-[14.5px] leading-[1.5] text-balance text-muted">{sub || " "}</p>
        </div>
        <SignInCrew step={step} state={step === "busy" ? "thinking" : state} guest={asking ? <AppTile asking={asking} /> : undefined} />
        <div className="rounded-2xl border border-line-2 bg-panel p-5">
          <AnimatedHeight>{children}</AnimatedHeight>
        </div>
      </div>
    </SetHead.Provider>
  );
}

/** An app's picture, or its first letter; roll's own CLI has roll's mark. */
export function AppTile({ asking, className = "size-[4.25rem] rounded-[1.1rem] text-[26px]" }: { asking: Asking; className?: string }) {
  const { name, logo, roll } = asking;
  return (
    <span aria-hidden className={`grid shrink-0 place-items-center overflow-hidden border border-line-2 bg-panel-2 font-semibold tracking-[-0.03em] text-fg ${className}`}>
      {roll ? <HorizonMark size={34} /> : logo ? <img src={logo} alt="" className="size-full object-cover" /> : (Array.from(name.trim())[0] ?? "?").toUpperCase()}
    </span>
  );
}

/** The card's two sizes of button, as the sign-in page's. */
export const cardPrimary =
  "flex h-11 min-w-0 items-center justify-center gap-2 rounded-lg bg-fg px-4 text-[13.5px] font-medium text-bg transition-opacity hover:opacity-90 disabled:opacity-40";
export const cardButton =
  "flex h-11 min-w-0 items-center justify-center gap-2 rounded-lg border border-line-2 bg-panel px-4 text-[13.5px] font-medium transition-colors hover:border-subtle disabled:opacity-50";

export function CardError({ error }: { error: string | null }) {
  if (!error) return null;
  return (
    <p role="alert" className="arrive mt-4 rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-[12.5px] leading-relaxed text-danger">
      {error}
    </p>
  );
}

/** Why a page can't go on: a connection request's problem by default, or the caller's own words. */
export function Problem({
  text,
  title = "This link doesn't work",
  next = "Go back to the app and start connecting again.",
  children,
}: {
  text: string;
  title?: string;
  next?: string;
  children?: ReactNode;
}) {
  return (
    <div>
      <Head title={title} sub="Nothing was connected." step="problem" />
      <p className="text-[13px] leading-relaxed text-muted">
        {text.charAt(0).toUpperCase() + text.slice(1)}
        {next ? ` ${next}` : ""}
      </p>
      {children && <div className="mt-4">{children}</div>}
    </div>
  );
}

/** A consent page that isn't ready: signing in, loading, or what went wrong. */
export function LoadState({ loaded, what }: { loaded: Exclude<Loaded<unknown>, { state: "ready" }>; what: string }) {
  if (loaded.state === "signed-out")
    return (
      <div>
        <Head title="Sign in first" sub={`Sign in to roll to ${what}.`} step="check" />
        <button onClick={requestSignIn} className={`${cardPrimary} w-full`}>
          Sign in
        </button>
        <p className="mt-3 text-center text-[12px] text-subtle">You&apos;ll come straight back here.</p>
      </div>
    );
  if (loaded.state === "error") return <Problem text={loaded.error} />;
  return (
    <div className="grid h-40 place-items-center">
      <LoaderCircle className="size-4 animate-spin text-subtle motion-reduce:animate-none" />
    </div>
  );
}
