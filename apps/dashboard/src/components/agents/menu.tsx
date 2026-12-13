import { useState, type ReactNode } from "react";
import { Menu as Root, MenuItem as Item, MenuPopup, MenuSub, MenuSubPopup, MenuSubTrigger, MenuTrigger } from "./ui/menu";

export interface MenuItem {
  label: string;
  icon?: ReactNode;
  onSelect: () => void;
  disabled?: boolean;
  danger?: boolean;
  /** Ask once more before `onSelect` ("Delete" → "Delete thread?"). */
  confirm?: string;
  line?: string;
  /** A submenu of these in place of `onSelect` ("Connect to…" → each access card). */
  items?: { label: string; hint?: string; /** A second line under it: what it is, or why it's off. */ line?: string; disabled?: boolean; onSelect: () => void }[];
  /** A quiet line under the submenu's choices or the confirmation. */
  note?: string;
}

/**
 * A small menu under its trigger, on the agents' Base UI menu (`ui/menu.tsx`): portalled, so a
 * scrolling strip (the views bar) or a stacked header never clips it or takes its taps; arrow
 * keys, Home/End and typing move through it; it closes on a pick, a click outside or Escape.
 */
export function Menu({
  trigger,
  label,
  items,
  align = "end",
  className = "",
  triggerClassName,
}: {
  trigger: ReactNode;
  label: string;
  items: (MenuItem | null | false)[];
  align?: "start" | "end";
  className?: string;
  /** In place of the icon button's own look (a name that opens the menu). */
  triggerClassName?: string;
}) {
  const [open, setOpen] = useState(false);
  const [armed, setArmed] = useState<string | null>(null);
  const shown = items.filter((i): i is MenuItem => !!i);
  return (
    <span className={`relative inline-flex ${className}`} data-nodrag>
      <Root
        open={open}
        onOpenChange={(o) => {
          setOpen(o);
          // Disarmed as it opens, not as it closes: "Delete thread?" turned back into "Delete" while the menu faded.
          if (o) setArmed(null);
        }}
      >
        <MenuTrigger
          aria-label={label}
          title={label}
          className={`${triggerClassName ?? "grid size-7 place-items-center rounded-md text-subtle hover:bg-fg/[0.07]"} transition-colors duration-150 hover:text-fg ${open ? "bg-fg/[0.07] text-fg" : ""}`}
        >
          {trigger}
        </MenuTrigger>
        <MenuPopup aria-label={label} align={align} sideOffset={6} className="min-w-48">
          {shown.map((i) => {
            if (i.items)
              return (
                <MenuSub key={i.label}>
                  <MenuSubTrigger disabled={i.disabled || !i.items.length}>
                    <span className="grid size-3.5 place-items-center text-muted [&>svg]:size-3.5 [&>svg]:stroke-[1.75]">{i.icon}</span>
                    {i.label}
                  </MenuSubTrigger>
                  <MenuSubPopup aria-label={i.label} className="min-w-48 max-w-72">
                    {i.items.map((s) => (
                      <Item key={s.label} disabled={s.disabled} onClick={s.onSelect} className={s.line ? "items-start py-1.5" : undefined}>
                        {s.line ? (
                          <span className="min-w-0 flex-1">
                            <span className="block truncate">{s.label}</span>
                            <span className="block text-[11.5px] leading-snug text-subtle">{s.line}</span>
                          </span>
                        ) : (
                          <span className="min-w-0 flex-1 truncate">{s.label}</span>
                        )}
                        {s.hint && <span className="ms-3 shrink-0 font-mono text-[10.5px] tracking-[0.04em] text-subtle uppercase">{s.hint}</span>}
                      </Item>
                    ))}
                    {i.note && <p className="mt-1 border-t border-line px-2 pt-1.5 pb-1 text-[11.5px] leading-snug text-subtle">{i.note}</p>}
                  </MenuSubPopup>
                </MenuSub>
              );
            const asking = armed === i.label;
            const label = asking ? i.confirm : i.label;
            const line = asking ? i.note : i.line;
            return (
              <Item
                key={i.label}
                aria-label={line ? label : undefined}
                aria-description={line}
                disabled={i.disabled}
                variant={i.danger ? "destructive" : "default"}
                closeOnClick={!i.confirm || asking}
                onClick={() => {
                  if (i.confirm && !asking) return setArmed(i.label);
                  i.onSelect();
                }}
              >
                <span className={`grid size-3.5 place-items-center [&>svg]:size-3.5 [&>svg]:stroke-[1.75] ${i.danger ? "" : "text-muted"}`}>{i.icon}</span>
                {line ? (
                  <span className="max-w-52 whitespace-normal">
                    {label}
                    <span className="block text-[11.5px] leading-snug text-subtle">{line}</span>
                  </span>
                ) : label}
              </Item>
            );
          })}
        </MenuPopup>
      </Root>
    </span>
  );
}
