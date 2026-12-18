import { AtSign, CheckCheck, ChevronDown, CircleCheck, CircleDot, GitPullRequest, Inbox, Keyboard, ListFilter, Mail } from "lucide-react";
import { useEffect, useState } from "react";
import { codeApi, type EmailLevel, type EmailSetting } from "@/lib/code-api";
import { noticeFailed } from "@/lib/notice";
import { cn } from "@/components/agents/ui/cn";
import { Menu, MenuGroup, MenuGroupLabel, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Popover, PopoverPopup, PopoverTitle, PopoverTrigger } from "@/components/agents/ui/popover";
import { Select } from "@/components/agents/ui/select";
import { SlidingThumb } from "@/components/agents/ui/thumb";
import { Tip } from "@/components/agents/ui/tooltip";
import { useNarrow } from "@/lib/use-narrow";

const views = {
  inbox: { name: "Inbox", icon: Inbox },
  unread: { name: "Unread", icon: Mail },
  done: { name: "Done", icon: CircleCheck },
  changes: { name: "Pull requests", icon: GitPullRequest },
  work: { name: "Issues", icon: CircleDot },
};
export type InboxView = keyof typeof views;
const feeds = ["inbox", "unread", "done"] as const;

const reasons = [
  { value: "", label: "All reasons" },
  { value: "mention", label: "Mentions" },
  { value: "reply", label: "Replies" },
  { value: "assigned", label: "Assigned" },
  { value: "review_requested", label: "Review requests" },
  { value: "released", label: "Releases" },
  { value: "reviewed,landed,closed,failed", label: "Your pull requests" },
  { value: "subscribed", label: "Subscriptions" },
];

const tool = "inline-flex h-7 shrink-0 items-center justify-center gap-1.5 rounded-md px-2 text-[12px] font-medium text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg data-popup-open:bg-fg/[0.06] motion-reduce:transition-none pointer-coarse:h-9";

function Count({ count, badge = false }: { count: number; badge?: boolean }) {
  if (!count) return null;
  return (
    <span className={cn("font-mono text-[11px] font-normal", badge ? "rounded-[5px] bg-panel-2 px-1 text-soft" : "text-muted")}>
      {count > 99 ? "99+" : count}
      {badge && <span className="sr-only"> unread</span>}
    </span>
  );
}

/** The shell's title switches between the inbox and your work. On phones it also holds the
 * three feeds, so the list starts directly under the same bar at every width. */
export function InboxViews({ view, onChange, unread }: { view: InboxView; onChange: (view: InboxView) => void; unread: number }) {
  const narrow = useNarrow();
  const inFeed = view !== "changes" && view !== "work";
  const current = !narrow && inFeed ? "inbox" : view;
  const { name, icon: Icon } = views[current];
  const choice = (v: InboxView) => {
    const { name, icon: Glyph } = views[v];
    return (
      <MenuRadioItem value={v} key={v} closeOnClick>
        <span className="flex items-center gap-2">
          <Glyph className="size-3.5 text-muted" /> {name}
          {v === "unread" && <Count count={unread} />}
        </span>
      </MenuRadioItem>
    );
  };
  return (
    <>
      <Menu>
        <MenuTrigger className="flex h-7 shrink-0 items-center gap-1.5 rounded-md px-1.5 text-[14px] font-[550] tracking-[-0.02em] transition-colors duration-150 hover:bg-fg/[0.06] data-popup-open:bg-fg/[0.06] motion-reduce:transition-none md:ml-1 md:gap-2 pointer-coarse:h-9">
          <span className="sr-only">Switch view, </span>
          <Icon className="hidden size-4 text-muted md:block" />
          {name}
          <ChevronDown className="size-3.5 text-subtle" />
          {narrow && (view === "inbox" || view === "unread") && <Count count={unread} badge />}
        </MenuTrigger>
        <MenuPopup aria-label="Inbox views" className="w-48">
          <MenuRadioGroup value={current} onValueChange={(v) => onChange(v as InboxView)}>
            {narrow ? feeds.map(choice) : choice("inbox")}
            <MenuSeparator />
            {choice("changes")}
            {choice("work")}
          </MenuRadioGroup>
        </MenuPopup>
      </Menu>
      {inFeed && (
        <span className="hidden items-center gap-2 sm:flex">
          <i aria-hidden className="mx-1.5 h-4 w-px bg-line-2" />
          <span role="group" aria-label="Notifications" className="relative flex items-center gap-0.5">
            <SlidingThumb selector='[aria-pressed="true"]' className="rounded-md bg-fg/[0.07]" />
            {feeds.map((v) => (
              <button
                key={v}
                type="button"
                aria-pressed={view === v}
                onClick={() => onChange(v)}
                className="relative inline-flex h-7 items-center gap-1.5 rounded-md px-2.5 text-[12.5px] font-medium tracking-[-0.01em] whitespace-nowrap text-muted transition-colors duration-150 hover:text-fg aria-pressed:text-fg motion-reduce:transition-none pointer-coarse:h-9"
              >
                {v === "inbox" ? "All" : views[v].name}
                {v === "unread" && <Count count={unread} />}
              </button>
            ))}
          </span>
        </span>
      )}
    </>
  );
}

function Shortcuts() {
  return (
    <Popover>
      <PopoverTrigger aria-label="Inbox shortcuts" title="Inbox shortcuts" className={cn(tool, "max-sm:hidden pointer-coarse:hidden")}>
        <Keyboard className="size-4" />
      </PopoverTrigger>
      <PopoverPopup align="end" className="w-56 flex-col gap-2 p-3">
        <PopoverTitle className="text-[13px] font-medium">Inbox shortcuts</PopoverTitle>
        {[
          ["Next / previous", "J", "K"],
          ["Open", "O", "Enter"],
          ["Mark done", "E"],
          ["Read / unread", "U"],
          ["Mute / unmute", "M"],
        ].map(([label, ...keys]) => (
          <div key={label} className="flex items-center gap-1 text-[12px] text-muted">
            <span className="mr-auto">{label}</span>
            {keys.map((key) => <kbd key={key} className="min-w-5 rounded border border-line-2 bg-fg/[0.03] px-1 text-center font-mono text-[11px] leading-[18px]">{key}</kbd>)}
          </div>
        ))}
      </PopoverPopup>
    </Popover>
  );
}

export function InboxActions({ reason, onReason, markAll, shortcuts }: {
  reason: string;
  onReason: (value: string) => void;
  markAll?: () => void;
  shortcuts: boolean;
}) {
  return (
    <span className="flex shrink-0 items-center gap-0.5">
      <Select
        label="Reason"
        title="Filter by reason"
        placeholder="Filter"
        variant="ghost"
        value={reason || null}
        onChange={onReason}
        options={reasons}
        icon={<ListFilter className="size-4" />}
        className={cn(
          "max-w-40 font-medium focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent motion-reduce:transition-none pointer-coarse:h-9 [&>span:last-child]:hidden",
          reason ? "bg-accent/[0.06] dark:bg-accent/10 *:text-accent hover:*:text-fg data-popup-open:*:text-fg max-lg:max-w-28" : "max-lg:[&>span]:hidden",
        )}
        popupClassName="w-48"
      />
      {markAll && (
        <>
          <i aria-hidden className="mx-1 hidden h-4 w-px bg-line-2 sm:block" />
          <Tip label="Mark all read" side="bottom">
            <button type="button" aria-label="Mark all read" onClick={markAll} className={tool}>
              <CheckCheck className="size-4" />
            </button>
          </Tip>
        </>
      )}
      <EmailMenu />
      {shortcuts && <Shortcuts />}
    </span>
  );
}

const levels: { value: EmailLevel; name: string; hint: string }[] = [
  { value: "participating", name: "What I take part in", hint: "Mentions, review requests, assignments, replies, your pull requests" },
  { value: "all", name: "Everything in my inbox", hint: "Also what you subscribed to, and releases you watch" },
  { value: "off", name: "Nothing", hint: "Your inbox keeps it all" },
];

/** What of the inbox reaches the person's email (GitHub's notification emails): one mail a pull
 *  request or issue a minute, to their own address. Hidden where mail doesn't go out. */
function EmailMenu() {
  const [setting, setSetting] = useState<EmailSetting | null>(null);
  useEffect(() => {
    let alive = true;
    codeApi.myEmail().then((s) => alive && setSetting(s), () => {});
    return () => {
      alive = false;
    };
  }, []);
  if (!setting?.available) return null;
  const choose = (level: EmailLevel) => {
    const was = setting;
    setSetting({ ...setting, level });
    codeApi.setMyEmail(level).then(setSetting, (e) => {
      setSetting(was);
      noticeFailed("Your email setting wasn't saved", e);
    });
  };
  return (
    <Menu>
      <MenuTrigger aria-label="Email" title="Email" className={cn(tool, setting.level === "off" && "text-subtle")}>
        <AtSign className="size-4" />
      </MenuTrigger>
      <MenuPopup aria-label="Email" align="end" className="w-72">
        <MenuGroup>
          <MenuGroupLabel>Email me about</MenuGroupLabel>
          <MenuRadioGroup value={setting.level} onValueChange={(v) => choose(v as EmailLevel)}>
            {levels.map((l) => (
              <MenuRadioItem key={l.value} value={l.value} closeOnClick>
                <span className="flex flex-col">
                  <span>{l.name}</span>
                  <span className="text-[11.5px] text-subtle">{l.hint}</span>
                </span>
              </MenuRadioItem>
            ))}
          </MenuRadioGroup>
        </MenuGroup>
      </MenuPopup>
    </Menu>
  );
}
