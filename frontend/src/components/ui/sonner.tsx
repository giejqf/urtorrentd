// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors
// Based on solid-ui (MIT): Copyright (c) 2023 shadcn, Copyright (c) 2023 Stefan E-K.

import { type Component, type ComponentProps, splitProps } from "solid-js";
import { Portal } from "solid-js/web";

import { Toaster as Sonner } from "solid-sonner";

import { appliedTheme } from "~/lib/theme";
import { cn } from "~/lib/utils";

type ToasterProps = ComponentProps<typeof Sonner>;

const MOBILE_OFFSET = {
  bottom: "calc(5.75rem + env(safe-area-inset-bottom))",
  left: "1rem",
  right: "1rem",
} as const;

/** Whether a Kobalte outside-interaction event targeted a toast popup. */
export function fromToast(e: { detail: { originalEvent: Event } }): boolean {
  const target = e.detail.originalEvent.target;
  return target instanceof Element && target.closest("[data-sonner-toaster]") !== null;
}

// Toasts on the popover surface, portaled outside `#root` so modal dialogs
// neither hide them from screen readers nor trap pointer events. Token
// overrides also live unlayered in `app.css` to beat solid-sonner's injected
// stylesheet under Tailwind v4 cascade layers.
const Toaster: Component<ToasterProps> = (props) => {
  const [local, rest] = splitProps(props, [
    "class",
    "style",
    "theme",
    "closeButton",
    "mobileOffset",
    "toastOptions",
  ]);
  return (
    <Portal>
      <Sonner
        theme={local.theme ?? appliedTheme()}
        closeButton={local.closeButton ?? true}
        mobileOffset={local.mobileOffset ?? MOBILE_OFFSET}
        class={cn("toaster group", local.class)}
        style={{
          "--normal-bg": "var(--popover)",
          "--normal-text": "var(--popover-foreground)",
          "--normal-border": "var(--border)",
          "--normal-bg-hover": "var(--accent)",
          "--normal-border-hover": "var(--border-strong)",
          "--border-radius": "var(--radius-lg)",
          ...local.style,
        }}
        toastOptions={{
          ...local.toastOptions,
          classes: {
            toast: "group toast",
            title: "group-[.toast]:font-medium",
            description: "group-[.toast]:text-sm group-[.toast]:text-muted-foreground",
            actionButton: "group-[.toast]:bg-primary group-[.toast]:text-primary-foreground",
            cancelButton: "group-[.toast]:bg-muted group-[.toast]:text-muted-foreground",
            ...local.toastOptions?.classes,
          },
        }}
        {...rest}
      />
    </Portal>
  );
};

export { Toaster };
