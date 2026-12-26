use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAccessibility, NSBezierPath, NSColor, NSCompositingOperation, NSFontWeightSemibold,
    NSGraphicsContext, NSImage, NSImageInterpolation, NSResponder, NSView,
    NSViewLayerContentsRedrawPolicy,
};
use objc2_foundation::{
    NSData, NSError, NSOperationQueue, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLResponse,
    NSURLSession,
};

use super::theme::{color_subdued, color_tile_bg, symbol_with_color};

const MAX_CACHED_IMAGES: usize = 512;
pub const ROW_ART_PX: u32 = 120;
const HOME_ART_PX: u32 = 80;
// mqdefault is 320x180 and views aspect-fill into squares, so 180 px is the largest square it covers
const YTIMG_MQ_PX: u32 = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtFallbackKind {
    Song,
    Playlist,
    Unavailable,
}

#[derive(Clone)]
enum CacheEntry {
    Loading,
    Loaded(Retained<NSImage>),
    Failed,
}

struct SharedQueue {
    completed: Mutex<Vec<(String, Option<Vec<u8>>)>>,
    drain_scheduled: AtomicBool,
}

thread_local! {
    static MAIN_ART_CACHE: RefCell<Option<Weak<RefCell<ArtCacheInner>>>> = const { RefCell::new(None) };
}

type ArtLoadedCb = Rc<dyn Fn(&str, &NSImage)>;

pub struct ArtCacheInner {
    entries: HashMap<String, CacheEntry>,
    lru_order: VecDeque<String>,
    waiters: HashMap<String, Vec<objc2::rc::Weak<ArtView>>>,
    on_loaded: RefCell<Option<ArtLoadedCb>>,
    pending_channel: Arc<SharedQueue>,
}

#[derive(Clone)]
pub struct ArtCache {
    inner: Rc<RefCell<ArtCacheInner>>,
}

impl ArtCache {
    pub fn new(_mtm: MainThreadMarker) -> Self {
        let inner = Rc::new(RefCell::new(ArtCacheInner {
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
            waiters: HashMap::new(),
            on_loaded: RefCell::new(None),
            pending_channel: Arc::new(SharedQueue {
                completed: Mutex::new(Vec::new()),
                drain_scheduled: AtomicBool::new(false),
            }),
        }));
        MAIN_ART_CACHE.with(|slot| {
            *slot.borrow_mut() = Some(Rc::downgrade(&inner));
        });
        Self { inner }
    }

    pub fn set_on_loaded(&self, cb: impl Fn(&str, &NSImage) + 'static) {
        *self.inner.borrow().on_loaded.borrow_mut() = Some(Rc::new(cb));
    }

    pub fn cached_small_image(&self, url: &str) -> Option<Retained<NSImage>> {
        let clean = url.trim();
        if clean.is_empty() {
            return None;
        }
        let inner = self.inner.borrow();
        for key in [
            artwork_url_for_px(clean, ROW_ART_PX),
            artwork_url_for_px(clean, HOME_ART_PX),
            clean.to_owned(),
        ] {
            if let Some(CacheEntry::Loaded(img)) = inner.entries.get(&key) {
                return Some(img.clone());
            }
        }
        None
    }

    pub fn ensure_loaded(&self, url: &str, target_px: u32) -> Option<Retained<NSImage>> {
        let clean = url.trim();
        if clean.is_empty() {
            return None;
        }
        let key = artwork_url_for_px(clean, target_px);
        let needs_fetch = {
            let mut inner = self.inner.borrow_mut();
            match inner.entries.get(&key).cloned() {
                Some(CacheEntry::Loaded(img)) => return Some(img),
                Some(CacheEntry::Loading | CacheEntry::Failed) => false,
                None => {
                    inner.entries.insert(key.clone(), CacheEntry::Loading);
                    true
                }
            }
        };
        if needs_fetch {
            self.start_fetch(&key);
        }
        None
    }

    pub fn bind_art(&self, view: &ArtView, url: Option<&str>, fallback: ArtFallbackKind) {
        self.bind_art_sized(view, url, ROW_ART_PX, fallback);
    }

    pub fn bind_art_sized(
        &self,
        view: &ArtView,
        url: Option<&str>,
        target_px: u32,
        fallback: ArtFallbackKind,
    ) {
        view.set_fallback(fallback);
        let clean_url = url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|u| artwork_url_for_px(u, target_px));
        let Some(url_str) = clean_url.as_deref() else {
            view.set_represented_url(None);
            view.set_image(None);
            return;
        };

        if view.represented_url().as_deref() == Some(url_str) {
            let mut inner = self.inner.borrow_mut();
            match inner.entries.get(url_str).cloned() {
                Some(CacheEntry::Loaded(img)) => {
                    drop(inner);
                    if !view.has_image() {
                        view.set_image(Some(img));
                    }
                    return;
                }
                Some(CacheEntry::Failed) => {
                    return;
                }
                Some(CacheEntry::Loading) => {
                    inner.add_waiter(url_str, view);
                    return;
                }
                None => {
                    if view.has_image() {
                        return;
                    }
                }
            }
        } else {
            view.set_represented_url(Some(url_str));
            view.set_image(None);
        }

        let needs_fetch = {
            let mut inner = self.inner.borrow_mut();
            match inner.entries.get(url_str).cloned() {
                Some(CacheEntry::Loaded(img)) => {
                    drop(inner);
                    view.set_image(Some(img));
                    return;
                }
                Some(CacheEntry::Failed) => {
                    return;
                }
                Some(CacheEntry::Loading) => {
                    inner.add_waiter(url_str, view);
                    false
                }
                None => {
                    inner.entries.insert(url_str.to_string(), CacheEntry::Loading);
                    inner.add_waiter(url_str, view);
                    true
                }
            }
        };

        if needs_fetch {
            self.start_fetch(url_str);
        }
    }

    fn start_fetch(&self, url_str: &str) {
        let ns_url_str = NSString::from_str(url_str);
        let ns_url = if url_str.starts_with('/') {
            Some(NSURL::fileURLWithPath(&ns_url_str))
        } else {
            NSURL::URLWithString(&ns_url_str)
        };
        let Some(ns_url) = ns_url else {
            self.finish_one(url_str.to_string(), None);
            return;
        };

        let url_owned = url_str.to_string();
        let channel = self.inner.borrow().pending_channel.clone();

        let completion = RcBlock::new(
            move |data: *mut NSData, _resp: *mut NSURLResponse, err: *mut NSError| {
                let bytes = if err.is_null() && !data.is_null() {
                    let data_ref: &NSData = unsafe { &*data };
                    let len = data_ref.length();
                    if len > 0 {
                        Some(data_ref.to_vec())
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Ok(mut guard) = channel.completed.lock() {
                    guard.push((url_owned.clone(), bytes));
                }
                if !channel.drain_scheduled.swap(true, Ordering::AcqRel) {
                    let main_block = RcBlock::new(|| {
                        MAIN_ART_CACHE.with(|slot| {
                            if let Some(weak) = slot.borrow().as_ref() {
                                if let Some(rc) = weak.upgrade() {
                                    ArtCacheInner::drain_completed(&rc);
                                }
                            }
                        });
                    });
                    unsafe {
                        NSOperationQueue::mainQueue().addOperationWithBlock(&main_block);
                    }
                }
            },
        );

        let session = NSURLSession::sharedSession();
        let task = unsafe { session.dataTaskWithURL_completionHandler(&ns_url, &completion) };
        task.resume();
    }

    fn finish_one(&self, url: String, bytes: Option<Vec<u8>>) {
        ArtCacheInner::apply_loaded(&self.inner, url, bytes);
    }
}

impl ArtCacheInner {
    fn add_waiter(&mut self, url: &str, view: &ArtView) {
        let list = self.waiters.entry(url.to_string()).or_default();
        let view_ptr = view as *const ArtView;
        let mut already = false;
        list.retain(|w| {
            let Some(loaded) = w.load() else {
                return false;
            };
            if Retained::as_ptr(&loaded) == view_ptr {
                already = true;
            }
            true
        });
        if !already {
            list.push(view.weak_ref());
        }
    }

    fn drain_completed(rc: &Rc<RefCell<Self>>) {
        loop {
            let items: Vec<(String, Option<Vec<u8>>)> = {
                let guard = rc.borrow();
                let Ok(mut q) = guard.pending_channel.completed.lock() else {
                    guard.pending_channel.drain_scheduled.store(false, Ordering::Release);
                    return;
                };
                guard.pending_channel.drain_scheduled.store(false, Ordering::Release);
                std::mem::take(&mut *q)
            };
            if items.is_empty() {
                break;
            }
            for (url, bytes) in items {
                Self::apply_loaded(rc, url, bytes);
            }
        }
    }

    fn apply_loaded(rc: &Rc<RefCell<Self>>, url: String, bytes: Option<Vec<u8>>) {
        let decoded = bytes
            .and_then(|raw| {
                let data = NSData::with_bytes(&raw);
                NSImage::initWithData(NSImage::alloc(), &data)
            })
            .filter(|img| {
                let sz = img.size();
                sz.width > 0.0 && sz.height > 0.0
            });

        let waiters = {
            let mut inner = rc.borrow_mut();
            if let Some(ref img) = decoded {
                inner.entries.insert(url.clone(), CacheEntry::Loaded(img.clone()));
                inner.lru_order.push_back(url.clone());
                let mut seen_evict = HashSet::new();
                while inner.lru_order.len() > MAX_CACHED_IMAGES {
                    if let Some(old) = inner.lru_order.pop_front() {
                        if old != url && seen_evict.insert(old.clone()) {
                            inner.entries.remove(&old);
                        }
                    }
                }
            } else {
                inner.entries.insert(url.clone(), CacheEntry::Failed);
            }
            inner.waiters.remove(&url).unwrap_or_default()
        };

        if let Some(img) = decoded {
            for w in waiters {
                if let Some(view) = w.load() {
                    if view.represented_url().as_deref() == Some(url.as_str()) {
                        view.set_image(Some(img.clone()));
                    }
                }
            }
            let cb = rc.borrow().on_loaded.borrow().clone();
            if let Some(cb) = cb {
                cb(&url, &img);
            }
        }
    }
}

pub struct ArtViewIvars {
    represented_url: RefCell<Option<String>>,
    image: RefCell<Option<Retained<NSImage>>>,
    fallback: Cell<ArtFallbackKind>,
    corner_radius: Cell<f64>,
    bg_color: RefCell<Retained<NSColor>>,
    on_image: RefCell<Option<Box<dyn Fn(Option<&NSImage>)>>>,
}

impl Default for ArtViewIvars {
    fn default() -> Self {
        Self {
            represented_url: RefCell::new(None),
            image: RefCell::new(None),
            fallback: Cell::new(ArtFallbackKind::Song),
            corner_radius: Cell::new(4.0),
            bg_color: RefCell::new(color_tile_bg()),
            on_image: RefCell::new(None),
        }
    }
}

define_class!(
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ArtViewIvars]
    pub struct ArtView;

    impl ArtView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, new_size: NSSize) {
            let _: () = unsafe { msg_send![super(self), setFrameSize: new_size] };
            self.setNeedsDisplay(true);
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: NSRect) {
            let bounds = self.bounds();
            if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
                return;
            }
            let radius = self.ivars().corner_radius.get();
            let clip_path = if radius > 0.0 {
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(bounds, radius, radius)
            } else {
                NSBezierPath::bezierPathWithRect(bounds)
            };

            if let Some(ctx) = NSGraphicsContext::currentContext() {
                ctx.saveGraphicsState();
                clip_path.addClip();
                ctx.setImageInterpolation(NSImageInterpolation::High);
            }

            self.ivars().bg_color.borrow().setFill();
            clip_path.fill();

            if let Some(img) = self.ivars().image.borrow().as_ref() {
                let sz = img.size();
                if sz.width > 0.0 && sz.height > 0.0 {
                    let draw_rect = aspect_fill_rect(bounds, sz);
                    unsafe {
                        img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                            draw_rect,
                            NSRect::ZERO,
                            NSCompositingOperation::SourceOver,
                            1.0,
                            true,
                            None,
                        );
                    }
                }
            } else {
                let sym_name = match self.ivars().fallback.get() {
                    ArtFallbackKind::Song => "music.note",
                    ArtFallbackKind::Playlist => "music.note.list",
                    ArtFallbackKind::Unavailable => "exclamationmark.triangle",
                };
                let pt = (bounds.size.width.min(bounds.size.height) * 0.42).clamp(12.0, 44.0);
                let fg = color_subdued();
                if let Some(sym) =
                    symbol_with_color(sym_name, pt, unsafe { NSFontWeightSemibold }, &fg)
                {
                    let sz = sym.size();
                    let dx = (bounds.size.width - sz.width) * 0.5;
                    let dy = (bounds.size.height - sz.height) * 0.5;
                    let rect = NSRect::new(NSPoint::new(dx, dy), sz);
                    unsafe {
                        sym.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                            rect,
                            NSRect::ZERO,
                            NSCompositingOperation::SourceOver,
                            1.0,
                            true,
                            None,
                        );
                    }
                }
            }

            if let Some(ctx) = NSGraphicsContext::currentContext() {
                ctx.restoreGraphicsState();
            }
        }
    }
);

impl ArtView {
    pub fn new(mtm: MainThreadMarker, corner_radius: f64) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(ArtViewIvars::default());
        let view: Retained<Self> = unsafe {
            msg_send![super(this), initWithFrame: NSRect::new(NSPoint::ZERO, NSSize::new(40.0, 40.0))]
        };
        view.ivars().corner_radius.set(corner_radius);
        view.setWantsLayer(true);
        view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::DuringViewResize);
        view.setAccessibilityElement(false);
        view
    }

    pub fn weak_ref(&self) -> objc2::rc::Weak<Self> {
        objc2::rc::Weak::new(self)
    }

    pub fn set_corner_radius(&self, radius: f64) {
        self.ivars().corner_radius.set(radius);
        self.setNeedsDisplay(true);
    }

    pub fn set_fallback(&self, fallback: ArtFallbackKind) {
        if self.ivars().fallback.get() != fallback {
            self.ivars().fallback.set(fallback);
            self.setNeedsDisplay(true);
        }
    }

    pub fn represented_url(&self) -> Option<String> {
        self.ivars().represented_url.borrow().clone()
    }

    pub fn set_represented_url(&self, url: Option<&str>) {
        *self.ivars().represented_url.borrow_mut() = url.map(ToOwned::to_owned);
    }

    pub fn has_image(&self) -> bool {
        self.ivars().image.borrow().is_some()
    }

    pub fn image(&self) -> Option<Retained<NSImage>> {
        self.ivars().image.borrow().clone()
    }

    pub fn set_on_image(&self, cb: impl Fn(Option<&NSImage>) + 'static) {
        *self.ivars().on_image.borrow_mut() = Some(Box::new(cb));
    }

    pub fn set_image(&self, img: Option<Retained<NSImage>>) {
        let changed = {
            let cur = self.ivars().image.borrow();
            match (cur.as_ref(), img.as_ref()) {
                (None, None) => false,
                (Some(a), Some(b)) => Retained::as_ptr(a) != Retained::as_ptr(b),
                _ => true,
            }
        };
        if changed {
            let next = img.clone();
            *self.ivars().image.borrow_mut() = img;
            self.setNeedsDisplay(true);
            if let Some(cb) = self.ivars().on_image.borrow().as_ref() {
                cb(next.as_deref());
            }
        }
    }
}

pub fn aspect_fill_rect(bounds: NSRect, image_size: NSSize) -> NSRect {
    let scale = (bounds.size.width / image_size.width).max(bounds.size.height / image_size.height);
    let dw = image_size.width * scale;
    let dh = image_size.height * scale;
    NSRect::new(
        NSPoint::new(
            bounds.origin.x + (bounds.size.width - dw) * 0.5,
            bounds.origin.y + (bounds.size.height - dh) * 0.5,
        ),
        NSSize::new(dw, dh),
    )
}

/// Pick a size-appropriate artwork URL for Google-hosted (`=wN-hN-...` or `=sN-...`) and i.ytimg.com thumbnails.
pub fn artwork_url_for_px(url: &str, target_px: u32) -> String {
    // signed ?sqp= URLs are bound to their exact filename, so only rewrite plain /vi/<id>/<file>.jpg URLs
    if target_px <= YTIMG_MQ_PX {
        if let Some(rest) = url.strip_prefix("https://i.ytimg.com/vi/") {
            if let Some((id, file)) = rest.split_once('/') {
                if !rest.contains('?')
                    && !id.is_empty()
                    && !file.contains('/')
                    && file.strip_suffix(".jpg").is_some_and(|stem| !stem.is_empty())
                {
                    return format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg");
                }
            }
        }
    }
    if !url.contains("googleusercontent.com") {
        return url.to_owned();
    }
    if let Some(i) = url.rfind("=w") {
        return format!("{}=w{target_px}-h{target_px}-l90-rj", &url[..i]);
    }
    if let Some(i) = url.rfind("=s") {
        if url[i + 2..].chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return format!("{}=w{target_px}-h{target_px}-l90-rj", &url[..i]);
        }
    }
    url.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fill_centers_landscape_and_portrait_to_cover_bounds() {
        let bounds = NSRect::new(NSPoint::ZERO, NSSize::new(160.0, 160.0));

        let square = aspect_fill_rect(bounds, NSSize::new(544.0, 544.0));
        assert!((square.origin.x).abs() < 1e-6);
        assert!((square.origin.y).abs() < 1e-6);
        assert!((square.size.width - 160.0).abs() < 1e-6);
        assert!((square.size.height - 160.0).abs() < 1e-6);

        // 16:9 thumbnail scales height to 160 and center-crops width
        let wide = aspect_fill_rect(bounds, NSSize::new(320.0, 180.0));
        assert!((wide.size.height - 160.0).abs() < 1e-6);
        assert!(wide.size.width > 160.0);
        assert!((wide.origin.x + wide.size.width * 0.5 - 80.0).abs() < 1e-6);
        assert!((wide.origin.y).abs() < 1e-6);

        // Portrait thumbnail scales width to 160 and center-crops height
        let tall = aspect_fill_rect(bounds, NSSize::new(180.0, 320.0));
        assert!((tall.size.width - 160.0).abs() < 1e-6);
        assert!(tall.size.height > 160.0);
        assert!((tall.origin.x).abs() < 1e-6);
        assert!((tall.origin.y + tall.size.height * 0.5 - 80.0).abs() < 1e-6);
    }

    #[test]
    fn rewrites_google_artwork_sizes_and_preserves_other_hosts() {
        assert_eq!(
            artwork_url_for_px("https://lh3.googleusercontent.com/abc=w120-h120-l90-rj", 544),
            "https://lh3.googleusercontent.com/abc=w544-h544-l90-rj"
        );
        assert_eq!(
            artwork_url_for_px("https://yt3.googleusercontent.com/xyz=s120-c-k-c0x00ffffff-no-rj", 240),
            "https://yt3.googleusercontent.com/xyz=w240-h240-l90-rj"
        );
        let yt = "https://i.ytimg.com/vi/x/mqdefault.jpg";
        assert_eq!(artwork_url_for_px(yt, 544), yt);
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/maxresdefault.jpg", 120),
            "https://i.ytimg.com/vi/x/mqdefault.jpg"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/maxresdefault.jpg", 180),
            "https://i.ytimg.com/vi/x/mqdefault.jpg"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/maxresdefault.jpg", 181),
            "https://i.ytimg.com/vi/x/maxresdefault.jpg"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/maxresdefault.jpg", 544),
            "https://i.ytimg.com/vi/x/maxresdefault.jpg"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/maxresdefault.jpg", 1088),
            "https://i.ytimg.com/vi/x/maxresdefault.jpg"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/hqdefault.jpg?sqp=abc", 120),
            "https://i.ytimg.com/vi/x/hqdefault.jpg?sqp=abc"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/pl_c/PL123/studio_square_thumbnail.jpg", 120),
            "https://i.ytimg.com/pl_c/PL123/studio_square_thumbnail.jpg"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi_webp/x/maxresdefault.webp", 120),
            "https://i.ytimg.com/vi_webp/x/maxresdefault.webp"
        );
        assert_eq!(
            artwork_url_for_px("https://i.ytimg.com/vi/x/sub/cover.jpg", 120),
            "https://i.ytimg.com/vi/x/sub/cover.jpg"
        );
    }
}
