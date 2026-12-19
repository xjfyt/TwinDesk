// Recent ordering and pin rules: TwinDesk 3.3.5 shared/cliprecent.js
// (C) 2026 inukaasith, GPL-3.0.
use super::{Entry, Settings, View, remove_saved, store::Store, writer::Writer};
use crate::{
    ClipResult, Item, picture,
    wire::{QUEUE_BYTES, QUEUE_ITEMS},
};
use std::{
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub(super) const MAX_PINS: usize = 50;
pub(super) const MAX_IMAGES: usize = 5;
pub(super) const BUDGET: usize = 32 * 1024 * 1024;
const DAY_MS: u64 = 86_400_000;
const MISSING: &str = "这条记录已失效";
const UNAVAILABLE: &str = "无法解锁或读取加密记录，原文件未覆盖。本次新增记录仅在内存中保留。";
const FAILED: &str = "无法更新加密记录，磁盘上的内容可能仍是旧版本。";

// Never reuse an index after an eviction, reload or reconnect.
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) struct Record {
    pub(super) entry: Entry,
    pub(super) png: Option<Arc<Vec<u8>>>,
}

impl Record {
    pub(crate) fn text(text: &str, received: bool, at_ms: u64) -> Self {
        let preview: String = text
            .chars()
            .take(160)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        Self {
            entry: Entry {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                received,
                temporary: false,
                pinned: false,
                at_ms,
                bytes: text.len(),
                preview: preview.into(),
                thumbnail: None,
                text: Some(text.into()),
            },
            png: None,
        }
    }

    pub(crate) fn image(
        pixels: &image::RgbaImage,
        png: impl Into<Arc<Vec<u8>>>,
        received: bool,
        at_ms: u64,
    ) -> ClipResult<Self> {
        let png = png.into();
        let (w, h) = pixels.dimensions();
        // Nearest-neighbor sampling needs only the final pixels. A generic
        // two-pass resizer allocates a full-width intermediate float image.
        let edge = w.max(h).max(96);
        let width = (w * 96).div_ceil(edge);
        let height = (h * 96).div_ceil(edge);
        let small = image::RgbaImage::from_fn(width, height, |x, y| {
            *pixels.get_pixel(
                (2 * x + 1) * w / (2 * width),
                (2 * y + 1) * h / (2 * height),
            )
        });
        let thumbnail = picture::for_system(&small)?;
        Ok(Self {
            entry: Entry {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                received,
                temporary: false,
                pinned: false,
                at_ms,
                bytes: png.len(),
                preview: format!("图片 · {w} × {h}").into(),
                thumbnail: Some(thumbnail.into()),
                text: None,
            },
            png: Some(png),
        })
    }

    fn item(&self) -> ClipResult<Item> {
        match &self.png {
            Some(png) => picture::decode(png).map(Item::Image),
            None => Ok(Item::Text(
                self.entry.text.as_deref().ok_or(MISSING)?.to_owned(),
            )),
        }
    }
}

#[derive(Default)]
pub(crate) struct History {
    records: Vec<Record>,
    retention_ms: u64,
    pruned_at: Option<Instant>,
    snapshot: Option<Arc<[Entry]>>,
    profile: PathBuf,
    local_id: String,
    writer: Option<Writer>,
    warning: Option<&'static str>,
    notice: Option<&'static str>,
    pub(crate) peer_history_only: bool,
    pub(crate) send_notice: Option<&'static str>,
    pub(crate) dirty: bool,
}

impl History {
    pub(crate) fn new(profile: PathBuf, local_id: String, settings: &Settings) -> Self {
        let mut history = Self {
            profile,
            local_id,
            retention_ms: u64::from(settings.keep_days) * DAY_MS,
            dirty: true,
            ..Self::default()
        };
        history.storage(settings.save, true);
        let expired = history.prune();
        if history.trim(settings.size) || expired {
            history.changed(None);
        }
        history
    }

    fn storage(&mut self, save: bool, initial: bool) {
        if let Some(writer) = self.writer.take() {
            writer.discard();
        }
        self.warning = None;
        if !save {
            if self.profile.is_absolute() && remove_saved(&self.profile).is_err() {
                self.warning = Some("未能删除旧的加密记录，请检查配置目录权限。");
            }
        } else if let Ok((store, records)) = Store::open(&self.profile, &self.local_id)
            && (initial || records.is_empty())
        {
            self.records.extend(records);
            match Writer::start(move |snapshot| store.save(snapshot)) {
                Ok(writer) => self.writer = Some(writer),
                Err(_) => self.warning = Some(UNAVAILABLE),
            }
        } else {
            self.warning = Some(UNAVAILABLE);
        }
        self.dirty = true;
    }

    pub(crate) fn configure(&mut self, old: &Settings, new: &Settings) {
        if new.save != old.save {
            self.storage(new.save, false);
        }
        self.retention_ms = u64::from(new.keep_days) * DAY_MS;
        let expired = self.prune();
        let trimmed = self.trim(new.size);
        if expired || trimmed || (!old.save && new.save) {
            self.changed(None);
        }
        if old.receive_queue && !new.receive_queue {
            self.records.retain(|r| !r.entry.temporary);
            self.snapshot = None;
            self.notice = None;
            self.dirty = true;
        }
    }

    pub(crate) fn view(&mut self) -> View {
        // Save status and private copies only change the notice. Preserve
        // snapshot identity so the UI can reuse its full-text search.
        let entries = self
            .snapshot
            .get_or_insert_with(|| self.records.iter().map(|r| r.entry.clone()).collect());
        View {
            entries: entries.clone(),
            peer_history_only: self.peer_history_only,
            send_notice: self.send_notice,
            warning: self.warning,
            notice: self.notice,
            ..Default::default()
        }
    }

    pub(crate) fn notify(&mut self, message: &'static str) {
        self.notice = Some(message);
        self.dirty = true;
    }

    fn changed(&mut self, notice: Option<&'static str>) {
        self.snapshot = None;
        self.notice = notice;
        self.dirty = true;
        if let Some(writer) = &self.writer {
            writer.schedule(&self.records);
        }
    }

    // Only ordinary records use our local wall clock. Queue items carry
    // peer timestamps and have their own session-only expiry policy.
    fn prune_at(&mut self, now: u64) -> bool {
        let before = self.records.len();
        self.records.retain(|r| {
            r.entry.pinned
                || r.entry.temporary
                || now.saturating_sub(r.entry.at_ms) < self.retention_ms
        });
        self.records.len() != before
    }

    fn prune(&mut self) -> bool {
        if self.retention_ms == 0 || self.records.is_empty() {
            return false;
        }
        self.pruned_at = Some(Instant::now());
        self.prune_at(crate::worker::now_ms())
    }

    pub(crate) fn expire(&mut self) {
        if self.prune() {
            self.changed(None);
        }
    }

    pub(crate) fn poll_save(&mut self) {
        // Reuse the worker's normal tick; never create an expiry timer.
        if self.retention_ms != 0
            && !self.records.is_empty()
            && self
                .pruned_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            self.expire();
        }
        if let Some(writer) = &self.writer {
            let warning = writer.failed().then_some(FAILED);
            if warning != self.warning {
                self.warning = warning;
                self.dirty = true;
            }
        }
    }

    // Reserve the pins first. Evict whole items, never leave a picture
    // preview that silently copies something else or cannot be restored.
    fn trim(&mut self, size: usize) -> bool {
        let before = self.records.len();
        let mut left = size.min(100);
        let mut images = MAX_IMAGES;
        let mut bytes = BUDGET;
        for r in self.records.iter().filter(|r| r.entry.pinned) {
            bytes -= r.entry.bytes;
            images -= usize::from(r.png.is_some());
        }
        self.records.retain(|r| {
            if r.entry.pinned || r.entry.temporary {
                return true;
            }
            if left == 0 || r.entry.bytes > bytes || (images == 0 && r.png.is_some()) {
                return false;
            }
            bytes -= r.entry.bytes;
            images -= usize::from(r.png.is_some());
            left -= 1;
            true
        });
        // Offline messages have a separate, memory-only allowance. They
        // cannot evict a normal record or a saved favorite.
        let mut queued = size.min(QUEUE_ITEMS);
        let mut available = bytes.min(QUEUE_BYTES);
        self.records.retain(|r| {
            if !r.entry.temporary {
                return true;
            }
            if queued == 0 || r.entry.bytes > available {
                return false;
            }
            queued -= 1;
            available -= r.entry.bytes;
            true
        });
        self.records.len() != before
    }

    pub(crate) fn receive_queue(&mut self, items: Vec<(&str, u64)>, settings: &Settings) {
        if !settings.recording() || !settings.receive_queue {
            return;
        }
        // The original queue is oldest first. Update the UI once, without
        // scheduling an encrypted snapshot or touching the clipboard.
        let mut added = false;
        for (text, at) in items {
            if self
                .records
                .iter()
                .any(|r| r.entry.received && r.entry.text.as_deref() == Some(text))
            {
                continue;
            }
            let mut record = Record::text(text, true, at);
            record.entry.temporary = true;
            self.records.insert(0, record);
            added = true;
        }
        if added {
            self.trim(settings.size);
            self.snapshot = None;
            if self.records.iter().any(|r| r.entry.temporary) {
                self.notify("离线文字仅在本次连接的最近记录中可用");
            } else {
                self.notify("最近记录容量不足，未接收离线文字");
            }
        }
    }

    pub(crate) fn add(&mut self, record: Record, settings: &Settings) {
        if !settings.recording() {
            return;
        }
        if let Some(index) = self.records.iter().position(|other| {
            other.entry.received == record.entry.received
                && other.entry.bytes == record.entry.bytes
                && other.entry.text == record.entry.text
                && other.png == record.png
        }) {
            if self.records[index].entry.pinned
                || (!settings.to_top && !self.records[index].entry.temporary)
            {
                return;
            }
            self.records.remove(index);
        }
        let id = record.entry.id;
        self.records.insert(0, record);
        self.trim(settings.size);
        if self.records.first().is_some_and(|r| r.entry.id == id) {
            self.changed(None);
        } else {
            self.notify("收藏已占满容量，本条未记录");
        }
    }

    fn index(&self, id: u64) -> ClipResult<usize> {
        self.records
            .iter()
            .position(|r| r.entry.id == id)
            .ok_or(MISSING)
    }

    pub(crate) fn item(&self, id: u64) -> ClipResult<Item> {
        self.records[self.index(id)?].item()
    }

    pub(crate) fn merge(&self, ids: &[u64]) -> ClipResult<Item> {
        if !(2..=super::MAX_SELECTION).contains(&ids.len()) {
            return Err("请选择 2 至 20 条文本");
        }
        self.selection(ids, false).map(Item::Text)
    }

    pub(crate) fn selection(&self, ids: &[u64], for_peer: bool) -> ClipResult<String> {
        if !(1..=super::MAX_SELECTION).contains(&ids.len()) {
            return Err(MISSING);
        }
        // Resolve the entire ordered selection in the worker. Never silently
        // omit an evicted item or forward temporary queue entries.
        let mut texts = Vec::with_capacity(ids.len());
        let mut bytes = (ids.len() - 1) * super::SEPARATOR.len();
        for (i, &id) in ids.iter().enumerate() {
            if ids[..i].contains(&id) {
                return Err(MISSING);
            }
            let entry = &self.records[self.index(id)?].entry;
            if for_peer && entry.temporary {
                return Err("临时接收的文字不能转发");
            }
            let text = entry.text.as_deref().ok_or(MISSING)?;
            bytes += text.len();
            if bytes > super::MAX_TEXT_BYTES {
                return Err("合并后超过 256 KiB，请减少所选文本");
            }
            texts.push(text);
        }
        Ok(texts.join(super::SEPARATOR))
    }

    pub(crate) fn pin(&mut self, id: u64, on: bool, size: usize) -> ClipResult<()> {
        let index = self.index(id)?;
        if self.records[index].entry.temporary {
            return Err("临时接收的文字不能收藏");
        }
        if self.records[index].entry.pinned == on {
            return Ok(());
        }
        if on && self.records.iter().filter(|r| r.entry.pinned).count() >= MAX_PINS {
            return Err("最多可收藏 50 条记录");
        }
        self.records[index].entry.pinned = on;
        if !on {
            self.prune();
        }
        self.trim(size);
        self.changed(None);
        Ok(())
    }

    pub(crate) fn remove(&mut self, id: u64) -> ClipResult<()> {
        let index = self.index(id)?;
        self.records.remove(index);
        self.changed(None);
        Ok(())
    }

    pub(crate) fn clear(&mut self) {
        self.records.retain(|r| r.entry.pinned);
        self.changed(Some("已清空未收藏的记录"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_limit_is_opt_in_and_skips_favorites_and_temporary_messages() {
        let mut history = History::default();
        let cfg = Settings {
            receive_queue: true,
            ..Default::default()
        };
        history.add(Record::text("favorite", false, 1), &cfg);
        let pin = history.view().entries[0].id;
        history.pin(pin, true, cfg.size).unwrap();
        history.add(Record::text("ordinary", false, 2), &cfg);
        history.receive_queue(vec![("temporary", 1)], &cfg);
        let snapshot = history.view().entries;
        assert_eq!(snapshot.len(), 3);
        let old = snapshot
            .iter()
            .find(|e| e.preview.as_ref() == "ordinary")
            .unwrap()
            .id;
        history.expire();
        assert!(Arc::ptr_eq(&snapshot, &history.view().entries));
        let next = Settings {
            keep_days: 1,
            ..cfg.clone()
        };
        history.configure(&cfg, &next);
        let trimmed = history.view().entries;
        assert_eq!(trimmed.len(), 2);
        assert!(trimmed.iter().all(|e| e.pinned || e.temporary));
        assert!(history.selection(&[old], true).is_err());
        history.pin(pin, false, cfg.size).unwrap();
        assert_eq!(history.view().entries.len(), 1);
        history.configure(&next, &Settings::default());
        assert!(history.view().entries.is_empty());
    }

    #[test]
    fn retention_uses_wall_clock_age_and_rewrites_the_saved_snapshot() {
        let mut history = History {
            retention_ms: DAY_MS,
            ..Default::default()
        };
        history.records.push(Record::text("old", false, 1));
        assert!(!history.prune_at(0));
        assert!(!history.prune_at(DAY_MS));
        assert!(history.prune_at(DAY_MS + 1));
        let (tx, rx) = flume::bounded(1);
        history.writer = Some(
            Writer::start(move |snapshot| {
                tx.send(snapshot.len())?;
                Ok(())
            })
            .unwrap(),
        );
        history.records.push(Record::text("old", false, 1));
        let snapshot = history.view().entries;
        history.poll_save();
        assert!(history.view().entries.is_empty());
        assert!(!Arc::ptr_eq(&snapshot, &history.view().entries));
        drop(history);
        assert_eq!(rx.try_recv().unwrap(), 0);
    }

    #[test]
    fn merge_preserves_order_and_rejects_partial_or_oversize_selections() {
        let mut h = History::default();
        let cfg = Settings::default();
        h.add(Record::text("第一", false, 1), &cfg);
        h.add(Record::text("second", true, 2), &cfg);
        let entries = h.view().entries;
        let (a, b) = (entries[1].id, entries[0].id);
        assert!(
            matches!(h.merge(&[a,b]), Ok(Item::Text(t)) if t == ["第一","second"].join(super::super::SEPARATOR))
        );
        assert!(h.merge(&[a, a]).is_err());
        assert!(h.merge(&[b]).is_err());
        h.notify("notice");
        assert!(Arc::ptr_eq(&entries, &h.view().entries));
        h.add(Record::text(&"x".repeat(crate::MAX_TEXT), true, 3), &cfg);
        let large = h.view().entries[0].id;
        assert!(h.merge(&[a, large]).is_err());
        h.remove(b).unwrap();
        assert!(h.merge(&[a, b]).is_err());
    }

    #[test]
    fn duplicate_rules_pins_and_stale_actions() {
        let mut cfg = Settings {
            size: 2,
            ..Default::default()
        };
        let mut h = History::default();
        h.add(Record::text("first", false, 1), &cfg);
        let stale = h.records[0].entry.id;
        h.add(Record::text("second", false, 2), &cfg);
        cfg.to_top = false;
        h.add(Record::text("first", false, 3), &cfg);
        assert_eq!(h.records[1].entry.at_ms, 1);
        cfg.to_top = true;
        h.add(Record::text("first", false, 4), &cfg);
        assert_eq!(h.records[0].entry.at_ms, 4);
        assert!(h.item(stale).is_err());
        assert!(h.remove(stale).is_err());
        let pin = h.records[0].entry.id;
        h.pin(pin, true, cfg.size).unwrap();
        h.add(Record::text("first", true, 5), &cfg);
        h.add(Record::text("first", false, 6), &cfg);
        assert_eq!(h.records.len(), 3);
        assert!(h.records[0].entry.received);
        assert_eq!(h.records[1].entry.id, pin);
        cfg.paused = true;
        h.add(Record::text("not listed", false, 7), &cfg);
        assert_eq!(h.records[0].entry.at_ms, 5);
        h.clear();
        assert_eq!(h.records.len(), 1);
        assert!(matches!(h.item(pin), Ok(Item::Text(s)) if s == "first"));
        h.pin(pin, false, 0).unwrap();
        assert!(h.records.is_empty());
    }

    #[test]
    fn bounded_images_copy_original_pixels_and_reserve_pins() {
        let cfg = Settings::default();
        let mut pixels = image::RgbaImage::from_pixel(192, 6, image::Rgba([20, 25, 90, 100]));
        let mut h = History::default();
        for n in 0..MAX_IMAGES {
            pixels.get_pixel_mut(0, 0)[0] = n as u8;
            let png = picture::for_system(&pixels).unwrap();
            h.add(Record::image(&pixels, png, true, n as u64).unwrap(), &cfg);
            let id = h.records[0].entry.id;
            h.pin(id, true, cfg.size).unwrap();
        }
        let png = picture::for_system(&pixels).unwrap();
        h.add(Record::image(&pixels, png, false, 6).unwrap(), &cfg);
        assert_eq!(h.records.len(), MAX_IMAGES);
        let entry = &h.records[0].entry;
        assert_eq!(
            picture::decode(entry.thumbnail.as_ref().unwrap())
                .unwrap()
                .dimensions(),
            (96, 3)
        );
        assert!(matches!(h.item(entry.id), Ok(Item::Image(img)) if img == pixels));
        assert!(entry.matches("图片"));
    }

    #[test]
    fn same_png_respects_direction_pin_and_recency() {
        let mut h = History::default();
        let mut cfg = Settings::default();
        let pixels = image::RgbaImage::from_fn(4096, 1, |x, _| image::Rgba([x as u8, 0, 0, 255]));
        let png = Arc::new(picture::for_system(&pixels).unwrap());
        let copy = |received, at| Record::image(&pixels, png.clone(), received, at).unwrap();
        h.add(copy(true, 1), &cfg);
        h.add(copy(false, 2), &cfg);
        h.add(copy(true, 3), &cfg);
        assert_eq!(h.records.len(), 2);
        let entry = &h.records[0].entry;
        assert_eq!(entry.at_ms, 3);
        let small = picture::decode(entry.thumbnail.as_ref().unwrap()).unwrap();
        assert_eq!(small.dimensions(), (96, 1));
        assert_eq!(small.get_pixel(0, 0), pixels.get_pixel(21, 0));
        let id = entry.id;
        h.pin(id, true, cfg.size).unwrap();
        h.add(copy(true, 4), &cfg);
        cfg.to_top = false;
        h.add(copy(false, 5), &cfg);
        assert_eq!(h.records[0].entry.id, id);
        assert_eq!(h.records[1].entry.at_ms, 2);
    }

    #[test]
    fn search_finds_context_after_multibyte_case_expansion() {
        let full = format!("{}\n👋NEEDLE", "İ".repeat(200));
        let entry = Record::text(&full, false, 1).entry;
        let at = entry.match_offset("needle").unwrap();
        assert_eq!(&full[at..], "NEEDLE");
        let excerpt = entry.excerpt(at);
        assert!(excerpt.starts_with('…'));
        assert!(excerpt.ends_with(" 👋NEEDLE"));
        assert!(!excerpt.contains('\n'));
        assert!(entry.matches("sent"));
        assert!(!entry.matches("received"));
        assert!(!entry.matches("不存在"));
    }

    #[test]
    fn no_profile_never_falls_back_to_plaintext_or_truncates_copy() {
        let mut cfg = Settings {
            save: true,
            ..Default::default()
        };
        let mut h = History::new(PathBuf::new(), "device".into(), &cfg);
        let full = format!("{}尾部Needle", "剪贴板".repeat(100));
        h.add(Record::text(&full, false, 1), &cfg);
        let view = h.view();
        assert!(view.warning.is_some());
        let e = &view.entries[0];
        assert!(!e.preview.contains("尾部"));
        assert!(e.matches("尾部needle"));
        assert!(matches!(h.item(e.id), Ok(Item::Text(s)) if s == full));
        cfg.size = 0;
        h.configure(&Settings::default(), &cfg);
        assert!(h.view().entries.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn encrypted_session_flushes_and_disable_cannot_recreate_history() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Settings {
            save: true,
            ..Default::default()
        };
        let open = || History::new(dir.path().to_owned(), "isolated".into(), &cfg);
        let mut first = open();
        first.add(Record::text("synthetic", false, 1), &cfg);
        drop(first);
        let mut next = open();
        assert!(
            matches!(next.item(next.records[0].entry.id), Ok(Item::Text(t)) if t == "synthetic")
        );
        next.add(Record::text("queued", false, 2), &cfg);
        next.configure(&cfg, &Settings::default());
        drop(next);
        assert!(!dir.path().join(super::super::FILE).exists());
    }

    #[test]
    fn damaged_storage_is_never_overwritten_and_disabling_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(super::super::FILE);
        std::fs::write(&path, []).unwrap();
        let cfg = Settings {
            save: true,
            ..Default::default()
        };
        let mut h = History::new(dir.path().to_owned(), "device".into(), &cfg);
        h.add(Record::text("only in memory", false, 1), &cfg);
        assert!(h.view().warning.is_some());
        assert!(std::fs::read(&path).unwrap().is_empty());
        h.configure(&cfg, &Settings::default());
        assert!(!path.exists());
        assert_eq!(h.view().entries.len(), 1);
    }
}
