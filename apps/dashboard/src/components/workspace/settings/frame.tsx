import { useContext, useEffect, useLayoutEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { ArrowLeft } from "lucide-react";
import { ShellMenu } from "@/components/shell-context";
import { keyTaken } from "@/lib/opened";
import type { WorkspaceProject } from "@/lib/workspace-api";
import type { Address } from "../../resource/address";
import { canvasOf } from "../../resource/calm";
import { usePanel } from "../../resource/coming";
import { ProjectIcon } from "../project-icon";
import { losesOnce } from "../../resource/once";
import { closeSettings } from "./open";
import "../../resource/resource.css";
import "./settings.css";

type Props = { address: Address; project: WorkspaceProject; /** It's on its way out. */ leaving?: boolean; children?: ReactNode };

/** The page the project's settings are on, over whatever is open and its bar. In the canvas's first load, so it stands before what's in it is here. */
export function SettingsFrame(props: Props) {
  const [panel, find] = usePanel();
  return (
    <>
      <i hidden ref={find} />
      {panel && createPortal(<Frame {...props} panel={panel} />, panel)}
    </>
  );
}

function Frame({ address, project, leaving, children, panel }: Props & { panel: Element }) {
  const page = useRef<HTMLDivElement>(null);
  const menu = useContext(ShellMenu);
  useCover(page, panel, !leaving);
  const close = () => closeSettings(address);
  useEffect(() => {
    if (leaving) return;
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // A field that had no use for it is left first, with what was typed.
      const field = !e.defaultPrevented && (e.target as HTMLElement).closest(".ps-page :is(input, textarea)");
      if (field) return e.preventDefault(), page.current!.focus({ preventScroll: true });
      if (keyTaken(e)) return;
      e.preventDefault();
      if (!losesOnce(e, page.current)) closeSettings(address);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [address, leaving]);
  return (
    <div className="rp-page ps-page" ref={page} tabIndex={-1} role="region" aria-label={`Settings of ${project.name}`} data-leaving={leaving || undefined} aria-busy={!children || undefined}>
      <div className="rp-ground" />
      <div className="rp-head" data-titlebar>
        <i className="rp-rule" />
        <span className="rp-menu">{menu}</span>
        <button type="button" className="rp-back" onClick={close} title={`Back to ${project.name} (Esc)`} aria-label={`Back to ${project.name}`}>
          <ArrowLeft />
          <span>{project.name}</span>
        </button>
        <span className="rp-slash">/</span>
        <div className="rp-title">
          <ProjectIcon project={project} className="size-7" />
          <div>
            <strong>Settings</strong>
          </div>
        </div>
      </div>
      <div className="rp-room">
        <div className="rp-body">{children}</div>
      </div>
    </div>
  );
}

/** While it's open the keyboard can't get to what's under it, and nothing there works or moves. Closed, whoever opened it has the keyboard again. */
function useCover(page: { current: HTMLDivElement | null }, panel: Element, open: boolean) {
  const had = useRef<HTMLElement | null>(null);
  useLayoutEffect(() => {
    if (!open) return;
    const from = document.activeElement as HTMLElement | null;
    if (!page.current!.contains(from)) had.current = from;
    const under = [...panel.children].filter((el): el is HTMLElement => el !== page.current && el instanceof HTMLElement && !el.inert);
    under.forEach((el) => (el.inert = true));
    const canvas = canvasOf();
    canvas?.setAttribute("data-covered", "");
    const id = setTimeout(() => canvas?.style.setProperty("content-visibility", "hidden"), 240);
    page.current!.focus({ preventScroll: true });
    return () => {
      clearTimeout(id);
      under.forEach((el) => (el.inert = false));
      canvas?.removeAttribute("data-covered");
      canvas?.style.removeProperty("content-visibility");
      // Once React is done, which puts the focus back to where it was before this.
      queueMicrotask(() => {
        const at = document.activeElement;
        if (at && at !== document.body && !at.closest(".ps-page")) return;
        // From a menu, that's the button that opened it.
        const back = had.current?.isConnected && panel.contains(had.current) ? had.current : panel.querySelector<HTMLElement>("[data-more]");
        back?.focus({ preventScroll: true });
      });
    };
  }, [open, page, panel]);
}
