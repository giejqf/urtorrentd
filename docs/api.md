# The HTTP API

The machine-readable reference is [`openapi.json`](../openapi.json) (OpenAPI
3.1), generated from the handlers and types and served at
`GET /api/v1/openapi.json`. This page is the human overview, and the map from
qBittorrent's WebAPI (the feature checklist, AGENTS.md section 2) onto this
API.

## Conventions ([ADR 0001](adr/0001-api-conventions.md))

- Everything is under `/api/v1`. Bodies are JSON both ways; the one binary
  payload is a `.torrent`, sent base64 inside JSON and returned as
  `application/x-bittorrent` by the export endpoint.
- Units: bytes, bytes per second, seconds, unix seconds. `null` means unknown,
  unlimited or "the default" (each field's schema says which); there are no
  magic numbers.
- Torrents are addressed by their lowercase hex v1 info-hash. Bulk actions
  take `{"hashes": [...]}` or `{"hashes": "all"}` and answer with
  `BulkResult` (`applied`, `not_found`, `failed`), so one bad hash never hides
  the others.
- Errors: an HTTP status and `{"error": {"code": ..., "message": ...}}`;
  clients branch on `code` (`ErrorCode` in the schema), never on the message.
- Authentication: a login session (`POST /auth/login` sets the
  `urtorrentd_sid` cookie) or an API key (`Authorization: Bearer <key>`).
  Loopback clients and whitelisted address blocks can be exempted in the
  settings. `POST /auth/login`, `GET /auth/status`, `POST /auth/setup` and
  `GET /openapi.json` are public.
- First run ([ADR 0007](adr/0007-first-run-setup.md)): while no password is
  set, `GET /auth/status` answers `{"setup_required": true}` and the first
  `POST /auth/setup` with `{"username": "me", "password": "..."}` (8
  characters or more) stores them and logs that client in (`204`, session
  cookie); later calls get `409 conflict`. Until then the temporary password
  printed at start works too.

## Typed clients

`openapi.json` is committed and kept current by a test (`cargo xtask openapi`
regenerates it). Every response in the integration tests is validated against
it, so the schema is what the API sends. Any OpenAPI 3.1 generator works; the
repository checks one path end to end (`cargo xtask sdk`, in
[`sdk/typescript`](../sdk/typescript)):

```sh
npx openapi-typescript openapi.json -o schema.d.ts   # types
# then, with openapi-fetch:
#   const api = createClient<paths>({ baseUrl });
#   const { data } = await api.GET("/api/v1/torrents", { params: { query: { filter: "seeding" } } });
```

`operationId`s (SDK method names) are unique and stable: they are the
handler names (`list_torrents`, `add_torrents`, `get_torrent`, ...).

## The web UI and other browser clients ([ADR 0008](adr/0008-web-ui.md))

The daemon serves the web UI ([`frontend/`](../frontend/AGENTS.md)) at `/`
on the same address: every path outside `/api/` is the UI's (its files, or
`index.html` for its routes), and the API's unknown paths stay JSON 404s.
The UI's files are public; the API behind them needs a session. The UI is a
client of this API like any other and uses nothing else.

Browser clients on other origins need their origin in the
`api_cors_origins` setting (exact origins): the daemon then answers their
preflights, marks every response to them (errors included) with
`Access-Control-Allow-Origin` / `-Credentials`, and lets their requests
through the CSRF check. Session cookies are `SameSite=Strict`, so a page on
another site authenticates with an API key. Behind a TLS-terminating
reverse proxy, see [settings.md](settings.md#the-web-ui-and-reverse-proxies).

## Live updates

`GET /api/v1/events` is a server-sent event stream (`text/event-stream`) of
the same updates `GET /sync` returns. Every event is named `sync`, its `id`
is the revision, and its `data` is a `SyncResponse`: the first one is
everything (or, with `?rev=N` or a `Last-Event-ID` header, the changes since
that revision), the next ones only what changed, at most once a second and
only when something did. Nothing is queued for a slow client: it gets the
latest changes, never a backlog. An idle stream sends a comment every 15 s.
Streams end when the daemon shuts down.

```ts
const events = new EventSource("/api/v1/events", { withCredentials: true });
events.addEventListener("sync", (e) => {
  const update: components["schemas"]["SyncResponse"] = JSON.parse(e.data);
  // update.full: replace the state; otherwise apply torrents, *_removed, tags, transfer
});
```

What a revision holds is the list as the daemon last *published* it, which
keeps a diff small however many torrents there are:

- A torrent whose clocks alone changed (`active_time`, `seeding_time`,
  `next_announce_in`, `last_activity`, `seen_complete`, `popularity`: they
  tick every second on every running torrent) is published once a minute,
  at a second of the minute of its own, so a sixtieth of the running
  torrents go each second, never all of them at once. Clocks in a
  revision are at most a minute old; `GET /torrents/{hash}` and
  `GET /torrents` have them as they are now.
- Any other change goes at once, at most 1000 torrents per revision (in
  turn, by info-hash): after "stop all" on 10 000 torrents, the rows follow
  over the next ten revisions. Added and removed torrents always go at once.
- After 5 s without a snapshot (a script polling now and then), the next
  revision publishes everything as it is.

`EventSource` reconnects on its own and sends the last id back, so a client
resumes where it left off (or gets everything, if that revision is too old).
Browsers cannot set headers on `EventSource`: use the login cookie; other
clients can send the API key. Polling `GET /sync` stays for scripts.

A stream opened with a login session is use of that session, so a page that
only watches stays signed in; and it ends when the session does (sign-out,
new credentials, or `api_session_timeout` idle seconds with nothing open),
so a signed-out page stops receiving. The session cookie itself has no
`Max-Age`: it lasts as long as the browser session, and the daemon decides
when the login session ends.

## Metadata preview

qBittorrent's `fetchMetadata` / `saveMetadata`: see what a magnet link holds
before adding it.

```sh
POST /api/v1/previews {"source": "magnet:?xt=urn:btih:<hash>&dn=..."}   # or an info-hash, or a .torrent URL
GET  /api/v1/previews/<hash>
{"hash": "...", "state": "fetching", "peers": 3, "seeds": 2, "swarm_seeds": 186, "swarm_leechers": 24, "metadata": null, ...}
{"hash": "...", "state": "ready", "name": "album", "swarm_seeds": 186, "swarm_leechers": 24, "metadata": {"files": [{"path": "album/01.flac", "size": 90000}, ...], ...}}
GET  /api/v1/previews/<hash>/torrent-file      # the .torrent
POST /api/v1/torrents {"urls": ["<hash>"], "options": {...}}   # adds it with the fetched metadata
```

A preview is not a torrent of the session: it is in no list, statistic or
file, and a restart forgets it. A magnet is fetched from its trackers,
`x.pe` peers and the DHT, outside the queue; once the metadata is here the
engine lets go of it and the daemon keeps the `.torrent`. Adding the same
info-hash (magnet or hash) uses that `.torrent`, so the files are known at
once. A preview nobody reads for 15 minutes is dropped; 32 at most at once.
The `add_trackers` setting is not applied to previews. While fetching,
`peers` and `seeds` count the connected peers; `swarm_seeds` and
`swarm_leechers` are the swarm as its trackers reported it, kept once the
metadata is here (`null` when no tracker answered: a `.torrent` URL, or a
magnet found through the DHT only).

## Share limits

A torrent's share limits (`share_limits`) are a ratio, a seeding time and an
inactive seeding time, each `global`, `unlimited` or a `limit`, and the
`action` once one is reached (`stop`, `remove`, `remove_with_files`, or
`null` for the category's, else the global one). `global` defers to the torrent's
category, when its category sets that limit (`share_limits` on
`POST`/`PUT /categories`), and otherwise to the settings (`max_ratio`,
`max_seeding_time`, `max_inactive_seeding_time`, `share_limit_action`). A
category whose limits are all `global` (the default) changes nothing.

```sh
POST /api/v1/categories {"name": "movies", "save_path": null, "download_path": null,
  "share_limits": {"ratio": {"mode": "limit", "value": 2.0}, "seeding_time": {"mode": "global"},
                   "inactive_seeding_time": {"mode": "global"}, "action": "stop"}}
```

## RSS

Feeds live in folders (`tv/anime`); each keeps its newest `rss_max_articles`
articles. With `rss_enabled` the daemon refreshes every feed at its interval
(`refresh_interval`, else `rss_refresh_interval`); `POST
/rss/feeds/{id}/refresh` refreshes one now either way, and `POST
/rss/feeds/refresh` several (`{"feeds": [1, 2]}` or `{"feeds": "all"}`).
`POST /rss/feeds/probe` fetches and reads a URL without keeping anything
(its title and how many articles it has; 502 when it cannot be fetched or
read), to look before adding. A feed added with `"skip_existing": true`
keeps what its first refresh finds without running the download rules on
it, so with `rss_auto_download` only later articles are downloaded (the
flag lasts until a refresh succeeds, in memory).

```sh
POST /api/v1/rss/feeds/probe {"url": "https://indexer.example/rss?passkey=..."}   # {"title": "Indexer", "articles": 88}
POST /api/v1/rss/feeds {"url": "https://indexer.example/rss?passkey=...", "folder": "tv", "name": "Indexer", "skip_existing": true}
GET  /api/v1/rss/feeds/1          # the feed and its articles: title, date, torrent_url, size, read, downloaded
PUT  /api/v1/rss/rules/Show%201080p {"must_contain": "show 1080p", "must_not_contain": "cam",
     "episode_filter": "2x1-;", "smart_filter": true, "feeds": [1], "add_options": {"category": "tv"}}
GET  /api/v1/rss/rules/Show%201080p/matches    # what its filters take now (no history)
POST /api/v1/rss/dry-run {"must_contain": "show 1080p", "feeds": [1]}   # a rule being edited: every article, verdict and reason
POST /api/v1/rss/feeds/1/read {"articles": ["item-3"], "unread": true}
POST /api/v1/rss/feeds/read {"feeds": "all"}   # every article of every feed read
```

`POST /rss/dry-run` takes a rule as `PUT` does, saves nothing, and answers
every article of its feeds, newest first, with a `verdict`: `take` (a
download would add it), `taken` (a rule added it already) or `filtered`,
with the `reason` (`does not match: amd64`, `excluded by must not contain:
beta`, `episode 1x5 is not in the episode filter`). Like `/matches`, it
applies no history (`last_match`, the smart filter's episodes).

Every article says which rule a download would add it by (`matched_rule`):
the first enabled rule on its feed, by name, whose filters take it, what
the rule took before aside.

A rule takes an article when its title passes:

- `must_contain`: words that must all appear, any order, case ignored; `*`
  is any text, `?` any character, `|` separates alternatives (`show 1080p |
  show 2160p`). With `use_regex` it is a regular expression. Empty takes all.
- `must_not_contain`: the same, and no match allowed.
- `episode_filter`: `1x2;1x8-15;2x1-;` is season 1 episode 2, episodes 8 to
  15, and season 2 on from episode 1 (every later season too); an item
  without a season keeps the previous one's. Titles are read as `S01E02`,
  `S01E02-E03` or `1x02`.
- `smart_filter`: each episode once (`S01E02`, `1x02`, or a date for daily
  shows); with `rss_download_repacks` a REPACK or PROPER once more. The
  episodes taken are in `matched_episodes`.
- `ignore_days`: after taking something, nothing for that many days.

With `rss_auto_download`, new articles of a rule's `feeds` go through the
rules (one rule per article), and saving a rule runs it over its feeds'
articles. What a rule takes is added with its `add_options`, marked
`downloaded` and read. Errors of a feed are in its `error` and the log,
without the URL (a feed URL can carry a passkey).

## Search

`GET /torrents`, `GET /torrents/files` and `GET /stats/torrents` take
`search`: words that must all match (case ignored, `*` any text, `?` one
character, everything else literal; at most 16 words and 512 bytes, more is
a 400).

- `GET /torrents?search=ubuntu%20iso` filters the list. A word matches the
  name (a display-name override if set), the category, a tag or the host of
  any of its trackers (working or not); a word of 6 or more hex digits also
  matches the start of the info-hash. It combines with `filter`, `category`,
  `tag`, `tracker` (a host, as the rows' `tracker_hosts` list them; `""` for
  torrents without trackers) and the rest, then `sort` and paging apply.
  `GET /torrents/hashes` takes the same parameters and answers only the
  info-hashes: a client that keeps the rows from the event stream (the web
  UI) asks it which ones match, instead of fetching every matching row.
- `GET /torrents/files?search=s01e0?%20mkv` searches file paths (with their
  torrent's folder) across every torrent, or one (`hash`). Torrents come by
  name, files in their order; `total` counts every match, `limit` (1 to
  1000, default 100) and `offset` page through them:

```json
{"total": 2, "files": [
  {"hash": "5a8e…", "torrent": "Show.S01.1080p", "index": 0,
   "path": "Show.S01.1080p/Show.S01E01.mkv", "size": 1468006400,
   "progress": 1.0, "priority": 4},
  ...
]}
```

`index` is the file's index in `GET /torrents/{hash}/files` (for priorities
and renames). The daemon keeps every torrent's file paths in memory,
refreshed on renames, content layouts, the incomplete-file suffix and
metadata arriving, so a search asks the engine only for the page it
returns. A magnet has no files until its metadata arrives.

## Client data

`/client-data` keeps JSON values by key for client UIs (their preferences,
column layouts): `PATCH {"ui.theme": "dark", "old.key": null}` stores and
removes, `GET ?keys=ui.theme,ui.columns` reads (all keys without `keys`).
The daemon never reads them. 4096 keys, 256 a request, 64 KiB a value.

## Webhooks ([ADR 0006](adr/0006-webhooks.md))

qBittorrent runs a program when a torrent is added or finishes; urtorrentd
calls a URL instead (it never runs a program):

```sh
POST /api/v1/webhooks {"url": "https://media.lan/hooks/torrents", "events": ["finished", "moved"], "secret": "..."}
POST /api/v1/webhooks/1/test      # {"status": 200, "error": null, "attempts": 1, ...}
```

Events: `added`, `metadata`, `finished`, `moved` (the content moved: a new
location, a download path reached its save path, a category change),
`error`, `removed`, and
`test`; `events: []` subscribes to all. Each is a `POST` of a
`WebhookPayload`:

```json
{"event": "finished", "time": 1790200000, "delivery": "5f0c...", "hash": "...", "detail": null,
 "torrent": {"name": "...", "category": "linux", "save_path": "...", "content_path": "...", "size": 1234, ...}}
```

With a secret, `X-Urtorrentd-Signature: sha256=<hex>` is the HMAC-SHA256 of
`<X-Urtorrentd-Timestamp>.<body>`; check it on the raw body. Redirects are
not followed; no answer, 429 and 5xx are retried after 2 s, 10 s and 60 s.
A webhook gets at most 4 requests at once, so one that does not answer
delays only its own deliveries. Past 16 384 deliveries waiting or retrying
across webhooks, new events are dropped, and the main log says so.
`GET /webhooks` shows each webhook's last 20 deliveries (since the start).

## Trackers across torrents

`GET /torrents/trackers` sums up every tracker host the torrents use, as it
stands now. A running torrent is `failing` on a host when its last announce
there failed and it does not work with another tracker on that host. The
failures come from this run's announces: after a restart a host shows as
failing again once an announce to it fails. So do `interval` (what the host
asks for, seconds) and `response_time` (how long it takes to answer,
seconds, from name resolution to the reply): the median over its trackers'
latest replies, `null` until one answers.

```sh
GET /api/v1/torrents/trackers
[{"host": "tracker.example.org", "torrents": 4, "private": 4, "working": 3,
  "failing": ["0123...cdef"], "fails": 7, "error": "connection timed out",
  "failing_since": 1790200000, "last_failure": 1790203300,
  "interval": 1800, "response_time": 0.42}, ...]
# Announce to one host now (its trackers alone, on each torrent)
POST /api/v1/torrents/trackers/reannounce {"hashes": "all", "hosts": ["tracker.example.org"]}
# Stop using a dead tracker, or give torrents more trackers, in bulk
POST /api/v1/torrents/trackers/remove  {"hashes": ["0123...cdef"], "hosts": ["tracker.example.org"]}
POST /api/v1/torrents/trackers         {"hashes": ["0123...cdef"], "urls": ["udp://open.example:6969/announce"]}
```

All three answer with a `BulkResult`. Removing takes hosts, not URLs, so a
client never needs a private tracker's URL. The daemon never adds trackers to
private torrents by itself (AGENTS.md rule 2), but a request like this one
is the user's choice.

## Statistics ([ADR 0005](adr/0005-statistics.md))

The daemon records history in `<data dir>/stats.db` (settings:
`stats_enabled`, retention per step; [settings.md](settings.md)). Series are
bytes and seconds per bucket, computed from differences of the library's
counters, never from rates. Each bucket is named by its start `t` (unix
seconds, UTC-aligned); buckets in which nothing moved are left out, and
`periods` says when anything was recorded at all (a gap outside every
period means the daemon was down or recording was off).

```sh
# A torrent's last day, per minute (the default step is the finest one kept)
GET /api/v1/stats/torrents/<hash>/traffic
{"hash": "...", "name": "...", "removed": null, "from": 1790112000, "to": 1790198400, "step": "minute",
 "points": [{"t": 1790197140, "downloaded": 0, "uploaded": 4194304, "peers_max": 3, "seeds_max": 0}, ...],
 "periods": [{"started": 1790100000, "ended": null, "clean": true}]}

# Its seeding history: a row per UTC day it ran or moved data
GET /api/v1/stats/torrents/<hash>/days?from=1787000000
{"days": [{"t": 1790121600, "uploaded": 734003200, "seeding_time": 86400, "uploaded_total": 9663676416,
           "ratio": 4.5, "swarm_seeds_max": 41, "swarm_leechers_max": 7, ...}], ...}

# What seeded most this week, and what happened to it
GET /api/v1/stats/top?from=1789593600&by=uploaded&limit=10
GET /api/v1/stats/timeline?hash=<hash>

# A torrent removed from the session, found by name (words, `*` and `?`)
GET /api/v1/stats/torrents?search=debian+12&removed=true
[{"hash": "...", "name": "debian-12.11.0-amd64-netinst.iso", "size": 663748608, "removed": 1789488000}]
```

A torrent's name and size are the ones last recorded: `null` until the
recorder has seen them (a torrent in the session gets them with its next
traffic, event or idle day; one removed right after it was added keeps its
name but no size).

### By place

With a GeoIP database configured (`geoip_database`, `geoip_asn_database`;
[settings.md](settings.md#geolocation)), peers carry `country`, `asn` and
`as_org`, and `/stats/geo` has the traffic by country or autonomous system.
One request sets both up with DB-IP Lite ([ADR 0009](adr/0009-geoip-download.md));
sending it again, say monthly, updates them (the daemon never downloads on
its own):

```sh
POST /api/v1/app/geoip/download {"source": "dbip_lite"}
{"country": {"path": "/var/lib/urtorrentd/geoip/dbip-country-lite.mmdb",
             "database_type": "DBIP-Country-Lite", "built": 1788226365, "loaded": 1790513987, "error": null},
 "asn": {"path": "/var/lib/urtorrentd/geoip/dbip-asn-lite.mmdb",
         "database_type": "DBIP-ASN-Lite (compat=GeoLite2-ASN)", "built": 1788226697, "loaded": 1790513987, "error": null}}
```

DB-IP's data is CC BY 4.0: a client that shows it credits DB-IP with a link
(`<a href="https://db-ip.com">IP Geolocation by DB-IP</a>`), as the web UI
does while the loaded database's `database_type` starts with `DBIP`.


```sh
# Where this torrent's upload went this week, with an hourly series of the top 5
GET /api/v1/stats/geo?hash=<hash>&from=1789593600&dim=country&limit=5&series=true
{"hash": "...", "step": "hour", "dim": "country", "located": true,
 "rows": [{"country": "DE", "asn": null, "as_org": null, "downloaded": 0, "uploaded": 734003200, "peers_max": 12}, ...],
 "points": [{"t": 1789596000, "country": "DE", "downloaded": 0, "uploaded": 4194304, "peers": 3}, ...],
 "unattributed": {"downloaded": 0, "uploaded": 16384}}

# Which networks peers came from, over all torrents
GET /api/v1/stats/geo?dim=asn&by=downloaded
```

The peers connected now, across torrents, come from `GET /transfer/peers`:
the peers of every torrent moving data, as the daemon samples them every
10 s for these statistics (whether or not recording is on), each with its
torrent's `hash`; `?hash=` gives every peer of one torrent now, idle ones
included. `here` places the daemon itself: its external address, as
trackers and peers report it (`external_v4` in `GET /transfer`), in the same
databases; `null` until an address is known.

```sh
GET /api/v1/transfer/peers
{"sampled": 1790000000, "here": {"country": "GB", "asn": 64500, "as_org": "Example Net"},
 "peers": [{"hash": "...", "address": "203.0.113.9:51413", "country": "DE", "download_rate": 1048576, ...}]}
```

Rows plus `unattributed` add up to the torrents' traffic over the range.
`unattributed` holds what no peer accounts for: web seeds, a connection whose
end was missed, and the last seconds of a running transfer (peers are sampled
every 10 s). A row with `country` (or `asn`) `null` is peers the database
does not place, or all peers when there is no database (`located` false):
traffic is recorded by peer either way, so a database added later locates
new traffic, not old. `peers` is distinct addresses per torrent and bucket;
peer addresses themselves are never stored. Places are kept per hour and per
day, with the same retention as the traffic.

### Breakdowns

The same per-peer accounting breaks traffic down by what peers are:

```sh
GET /api/v1/stats/peers?dim=client&step=day      # qBittorrent, Transmission, ... (no versions)
GET /api/v1/stats/peers?dim=source&hash=<hash>   # tracker, dht, pex, lsd, incoming, manual, resume
GET /api/v1/stats/peers?dim=transport            # tcp, utp; also encryption, ip_version, direction
```

and torrents' traffic by what they belong to (`/stats/peers`, `/stats/groups`
and `/stats/trackers` take `series=true` like `/stats/geo`):

```sh
GET /api/v1/stats/groups?group=category&from=1787000000
GET /api/v1/stats/groups?group=tag               # a torrent counts in each of its tags
GET /api/v1/stats/trackers?step=day&from=1787000000&series=true
{"rows": [{"host": "tracker.example.org", "uploaded": 9663676416, "downloaded": 0, "torrents": 12,
           "announces": 1310, "announce_errors": 4}, ...],
 "points": [{"t": 1787011200, "host": "tracker.example.org", "uploaded": 1073741824, "downloaded": 0,
             "announces": 187, "announce_errors": 0}, ...]}
```

Groups follow each torrent's category and tags as they are now (or were when
it was removed): moving a torrent to another category moves its history.
Trackers are grouped by the host of the tracker each torrent last worked
with; only hosts are stored, never URLs (private trackers put the passkey in
them). Announces are counted per host as they are answered or fail.

`GET /api/v1/stats/idle-seeds?days=30` lists the complete torrents with what
each uploaded in the last `days` days, `value` = uploaded ÷ size, least
first: the top of the list is what shares least for the disk it takes.
`recorded_from` is where the window's data starts: `from`, or when recording
began if that was later (`null` when nothing was recorded).

With `stats_scrape_interval` set ([settings.md](settings.md#statistics)),
the daemon scrapes the trackers of every torrent that often and the days
gain `swarm_completed_max`, the swarm's completed downloads. Off by default:
announces already report the swarm's seeds and leechers.

A time-of-day pattern (an hour × weekday heatmap) is the hourly series
binned in the viewer's time zone; `sdk/typescript/check.ts` shows it.
Removed torrents keep their history (with `removed` set) until the retention
expires or `DELETE /stats/torrents/{hash}` purges it. `peers_max` and
`seeds_max` in traffic and days are sampled every 2 s, so a short
connection may not show; in `/stats/geo` and `/stats/peers` they count the
peers that moved data (sampled every 10 s). If `stats.db` cannot
be opened, the daemon runs without statistics and `/stats` answers
`503 unavailable`.

## Sign-in and security

Login sessions and failed logins live in the daemon's memory (a restart
ends the sessions and forgets the failures). Sessions are listed by an id
that is not their cookie; the API key is never shown after it is made.

```sh
# Who is signed in, and from where
curl -s -b jar localhost:8080/api/v1/auth/sessions
# [{"id":"3f1c0a9b2d4e5f60","current":true,"created":1790000000,
#   "last_used":{"time":1790003600,"address":"10.66.0.2","user_agent":"Mozilla/5.0 ..."}}]
# End every other session; lift a login ban
curl -s -b jar -X DELETE localhost:8080/api/v1/auth/sessions
curl -s -b jar -X DELETE localhost:8080/api/v1/auth/bans/203.0.113.99
```

`POST /auth/check` shows how the settings apply to the request that asks,
the way to see whether a reverse proxy is set up right:

```sh
curl -s -X POST -H 'Authorization: Bearer urtd_...' https://torrents.example.com/api/v1/auth/check
# {"peer":"127.0.0.1","client":"198.51.100.7","proxy":"trusted","host":"torrents.example.com",
#  "host_check":"allowed","https":true,"auth":"api_key","csrf":"not_applied"}
```

`proxy` is `untrusted` when forwarding headers come from an address not in
`api_trusted_proxies` (they are ignored). The cross-origin check applies to
every state-changing request except those authenticated with the API key,
clients that need no login included; `csrf` says why this one passed. It is a POST so that a
browser sends its `Origin`; a request the checks refuse gets their error.

## Endpoints

| Method | Path | What |
|---|---|---|
| POST | `/auth/login` | Log in (public); sets the session cookie |
| GET | `/auth/status` | Whether first-run setup is still open (public) |
| POST | `/auth/setup` | First run: choose the user name and password, logged in at once (public; `409` once set) |
| POST | `/auth/logout` | End the session |
| PUT | `/auth/credentials` | Change user name and password (ends every session) |
| POST, DELETE | `/auth/api-key` | Create (rotate) or delete the API key |
| GET | `/auth/account` | The user name; when the API key was made and its last use (never the key) |
| GET, DELETE | `/auth/sessions` | Login sessions (opened, last use: time, address, user agent; which one is this request's); end every other one |
| DELETE | `/auth/sessions/{id}` | End one login session |
| GET | `/auth/bans` | Addresses with failed logins since their last success, and their bans |
| DELETE | `/auth/bans/{address}` | Lift a ban and forget the failures |
| POST | `/auth/check` | How the daemon sees this request ([Sign-in and security](#sign-in-and-security)) |
| GET | `/app` | Version, library, pid, start time, data dir, default save path, peer port, settings waiting for a restart (since when, and their running values), a restart waiting for idle torrents, the system time zone |
| GET | `/app/system` | The machine: CPUs, kernel, memory, the open-file limit and how many are open, the default save path's file system (type, size, free) |
| POST | `/app/shutdown` | Graceful shutdown |
| POST, DELETE | `/app/restart` | Graceful shutdown, then the same binary starts again in the same process (settings in `restart_required` take effect); `?when=idle` waits until no torrent is checking, moving or receiving data; `DELETE` calls a waiting restart off |
| POST | `/app/geoip/download` | Download DB-IP Lite's country and ASN databases now and use them ([ADR 0009](adr/0009-geoip-download.md)); 502 when the download fails or is not a database of the right kind (the loaded one stays), 409 while another runs |
| POST | `/app/fetched-trackers/refresh` | Fetch the `add_trackers_url` list now rather than at its daily turn (202; 409 when it is not set); `GET /app` → `fetched_trackers.fetching` while it runs |
| GET, PATCH | `/settings` | All settings; change some ([settings.md](settings.md)) |
| GET | `/fs/directory` | List a directory (for choosing paths): each entry with whether the daemon can write in it and how many entries it holds (up to 1 000) |
| GET | `/fs/file-system` | The file system holding a path, or its nearest existing parent: mount point, type, size, free space |
| GET, PUT | `/app/cookies` | The cookie jar for the daemon's own HTTP requests |
| GET | `/app/interfaces` | Network interfaces and their addresses |
| GET | `/watch-folders` | The watch folders' standing (last read, why one cannot be read) and the last 100 files they took, with what became of each (added, duplicate, rejected) |
| GET, POST | `/torrents` | The list (filter, category, tag, tracker, hashes, private, search, sort, paging); add torrents |
| GET | `/torrents/count` | How many torrents |
| GET | `/torrents/hashes` | The info-hashes of the list, filtered, sorted and paged as `GET /torrents` ([Search](#search)) |
| GET | `/torrents/files` | Search file names across torrents ([Search](#search)) |
| POST | `/torrents/parse` | Describe a `.torrent` without adding it |
| GET, POST | `/previews` | Metadata previews; fetch a magnet's (or URL's) metadata without adding the torrent |
| GET, DELETE | `/previews/{hash}` | A preview (fetching, ready with the metadata, failed); drop it |
| GET | `/previews/{hash}/torrent-file` | A ready preview as a `.torrent` |
| POST | `/torrents/start`, `/stop`, `/force-start`, `/recheck`, `/reannounce` | Bulk lifecycle |
| POST | `/torrents/delete` | Remove torrents (`delete_files`: their content too). They leave the list at once and the engine removes them side by side; the answer waits for every one (trackers hear `stopped` first: seconds when one does not answer). One whose files could not all be deleted is removed and reported in `failed`. Adding a torrent that is being removed waits for the removal |
| POST | `/torrents/queue` | Move in the queue (top, up, down, bottom) |
| PUT | `/torrents/{hash}/queue-position` | Put one torrent at a place in the queue (`{"position": 3}`: 0 first, past the end last; the others shift; one re-plan) |
| POST | `/torrents/download-path` | Move incomplete torrents to a download path, or back |
| POST | `/torrents/location` | Set the save path: the content moves there now, except an incomplete torrent's in its download path, which goes there when the torrent completes; automatic management off |
| POST | `/torrents/sequential`, `/first-last-piece-priority`, `/limits`, `/share-limits`, `/category`, `/tags`, `/auto-management`, `/peers` | Bulk settings and peers |
| GET, PATCH | `/torrents/{hash}` | Everything about one torrent; change its name or comment |
| GET | `/torrents/{hash}/files` | Files with progress, priority, piece range, availability |
| POST | `/torrents/{hash}/files/priority`, `/files/rename`, `/folders/rename` | File priorities and renames |
| GET, POST | `/torrents/trackers` | Tracker hosts across the torrents now: torrents on each, working, failing with the latest error ([Trackers](#trackers-across-torrents)); add trackers to many torrents |
| POST | `/torrents/trackers/remove` | Remove every tracker on some hosts from many torrents |
| POST | `/torrents/trackers/reannounce` | Reannounce to the trackers on some hosts alone, on many torrents |
| GET, POST | `/torrents/{hash}/trackers` | Trackers (with a row per listen socket) and DHT / PEX / LSD sources; add trackers |
| POST | `/torrents/{hash}/trackers/remove`, `/trackers/edit` | Remove or replace trackers |
| POST | `/torrents/{hash}/trackers/reannounce` | Reannounce to some trackers alone, even when another of their tier works |
| GET, POST | `/torrents/{hash}/webseeds` | Web seeds; add |
| POST | `/torrents/{hash}/webseeds/remove`, `/webseeds/edit` | Remove or replace web seeds |
| GET | `/torrents/{hash}/peers` | Connected peers, with country and network (GeoIP) |
| GET | `/torrents/{hash}/pieces`, `/pieces/hashes` | Piece states, availability and priorities; piece hashes |
| GET | `/torrents/{hash}/torrent-file` | The `.torrent` (current trackers and web seeds) |
| GET, POST, PUT | `/categories` | Categories (save path, download path, share limits); create; edit |
| POST | `/categories/remove` | Remove categories |
| GET, POST | `/tags` | Tags; create |
| POST | `/tags/remove` | Delete tags (also from torrents) |
| GET | `/transfer` | Rates, session and all-time totals, limits in force, connectivity, DHT nodes, external addresses, free space |
| PUT | `/transfer/alt-speed` | Switch to or from the alternative limits |
| GET | `/transfer/peers` | Peers across the torrents moving data (sampled every 10 s), or all of one torrent's now; located, with where the daemon is ([By place](#by-place)) |
| POST | `/transfer/bans` | Ban peer addresses |
| GET | `/sync` | Incremental updates: everything, then changes since `rev` |
| GET | `/events` | The same updates pushed as server-sent events |
| GET | `/log`, `/log/peers` | Main log: each entry says what it is about (`topic`: `torrents`, `trackers`, `rss`, `webhooks`, ...; filter with `?topics=`) and the torrent it concerns; peer (ban) log: each entry says who banned or unbanned (`source`: `engine` on one torrent, named by `torrent`, or `settings`) |
| GET, POST | `/rss/feeds` | RSS feeds; add one |
| GET, PATCH, DELETE | `/rss/feeds/{id}` | A feed with its articles; change it; remove it |
| POST | `/rss/feeds/{id}/refresh`, `/rss/feeds/{id}/read` | Refresh now; mark articles read (or `unread`) |
| POST | `/rss/feeds/refresh`, `/rss/feeds/read` | Refresh several feeds now; mark every article of several feeds read (`{"feeds": [1, 2]}` or `"all"`) |
| POST | `/rss/feeds/probe` | Fetch and read a feed's URL, keeping nothing: its title and article count |
| GET | `/rss/articles` | Articles across feeds (unread only, one feed) |
| GET, POST | `/rss/folders` | Folders; add one |
| POST | `/rss/folders/remove`, `/rss/folders/move` | Remove a folder with its feeds; move one |
| GET | `/rss/rules` | Download rules |
| PUT, DELETE | `/rss/rules/{name}` | Create or replace a rule; remove it |
| POST | `/rss/rules/{name}/rename` | Rename a rule |
| GET | `/rss/rules/{name}/matches` | What a rule's filters take from its feeds |
| POST | `/rss/dry-run` | A rule being edited, unsaved: every article of its feeds with what it would do and why ([RSS](#rss)) |
| GET, PATCH | `/client-data` | The client data store (JSON by key) |
| GET, POST | `/webhooks` | Webhooks with their last deliveries; add one |
| GET, PATCH, DELETE | `/webhooks/{id}` | One webhook; change it; remove it |
| POST | `/webhooks/{id}/test` | Deliver a `test` event now |
| GET | `/webhooks/{id}/deliveries/{delivery}` | What one of the last 20 deliveries sent (its payload) |
| POST | `/webhooks/{id}/deliveries/{delivery}/redeliver` | Send it again now, once: same payload and delivery id, fresh timestamp and signature |
| GET, DELETE | `/stats` | What the statistics database holds: size, torrents (and how many were removed), oldest bucket per step; delete everything recorded (the file shrinks; recording goes on) |
| DELETE | `/stats/removed` | Delete the history of every torrent removed from the session |
| GET | `/stats/transfer` | Session traffic over time, with the recording periods |
| GET | `/stats/torrents` | The torrents with history, removed ones included, found by name: the most recently removed first |
| GET | `/stats/torrents/{hash}/traffic` | A torrent's traffic over time (minute, hour or day buckets) |
| GET | `/stats/torrents/{hash}/days` | A torrent's days: bytes, running and seeding time, all-time counters, ratio, swarm size |
| DELETE | `/stats/torrents/{hash}` | Delete a torrent's history |
| GET | `/stats/top` | Torrents ranked by bytes up or down over a range (removed ones too) |
| GET | `/stats/geo` | Peer traffic by country or autonomous system, per torrent or overall, optionally as a series |
| GET | `/stats/peers` | Peer traffic by client, discovery source, transport, encryption, IP version or direction |
| GET | `/stats/groups` | Traffic by category or tag |
| GET | `/stats/trackers` | Per tracker host: traffic of its torrents, announces answered and failed, optionally as a series |
| GET | `/stats/idle-seeds` | Complete torrents by what they uploaded in the last days relative to their size, least first |
| GET | `/stats/timeline` | What happened to torrents (added, finished, moved, errors, state changes, removed) |

## Adding torrents: qBittorrent's `torrents/add` parameters

| qBittorrent | Here (`AddTorrentsRequest`) |
|---|---|
| `torrents` (file parts) | `torrents`: base64 `.torrent` files |
| `urls` | `urls`: magnet links, bare info-hashes, `http(s)` URLs |
| `savepath` | `options.save_path` |
| `downloadPath`, `useDownloadPath` | `options.download_path`, `options.use_download_path` |
| `category`, `tags` | `options.category`, `options.tags` (created if missing) |
| `stopped` | `options.stopped` |
| `forced` | `options.forced` |
| `addToTopOfQueue` | `options.add_to_top_of_queue` |
| `stopCondition` | `options.stop_condition` (magnets: held when the metadata arrives, nothing downloaded) |
| `contentLayout` | `options.content_layout` (magnets: applied while held once the metadata arrives) |
| `rename` | `options.rename` |
| `upLimit`, `dlLimit` | `options.upload_limit`, `options.download_limit` |
| `ratioLimit`, `seedingTimeLimit`, `inactiveSeedingTimeLimit`, `shareLimitAction` | `options.share_limits` |
| `autoTMM` | `options.auto_management` |
| `sequentialDownload` | `options.sequential` |
| `filePriorities` | `options.file_priorities` |
| `skip_checking` | unsupported: skipping verification would advertise unverified data (AGENTS.md rule 1) |
| `firstLastPiecePrio` | `options.first_last_piece_priority` |
| `downloader` | not applicable: one built-in downloader; `options.cookie` sets the `Cookie` header |
| (none) | `options.max_connections`, `options.max_uploads`, `options.preallocate` |

## Other parameters

Parameters of the reference whose counterpart is not plain (a `hash` or
`hashes` parameter is always the path's `{hash}` or the body's `hashes`):

| qBittorrent | Here |
|---|---|
| `app/getDirectoryContent` `mode` | `GET /fs/directory?mode=` |
| `app/getDirectoryContent` `withMetadata` | unsupported: the listing is for choosing paths; entries carry `writable` and `entries` instead of sizes and dates |
| `log/main` `normal`, `info`, `warning`, `critical` | `GET /log?levels=` (and `topics=`) |
| `log/main`, `log/peers` `last_known_id` | `after` |
| `rss/items` `withData` | `GET /rss/feeds` without articles; `GET /rss/feeds/{id}` and `GET /rss/articles` with them |
| `sync/maindata` `rid` | `GET /sync?rev=` (or `Last-Event-ID` on `GET /events`) |
| `sync/torrentPeers` `rid` | not needed: `GET /torrents/{hash}/peers` answers the full list (peer lists are small) |
| `torrents/info` `includeFiles`, `includeTrackers` | `GET /torrents/files`, `GET /torrents/{hash}/trackers` |
| `torrents/reannounce` `urls` | `POST /torrents/{hash}/trackers/reannounce` |
| `torrents/removeTags` without `tags` | `POST /torrents/tags` with `"mode": "set", "tags": []` |
| `torrents/createCategory`, `editCategory` `downloadPathEnabled` | unsupported (a daemon feature not built): a category's `download_path` is its own or, when `null`, the global one; it cannot turn the global one off |
| `torrents/fetchMetadata` `downloader` | not applicable: one built-in downloader |

## Coverage of qBittorrent 5.2.3's WebAPI

Every action of the reference (`docs/reference/qbittorrent-5.2.3-endpoints.txt`)
has a row; `tests/coverage.rs` fails otherwise. **done**: offered here (the
column names the endpoint). **unsupported**: with the reason.

| qBittorrent | Status | Here / why not |
|---|---|---|
| `auth/login` | done | `POST /auth/login` |
| `auth/logout` | done | `POST /auth/logout` |
| `app/version` | done | `GET /app` (`version`) |
| `app/webapiVersion` | done | `GET /app` (`api_version`) |
| `app/buildInfo` | done | `GET /app` (`version`, `library`) |
| `app/processInfo` | done | `GET /app` (`pid`, `started_at`) |
| `app/shutdown` | done | `POST /app/shutdown` |
| `app/preferences` | done | `GET /settings` |
| `app/setPreferences` | done | `PATCH /settings` |
| `app/defaultSavePath` | done | `GET /app` (`default_save_path`) |
| `app/getDirectoryContent` | done | `GET /fs/directory` |
| `app/sendTestEmail` | unsupported | no e-mail (maintainer decision); webhooks notify: `POST /webhooks/{id}/test` |
| `app/cookies` | done | `GET /app/cookies`: the jar sent with `.torrent` downloads, RSS feeds and the tracker list |
| `app/setCookies` | done | `PUT /app/cookies` |
| `app/rotateAPIKey` | done | `POST /auth/api-key` |
| `app/deleteAPIKey` | done | `DELETE /auth/api-key` |
| `app/networkInterfaceList` | done | `GET /app/interfaces` |
| `app/networkInterfaceAddressList` | done | `GET /app/interfaces` (each interface with its addresses) |
| `log/main` | done | `GET /log` |
| `log/peers` | done | `GET /log/peers` |
| `sync/maindata` | done | `GET /sync`; pushed: `GET /events` (server-sent events) |
| `sync/torrentPeers` | done | `GET /torrents/{hash}/peers` (the full list each time; peer lists are small); `country` (code), `asn`, `as_org` from the GeoIP database |
| `transfer/info` | done | `GET /transfer` |
| `transfer/uploadLimit` | done | `GET /transfer` (`upload_limit` in force) |
| `transfer/downloadLimit` | done | `GET /transfer` (`download_limit` in force) |
| `transfer/setUploadLimit` | done | `PATCH /settings` (`upload_limit`, `alt_upload_limit`) |
| `transfer/setDownloadLimit` | done | `PATCH /settings` (`download_limit`, `alt_download_limit`) |
| `transfer/speedLimitsMode` | done | `GET /transfer` (`alt_speed_enabled`) |
| `transfer/setSpeedLimitsMode` | done | `PUT /transfer/alt-speed` |
| `transfer/toggleSpeedLimitsMode` | done | `PUT /transfer/alt-speed` |
| `transfer/banPeers` | done | `POST /transfer/bans` (ranges: the `banned_ip_ranges` setting) |
| `torrents/count` | done | `GET /torrents/count` |
| `torrents/info` | done | `GET /torrents` (also `search`: name, category, tags, tracker host, info-hash prefix; `tracker`: a tracker host; `GET /torrents/hashes`: only the info-hashes); `includeFiles`: `GET /torrents/files` (every torrent's files, paged); `includeTrackers`: `GET /torrents/{hash}/trackers` |
| `torrents/properties` | done | `GET /torrents/{hash}` |
| `torrents/trackers` | done | `GET /torrents/{hash}/trackers` |
| `torrents/webseeds` | done | `GET /torrents/{hash}/webseeds` |
| `torrents/addWebSeeds` | done | `POST /torrents/{hash}/webseeds` |
| `torrents/editWebSeed` | done | `POST /torrents/{hash}/webseeds/edit` |
| `torrents/removeWebSeeds` | done | `POST /torrents/{hash}/webseeds/remove` |
| `torrents/files` | done | `GET /torrents/{hash}/files` |
| `torrents/pieceHashes` | done | `GET /torrents/{hash}/pieces/hashes` |
| `torrents/pieceStates` | done | `GET /torrents/{hash}/pieces` (`states`) |
| `torrents/pieceAvailability` | done | `GET /torrents/{hash}/pieces` (`availability`) |
| `torrents/add` | done | `POST /torrents` (parameters above) |
| `torrents/addTrackers` | done | `POST /torrents/{hash}/trackers` |
| `torrents/editTracker` | done | `POST /torrents/{hash}/trackers/edit` |
| `torrents/removeTrackers` | done | `POST /torrents/{hash}/trackers/remove` |
| `torrents/addPeers` | done | `POST /torrents/peers` |
| `torrents/stop` | done | `POST /torrents/stop` |
| `torrents/start` | done | `POST /torrents/start` |
| `torrents/filePrio` | done | `POST /torrents/{hash}/files/priority` |
| `torrents/uploadLimit` | done | `GET /torrents` / `GET /torrents/{hash}` (`upload_limit`) |
| `torrents/downloadLimit` | done | `GET /torrents` / `GET /torrents/{hash}` (`download_limit`) |
| `torrents/setUploadLimit` | done | `POST /torrents/limits` |
| `torrents/setDownloadLimit` | done | `POST /torrents/limits` |
| `torrents/setShareLimits` | done | `POST /torrents/share-limits` |
| `torrents/toggleSequentialDownload` | done | `POST /torrents/sequential` (set, not toggle) |
| `torrents/toggleFirstLastPiecePrio` | done | `POST /torrents/first-last-piece-priority` (set, not toggle) |
| `torrents/setSuperSeeding` | unsupported | super-seeding is a library non-goal |
| `torrents/setForceStart` | done | `POST /torrents/force-start` |
| `torrents/delete` | done | `POST /torrents/delete` |
| `torrents/increasePrio` | done | `POST /torrents/queue` (`up`) |
| `torrents/decreasePrio` | done | `POST /torrents/queue` (`down`) |
| `torrents/topPrio` | done | `POST /torrents/queue` (`top`) |
| `torrents/bottomPrio` | done | `POST /torrents/queue` (`bottom`) |
| `torrents/setLocation` | done | `POST /torrents/location` |
| `torrents/setSavePath` | done | `POST /torrents/location` |
| `torrents/setDownloadPath` | done | `POST /torrents/download-path` (incomplete torrents move; `null` moves back to the save path) |
| `torrents/rename` | done | `PATCH /torrents/{hash}` (`name`) |
| `torrents/setComment` | done | `PATCH /torrents/{hash}` (`comment`) |
| `torrents/setAutoManagement` | done | `POST /torrents/auto-management` |
| `torrents/recheck` | done | `POST /torrents/recheck` |
| `torrents/reannounce` | done | `POST /torrents/reannounce` (all trackers); one tracker alone: `POST /torrents/{hash}/trackers/reannounce`, one host alone: `POST /torrents/trackers/reannounce` |
| `torrents/setCategory` | done | `POST /torrents/category` |
| `torrents/createCategory` | done | `POST /categories` |
| `torrents/editCategory` | done | `PUT /categories` |
| `torrents/removeCategories` | done | `POST /categories/remove` |
| `torrents/categories` | done | `GET /categories` |
| `torrents/addTags` | done | `POST /torrents/tags` (`add`) |
| `torrents/setTags` | done | `POST /torrents/tags` (`set`) |
| `torrents/removeTags` | done | `POST /torrents/tags` (`remove`) |
| `torrents/createTags` | done | `POST /tags` |
| `torrents/deleteTags` | done | `POST /tags/remove` |
| `torrents/tags` | done | `GET /tags` |
| `torrents/renameFile` | done | `POST /torrents/{hash}/files/rename` |
| `torrents/renameFolder` | done | `POST /torrents/{hash}/folders/rename` (one rename per file, not atomic) |
| `torrents/export` | done | `GET /torrents/{hash}/torrent-file` |
| `torrents/SSLParameters` | unsupported | SSL torrents are a library non-goal |
| `torrents/setSSLParameters` | unsupported | as above |
| `torrents/fetchMetadata` | done | `POST /previews`, `GET /previews/{hash}` |
| `torrents/parseMetadata` | done | `POST /torrents/parse` |
| `torrents/saveMetadata` | done | `GET /previews/{hash}/torrent-file` |
| `rss/addFolder` | done | `POST /rss/folders` |
| `rss/addFeed` | done | `POST /rss/feeds` (`folder`, `refresh_interval`) |
| `rss/setFeedURL` | done | `PATCH /rss/feeds/{id}` (`url`) |
| `rss/setFeedRefreshInterval` | done | `PATCH /rss/feeds/{id}` (`refresh_interval`) |
| `rss/removeItem` | done | `DELETE /rss/feeds/{id}`, `POST /rss/folders/remove` |
| `rss/moveItem` | done | `PATCH /rss/feeds/{id}` (`folder`), `POST /rss/folders/move` |
| `rss/items` | done | `GET /rss/feeds`, `GET /rss/feeds/{id}`, `GET /rss/articles`, `GET /rss/folders` |
| `rss/markAsRead` | done | `POST /rss/feeds/{id}/read` |
| `rss/refreshItem` | done | `POST /rss/feeds/{id}/refresh` |
| `rss/setRule` | done | `PUT /rss/rules/{name}` |
| `rss/renameRule` | done | `POST /rss/rules/{name}/rename` |
| `rss/removeRule` | done | `DELETE /rss/rules/{name}` |
| `rss/rules` | done | `GET /rss/rules` |
| `rss/matchingArticles` | done | `GET /rss/rules/{name}/matches` |
| `search/start` | unsupported | search plugins are out of scope (urtorrent non-goal) |
| `search/stop` | unsupported | as above |
| `search/status` | unsupported | as above |
| `search/results` | unsupported | as above |
| `search/delete` | unsupported | as above |
| `search/downloadTorrent` | unsupported | as above |
| `search/plugins` | unsupported | as above |
| `search/installPlugin` | unsupported | as above |
| `search/uninstallPlugin` | unsupported | as above |
| `search/enablePlugin` | unsupported | as above |
| `search/updatePlugins` | unsupported | as above |
| `torrentcreator/addTask` | unsupported | torrent creation is a library non-goal (open question, AGENTS.md section 8) |
| `torrentcreator/status` | unsupported | as above |
| `torrentcreator/torrentFile` | unsupported | as above |
| `torrentcreator/deleteTask` | unsupported | as above |
| `clientdata/load` | done | `GET /client-data?keys=` |
| `clientdata/store` | done | `PATCH /client-data` (`null` removes a key) |
