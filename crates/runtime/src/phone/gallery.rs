//! TD-063. Android Hub.kt and iOS Hub.swift use short, session-local media
//! IDs. Only a local click can turn on browsing or request an original.
use super::*;
use base64_simd::STANDARD;
use image::{DynamicImage, Frame, ImageDecoder, codecs::jpeg::JpegDecoder};
use std::{collections::VecDeque, io::Cursor, sync::Arc};

#[derive(Clone, Copy)]
pub enum GalleryAction {
    Open,
    Close,
    Ask,
    Refresh,
    Previous,
    Next,
    Import(Selection),
}

#[derive(Clone)]
pub struct Photo {
    id: String,
    pub name: String,
    pub video: bool,
    pub size: u64,
    pub dimensions: (u32, u32),
    pub thumbnail: Option<Arc<Frame>>,
}

#[derive(Clone, Default)]
pub struct GalleryView {
    pub revision: u64,
    pub open: bool,
    pub backup: bool,
    pub permission: Permission,
    pub loading: bool,
    pub previous: bool,
    pub next: bool,
    pub items: Arc<[Photo]>,
    pub notice: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Gallery {
    view: GalleryView,
    // Reset on refresh. Only opaque numeric cursor strings go back to the phone.
    before: String,
    next: Option<String>,
    history: VecDeque<String>,
    thumbnails: Vec<String>,
    deadline: Option<Instant>,
}

pub(super) fn cursor(s: &str) -> bool {
    let numeric = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    s.len() <= 40
        && s.split_once(':')
            .map_or_else(|| numeric(s), |(date, id)| numeric(date) && numeric(id))
}

fn parse_page(m: &Value) -> Option<(Vec<Photo>, Option<String>)> {
    let rows = m["items"].as_array().filter(|rows| rows.len() <= PAGE)?;
    let mut items = Vec::<Photo>::with_capacity(rows.len());
    for row in rows {
        let id = row["id"].as_str()?;
        let video = row["video"].as_bool()?;
        let n = id.strip_prefix(if video { 'v' } else { 'i' })?;
        if !(1..=19).contains(&n.len())
            || !n.bytes().all(|b| b.is_ascii_digit())
            || items.iter().any(|item| item.id == id)
        {
            return None;
        }
        let dimension =
            |key: &str| u32::try_from(row[key].as_u64().unwrap_or_default()).unwrap_or_default();
        items.push(Photo {
            id: id.into(),
            name: twindesk_session::display_name(row["name"].as_str().unwrap_or_default(), id),
            video,
            size: row["size"].as_u64().unwrap_or_default(),
            dimensions: (dimension("w"), dimension("h")),
            thumbnail: None,
        });
    }
    let next = if m["more"] == true && !items.is_empty() {
        Some(
            m["next"]
                .as_str()
                .filter(|s| cursor(s) && *s != m["before"])?
                .to_owned(),
        )
    } else {
        None
    };
    Some((items, next))
}

fn thumbnail(data: &Value) -> Option<Arc<Frame>> {
    let data = data.as_str()?.strip_prefix("data:image/jpeg;base64,")?;
    if data.len() > 128 * 1024 {
        return None;
    }
    let jpeg = STANDARD.decode_to_vec(data).ok()?;
    let mut decoder = JpegDecoder::new(Cursor::new(jpeg)).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(512);
    limits.max_image_height = Some(512);
    limits.max_alloc = Some(4 * 1024 * 1024);
    decoder.set_limits(limits).ok()?;
    let mut rgba = DynamicImage::from_decoder(decoder)
        .ok()?
        .thumbnail(96, 96)
        .into_rgba8();
    for pixel in rgba.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(Frame::new(rgba)))
}

impl Gallery {
    pub(super) fn can_backup(&self) -> bool {
        self.view.open
            && self.view.backup
            && !self.view.loading
            && matches!(
                self.view.permission,
                Permission::Granted | Permission::Partial
            )
    }

    pub(super) fn open(&self) -> bool {
        self.view.open
    }

    pub(super) fn publish(&self, state: &State) {
        state.edit(|v| v.phone.gallery = self.view.clone());
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    fn reset(&mut self) {
        let revision = self.view.revision.wrapping_add(1);
        *self = Self::default();
        self.view.revision = revision;
    }

    fn wait(&mut self) {
        self.deadline = Some(Instant::now() + TIMEOUT);
        self.view.loading = true;
        self.view.notice = None;
    }

    pub(super) fn timeout(&mut self) {
        self.deadline = None;
        self.view.loading = false;
        self.view.notice = Some("手机相册响应超时，请刷新。");
    }

    fn page(&mut self, tx: &Sender<Value>) {
        self.view.items = Arc::default();
        self.view.revision = self.view.revision.wrapping_add(1);
        self.thumbnails.clear();
        self.next = None;
        self.view.next = false;
        self.view.previous = !self.history.is_empty();
        self.view.notice = None;
        if tx
            .try_send(json!({"t":"media.list","kind":"all","before":self.before,"n":PAGE}))
            .is_ok()
        {
            self.wait();
        } else {
            self.view.notice = Some("手机连接繁忙，请重试。");
        }
    }

    pub(super) fn act(
        &mut self,
        revision: u64,
        action: GalleryAction,
        tx: &Sender<Value>,
    ) -> Result<()> {
        use GalleryAction::*;
        if revision != self.view.revision && !matches!(action, Close) {
            return Ok(());
        }
        match action {
            Close if self.view.open => {
                self.reset();
                // A stalled peer cannot leave browsing enabled after local revocation.
                tx.send_timeout(policy(Scope::Disabled), Duration::from_millis(350))
                    .map_err(|_| anyhow::anyhow!("手机连接繁忙"))?;
            }
            _ if self.view.loading => {}
            // Always recheck permission before returning to the first page.
            Open | Refresh if self.view.open == matches!(action, Refresh) => {
                if tx.try_send(policy(Scope::Gallery)).is_ok() {
                    self.reset();
                    self.view.open = true;
                    self.wait();
                } else {
                    self.view.notice = Some("手机连接繁忙，请重试。");
                }
            }
            _ if !self.view.open => {}
            Ask if self.view.permission == Permission::Ask => {
                self.view.notice = Some(
                    if tx.try_send(json!({"t":"hub.ask","what":"media"})).is_ok() {
                        "请在手机上确认照片权限。"
                    } else {
                        "手机连接繁忙，请重试。"
                    },
                );
            }
            _ if !matches!(
                self.view.permission,
                Permission::Granted | Permission::Partial
            ) => {}
            Next => {
                if let Some(next) = self.next.take() {
                    if self.history.len() == 64 {
                        self.history.pop_front();
                    }
                    self.history
                        .push_back(std::mem::replace(&mut self.before, next));
                    self.page(tx);
                }
            }
            Previous => {
                if let Some(before) = self.history.pop_back() {
                    self.before = before;
                    self.page(tx);
                }
            }
            Import(selection) => {
                if let Some(items) = selected(&self.view.items, selection) {
                    let ids: Vec<_> = items.iter().map(|item| &item.id).collect();
                    // No file path is accepted here. The phone responds as an ordinary
                    // file.offer with its own batch ID and all existing checks still apply.
                    self.view.notice = Some(
                        if tx.try_send(json!({"t":"media.save","ids":ids})).is_ok() {
                            "已请求原件，请在手机文件传输中查看接收结果。"
                        } else {
                            "手机连接繁忙，请重试。"
                        },
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn wire(&mut self, m: &Value, tx: &Sender<Value>) -> bool {
        if !self.view.open {
            return false;
        }
        match m["t"].as_str() {
            Some("hub.set") if m["what"] == "media" && m["on"] == false => {
                self.reset();
                self.view.notice = Some("手机已关闭相册共享。");
            }
            Some("hub.state") => {
                let permission = match m["media"]["perm"].as_str() {
                    Some("ok") => Permission::Granted,
                    Some("partial") => Permission::Partial,
                    Some("ask") => Permission::Ask,
                    _ => Permission::Denied,
                };
                if permission == self.view.permission {
                    if self.view.backup && m["media"]["backup"] != true {
                        self.view.backup = false;
                        return true;
                    }
                    return false;
                }
                if self.view.permission == Permission::Unknown && !self.view.loading {
                    return false;
                }
                // Once a gallery has loaded, any change in scope invalidates
                // the page. Require a local click before another query.
                let was_allowed = matches!(
                    self.view.permission,
                    Permission::Granted | Permission::Partial
                );
                self.reset();
                self.view.open = true;
                if was_allowed {
                    self.view.notice = Some("手机照片权限已变更，请刷新。");
                    return true;
                }
                self.view.permission = permission;
                self.view.backup = m["media"]["backup"] == true;
                if matches!(permission, Permission::Granted | Permission::Partial) {
                    self.page(tx);
                }
            }
            Some("media.list")
                if self.view.loading
                    && matches!(
                        self.view.permission,
                        Permission::Granted | Permission::Partial
                    )
                    && m["kind"] == "all"
                    && m["before"] == self.before
                    && m.get("album").is_none() =>
            {
                self.deadline = None;
                self.view.loading = false;
                let Some((items, next)) = parse_page(m) else {
                    self.view.notice = Some("手机相册列表无效，请刷新。");
                    return true;
                };
                self.view.next = next.is_some();
                self.next = next;
                self.thumbnails = items.iter().map(|item| item.id.clone()).collect();
                self.view.items = items.into();
                if self.thumbnails.is_empty() {
                    self.view.notice = Some("手机没有可显示的照片或视频。");
                } else if tx
                    .try_send(json!({"t":"media.thumb","ids":self.thumbnails}))
                    .is_err()
                {
                    self.thumbnails.clear();
                }
            }
            Some("media.thumb") => {
                let Some(index) = self.thumbnails.iter().position(|id| m["id"] == *id) else {
                    return false;
                };
                let id = self.thumbnails.swap_remove(index);
                let Some(frame) = thumbnail(&m["data"]) else {
                    return false;
                };
                if let Some(item) = Arc::make_mut(&mut self.view.items)
                    .iter_mut()
                    .find(|item| item.id == id)
                {
                    item.thumbnail = Some(frame);
                }
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{GalleryAction::*, *};

    #[test]
    fn android_and_ios_require_permission_and_a_current_selection() {
        for (perm, cursor) in [("ok", "1728327000:42"), ("partial", "1728327000123")] {
            let (tx, rx) = flume::bounded(4);
            let mut gallery = Gallery::default();
            let state = json!({"t":"hub.state","media":{"perm":perm}});
            assert!(!gallery.wire(&state, &tx));
            assert!(!gallery.wire(&json!({"t":"hub.set","what":"media","on":true}), &tx));
            assert!(rx.is_empty());
            gallery.act(0, Open, &tx).unwrap();
            let policy = rx.try_recv().unwrap();
            assert_eq!(policy["media"], true);
            for key in ["calls", "messages", "files", "backup", "bt"] {
                assert_eq!(policy[key], false);
            }
            let ask = json!({"t":"hub.state","media":{"perm":"ask"}});
            assert!(gallery.wire(&ask, &tx));
            assert!(rx.is_empty());
            gallery.act(gallery.view.revision, Ask, &tx).unwrap();
            assert_eq!(
                rx.try_recv().unwrap(),
                json!({"t":"hub.ask","what":"media"})
            );
            assert!(gallery.wire(&state, &tx));
            assert_eq!(
                rx.try_recv().unwrap(),
                json!({"t":"media.list","kind":"all","before":"","n":8})
            );
            let page = json!({"t":"media.list","kind":"all","before":"","more":true,"next":cursor,
                "items":[{"id":"i11","video":false,"name":"IMG.JPG","w":800,"h":600},
                         {"id":"v42","video":true,"name":"VID.MOV","size":0}]});
            assert!(gallery.wire(&page, &tx));
            assert_eq!(
                rx.try_recv().unwrap(),
                json!({"t":"media.thumb","ids":["i11","v42"]})
            );
            let revision = gallery.view.revision;
            let mut picks = [false; PAGE];
            picks[..2].fill(true);
            gallery.act(revision, Import(picks), &tx).unwrap();
            assert_eq!(
                rx.try_recv().unwrap(),
                json!({"t":"media.save","ids":["i11","v42"]})
            );
            gallery.act(revision, Next, &tx).unwrap();
            assert_eq!(rx.try_recv().unwrap()["before"], cursor);
            assert!(!gallery.wire(&page, &tx));
            assert!(gallery.wire(
                &json!({"t":"media.list","kind":"all","before":cursor,
                "items":[{"id":"i12","video":false,"name":"IMG2.JPG"}]}),
                &tx
            ));
            assert_eq!(rx.try_recv().unwrap()["ids"], json!(["i12"]));
            picks[1] = false;
            gallery.act(revision, Import(picks), &tx).unwrap();
            assert!(rx.is_empty());
            assert!(gallery.wire(&json!({"t":"hub.set","what":"media","on":false}), &tx));
            assert!(!gallery.view.open && gallery.view.items.is_empty());
            assert!(!gallery.wire(&state, &tx));
            assert!(rx.is_empty());
        }
    }

    #[test]
    fn expired_and_revoked_queries_require_local_refresh() {
        let (tx, rx) = flume::bounded(4);
        let mut gallery = Gallery::default();
        let state = json!({"t":"hub.state","media":{"perm":"ok"}});
        gallery.act(0, Open, &tx).unwrap();
        gallery.timeout();
        assert!(!gallery.wire(&state, &tx));
        gallery.act(gallery.view.revision, Refresh, &tx).unwrap();
        assert!(gallery.wire(&state, &tx));
        assert!(gallery.wire(&json!({"t":"hub.state","media":{"perm":"none"}}), &tx));
        assert!(!gallery.wire(&state, &tx));
        gallery.act(gallery.view.revision, Close, &tx).unwrap();
        assert_eq!(rx.try_iter().last().unwrap(), policy(Scope::Disabled));
        assert!(!gallery.view.open);
    }

    #[test]
    fn validate_page_and_jpeg_before_display() {
        for id in ["../x", "i1/2", "v45", "i", "i12345678901234567890"] {
            assert!(parse_page(&json!({"items":[{"id":id,"video":false}]})).is_none());
        }
        assert!(!cursor("123:456:789"));
        assert!(thumbnail(&json!("data:image/jpeg;base64,Zm9v")).is_none());
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[255, 0, 0], 1, 1, image::ExtendedColorType::Rgb8)
            .unwrap();
        let data = json!(format!(
            "data:image/jpeg;base64,{}",
            STANDARD.encode_to_string(jpeg)
        ));
        let frame = thumbnail(&data).unwrap();
        assert!(frame.buffer().width() <= 96);
        assert!(frame.buffer().get_pixel(0, 0)[2] > 240);
    }
}
