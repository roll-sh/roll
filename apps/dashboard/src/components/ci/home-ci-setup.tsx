import { useLocation, useNavigate } from "@tanstack/react-router";
import { useCallback, useRef } from "react";
import { MakeDialog } from "../workspace/make-dialog";
import { CiSetup } from "./ci-setup";

/** The setup over Home, for as long as the address asks for it. */
export function HomeCiSetup({ owners }: { owners: readonly string[] }) {
  const open = useLocation({ select: (l) => "ci" in (l.search as object) });
  const navigate = useNavigate();
  const close = useCallback(() => {
    const rest = new URLSearchParams(window.location.search);
    rest.delete("ci");
    void navigate({ href: window.location.pathname + (rest.size ? `?${rest}` : ""), replace: true });
  }, [navigate]);
  // As it closes the address says nothing of it any more.
  const shown = useRef(owners);
  if (open) shown.current = owners;
  return (
    <MakeDialog open={open} label="CI" onClose={close}>
      <CiSetup owners={shown.current} returnTo="/dashboard?ci" onClose={close} />
    </MakeDialog>
  );
}
