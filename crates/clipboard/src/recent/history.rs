// Recent ordering and pin rules: TwinDesk 3.3.5 shared/cliprecent.js
// (C) 2026 inukaasith, GPL-3.0.
use super::{Entry, Settings, View, remove_saved, store::Store, writer::Writer};
use crate::{ClipResult, Item, picture};
use std::{
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) const MAX_PINS: usize = 50;
pub(super) const MAX_IMAGES: usize = 5;
pub(super) const BUDGET: usize = 32 * 1024 * 1024;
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
        let scale = w.max(h).div_ceil(96);
        let small = image::imageops::resize(
            pixels,
            w.div_ceil(scale),
            h.div_ceil(scale),
            image::imageops::FilterType::Nearest,
        );
        let thumbnail = picture::for_system(&small)?;
        Ok(Self {
            entry: Entry {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                received,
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
    profile: PathBuf,
    local_id: String,
    writer: Option<Writer>,
    warning: Option<&'static str>,
    notice: Option<&'static str>,
    pub(crate) dirty: bool,
}

impl History {
    pub(crate) fn new(profile: PathBuf, local_id: String, settings: &Settings) -> Self {
        let mut history = Self {
            profile,
            local_id,
            dirty: true,
            ..Self::default()
        };
        history.storage(settings.save, true);
        if history.trim(settings.size) {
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
        let trimmed = self.trim(new.size);
        if trimmed || (!old.save && new.save) {
            self.changed(None);
        }
    }

    pub(crate) fn view(&self) -> View {
        View {
            entries: self
                .records
                .iter()
                .map(|record| record.entry.clone())
                .collect(),
            warning: self.warning,
            notice: self.notice,
        }
    }

    pub(crate) fn notify(&mut self, message: &'static str) {
        self.notice = Some(message);
        self.dirty = true;
    }

    fn changed(&mut self, notice: Option<&'static str>) {
        self.notice = notice;
        self.dirty = true;
        if let Some(writer) = &self.writer {
            writer.schedule(&self.records);
        }
    }

    pub(crate) fn poll_save(&mut self) {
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
            if r.entry.pinned {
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
        self.records.len() != before
    }

    pub(crate) fn add(&mut self, record: Record, settings: &Settings) {
        if !settings.recording() {
            return;
        }
        if let Some(text) = &record.entry.text
            && let Some(index) = self.records.iter().position(|other| {
                other.entry.received == record.entry.received
                    && other.entry.text.as_ref() == Some(text)
            })
        {
            if self.records[index].entry.pinned || !settings.to_top {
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

    pub(crate) fn pin(&mut self, id: u64, on: bool, size: usize) -> ClipResult<()> {
        let index = self.index(id)?;
        if self.records[index].entry.pinned == on {
            return Ok(());
        }
        if on && self.records.iter().filter(|r| r.entry.pinned).count() >= MAX_PINS {
            return Err("最多可收藏 50 条记录");
        }
        self.records[index].entry.pinned = on;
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
        let pixels = image::RgbaImage::from_pixel(192, 6, image::Rgba([20, 25, 90, 100]));
        let png = picture::for_system(&pixels).unwrap();
        let mut h = History::default();
        for n in 0..MAX_IMAGES {
            h.add(
                Record::image(&pixels, png.clone(), true, n as u64).unwrap(),
                &cfg,
            );
            let id = h.records[0].entry.id;
            h.pin(id, true, cfg.size).unwrap();
        }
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
