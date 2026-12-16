"use client";

import * as React from "react";
import * as DropdownMenuPrimitive from "@radix-ui/react-dropdown-menu";
import { Check, ChevronRight } from "lucide-react";

import { cn } from "@/lib/utils";

const DropdownMenu = DropdownMenuPrimitive.Root;
const DropdownMenuTrigger = DropdownMenuPrimitive.Trigger;
const DropdownMenuGroup = DropdownMenuPrimitive.Group;
const DropdownMenuRadioGroup = DropdownMenuPrimitive.RadioGroup;

function DropdownMenuContent({
  className,
  sideOffset = 6,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Content>) {
  return (
    <DropdownMenuPrimitive.Portal>
      <DropdownMenuPrimitive.Content
        data-slot="dropdown-menu-content"
        sideOffset={sideOffset}
        className={cn(
          "z-50 min-w-[12rem] max-w-[calc(100vw-1.5rem)] overflow-hidden overscroll-contain rounded-lg border border-border bg-popover p-1 text-popover-foreground shadow-md",
          "data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95",
          "data-[side=bottom]:slide-in-from-top-1 data-[side=top]:slide-in-from-bottom-1",
          className,
        )}
        {...props}
      />
    </DropdownMenuPrimitive.Portal>
  );
}

function DropdownMenuItem({
  className,
  inset,
  variant = "default",
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Item> & {
  inset?: boolean;
  variant?: "default" | "destructive";
}) {
  return (
    <DropdownMenuPrimitive.Item
      data-slot="dropdown-menu-item"
      data-variant={variant}
      className={cn(
        "relative flex cursor-pointer select-none items-center gap-2 rounded-md px-2 py-1.5 text-sm outline-none transition-colors pointer-coarse:min-h-11",
        "focus:bg-accent focus:text-accent-foreground",
        "data-[disabled]:pointer-events-none data-[disabled]:opacity-50",
        "data-[variant=destructive]:text-destructive data-[variant=destructive]:focus:bg-destructive/10",
        "[&_svg]:size-4 [&_svg]:shrink-0",
        inset && "pl-8",
        className,
      )}
      {...props}
    />
  );
}

function DropdownMenuCheckboxItem({
  className,
  children,
  checked,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.CheckboxItem>) {
  return (
    <DropdownMenuPrimitive.CheckboxItem
      className={cn(
        "relative flex cursor-pointer select-none items-center gap-2 rounded-md py-1.5 pl-8 pr-2 text-sm outline-none transition-colors pointer-coarse:min-h-11 focus:bg-accent focus:text-accent-foreground data-[disabled]:pointer-events-none data-[disabled]:opacity-50",
        className,
      )}
      checked={checked}
      {...props}
    >
      <span className="absolute left-2 flex size-4 items-center justify-center">
        <DropdownMenuPrimitive.ItemIndicator>
          <Check className="size-4" aria-hidden />
        </DropdownMenuPrimitive.ItemIndicator>
      </span>
      {children}
    </DropdownMenuPrimitive.CheckboxItem>
  );
}

function DropdownMenuLabel({
  className,
  inset,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Label> & { inset?: boolean }) {
  return (
    <DropdownMenuPrimitive.Label
      className={cn("px-2 py-1.5 text-xs font-medium text-muted-foreground", inset && "pl-8", className)}
      {...props}
    />
  );
}

// Radix が進行方向と submenu の位置から一時的な猶予領域を作る。
// 領域内の別トリガーでマウスが止まったときだけ、次の pointermove を待たず切り替える。
const SUBMENU_DWELL_MS = 350;
const MENU_CONTENT_SELECTOR = '[data-slot="dropdown-menu-content"], [data-slot="dropdown-menu-sub-content"]';
const OpenSubmenu = React.createContext<(() => void) | null>(null);

function DropdownMenuSub({
  open,
  defaultOpen = false,
  onOpenChange,
  children,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Sub>) {
  const [uncontrolledOpen, setUncontrolledOpen] = React.useState(defaultOpen);
  const changeOpen = React.useCallback((next: boolean) => {
    if (open === undefined) setUncontrolledOpen(next);
    onOpenChange?.(next);
  }, [open, onOpenChange]);
  const requestOpen = React.useCallback(() => changeOpen(true), [changeOpen]);
  return (
    <DropdownMenuPrimitive.Sub {...props} open={open ?? uncontrolledOpen} onOpenChange={changeOpen}>
      <OpenSubmenu.Provider value={requestOpen}>{children}</OpenSubmenu.Provider>
    </DropdownMenuPrimitive.Sub>
  );
}

function DropdownMenuSubTrigger({
  className,
  inset,
  children,
  onPointerMove,
  onPointerLeave,
  onPointerDown,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.SubTrigger> & { inset?: boolean }) {
  const requestOpen = React.useContext(OpenSubmenu);
  const dwell = React.useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const cancelDwell = React.useCallback(() => {
    clearTimeout(dwell.current);
    dwell.current = undefined;
  }, []);
  React.useEffect(() => cancelDwell, [cancelDwell, requestOpen]);

  return (
    <DropdownMenuPrimitive.SubTrigger
      data-slot="dropdown-menu-sub-trigger"
      onPointerMove={(event) => {
        onPointerMove?.(event);
        cancelDwell();
        if (event.defaultPrevented || event.pointerType !== "mouse" || props.disabled || !requestOpen) return;
        const trigger = event.currentTarget;
        if (trigger.getAttribute("aria-expanded") !== "false") return;
        const menu = trigger.closest(MENU_CONTENT_SELECTOR);
        const sibling = Array.from(menu?.querySelectorAll<HTMLElement>(
          '[data-slot="dropdown-menu-sub-trigger"][aria-expanded="true"]',
        ) ?? []).find((item) => item.closest(MENU_CONTENT_SELECTOR) === menu);
        if (!sibling) return;
        const doc = trigger.ownerDocument;
        const active = doc.activeElement;
        const { clientX, clientY } = event;
        dwell.current = setTimeout(() => {
          dwell.current = undefined;
          if (
            !trigger.isConnected || menu?.getAttribute("data-state") !== "open" ||
            trigger.hasAttribute("data-disabled") || trigger.getAttribute("aria-expanded") !== "false" ||
            sibling.getAttribute("aria-expanded") !== "true" || doc.activeElement !== active ||
            !trigger.contains(doc.elementFromPoint(clientX, clientY))
          ) return;
          trigger.focus({ preventScroll: true });
          requestOpen();
        }, SUBMENU_DWELL_MS);
      }}
      onPointerLeave={(event) => {
        cancelDwell();
        onPointerLeave?.(event);
      }}
      onPointerDown={(event) => {
        cancelDwell();
        onPointerDown?.(event);
      }}
      className={cn(
        "relative flex cursor-pointer select-none items-center gap-2 rounded-md px-2 py-1.5 text-sm outline-none transition-colors pointer-coarse:min-h-11",
        "focus:bg-accent focus:text-accent-foreground data-[state=open]:bg-accent data-[state=open]:text-accent-foreground",
        "data-[disabled]:pointer-events-none data-[disabled]:opacity-50",
        "[&_svg]:size-4 [&_svg]:shrink-0",
        inset && "pl-8",
        className,
      )}
      {...props}
    >
      {children}
      <ChevronRight className="ml-auto size-4 text-muted-foreground" aria-hidden />
    </DropdownMenuPrimitive.SubTrigger>
  );
}

function DropdownMenuSubContent({
  className,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.SubContent>) {
  return (
    <DropdownMenuPrimitive.Portal>
      <DropdownMenuPrimitive.SubContent
        data-slot="dropdown-menu-sub-content"
        sideOffset={4}
        className={cn(
          "z-50 min-w-[10rem] max-w-[calc(100vw-1.5rem)] overflow-hidden overscroll-contain rounded-lg border border-border bg-popover p-1 text-popover-foreground shadow-md",
          "data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95",
          "data-[side=left]:slide-in-from-right-1 data-[side=right]:slide-in-from-left-1",
          className,
        )}
        {...props}
      />
    </DropdownMenuPrimitive.Portal>
  );
}

function DropdownMenuSeparator({
  className,
  ...props
}: React.ComponentProps<typeof DropdownMenuPrimitive.Separator>) {
  return (
    <DropdownMenuPrimitive.Separator
      className={cn("-mx-1 my-1 h-[7px] shiki-dash-x", className)}
      {...props}
    />
  );
}

export {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuGroup,
  DropdownMenuRadioGroup,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuCheckboxItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubTrigger,
  DropdownMenuSubContent,
};
