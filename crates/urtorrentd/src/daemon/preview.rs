// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026 urtorrentd contributors

//! Metadata previews (qBittorrent's `fetchMetadata` / `saveMetadata`): a
//! torrent's metadata without adding it. A URL is downloaded and parsed; a
//! magnet link is added to the engine with `hold_after_metadata`, outside the
//! queue and outside the registry (so it is in no list, statistic or file),
//! and once the metadata arrives the daemon keeps the `.torrent` bytes and
//! removes the engine torrent. Adding the same info-hash uses the bytes.
//! Previews live in memory only; one that is not read for
//! [`PREVIEW_TTL`] goes away. The trackers of the `add_trackers` setting are
//! not added to a preview (AGENTS.md rule 2 holds either way: a magnet's
//! privacy is unknown until its metadata arrives).

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use urtorrent::{AddTorrent, InfoHash, TorrentId, TorrentStatus};

use super::Daemon;
use super::add::{Parsed, Source, parse_metadata};
use crate::error::{ApiError, ApiResult, ErrorCode};
use crate::model::{PreviewInfo, PreviewRequest, PreviewState};
use crate::util::{hex, now, parse_hash};

/// Previews at once.
pub(crate) const MAX_PREVIEWS: usize = 32;
/// A preview not read for this long is dropped.
pub(crate) const PREVIEW_TTL: Duration = Duration::from_secs(15 * 60);

/// A preview.
#[derive(Debug)]
pub(crate) struct Preview {
    /// The engine torrent while fetching.
    id: Option<TorrentId>,
    name: String,
    created: u64,
    touched: Instant,
    /// The `.torrent`, once here.
    metainfo: Option<Vec<u8>>,
    error: Option<String>,
    /// The swarm as the trackers last reported it (seeds, leechers), kept
    /// when the engine torrent goes.
    swarm: (Option<u32>, Option<u32>),
}

impl Preview {
    pub(crate) fn id_opt(&self) -> Option<TorrentId> {
        self.id
    }
}

/// What a fetching preview's engine torrent says about its swarm.
#[derive(Debug, Clone, Copy, Default)]
struct Live {
    peers: Option<u32>,
    seeds: Option<u32>,
    swarm: (Option<u32>, Option<u32>),
}

impl Live {
    fn of(s: &TorrentStatus) -> Live {
        Live {
            peers: Some(u32::try_from(s.peers).unwrap_or(u32::MAX)),
            seeds: Some(u32::try_from(s.seeds).unwrap_or(u32::MAX)),
            swarm: (s.swarm_seeders, s.swarm_leechers),
        }
    }
}

fn no_preview(hash: &str) -> ApiError {
    ApiError::not_found(format!("no preview of {hash}"))
}

impl Daemon {
    fn preview_hash(&self, id: TorrentId) -> Option<InfoHash> {
        self.state()
            .previews
            .iter()
            .find(|(_, p)| p.id == Some(id))
            .map(|(h, _)| *h)
    }

    /// Start a preview (or return the one there is).
    pub(crate) async fn create_preview(&self, req: PreviewRequest) -> ApiResult<PreviewInfo> {
        let p: Parsed = self.resolve_url(&req.source, req.cookie.as_deref()).await?;
        let hash = p.hash;
        {
            let _ops = self.ops_after_removal(&hash).await;
            if self.state().torrents.contains_key(&hash) {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::Duplicate,
                    format!("torrent {} is already added", hex(&hash)),
                ));
            }
            // Evict any expired previews before checking the capacity cap, and
            // allow replacing a Failed preview.
            let (evict, exists) = {
                let mut st = self.state();
                let mut evict = Vec::new();
                let old: Vec<InfoHash> = st
                    .previews
                    .iter()
                    .filter(|(_, p)| p.touched.elapsed() >= PREVIEW_TTL)
                    .map(|(h, _)| *h)
                    .collect();
                for h in old {
                    if let Some(p) = st.previews.remove(&h)
                        && let Some(id) = p.id
                    {
                        evict.push(id);
                    }
                }
                if st.previews.get(&hash).is_some_and(|p| p.error.is_some())
                    && let Some(p) = st.previews.remove(&hash)
                    && let Some(id) = p.id
                {
                    evict.push(id);
                }
                let exists = st.previews.contains_key(&hash);
                if !exists && st.previews.len() >= MAX_PREVIEWS {
                    (evict, None)
                } else {
                    (evict, Some(exists))
                }
            };
            for id in evict {
                self.drop_engine_preview(Some(id)).await;
            }
            let Some(exists) = exists else {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    ErrorCode::Busy,
                    format!("{MAX_PREVIEWS} previews at once at most; delete some"),
                ));
            };
            if !exists {
                let (id, metainfo) = match p.source {
                    Source::Metainfo { bytes } => (None, Some(bytes)),
                    Source::Magnet { uri } => {
                        let dir = self.store.root().join("previews");
                        let add = AddTorrent::magnet(uri, dir)
                            .hold_after_metadata(true)
                            .auto_managed(false);
                        let session = self.session.clone();
                        // Spawn the engine add so client disconnect cannot cancel
                        // between add_torrent and previews.insert, leaking a torrent.
                        let id = tokio::spawn(async move { session.add_torrent(add).await })
                            .await
                            .map_err(|e| ApiError::internal(e.to_string()))??;
                        (Some(id), None)
                    }
                };
                self.state().previews.insert(
                    hash,
                    Preview {
                        id,
                        name: p.name,
                        created: now(),
                        touched: Instant::now(),
                        metainfo,
                        error: None,
                        swarm: (None, None),
                    },
                );
                // If metadata or an error arrived before `previews.insert` ran,
                // handle it now so the preview never stalls in `Fetching`.
                if let Some(id) = id
                    && let Ok(s) = self.session.status(id).await
                {
                    if s.has_metadata {
                        self.preview_metadata(id).await;
                    } else if let Some(err) = s.error {
                        self.preview_failed(id, &err).await;
                    }
                }
            }
        }
        self.preview(&hex(&hash)).await
    }

    fn preview_view(&self, hash: &InfoHash, p: &Preview, live: Option<Live>) -> PreviewInfo {
        let metadata = p.metainfo.as_deref().and_then(|b| parse_metadata(b).ok());
        let state = if p.error.is_some() {
            PreviewState::Failed
        } else if metadata.is_some() {
            PreviewState::Ready
        } else {
            PreviewState::Fetching
        };
        let left = PREVIEW_TTL.saturating_sub(p.touched.elapsed());
        PreviewInfo {
            hash: hex(hash),
            name: metadata
                .as_ref()
                .map_or_else(|| p.name.clone(), |m| m.name.clone()),
            state,
            created: p.created,
            expires: now() + left.as_secs(),
            peers: live
                .filter(|_| state == PreviewState::Fetching)
                .and_then(|l| l.peers),
            seeds: live
                .filter(|_| state == PreviewState::Fetching)
                .and_then(|l| l.seeds),
            swarm_seeds: live.map_or(p.swarm.0, |l| l.swarm.0.or(p.swarm.0)),
            swarm_leechers: live.map_or(p.swarm.1, |l| l.swarm.1.or(p.swarm.1)),
            metadata,
            error: p.error.clone(),
        }
    }

    /// One preview (reading it keeps it).
    pub(crate) async fn preview(&self, hash: &str) -> ApiResult<PreviewInfo> {
        let h = parse_hash(hash)
            .ok_or_else(|| ApiError::bad_request(format!("{hash:?} is not an info-hash")))?;
        let id = {
            let mut st = self.state();
            let p = st.previews.get_mut(&h).ok_or_else(|| no_preview(hash))?;
            p.touched = Instant::now();
            p.id
        };
        let live = match id {
            Some(id) => self.session.status(id).await.ok().map(|s| Live::of(&s)),
            None => None,
        };
        let st = self.state();
        let p = st.previews.get(&h).ok_or_else(|| no_preview(hash))?;
        Ok(self.preview_view(&h, p, live))
    }

    /// Every preview (reading them keeps them).
    pub(crate) async fn previews(&self) -> ApiResult<Vec<PreviewInfo>> {
        let statuses = self.session.statuses().await?;
        let mut st = self.state();
        let mut out: Vec<PreviewInfo> = st
            .previews
            .iter_mut()
            .map(|(h, p)| {
                p.touched = Instant::now();
                let live =
                    p.id.and_then(|id| statuses.iter().find(|s| s.id == id).map(Live::of));
                self.preview_view(h, p, live)
            })
            .collect();
        out.sort_by(|a, b| a.created.cmp(&b.created).then(a.hash.cmp(&b.hash)));
        Ok(out)
    }

    /// A ready preview's `.torrent` (qBittorrent's `saveMetadata`).
    pub(crate) fn preview_file(&self, hash: &str) -> ApiResult<Vec<u8>> {
        let h = parse_hash(hash)
            .ok_or_else(|| ApiError::bad_request(format!("{hash:?} is not an info-hash")))?;
        let mut st = self.state();
        let p = st.previews.get_mut(&h).ok_or_else(|| no_preview(hash))?;
        p.touched = Instant::now();
        p.metainfo
            .clone()
            .ok_or_else(|| ApiError::conflict(format!("the metadata of {hash} is not here yet")))
    }

    /// Drop a preview.
    pub(crate) async fn delete_preview(&self, hash: &str) -> ApiResult<()> {
        let h = parse_hash(hash)
            .ok_or_else(|| ApiError::bad_request(format!("{hash:?} is not an info-hash")))?;
        let _ops = self.ops.lock().await;
        let p = self
            .state()
            .previews
            .remove(&h)
            .ok_or_else(|| no_preview(hash))?;
        self.drop_engine_preview(p.id).await;
        Ok(())
    }

    async fn drop_engine_preview(&self, id: Option<TorrentId>) {
        if let Some(id) = id {
            match self.session.remove_torrent(id).await {
                Ok(()) | Err(urtorrent::Error::NoSuchTorrent) => {}
                Err(e) => tracing::debug!("removing a preview: {e}"),
            }
        }
    }

    /// Taken by an add (the ops lock held): the `.torrent` if it is here;
    /// the engine torrent is removed either way.
    pub(crate) async fn take_preview(&self, hash: &InfoHash) -> Option<Vec<u8>> {
        let p = self.state().previews.remove(hash)?;
        self.drop_engine_preview(p.id).await;
        p.metainfo
    }

    /// `MetadataReceived` for a preview: keep the `.torrent`, drop the engine
    /// torrent. Whether `id` was a preview's.
    pub(crate) async fn preview_metadata(&self, id: TorrentId) -> bool {
        let Some(hash) = self.preview_hash(id) else {
            return false;
        };
        let file = self.session.torrent_file(id).await;
        let swarm = self
            .session
            .status(id)
            .await
            .map(|s| (s.swarm_seeders, s.swarm_leechers))
            .unwrap_or_default();
        self.drop_engine_preview(Some(id)).await;
        let mut st = self.state();
        if let Some(p) = st.previews.get_mut(&hash)
            && p.id == Some(id)
        {
            p.id = None;
            p.swarm = swarm;
            match file {
                Ok(Some(bytes)) => p.metainfo = Some(bytes),
                Ok(None) => p.error = Some("the metadata could not be read".into()),
                Err(e) => p.error = Some(e.to_string()),
            }
        }
        true
    }

    /// `TorrentError` for a preview. Whether `id` was a preview's.
    pub(crate) async fn preview_failed(&self, id: TorrentId, error: &str) -> bool {
        let Some(hash) = self.preview_hash(id) else {
            return false;
        };
        self.drop_engine_preview(Some(id)).await;
        if let Some(p) = self.state().previews.get_mut(&hash)
            && p.id == Some(id)
        {
            p.id = None;
            p.error = Some(error.to_string());
        }
        true
    }

    /// Drop the previews nobody read for [`PREVIEW_TTL`] (the tick).
    pub(crate) async fn expire_previews(&self) {
        let _ops = self.ops.lock().await;
        let expired: Vec<Option<TorrentId>> = {
            let mut st = self.state();
            let old: Vec<InfoHash> = st
                .previews
                .iter()
                .filter(|(_, p)| p.touched.elapsed() >= PREVIEW_TTL)
                .map(|(h, _)| *h)
                .collect();
            old.iter()
                .filter_map(|h| st.previews.remove(h))
                .map(|p| p.id)
                .collect()
        };
        for id in expired {
            self.drop_engine_preview(id).await;
        }
    }
}
