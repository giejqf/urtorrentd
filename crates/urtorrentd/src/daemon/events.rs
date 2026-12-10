// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

//! The single consumer of `Session::events()` (AGENTS.md 4.4): keeps caches
//! fresh, feeds the main and peer logs, stores magnets' metadata, saves
//! resume data at the moments that matter, and runs the event-driven
//! policies (held magnets, download-path moves).

use std::sync::{Arc, Weak};

use urtorrent::{ErrorKind, Event, EventStream, InfoHash, TorrentId};

use super::{Daemon, ResumeSave, TrackerFailure, TrackerReplyInfo};
use crate::log::LogTopic;
use crate::log::{LogLevel, PeerLogSource};
use crate::model::TimelineKind;
use crate::stats::peers::PeerSample;
use crate::util::{blocking, hex, now};

pub(crate) async fn run(daemon: Weak<Daemon>, mut events: EventStream) {
    // After `Event::Lagged`, the events queued behind the gap go first, and
    // the state is reconciled once the queue is empty: what those events
    // bring is then not done a second time by the reconciliation.
    let mut reconcile = false;
    loop {
        let ev = match reconcile.then(|| events.try_recv()) {
            Some(Some(ev)) => Some(ev),
            Some(None) => {
                reconcile = false;
                let Some(d) = daemon.upgrade() else {
                    return;
                };
                if d.is_closed() {
                    return;
                }
                d.reconcile_after_lag().await;
                continue;
            }
            None => events.recv().await,
        };
        let Some(ev) = ev else {
            return;
        };
        let Some(d) = daemon.upgrade() else {
            return;
        };
        if d.is_closed() {
            return;
        }
        reconcile |= matches!(ev, Event::Lagged { .. });
        d.on_event(ev).await;
    }
}

fn kind_text(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::ContentMissing => {
            "its files are missing; start it once they are back, or recheck"
        }
        ErrorKind::Io => "a disk error; start or recheck it to retry",
        ErrorKind::Metadata => "its metadata is unusable; remove it",
        _ => "an error",
    }
}

impl Daemon {
    fn hash_of(&self, id: TorrentId) -> Option<InfoHash> {
        self.state().by_id.get(&id).copied()
    }

    async fn on_event(self: &Arc<Self>, ev: Event) {
        match ev {
            Event::MetadataReceived { id } => {
                if !self.preview_metadata(id).await {
                    self.on_metadata(id).await;
                }
            }
            Event::Checked { id, .. } => {
                if let Some(h) = self.hash_of(id) {
                    // Complete files lose the incomplete-file suffix (a check
                    // sends no `FileCompleted`), incomplete ones gain it.
                    self.apply_suffix(h, id).await;
                    // A fresh check result is worth keeping at once: a
                    // restart then skips the check.
                    self.save_resume(ResumeSave::One(h)).await;
                }
            }
            Event::FileCompleted { id, index, .. } => {
                if let Some(h) = self.hash_of(id) {
                    self.file_completed(h, id, index).await;
                }
            }
            Event::TorrentFinished { id } => self.on_finished(id).await,
            Event::TorrentError {
                id, error, kind, ..
            } => {
                if self.preview_failed(id, &error).await {
                    return;
                }
                if let Some(h) = self.hash_of(id) {
                    self.lifecycle(h, TimelineKind::Error, Some(error.clone()))
                        .await;
                    self.logs.log(
                        LogLevel::Error,
                        LogTopic::Torrents,
                        Some(hex(&h)),
                        format!(
                            "torrent {} stopped: {error} ({})",
                            self.name_of(&h),
                            kind_text(kind)
                        ),
                    );
                }
            }
            Event::PeerBanned { id, ip, reason, .. } => {
                let hash = self.hash_of(id);
                let name = hash.map(|h| self.name_of(&h));
                self.logs.peer(
                    ip,
                    true,
                    PeerLogSource::Engine,
                    hash.map(|h| hex(&h)),
                    match name {
                        Some(n) => format!("{reason} ({n})"),
                        None => reason,
                    },
                );
            }
            Event::PeerDisconnected { id, info, .. } => {
                if let Ok(stats) = &self.stats {
                    let loc = self.geo.lookup(info.addr.ip());
                    let st = self.state();
                    if let Some(h) = st.by_id.get(&id).copied() {
                        stats.peer_closed(now(), h, &PeerSample::of(&info), &|_| loc.clone());
                    }
                }
            }
            Event::TrackerReply {
                id,
                url,
                interval,
                response_time,
                ..
            } => {
                if let Ok(stats) = &self.stats {
                    stats.announce(now(), &url, true);
                }
                if let Some(h) = self.hash_of(id)
                    && let Some(e) = self.state().torrents.get_mut(&h)
                {
                    e.tracker_failures.remove(&url);
                    e.tracker_replies.insert(
                        url,
                        TrackerReplyInfo {
                            interval: interval.as_secs(),
                            response_time: response_time.as_secs_f64(),
                        },
                    );
                }
            }
            Event::TrackerError { id, url, error } => {
                let t = now();
                if let Ok(stats) = &self.stats {
                    stats.announce(t, &url, false);
                }
                if let Some(h) = self.hash_of(id)
                    && let Some(e) = self.state().torrents.get_mut(&h)
                {
                    let f = e
                        .tracker_failures
                        .entry(url)
                        .or_insert_with(|| TrackerFailure {
                            fails: 0,
                            error: String::new(),
                            since: t,
                            last: t,
                        });
                    f.fails = f.fails.saturating_add(1);
                    f.error = error;
                    f.last = t;
                }
            }
            Event::ScrapeReply {
                id,
                complete,
                incomplete,
                downloaded,
                ..
            } => {
                if let (Some(h), Ok(stats)) = (self.hash_of(id), &self.stats) {
                    stats.scraped(h, complete, incomplete, downloaded);
                }
            }
            Event::PeerConnected { incoming: true, .. } => {
                self.state().incoming_seen = true;
            }
            Event::ExternalAddress { ip } => {
                self.logs.info(
                    LogTopic::Network,
                    format!("external address detected: {ip}"),
                );
            }
            Event::Lagged { dropped } => {
                self.logs.warn(
                    LogTopic::Daemon,
                    format!("{dropped} engine events were dropped; refreshing all caches"),
                );
                {
                    let mut st = self.state();
                    for e in st.torrents.values_mut() {
                        e.tracker_urls = None;
                        e.content = None;
                        // An answer may be among the dropped events: the
                        // next failure brings a tracker back.
                        e.tracker_failures.clear();
                    }
                }
                self.clear_file_index();
                // `run` reconciles the state once the queue is empty.
            }
            _ => {}
        }
    }

    /// A magnet's metadata arrived: keep the `.torrent`, then apply what
    /// waited for it.
    async fn on_metadata(self: &Arc<Self>, id: TorrentId) {
        let Some(hash) = self.hash_of(id) else {
            return;
        };
        // Handled already (the record drops the magnet link once the
        // `.torrent` is stored): a reconciliation after `Lagged` and the
        // event itself can both get here.
        if self
            .state()
            .torrents
            .get(&hash)
            .is_some_and(|e| e.record.magnet.is_none())
        {
            return;
        }
        self.lifecycle(hash, TimelineKind::Metadata, None).await;
        match self.session.torrent_file(id).await {
            Ok(Some(bytes)) => {
                let store = self.store.clone();
                let h = hex(&hash);
                match blocking(move || store.save_metainfo(&h, &bytes)).await {
                    Ok(()) => {
                        let _ = self.update_record(hash, |r| r.magnet = None).await;
                    }
                    Err(e) => {
                        self.logs.warn_on(
                            LogTopic::Torrents,
                            &hash,
                            format!("saving metadata of {}: {e}", hex(&hash)),
                        );
                    }
                }
            }
            Ok(None) => {}
            Err(e) => self.logs.warn_on(
                LogTopic::Torrents,
                &hash,
                format!("reading metadata of {}: {e}", hex(&hash)),
            ),
        }
        {
            let mut st = self.state();
            if let Some(e) = st.torrents.get_mut(&hash) {
                e.content = None;
                e.tracker_urls = None;
            }
        }
        self.invalidate_files(&hash);
        let status = self.session.status(id).await;
        // Trackers from the settings only once we know the torrent is public
        // (AGENTS.md rule 2).
        if let Ok(s) = &status
            && !s.private
        {
            let urls = self.settings().add_trackers;
            self.add_auto_trackers(id, &urls).await;
            let fetched = self.fetched_trackers();
            self.add_auto_trackers(id, &fetched).await;
        }
        if let Some(dir) = self.settings().export_dir {
            self.export_torrent(hash, id, &dir).await;
        }
        self.logs.info_on(
            LogTopic::Torrents,
            &hash,
            format!("received metadata for {}", self.name_of(&hash)),
        );
        match status {
            Ok(s) if s.state == urtorrent::TorrentState::Held => {
                self.finish_hold(hash, id).await;
            }
            _ => {
                self.apply_suffix(hash, id).await;
                let first_last = self
                    .state()
                    .torrents
                    .get(&hash)
                    .is_some_and(|e| e.record.first_last_piece_priority);
                if first_last && let Err(e) = self.apply_first_last(id, true).await {
                    self.logs.warn_on(
                        LogTopic::Torrents,
                        &hash,
                        format!("{}: first and last pieces: {e}", self.name_of(&hash)),
                    );
                }
            }
        }
    }

    async fn on_finished(self: &Arc<Self>, id: TorrentId) {
        let Some(hash) = self.hash_of(id) else {
            return;
        };
        self.logs.info_on(
            LogTopic::Torrents,
            &hash,
            format!("finished downloading {}", self.name_of(&hash)),
        );
        self.lifecycle(hash, TimelineKind::Finished, None).await;
        self.save_resume(ResumeSave::One(hash)).await;
        let target = {
            let st = self.state();
            st.torrents
                .get(&hash)
                .filter(|e| e.record.download_path.is_some())
                .map(|e| (e.record.save_path.clone(), e.record.auto_management))
        };
        let s = self.settings();
        if let Some(dir) = s.export_dir_finished {
            self.export_torrent(hash, id, &dir).await;
        }
        match target {
            Some((path, managed)) => self.spawn_move(
                hash,
                id,
                super::ops::MoveTo::Save { path, managed },
                s.recheck_on_completion,
            ),
            None if s.recheck_on_completion => self.recheck_finished(hash, id).await,
            None => {}
        }
    }

    /// After `Event::Lagged`, once the events queued behind the gap are
    /// handled (`run`): do what the dropped ones would have done. Magnets
    /// whose metadata is not stored yet (`on_metadata` also finishes their
    /// hold), complete torrents still in their download path, previews that
    /// settled, and, in the background, the incomplete-file suffix.
    ///
    /// Held torrents are left alone: a magnet's hold ends in `on_metadata`,
    /// and any other held torrent is a `.torrent` whose add is still under
    /// way (`add_one` ends its hold after the layout renames).
    async fn reconcile_after_lag(self: &Arc<Self>) {
        let Ok(statuses) = self.session.statuses().await else {
            return;
        };
        let mut metadata_ids = Vec::new();
        let mut finished_ids = Vec::new();
        let mut suffix_ids = Vec::new();
        let mut preview_ready = Vec::new();
        let mut preview_err = Vec::new();
        let has_suffix = self.incomplete_suffix().is_some();
        {
            let st = self.state();
            for s in &statuses {
                if let Some(e) = st.torrents.get(&s.info_hash) {
                    if s.has_metadata && e.record.magnet.is_some() {
                        metadata_ids.push(e.id);
                    }
                    // A complete torrent's download path is cleared when it
                    // moves on: one still set missed its `TorrentFinished`
                    // (or its move failed, and this tries again).
                    if s.complete && e.record.download_path.is_some() && !e.moving {
                        finished_ids.push(e.id);
                    }
                    if has_suffix
                        && s.has_metadata
                        && !e.moving
                        && !matches!(
                            s.state,
                            urtorrent::TorrentState::Checking
                                | urtorrent::TorrentState::QueuedForChecking
                                | urtorrent::TorrentState::Held
                        )
                    {
                        suffix_ids.push((s.info_hash, e.id));
                    }
                } else if let Some(p_id) = st.previews.get(&s.info_hash).and_then(|p| p.id_opt())
                    && p_id == s.id
                {
                    if s.has_metadata {
                        preview_ready.push(p_id);
                    } else if let Some(err) = &s.error {
                        preview_err.push((p_id, err.clone()));
                    }
                }
            }
        }
        for id in metadata_ids {
            self.on_metadata(id).await;
        }
        for id in finished_ids {
            self.on_finished(id).await;
        }
        for id in preview_ready {
            self.preview_metadata(id).await;
        }
        for (id, err) in preview_err {
            self.preview_failed(id, &err).await;
        }
        // One `files` call per torrent: with thousands of torrents that
        // would hold up the event pump (and lag it again), so it runs
        // beside it, one pass at a time.
        if !suffix_ids.is_empty() {
            let d = self.clone();
            tokio::spawn(async move {
                let _one_pass = d.suffix_lock.lock().await;
                for (hash, id) in suffix_ids {
                    if d.is_closed() {
                        return;
                    }
                    let current = d.state().torrents.get(&hash).is_some_and(|e| e.id == id);
                    if current {
                        d.apply_suffix(hash, id).await;
                    }
                }
            });
        }
    }
}
