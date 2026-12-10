// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

// The torrents screen (AGENTS.md 6.3): the list and one torrent's details,
// or with several chosen, the panel and bar that act on all of them.
// Filters, search and the open torrent live in the URL; the list is the
// live store filtered, sorted and grouped in memos (4.3); search uses the
// daemon's matching (4.4).

import { useLocation, useNavigate, useParams, useSearchParams } from "@solidjs/router";
import { createQuery, keepPreviousData } from "@tanstack/solid-query";
import LayoutGrid from "lucide-solid/icons/layout-grid";
import ListFilterIcon from "lucide-solid/icons/list-filter";
import X from "lucide-solid/icons/x";
import Plus from "lucide-solid/icons/plus";
import { createEffect, createMemo, createSignal, For, Match, on, Show, Switch } from "solid-js";

import { api, type Schemas, unwrap } from "~/api/client";
import { PromptDialog } from "~/components/prompt-dialog";
import { Button } from "~/components/ui/button";
import { ContextMenu, ContextMenuTrigger } from "~/components/ui/context-menu";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuGroupLabel,
  DropdownMenuItem,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "~/components/ui/dropdown-menu";
import { Sheet, SheetContent, SheetTitle } from "~/components/ui/sheet";
import { Skeleton } from "~/components/ui/skeleton";
import { useLive } from "~/features/shell/live";
import { PageHeader } from "~/features/shell/page-header";
import { useAuth } from "~/features/auth/auth";
import { useShell } from "~/features/shell/protected";
import { type FilterParams, STATUS_LABELS } from "~/features/shell/sidebar";
import { formatCount } from "~/lib/format";
import { FILTERS } from "~/lib/torrent";
import { usePref } from "~/lib/prefs";
import { useNarrow, useWide } from "~/lib/use-wide";
import { cn } from "~/lib/utils";

import { actions, copy, isRunning } from "./actions";
import { BulkPanel, SelectionBar } from "./bulk-panel";
import { DetailPanel } from "./detail-panel";
import { RowMenu } from "./row-menu";
import { TorrentDialogsProvider, useTorrentDialogs } from "./torrent-dialogs";
import { StatusChips, TransferStrip } from "./phone-parts";
import { type SelectMode, TorrentList } from "./torrent-list";
import {
  DEFAULT_DISPLAY,
  type Display,
  type ListFilter,
  countAll,
  listItems,
  matches,
  SORT_KEYS,
  type SortKey,
  sortTorrents,
  type StatusFilter,
  viewTitle,
} from "./view";

type TorrentSummary = Schemas["TorrentSummary"];

const STATUSES = new Set<string>([...FILTERS, "queued"]);

function isDisplay(v: unknown): v is Display {
  if (typeof v !== "object" || v === null) return false;
  const d = v as Record<string, unknown>;
  return (
    typeof d.group === "boolean" &&
    typeof d.reverse === "boolean" &&
    SORT_KEYS.some((k) => k.key === d.sort)
  );
}

function EmptyState(props: { title: string; text: string; action?: () => void; label?: string }) {
  return (
    <div class="flex h-full min-h-60 items-center justify-center p-8">
      <div class="flex max-w-sm flex-col items-center gap-3 text-center">
        <h2 class="m-0 text-md font-semibold">{props.title}</h2>
        <p class="m-0 text-base text-muted-foreground">{props.text}</p>
        <Show when={props.action}>
          <Button variant="outline" size="sm" onClick={() => props.action?.()}>
            {props.label}
          </Button>
        </Show>
      </div>
    </div>
  );
}

function LoadingRows() {
  return (
    <div class="flex flex-col" aria-label="Loading torrents" role="status">
      <For each={Array.from({ length: 8 })}>
        {() => (
          <div class="flex h-10 items-center gap-3 border-b border-row-divider px-4">
            <Skeleton class="size-[18px] rounded-full" />
            <Skeleton class="h-3 w-2/5" />
          </div>
        )}
      </For>
    </div>
  );
}

export default function Torrents() {
  const params = useParams<{ hash?: string }>();
  const navigate = useNavigate();
  const location = useLocation();
  return (
    <TorrentDialogsProvider
      onRemoved={(gone) => {
        if (params.hash && gone.includes(params.hash))
          navigate(`/torrents${location.search}`, { scroll: false });
      }}
    >
      <Screen />
    </TorrentDialogsProvider>
  );
}

function Screen() {
  const live = useLive();
  const dialogs = useTorrentDialogs();
  const params = useParams<{ hash?: string }>();
  const [search, setSearch] = useSearchParams<FilterParams>();
  const navigate = useNavigate();
  const location = useLocation();
  const wide = useWide();
  const narrow = useNarrow();
  const [display, setDisplay] = usePref("torrents.display", DEFAULT_DISPLAY, isDisplay);
  const shell = useShell();
  const auth = useAuth();
  const [prompt, setPrompt] = createSignal<"category" | "tag" | null>(null);

  // The daemon's search: which info-hashes match (AGENTS.md 4.4).
  const q = () => search.q?.trim() ?? "";
  const found = createQuery(() => ({
    queryKey: ["torrents", "search", q()],
    queryFn: async () =>
      new Set(
        await unwrap(api.GET("/api/v1/torrents/hashes", { params: { query: { search: q() } } })),
      ),
    enabled: q() !== "",
    refetchInterval: 5_000,
    placeholderData: keepPreviousData,
  }));

  const filter = createMemo<ListFilter>(() => ({
    status: STATUSES.has(search.status ?? "") ? (search.status as StatusFilter) : "all",
    category: search.category ?? null,
    tag: search.tag ?? null,
    tracker: search.tracker ?? null,
    search: q() === "" ? null : (found.data ?? new Set<string>()),
  }));
  const filtered = () =>
    filter().status !== "all" ||
    filter().category !== null ||
    filter().tag !== null ||
    filter().tracker !== null ||
    filter().search !== null;
  const visible = createMemo(() =>
    sortTorrents(
      live.torrents().filter((t) => matches(t, filter())),
      display(),
    ),
  );
  const items = createMemo(() => listItems(visible(), display().group));
  /** The torrents in the order they show (grouped or not). */
  const order = createMemo(() => items().flatMap((i) => (i.kind === "torrent" ? [i.hash] : [])));

  // Selection: the open torrent (in the URL) and the others picked with it.
  const focus = () => (params.hash && live.state.torrents[params.hash] ? params.hash : null);
  const focused = (): TorrentSummary | null => {
    const h = focus();
    return h ? (live.state.torrents[h] ?? null) : null;
  };
  const [picked, setPicked] = createSignal<ReadonlySet<string>>(new Set());
  let anchor: string | null = null;
  const selection = createMemo<ReadonlySet<string>>(() => {
    const s = new Set([...picked()].filter((h) => live.state.torrents[h]));
    const f = focus();
    if (f) s.add(f);
    return s;
  });
  // A torrent opened alone (a plain click) is picked once the URL says so:
  // picking it first would show two chosen, and the panel's unsaved
  // options would go before the question about leaving them.
  let pendingOne: string | null = null;
  createEffect(
    on(
      () => params.hash,
      (h) => {
        if (h && (h === pendingOne || !picked().has(h))) {
          setPicked(new Set([h]));
          anchor = h;
        }
        pendingOne = null;
      },
    ),
  );

  const open = (hash: string | null) =>
    navigate(`/torrents${hash ? `/${hash}` : ""}${location.search}`, { scroll: false });

  const select = (hash: string, mode: SelectMode) => {
    if (mode === "toggle") {
      pendingOne = null;
      const next = new Set(selection());
      if (next.has(hash)) {
        next.delete(hash);
        setPicked(next);
        if (focus() === hash) open([...next][0] ?? null);
        return;
      }
      next.add(hash);
      setPicked(next);
    } else if (mode === "range" && anchor && order().includes(anchor)) {
      pendingOne = null;
      const ends = [order().indexOf(anchor), order().indexOf(hash)].sort((x, y) => x - y);
      const from = ends[0] ?? 0;
      setPicked(new Set(order().slice(from, (ends[1] ?? from) + 1)));
      open(hash);
      return;
    } else if (hash === focus()) {
      pendingOne = null;
      setPicked(new Set([hash]));
    } else {
      pendingOne = hash;
      open(hash);
      return;
    }
    anchor = hash;
    open(hash);
  };

  const move = (delta: number, extend: boolean) => {
    const list = order();
    if (list.length === 0) return;
    const at = focus() ? list.indexOf(focus() as string) : -1;
    const next = list[Math.min(Math.max(at + delta, 0), list.length - 1)];
    if (next) select(next, extend ? "range" : "one");
  };

  const chosen = () => [...selection()];
  const toggleRun = () => {
    const hashes = chosen();
    if (hashes.length === 0) return;
    const anyRunning = hashes.some((h) => {
      const t = live.state.torrents[h];
      return t ? isRunning(t) : false;
    });
    void (anyRunning ? actions.stop(hashes) : actions.start(hashes));
  };

  const clear = () => {
    setPicked(new Set<string>());
    open(null);
  };
  const copyMagnets = () => {
    const text = chosen()
      .map((h) => live.state.torrents[h]?.magnet_uri ?? "")
      .filter((m) => m !== "")
      .join("\n");
    if (text === "") return;
    void copy(text, selection().size === 1 ? "Magnet link" : "Magnet links");
  };

  // The keys the context menu shows (S, ⇧F, R, A, L, M, ⌘C, ⌫) and the list's own.
  const onKey = (e: KeyboardEvent) => {
    if (e.altKey) return;
    const key = e.key;
    const mod = e.metaKey || e.ctrlKey;
    const hashes = chosen();
    if (key === "ArrowDown" || (key === "j" && !mod)) move(1, e.shiftKey);
    else if (key === "ArrowUp" || (key === "k" && !mod)) move(-1, e.shiftKey);
    else if (key === "Home") move(-order().length, e.shiftKey);
    else if (key === "End") move(order().length, e.shiftKey);
    else if (key === " " || (key === "s" && !mod)) toggleRun();
    else if (key === "F" && e.shiftKey && !mod && hashes.length > 0)
      void actions.forceStart(hashes, true);
    else if (key === "r" && !mod && hashes.length > 0) void actions.recheck(hashes);
    else if (key === "a" && !mod && hashes.length > 0) void actions.reannounce(hashes);
    else if (key === "l" && !mod && hashes.length > 0) dialogs.shareLimits(hashes);
    else if (key === "m" && !mod && hashes.length > 0) dialogs.move(hashes);
    else if (key === "c" && mod && hashes.length > 0) copyMagnets();
    else if ((key === "Delete" || key === "Backspace") && hashes.length > 0) dialogs.remove(hashes);
    else if (key === "Escape") clear();
    else if (key === "a" && mod) setPicked(new Set(order()));
    else return;
    e.preventDefault();
  };

  const labels = STATUS_LABELS as Record<StatusFilter, string>;
  const title = () => viewTitle(filter(), labels, q());

  const clearFilters = () =>
    setSearch({
      status: undefined,
      category: undefined,
      tag: undefined,
      tracker: undefined,
      q: undefined,
    });
  const filterItems = () => (
    <>
      <DropdownMenuGroup>
        <DropdownMenuGroupLabel>Status</DropdownMenuGroupLabel>
        <DropdownMenuRadioGroup
          value={filter().status}
          onChange={(v) => setSearch({ status: v === "all" ? undefined : v })}
        >
          <For each={[...FILTERS, "queued" as const]}>
            {(s) => <DropdownMenuRadioItem value={s}>{labels[s]}</DropdownMenuRadioItem>}
          </For>
        </DropdownMenuRadioGroup>
      </DropdownMenuGroup>
      <DropdownMenuSeparator />
      <DropdownMenuItem disabled={!filtered()} onSelect={clearFilters}>
        Clear every filter
      </DropdownMenuItem>
    </>
  );
  const displayItems = () => (
    <>
      <DropdownMenuCheckboxItem
        checked={display().group}
        onChange={(group) => setDisplay({ ...display(), group })}
      >
        Group by state
      </DropdownMenuCheckboxItem>
      <DropdownMenuSeparator />
      <DropdownMenuGroup>
        <DropdownMenuGroupLabel>Sort by</DropdownMenuGroupLabel>
        <DropdownMenuRadioGroup
          value={display().sort}
          onChange={(sort) =>
            setDisplay({
              ...display(),
              sort: sort as SortKey,
              reverse: SORT_KEYS.find((k) => k.key === sort)?.reverse ?? false,
            })
          }
        >
          <For each={SORT_KEYS}>
            {(k) => <DropdownMenuRadioItem value={k.key}>{k.label}</DropdownMenuRadioItem>}
          </For>
        </DropdownMenuRadioGroup>
      </DropdownMenuGroup>
      <DropdownMenuSeparator />
      <DropdownMenuCheckboxItem
        checked={display().reverse}
        onChange={(reverse) => setDisplay({ ...display(), reverse })}
      >
        Descending
      </DropdownMenuCheckboxItem>
    </>
  );
  const instance = () => {
    const a = auth.state();
    return a.kind === "signed-in" ? (a.app.instance_name ?? "urtorrentd") : "urtorrentd";
  };
  const counts = createMemo(() => countAll(live.torrents()));

  // The detail stays mounted (hidden) while several are chosen, so its
  // unsaved options outlast the multi-selection.
  const panel = () => (
    <>
      <Show when={selection().size > 1}>
        <BulkPanel
          hashes={chosen()}
          shown={order().length}
          onSelectAll={() => setPicked(new Set(order()))}
          onClear={clear}
          class="h-full"
        />
      </Show>
      <div class={cn("h-full", selection().size > 1 && "hidden")}>
        <Show
          when={focused()}
          fallback={
            <div class="flex h-full items-center justify-center bg-card p-8 text-center text-base text-subtle">
              Select a torrent to see its details.
            </div>
          }
        >
          {(t) => <DetailPanel torrent={t()} onDelete={dialogs.remove} class="h-full" />}
        </Show>
      </div>
    </>
  );

  return (
    <div class="flex min-w-0 flex-1">
      <main
        class={cn(
          "relative flex min-w-0 flex-1 flex-col border-r border-divider max-sm:border-r-0",
          narrow() && focused() && "hidden",
        )}
      >
        <PageHeader
          title={title()}
          sub={`${instance()} · ${formatCount(visible().length)} torrents`}
          flush
          count={
            <>
              <span class="mono text-xs text-subtle">{formatCount(visible().length)}</span>
              <Show when={q() !== ""}>
                <Button
                  variant="ghost"
                  size="icon"
                  class="size-6 text-subtle"
                  aria-label="Clear the search"
                  onClick={() => setSearch({ q: undefined })}
                >
                  <X />
                </Button>
              </Show>
            </>
          }
        >
          <Show when={narrow()}>
            <Show when={q() !== ""}>
              <Button
                variant="ghost"
                size="icon"
                class="size-11"
                aria-label="Clear the search"
                onClick={() => setSearch({ q: undefined })}
              >
                <X class="size-5" />
              </Button>
            </Show>
            <DropdownMenu>
              <DropdownMenuTrigger
                as={Button}
                variant="ghost"
                size="icon"
                class="size-11"
                aria-label="Filter and display"
              >
                <ListFilterIcon class="size-5" />
              </DropdownMenuTrigger>
              <DropdownMenuContent class="min-w-56">
                {filterItems()}
                <DropdownMenuSeparator />
                {displayItems()}
              </DropdownMenuContent>
            </DropdownMenu>
          </Show>
          <Show when={!narrow()}>
            <DropdownMenu>
              <DropdownMenuTrigger as={Button} variant="outline" size="sm">
                <ListFilterIcon />
                Filter
              </DropdownMenuTrigger>
              <DropdownMenuContent class="min-w-52">{filterItems()}</DropdownMenuContent>
            </DropdownMenu>
            <DropdownMenu>
              <DropdownMenuTrigger as={Button} variant="outline" size="sm">
                <LayoutGrid />
                Display
              </DropdownMenuTrigger>
              <DropdownMenuContent class="min-w-52">{displayItems()}</DropdownMenuContent>
            </DropdownMenu>
            <Button size="sm" onClick={() => shell.openAdd()}>
              <Plus class="stroke-[2.5]" />
              Add
            </Button>
          </Show>
        </PageHeader>
        <Show when={narrow()}>
          <StatusChips
            status={filter().status}
            counts={counts().status}
            labels={labels}
            onPick={(st) => setSearch({ status: st === "all" ? undefined : st })}
          />
        </Show>

        <ContextMenu>
          <ContextMenuTrigger class="flex min-h-0 flex-1 flex-col">
            <Switch>
              <Match when={!live.ready()}>
                <LoadingRows />
              </Match>
              <Match when={true}>
                <TorrentList
                  items={items()}
                  torrents={live.state.torrents}
                  selected={selection()}
                  checkboxes={selection().size > 1}
                  compact={narrow()}
                  focus={focus()}
                  onSelect={select}
                  onKey={onKey}
                  empty={
                    <Show
                      when={live.torrents().length > 0}
                      fallback={
                        <EmptyState
                          title="No torrents yet"
                          text="Add a magnet link or a .torrent file to start."
                          action={() => shell.openAdd()}
                          label="Add torrents"
                        />
                      }
                    >
                      <EmptyState
                        title="No torrents match"
                        text="No torrent passes the filters and search in use."
                        action={clearFilters}
                        label="Clear every filter"
                      />
                    </Show>
                  }
                />
              </Match>
            </Switch>
          </ContextMenuTrigger>
          <Show when={selection().size > 0}>
            <RowMenu hashes={chosen()} onCopy={copyMagnets} onPrompt={setPrompt} />
          </Show>
        </ContextMenu>
        <Show when={selection().size > 1}>
          <SelectionBar hashes={chosen()} onClear={clear} />
        </Show>
        <Show when={narrow()}>
          <TransferStrip />
        </Show>
      </main>
      <Show when={narrow() && focused()}>
        {(t) => (
          <DetailPanel
            torrent={t()}
            onDelete={dialogs.remove}
            phone
            onBack={() => open(null)}
            class="min-w-0 flex-1"
          />
        )}
      </Show>

      <Show when={wide()}>
        <aside class="flex w-[420px] flex-none flex-col" aria-label="Torrent details">
          {panel()}
        </aside>
      </Show>
      <Sheet
        open={!wide() && !narrow() && focused() !== null}
        onOpenChange={(o) => {
          if (!o) open(null);
        }}
      >
        <SheetContent position="right" class="w-full max-w-[420px] p-0">
          <SheetTitle class="sr-only">Torrent details</SheetTitle>
          {panel()}
        </SheetContent>
      </Sheet>

      <PromptDialog
        open={prompt() === "category"}
        title="New category"
        label="Name"
        action="Create and set"
        onClose={() => setPrompt(null)}
        onSubmit={(name) => void actions.category(chosen(), name)}
      />
      <PromptDialog
        open={prompt() === "tag"}
        title="New tag"
        label="Tag"
        action="Create and add"
        onClose={() => setPrompt(null)}
        onSubmit={(tag) => void actions.tags(chosen(), "add", [tag])}
      />
    </div>
  );
}
