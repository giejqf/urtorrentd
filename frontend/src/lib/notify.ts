// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

// Browser notifications when a download finishes: the viewer's opt-in
// (kept with the look, lib/theme.ts), and the browser's permission, which
// only a secure page (HTTPS or localhost) can ask for.

import { createRoot, createSignal } from "solid-js";

import type { Schemas } from "~/api/client";

import { notifyChoice } from "./theme";

export type NotifyPermission = NotificationPermission | "unsupported";

/** Whether this browser can show notifications for this page at all. */
export function canNotify(): boolean {
  return typeof window !== "undefined" && window.isSecureContext && "Notification" in window;
}

function readPermission(): NotifyPermission {
  return canNotify() ? Notification.permission : "unsupported";
}

interface PermState {
  get: () => NotifyPermission;
  refresh: () => void;
}

let permState: PermState | undefined;
function perm(): PermState {
  permState ??= createRoot(() => {
    const [get, set] = createSignal<NotifyPermission>(readPermission());
    const refresh = () => set(readPermission());
    if (typeof window !== "undefined") {
      window.addEventListener("focus", refresh);
      if (typeof document !== "undefined") {
        document.addEventListener("visibilitychange", refresh);
      }
      void navigator.permissions
        ?.query({ name: "notifications" })
        .then((status) => {
          status.addEventListener("change", refresh);
        })
        .catch(() => undefined);
    }
    return { get, refresh };
  });
  return permState;
}

/** Reactive permission state for this browser. */
export function notifyPermission(): NotifyPermission {
  return perm().get();
}

/** Refresh the cached browser permission (e.g. when opening the menu). */
export function refreshNotifyPermission(): void {
  perm().refresh();
}

/** Whether notifications are both chosen and allowed in this browser. */
export function notifyActive(): boolean {
  return canNotify() && notifyChoice() === "on" && notifyPermission() === "granted";
}

/** Ask the browser for notification permission; returns the resulting state. */
export async function askToNotify(): Promise<NotifyPermission> {
  if (!canNotify()) {
    perm().refresh();
    return "unsupported";
  }
  if (Notification.permission === "granted") {
    perm().refresh();
    return "granted";
  }
  try {
    const result = await Notification.requestPermission();
    perm().refresh();
    return result;
  } catch {
    perm().refresh();
    return readPermission();
  }
}

/** Tell the viewer, when chosen and allowed, that these finished. */
export function notifyFinished(
  done: readonly Schemas["TorrentSummary"][],
  onOpen?: (hash: string) => void,
): void {
  if (done.length === 0 || notifyChoice() !== "on" || !canNotify()) return;
  if (Notification.permission !== "granted") return;
  for (const t of done.slice(0, 5)) {
    try {
      // The name is text in a system notification, never markup.
      const n = new Notification("Download finished", { body: t.name, tag: t.hash });
      n.onclick = () => {
        window.focus();
        onOpen?.(t.hash);
        n.close?.();
      };
    } catch {
      // Mobile browsers (e.g. Android Chrome) throw on `new Notification(...)`
      // outside a service worker; never break the live stream handler.
      return;
    }
  }
  if (done.length > 5) {
    try {
      const n = new Notification("Downloads finished", {
        body: `and ${done.length - 5} more`,
        tag: "urtorrentd-finished-more",
      });
      n.onclick = () => {
        window.focus();
        n.close?.();
      };
    } catch {
      // Same mobile constructor guard as above.
    }
  }
}
