import { radioArrows } from "../menu-keys";
import { useLocation, useNavigate } from "@tanstack/react-router";
import { ChevronDown, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { DialogSheet } from "@/components/agents/ui/dialog";
import { Switch } from "@/components/ui";
import { Menu, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "@/components/agents/ui/menu";
import { viewerBots, type BotColor } from "@/lib/bots-api";
import { freeColor, botColor } from "@/lib/bot-color";
import { newBotDraft, uniqueHandle } from "@/lib/bot-defaults";
import { handleFrom, handleProblem, TEMPLATES, type BotTemplate } from "@/lib/bot-templates";
import { isExpandedPage, openTeammate, panelHref, type PanelView } from "@/lib/bots-panel";
import { addTeamBot, useTeam } from "@/lib/bots-team";
import { madeHere, scopeOfName } from "@/lib/desks";
import { useOrgs } from "@/lib/org-scope";
import { useViewer } from "@/lib/viewer";
import { forgetDrafts, useDraft } from "@/lib/drafts";
import { errorText } from "@/lib/error-text";
import { field } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { ColorRow, faceChoices, FaceRow } from "./look";
import { setNewBotOpen, useNewBotOpen } from "./new-bot-open";

/**
 * New bot (docs/code/bots.md §10.2): a small popup, one decision at a time. The face, large and
 * alive, changing as the person chooses; a name (the handle follows it, made unique, shown small
 * and editable on a click); a face from a row with a shuffle for more; a colour; and its role, one
 * row of small cards (an engineer unless they pick another; a manager can also lead other
 * bots); and, if they want, its job description, exactly what it has to do in their words. Create makes it with everything else defaulted (`newBotDraft`), closes into the sidebar
 * and opens the new bot's chat, where it says hello. It's made where the viewer is: the org of the
 * page they're on, else the sidebar's.
 */
export function NewBotDialog() {
  const asked = useNewBotOpen();
  const [key, setKey] = useState(0);
  const navigate = useNavigate();
  const pathname = useLocation({ select: (l) => l.pathname });
  const close = () => {
    setNewBotOpen(null);
    // A link to /dashboard/bots/new opened it over Home: closing leaves Home's own address.
    if (/^\/dashboard\/bots\/new\/?$/.test(pathname)) void navigate({ href: "/dashboard", replace: true });
  };
  return (
    <DialogSheet
      open={!!asked}
      onClose={close}
      onExited={() => setKey((k) => k + 1)}
      label="New bot"
      className="pop row-start-2 flex max-h-[calc(100dvh-1.5rem)] w-[min(440px,100%)] min-w-0 flex-col overflow-y-auto rounded-2xl text-fg"
    >
      <Form
        key={key}
        owner={asked?.owner}
        onClose={close}
        onMade={(view) => {
          // Made from a bot's page, where the panel doesn't show: its own page instead.
          if (isExpandedPage(pathname)) void navigate({ href: panelHref(view) });
          else openTeammate(view);
        }}
      />
    </DialogSheet>
  );
}

const JOB_DRAFT = "new-bot-job";

interface Place {
  owner: string;
  org: boolean;
  label: string;
}

function Form({ owner: askedOwner, onClose, onMade }: { owner?: string; onClose: () => void; onMade: (view: PanelView) => void }) {
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const { orgs, scope } = useOrgs();
  const team = useTeam();
  const where = useLocation({ select: (l) => l.pathname + (l.searchStr ?? "") });
  const places = useMemo<Place[]>(() => [...orgs.map((o) => ({ owner: o.name, org: true, label: o.display_name || o.name })), ...(me ? [{ owner: me, org: false, label: "you" }] : [])], [orgs, me]);
  // Whose: the org of the page they're on, else the org the sidebar is on, else the person's own.
  const start = askedOwner ?? pageOwner(where, places) ?? orgs.find((o) => o.id === scope)?.name ?? me ?? places[0]?.owner ?? "";
  const [owner, setOwner] = useState(start);
  useEffect(() => {
    if (!owner && start) setOwner(start);
  }, [owner, start]);
  const place = places.find((p) => p.owner.toLowerCase() === owner.toLowerCase()) ?? null;

  const [name, setName] = useState("");
  const [handle, setHandle] = useState("");
  const [editingHandle, setEditingHandle] = useState(false);
  const [handleEdited, setHandleEdited] = useState(false);
  const [choices, setChoices] = useState(() => faceChoices(owner, team.bots));
  const [seed, setSeed] = useState<string | null>(() => choices.seeds[0]);
  const taken = team.bots.filter((b) => b.owner.toLowerCase() === owner.toLowerCase()).map((b) => botColor(b.owner, b.handle, b.avatar));
  // A colour none of the owner's bots has yet, until one is picked.
  const [picked, setPicked] = useState<BotColor | null>(null);
  const color = picked ?? freeColor(taken, seed ?? "new");
  const [template, setTemplate] = useState<BotTemplate["id"]>("engineer");
  // Long enough to be worth keeping when the popup closes by accident.
  const [job, setJob] = useDraft(JOB_DRAFT, () => "");
  const [fullAccess, setFullAccess] = useState(true);
  // Who it reports to, offered only when the owner has a manager and this one won't be one.
  const managers = team.bots.filter((b) => b.owner.toLowerCase() === owner.toLowerCase() && b.can_lead);
  const [lead, setLead] = useState<string | null>(null);
  const reportsTo = template !== "manager" && managers.some((m) => m.handle === lead) ? lead : null;
  const [making, setMaking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const nameField = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!handleEdited) setHandle(handleFrom(name));
  }, [name, handleEdited]);
  const problem = handle ? handleProblem(handle) : null;
  const ready = !!name.trim() && !!handle && !problem && !!place && !making;

  const create = async () => {
    if (!ready || !place) return;
    setMaking(true);
    setError(null);
    try {
      const options = await viewerBots.options(place.owner);
      const known = new Set(team.bots.filter((b) => b.owner.toLowerCase() === place.owner.toLowerCase()).map((b) => b.handle.toLowerCase()));
      const free = (h: string) => (known.has(h) ? Promise.resolve(false) : viewerBots.handleFree(place.owner, h).catch(() => true));
      const h = handleEdited ? handle : await uniqueHandle(handle, free);
      if (!h || (handleEdited && !(await free(h)))) throw new Error(`@${handle} is taken in ${place.owner}. Pick another handle.`);
      // A person's own bot (in their own account, or theirs in an org) is theirs alone (`members`):
      // in an org it shows as "@ana's bot" (docs/code/bots.md §4.7). Only an org's bot is public.
      const personal = !place.org || !options.manage;
      const bot = await viewerBots.create(place.owner, { ...newBotDraft({ name, handle: h, seed, color, role: "", template, fullAccess, job }, options, personal), ...(reportsTo ? { reports_to: reportsTo } : {}) });
      forgetDrafts(JOB_DRAFT);
      addTeamBot(bot);
      onClose();
      madeHere("bots", bot.id, scopeOfName(bot.owner, orgs));
      onMade({ kind: "bot", owner: bot.owner, handle: bot.handle });
    } catch (e) {
      setError(errorText(e));
      setMaking(false);
    }
  };

  return (
    <form
      className="relative flex flex-col items-center px-6 pt-7 pb-5"
      onSubmit={(e) => {
        e.preventDefault();
        void create();
      }}
    >
      <button type="button" onClick={onClose} aria-label="Close" className="absolute top-3 right-3 grid size-8 place-items-center rounded-lg text-subtle transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
        <X className="size-4" />
      </button>
      <div key={`${seed}:${color}`} className="bot-arrive">
        <BotAvatar owner={owner || "new"} handle={handle || "new-bot"} avatar={{ kind: "generated", seed, color }} size={112} look />
      </div>

      <label htmlFor="new-bot-name" className="sr-only">
        Name
      </label>
      <input
        id="new-bot-name"
        ref={nameField}
        autoFocus
        required
        value={name}
        maxLength={60}
        autoComplete="off"
        spellCheck={false}
        onChange={(e) => setName(e.target.value)}
        placeholder="Name your bot"
        className="mt-5 w-full bg-transparent text-center text-[22px] font-semibold tracking-[-0.04em] outline-none placeholder:font-medium placeholder:text-subtle"
      />
      <div className="mt-1 flex h-6 items-center justify-center gap-1.5 text-[12px] text-subtle">
        {editingHandle ? (
          <span className="relative">
            <span className="pointer-events-none absolute top-1/2 left-1.5 -translate-y-1/2 font-mono">@</span>
            <input
              autoFocus
              aria-label="Handle"
              value={handle}
              spellCheck={false}
              autoCapitalize="none"
              onChange={(e) => {
                setHandleEdited(true);
                setHandle(e.target.value.toLowerCase());
              }}
              onBlur={() => setEditingHandle(false)}
              onKeyDown={(e) => e.key === "Escape" && (e.preventDefault(), e.stopPropagation(), setEditingHandle(false))}
              className="h-6 w-44 rounded-md border border-line-2 bg-bg/40 pr-1.5 pl-5 font-mono text-[12px] text-fg outline-none focus:border-line-3"
            />
          </span>
        ) : handle ? (
          <button type="button" onClick={() => setEditingHandle(true)} title="Change its handle" className="rounded-md px-1.5 font-mono transition-colors hover:bg-fg/[0.05] hover:text-fg">
            @{handle}
          </button>
        ) : null}
        {places.length > 1 && place && <OwnerPicker places={places} value={place.owner} onChange={setOwner} />}
      </div>
      {problem && <p className="mt-1 text-[12px] text-danger">{problem}</p>}

      <div className="mt-5 w-full space-y-4">
        <FaceRow
          owner={owner}
          choices={choices}
          value={seed}
          color={color}
          size={30}
          onPick={setSeed}
          onShuffle={() => {
            const next = faceChoices(owner, team.bots, undefined, choices);
            setChoices(next);
            setSeed(next.seeds[0]);
          }}
        />
        <Field label="Colour">
          <ColorRow value={color} onPick={setPicked} />
        </Field>
        <Field label="Role">
          <div role="radiogroup" aria-label="Role" onKeyDown={(e) => radioArrows(e, TEMPLATES.map((t) => t.id), template, setTemplate)} className="grid grid-cols-2 gap-1.5">
            {TEMPLATES.map((t) => {
              const on = template === t.id;
              return (
                <button
                  key={t.id}
                  type="button"
                  role="radio"
                  aria-checked={on}
                  tabIndex={on ? 0 : -1}
                  onClick={() => setTemplate(t.id)}
                  className={`rounded-xl border px-3 py-2 text-left transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 ${on ? "border-line-3 bg-fg/[0.06]" : "border-line hover:border-line-2 hover:bg-fg/[0.03]"}`}
                >
                  <span className={`block text-[12.5px] font-medium ${on ? "text-fg" : "text-fg/85"}`}>{t.label}</span>
                  <span className="mt-0.5 block text-[11.5px] leading-snug text-muted">{t.blurb}</span>
                </button>
              );
            })}
          </div>
        </Field>
        <div>
          <label htmlFor="new-bot-job" className="mb-1.5 block text-[11.5px] font-medium text-subtle">
            Job description
          </label>
          <textarea
            id="new-bot-job"
            value={job}
            rows={3}
            onChange={(e) => setJob(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                e.preventDefault();
                void create();
              }
            }}
            placeholder="Exactly what it has to do. It reads this before everything you ask it."
            className={`${field} block max-h-56 min-h-[4.75rem] resize-none leading-relaxed [field-sizing:content]`}
          />
        </div>
        {template !== "manager" && managers.length > 0 && (
          <Field label="Reports to">
            <div role="radiogroup" aria-label="Reports to" onKeyDown={(e) => radioArrows(e, [null, ...managers.map((m) => m.handle)], reportsTo, setLead)} className="flex flex-wrap gap-1.5">
              {[null, ...managers].map((m) => {
                const on = (m?.handle ?? null) === reportsTo;
                return (
                  <button
                    key={m?.id ?? "nobody"}
                    type="button"
                    role="radio"
                    aria-checked={on}
                    tabIndex={on ? 0 : -1}
                    onClick={() => setLead(m?.handle ?? null)}
                    className={`inline-flex h-7 items-center gap-1.5 rounded-full border pr-2.5 text-[12px] transition-colors duration-150 outline-none focus-visible:ring-2 focus-visible:ring-accent/60 ${m ? "pl-1" : "pl-2.5"} ${on ? "border-line-3 bg-fg/[0.06] text-fg" : "border-line text-muted hover:border-line-2 hover:text-fg"}`}
                  >
                    {m && <BotAvatar owner={m.owner} handle={m.handle} avatar={m.avatar} size={18} />}
                    {m ? m.display_name : "Nobody"}
                  </button>
                );
              })}
            </div>
          </Field>
        )}
        <label className="flex items-center justify-between gap-4">
          <span>
            <span className="block text-[13px] font-medium">Full access</span>
            <span className="mt-0.5 block text-[12px] leading-snug text-muted">
              {fullAccess
                ? place?.org ? "All current and future repositories here, within each person’s permissions." : "All your current and future repositories, with the same read and write access as you."
                : "Start with no repositories. You can choose them later in the bot’s profile."}
            </span>
          </span>
          <Switch checked={fullAccess} onChange={setFullAccess} disabled={making} aria-label="Full access" />
        </label>
      </div>

      {error && (
        <p role="alert" className="mt-4 w-full text-[12.5px] text-danger">
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={!ready}
        className="mt-5 inline-flex h-9 w-full items-center justify-center rounded-lg bg-fg text-[13px] font-medium text-bg transition-opacity duration-150 hover:opacity-85 disabled:opacity-35 outline-none focus-visible:ring-2 focus-visible:ring-accent/70"
      >
        {making ? <span className="shimmer">Creating…</span> : "Create"}
      </button>
    </form>
  );
}

function Field({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div>
      <p className="mb-1.5 text-[11.5px] font-medium text-subtle">{label}</p>
      {children}
    </div>
  );
}

/** The owner a page is about, when the viewer can make a bot there: `/rollhq/clsx`, `/dashboard/bots/rollhq/…`, `?owner=rollhq`. */
export function pageOwner(href: string, places: readonly Place[]): string | null {
  const [path, query = ""] = href.split("?");
  const named = new URLSearchParams(query).get("owner");
  const parts = path.split("/").filter(Boolean);
  const candidates = [named, parts[0] === "dashboard" ? (parts[1] === "bots" ? parts[2] : null) : parts[0]?.replace(/^@/, "")].filter((x): x is string => !!x);
  for (const c of candidates) {
    const p = places.find((x) => x.owner.toLowerCase() === decodeURIComponent(c).toLowerCase());
    if (p?.org) return p.owner;
  }
  return null;
}

/** "in rollhq ▾": only when the person can make a bot in more than one place. */
function OwnerPicker({ places, value, onChange }: { places: Place[]; value: string; onChange: (owner: string) => void }) {
  const here = places.find((p) => p.owner === value);
  return (
    <Menu>
      <MenuTrigger className="inline-flex items-center gap-0.5 rounded-md px-1.5 transition-colors hover:bg-fg/[0.05] hover:text-fg outline-none focus-visible:ring-2 focus-visible:ring-accent/60">
        in {here?.org ? here.label : "your account"}
        <ChevronDown className="size-3.5" />
      </MenuTrigger>
      <MenuPopup align="center">
        <MenuRadioGroup value={value} onValueChange={(v) => onChange(String(v))}>
          {places.map((p) => (
            <MenuRadioItem key={p.owner} value={p.owner} closeOnClick>
              {p.org ? p.label : "Your account"}
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
      </MenuPopup>
    </Menu>
  );
}
