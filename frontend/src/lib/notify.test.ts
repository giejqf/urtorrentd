// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

import { afterEach, describe, expect, it, vi } from "vitest";

import { torrent } from "~/test/fixtures";

import {
  askToNotify,
  canNotify,
  notifyActive,
  notifyFinished,
  refreshNotifyPermission,
} from "./notify";

let choice: "on" | "off" = "on";
vi.mock("./theme", () => ({
  notifyChoice: () => choice,
}));

interface Recorded {
  title: string;
  body?: string;
  tag?: string;
  onclick: (() => void) | null;
  closed: boolean;
}

function stubBrowser(opts: {
  secure?: boolean;
  permission?: NotificationPermission;
  requestResult?: NotificationPermission;
  throwOnConstruct?: boolean;
  hasNotification?: boolean;
}) {
  const created: Recorded[] = [];
  const focus = vi.fn();
  class FakeNotification {
    static permission: NotificationPermission = opts.permission ?? "granted";
    static requestPermission = vi.fn(async () => {
      const next = opts.requestResult ?? FakeNotification.permission;
      FakeNotification.permission = next;
      return next;
    });
    private readonly rec: Recorded;
    constructor(title: string, init?: { body?: string; tag?: string }) {
      if (opts.throwOnConstruct) throw new TypeError("Illegal constructor");
      this.rec = {
        title,
        body: init?.body,
        tag: init?.tag,
        onclick: null,
        closed: false,
      };
      created.push(this.rec);
    }
    get onclick() {
      return this.rec.onclick;
    }
    set onclick(fn: (() => void) | null) {
      this.rec.onclick = fn;
    }
    close() {
      this.rec.closed = true;
    }
  }
  const win: Record<string, unknown> = {
    isSecureContext: opts.secure ?? true,
    focus,
    addEventListener: vi.fn(),
  };
  if (opts.hasNotification ?? true) {
    win.Notification = FakeNotification;
    vi.stubGlobal("Notification", FakeNotification);
  }
  vi.stubGlobal("window", win);
  vi.stubGlobal("navigator", {});
  return { created, focus, FakeNotification };
}

afterEach(() => {
  choice = "on";
  vi.unstubAllGlobals();
});

describe("notify", () => {
  it("reports support only in secure contexts with Notification", () => {
    stubBrowser({ secure: false });
    expect(canNotify()).toBe(false);
    stubBrowser({ secure: true, hasNotification: false });
    expect(canNotify()).toBe(false);
    stubBrowser({ secure: true, hasNotification: true });
    expect(canNotify()).toBe(true);
  });

  it("distinguishes granted, default and denied permission requests", async () => {
    stubBrowser({ permission: "default", requestResult: "default" });
    expect(await askToNotify()).toBe("default");

    stubBrowser({ permission: "default", requestResult: "denied" });
    expect(await askToNotify()).toBe("denied");

    stubBrowser({ permission: "default", requestResult: "granted" });
    expect(await askToNotify()).toBe("granted");
    expect(notifyActive()).toBe(true);

    stubBrowser({ permission: "denied" });
    refreshNotifyPermission();
    expect(notifyActive()).toBe(false);
  });

  it("focuses and opens the torrent when a notification is clicked", () => {
    const { created, focus } = stubBrowser({ permission: "granted" });
    const opened: string[] = [];
    const hash = "a".repeat(40);
    notifyFinished([torrent({ hash, name: "debian.iso" })], (h) => opened.push(h));
    expect(created).toHaveLength(1);
    expect(created[0]?.title).toBe("Download finished");
    expect(created[0]?.body).toBe("debian.iso");
    expect(created[0]?.tag).toBe(hash);

    created[0]?.onclick?.();
    expect(focus).toHaveBeenCalledOnce();
    expect(opened).toEqual([hash]);
    expect(created[0]?.closed).toBe(true);
  });

  it("batches more than five completions with a shared overflow tag", () => {
    const { created } = stubBrowser({ permission: "granted" });
    const list = Array.from({ length: 7 }, (_, i) =>
      torrent({ hash: String(i).repeat(40), name: `file-${i}` }),
    );
    notifyFinished(list);
    expect(created).toHaveLength(6);
    expect(created[5]?.title).toBe("Downloads finished");
    expect(created[5]?.body).toBe("and 2 more");
    expect(created[5]?.tag).toBe("urtorrentd-finished-more");
  });

  it("does nothing when opted out, denied, or constructor throws", () => {
    const { created } = stubBrowser({ permission: "granted" });
    choice = "off";
    notifyFinished([torrent({ hash: "a".repeat(40), name: "x" })]);
    expect(created).toHaveLength(0);

    choice = "on";
    const denied = stubBrowser({ permission: "denied" });
    notifyFinished([torrent({ hash: "a".repeat(40), name: "x" })]);
    expect(denied.created).toHaveLength(0);

    stubBrowser({ permission: "granted", throwOnConstruct: true });
    expect(() => notifyFinished([torrent({ hash: "a".repeat(40), name: "x" })])).not.toThrow();
  });
});
