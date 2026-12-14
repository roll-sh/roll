/** Ported from T3 Code's `components/ui/popover.tsx` (MIT), in roll's colours. */

import { Popover as PopoverPrimitive } from "@base-ui/react/popover";
import { cn, mergeClass, glass, popupMotion } from "./cn";
import { useLayer } from "./layer";

export const Popover = PopoverPrimitive.Root;
export const PopoverTrigger = PopoverPrimitive.Trigger;
export const PopoverClose = PopoverPrimitive.Close;
export const PopoverTitle = PopoverPrimitive.Title;

export function PopoverPopup({
  children,
  className,
  side = "bottom",
  align = "center",
  sideOffset = 4,
  alignOffset = 0,
  anchor,
  positionMethod,
  collisionAvoidance,
  collisionBoundary,
  ...props
}: PopoverPrimitive.Popup.Props & {
  side?: PopoverPrimitive.Positioner.Props["side"];
  align?: PopoverPrimitive.Positioner.Props["align"];
  sideOffset?: PopoverPrimitive.Positioner.Props["sideOffset"];
  alignOffset?: PopoverPrimitive.Positioner.Props["alignOffset"];
  anchor?: PopoverPrimitive.Positioner.Props["anchor"];
  positionMethod?: PopoverPrimitive.Positioner.Props["positionMethod"];
  collisionAvoidance?: PopoverPrimitive.Positioner.Props["collisionAvoidance"];
  collisionBoundary?: PopoverPrimitive.Positioner.Props["collisionBoundary"];
}) {
  const layer = useLayer();
  return (
    <PopoverPrimitive.Portal {...layer}>
      <PopoverPrimitive.Positioner
        className="z-[130]"
        side={side}
        align={align}
        sideOffset={sideOffset}
        alignOffset={alignOffset}
        anchor={anchor}
        positionMethod={positionMethod}
        collisionPadding={8}
        collisionAvoidance={collisionAvoidance}
        collisionBoundary={collisionBoundary}
      >
        <PopoverPrimitive.Popup
          className={mergeClass(cn("relative flex max-h-(--available-height) max-w-(--available-width) rounded-lg text-fg outline-none [-webkit-app-region:no-drag]", glass, popupMotion), className)}
          {...props}
        >
          {children}
        </PopoverPrimitive.Popup>
      </PopoverPrimitive.Positioner>
    </PopoverPrimitive.Portal>
  );
}
