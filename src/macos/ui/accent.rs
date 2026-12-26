use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::f64::consts::TAU;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAccessibilityHighContrastAqua,
    NSAppearanceNameAccessibilityHighContrastDarkAqua, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSBitmapFormat, NSBitmapImageRep, NSCalibratedRGBColorSpace,
    NSColor, NSColorRenderingIntent, NSColorSpace, NSCompositingOperation, NSGraphicsContext,
    NSImage, NSImageInterpolation, NSView,
};
use objc2_foundation::{NSArray, NSOperationQueue, NSPoint, NSRect, NSSize};

use crate::app::{App, PlaybackStatus, PlayerNotice};
use crate::model::VideoId;

use super::art::{ArtCache, ROW_ART_PX, artwork_url_for_px, aspect_fill_rect};
use super::motion::set_layer_background_color;
use super::theme::{canvas, hex_color, increase_contrast, ink, ink2, rgba};

pub const SAMPLE_SIDE: usize = 32;
const SAMPLE_PIXELS: usize = SAMPLE_SIDE * SAMPLE_SIDE;
pub const SAMPLE_BYTES: usize = SAMPLE_PIXELS * 4;
const HUE_BINS: usize = 24;
const MIN_COLORED_PIXELS: f64 = SAMPLE_PIXELS as f64 * 0.04;
pub const MAX_CACHED_ACCENTS: usize = 64;
const HOME_ART_PX: u32 = 80;
const LIT_LIGHT_L: f64 = 0.45;

const ROOM_FALLBACK_DARK: Srgb = Srgb {
    r: 0x18 as f64 / 255.0,
    g: 0x18 as f64 / 255.0,
    b: 0x17 as f64 / 255.0,
};
const ROOM_FALLBACK_LIGHT: Srgb = Srgb {
    r: 0xEF as f64 / 255.0,
    g: 0xEE as f64 / 255.0,
    b: 0xEA as f64 / 255.0,
};

// srgb colour with channels in 0..=1
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Srgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Accent {
    pub lit_dark: Srgb,
    pub lit_light: Srgb,
    pub room_dark: Srgb,
    pub room_light: Srgb,
}

// what every accent-coloured part shows: the cover's colour while it sounds, ink when the
// cover has none, and grey while nothing sounds
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lit {
    Cover(Accent),
    Plain,
    Quiet,
}

pub fn lit_for(
    status: PlaybackStatus,
    has_current: bool,
    unplayable: bool,
    sampled: Option<Accent>,
) -> Lit {
    if !has_current || unplayable {
        return Lit::Quiet;
    }
    match status {
        PlaybackStatus::Playing => sampled.map_or(Lit::Plain, Lit::Cover),
        PlaybackStatus::Buffering => Lit::Plain,
        PlaybackStatus::Paused | PlaybackStatus::Stopped => Lit::Quiet,
    }
}

pub fn dynamic_srgb(dark: Srgb, light: Srgb) -> Retained<NSColor> {
    let provider = RcBlock::new(move |look: NonNull<NSAppearance>| -> NonNull<NSColor> {
        let (aqua, dark_aqua, hc_aqua, hc_dark_aqua) = unsafe {
            (
                NSAppearanceNameAqua,
                NSAppearanceNameDarkAqua,
                NSAppearanceNameAccessibilityHighContrastAqua,
                NSAppearanceNameAccessibilityHighContrastDarkAqua,
            )
        };
        let names = NSArray::from_slice(&[aqua, dark_aqua, hc_aqua, hc_dark_aqua]);
        let best = unsafe { look.as_ref() }.bestMatchFromAppearancesWithNames(&names);
        let is_dark = best
            .as_deref()
            .is_some_and(|n| n == dark_aqua || n == hc_dark_aqua);
        let c = if is_dark { dark } else { light };
        NonNull::new(Retained::autorelease_ptr(rgba(c.r, c.g, c.b, 1.0))).unwrap()
    });
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

pub fn is_view_dark(view: &NSView) -> bool {
    let (aqua, dark_aqua, hc_aqua, hc_dark_aqua) = unsafe {
        (
            NSAppearanceNameAqua,
            NSAppearanceNameDarkAqua,
            NSAppearanceNameAccessibilityHighContrastAqua,
            NSAppearanceNameAccessibilityHighContrastDarkAqua,
        )
    };
    let names = NSArray::from_slice(&[aqua, dark_aqua, hc_aqua, hc_dark_aqua]);
    view.effectiveAppearance()
        .bestMatchFromAppearancesWithNames(&names)
        .as_deref()
        .is_some_and(|n| n == dark_aqua || n == hc_dark_aqua)
}

pub fn accent_color(lit: Lit) -> Retained<NSColor> {
    match lit {
        Lit::Cover(a) => dynamic_srgb(a.lit_dark, a.lit_light),
        Lit::Plain => ink(),
        Lit::Quiet => ink2(),
    }
}

// covers have a dark scrim in both appearances
pub fn accent_on_art_color(lit: Lit) -> Retained<NSColor> {
    match lit {
        Lit::Cover(a) => rgba(a.lit_dark.r, a.lit_dark.g, a.lit_dark.b, 1.0),
        Lit::Plain | Lit::Quiet => hex_color(0xEDECE9, 1.0),
    }
}

pub fn room_color(lit: Lit) -> Retained<NSColor> {
    match lit {
        Lit::Cover(a) => dynamic_srgb(a.room_dark, a.room_light),
        Lit::Plain | Lit::Quiet => dynamic_srgb(ROOM_FALLBACK_DARK, ROOM_FALLBACK_LIGHT),
    }
}

thread_local! {
    static CURRENT_LIT: Cell<Lit> = const { Cell::new(Lit::Quiet) };
    static MAIN_ACCENT_CONTROLLER: RefCell<Option<Weak<RefCell<AccentControllerInner>>>> = const { RefCell::new(None) };
}

pub fn current_lit() -> Lit {
    CURRENT_LIT.with(Cell::get)
}

pub fn current_accent_color() -> Retained<NSColor> {
    accent_color(current_lit())
}

pub fn current_accent_on_art_color() -> Retained<NSColor> {
    accent_on_art_color(current_lit())
}

pub fn current_room_color() -> Retained<NSColor> {
    room_color(current_lit())
}

// everything a layer's accent colour depends on, so a layer repaints only when one of them changes
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LitKey {
    lit: Lit,
    dark: bool,
    contrast: bool,
}

impl LitKey {
    pub fn lit(self) -> Lit {
        self.lit
    }
}

pub fn lit_key(view: &NSView) -> LitKey {
    LitKey {
        lit: current_lit(),
        dark: is_view_dark(view),
        contrast: increase_contrast(),
    }
}

// the background of a view that takes the room's colour while the room is open
#[derive(Default)]
pub struct RoomFill {
    painted: Cell<Option<(bool, LitKey)>>,
}

impl RoomFill {
    pub fn sync(&self, view: &NSView, in_room: bool) {
        let next = (in_room, lit_key(view));
        let prev = self.painted.replace(Some(next));
        let Some(fade) = room_fill_fade(prev, next) else {
            return;
        };
        let Some(layer) = view.layer() else {
            return;
        };
        let color = if in_room { current_room_color() } else { canvas() };
        set_layer_background_color(&layer, view, &color, fade);
    }
}

// song changes fade in the room, opening or switching appearance snaps
fn room_fill_fade(prev: Option<(bool, LitKey)>, next: (bool, LitKey)) -> Option<bool> {
    if prev == Some(next) {
        return None;
    }
    let (in_room, next_key) = next;
    Some(
        in_room
            && prev.is_some_and(|(was_in_room, old_key)| was_in_room && old_key.lit != next_key.lit),
    )
}

#[derive(Default)]
pub struct AccentStore {
    current_video_id: Option<VideoId>,
    generation: u64,
    entries: HashMap<VideoId, Option<Accent>>,
    order: VecDeque<VideoId>,
    in_flight: Option<(u64, VideoId)>,
}

impl AccentStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn select_song(&mut self, video_id: Option<&VideoId>) -> (u64, Option<Option<Accent>>) {
        if video_id != self.current_video_id.as_ref() {
            self.current_video_id = video_id.cloned();
            self.generation += 1;
            self.in_flight = None;
        }
        let cached = video_id.and_then(|vid| {
            let val = self.entries.get(vid).copied()?;
            self.touch(vid);
            Some(val)
        });
        (self.generation, cached)
    }

    pub fn mark_in_flight(&mut self, generation: u64, video_id: VideoId) -> bool {
        if generation != self.generation || self.current_video_id.as_ref() != Some(&video_id) {
            return false;
        }
        if self.in_flight.as_ref() == Some(&(generation, video_id.clone())) {
            return false;
        }
        self.in_flight = Some((generation, video_id));
        true
    }

    // drops late results for any earlier song or generation
    pub fn apply_result(
        &mut self,
        generation: u64,
        video_id: VideoId,
        accent: Option<Accent>,
    ) -> bool {
        if generation != self.generation || self.current_video_id.as_ref() != Some(&video_id) {
            return false;
        }
        if self.in_flight.as_ref() == Some(&(generation, video_id.clone())) {
            self.in_flight = None;
        }
        self.entries.insert(video_id.clone(), accent);
        self.touch(&video_id);
        while self.order.len() > MAX_CACHED_ACCENTS {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
        true
    }

    pub fn current_sampled(&self) -> Option<Accent> {
        self.current_video_id
            .as_ref()
            .and_then(|vid| self.entries.get(vid).copied().flatten())
    }

    fn touch(&mut self, video_id: &VideoId) {
        if let Some(pos) = self.order.iter().position(|v| v == video_id) {
            self.order.remove(pos);
        }
        self.order.push_back(video_id.clone());
    }
}

struct PendingArt {
    generation: u64,
    video_id: VideoId,
    keys: [String; 3],
}

struct AccentControllerInner {
    store: AccentStore,
    pending_art: Option<PendingArt>,
    playback: (PlaybackStatus, bool, bool),
    on_change: Option<Rc<dyn Fn()>>,
}

#[derive(Clone)]
pub struct AccentController {
    inner: Rc<RefCell<AccentControllerInner>>,
}

impl AccentController {
    pub fn new(art_cache: &ArtCache) -> Self {
        let inner = Rc::new(RefCell::new(AccentControllerInner {
            store: AccentStore::new(),
            pending_art: None,
            playback: (PlaybackStatus::Stopped, false, false),
            on_change: None,
        }));
        MAIN_ACCENT_CONTROLLER.with(|slot| {
            *slot.borrow_mut() = Some(Rc::downgrade(&inner));
        });
        let controller = Self { inner };
        let cb_ctrl = controller.clone();
        art_cache.set_on_loaded(move |url, img| {
            cb_ctrl.handle_art_loaded(url, img);
        });
        controller
    }

    pub fn set_on_change(&self, cb: Rc<dyn Fn()>) {
        self.inner.borrow_mut().on_change = Some(cb);
    }

    pub fn sync(&self, app: &App, art_cache: &ArtCache) {
        let now = app.now_playing();
        let has_current = now.is_some();
        let unplayable = matches!(app.player.notice, Some(PlayerNotice::Unplayable { .. }));
        let vid = now.map(|e| &e.song.video_id);
        let url = now
            .and_then(|e| e.song.thumbnail_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (sample_req, lit_changed, cb) = {
            let mut inner = self.inner.borrow_mut();
            inner.playback = (app.player.status, has_current, unplayable);
            let (generation, cached) = inner.store.select_song(vid);
            let mut sample_req = None;
            if let Some((vid, url)) = vid.zip(url) {
                if cached.is_some() {
                    inner.pending_art = None;
                } else if let Some(img) = art_cache.cached_small_image(url) {
                    inner.pending_art = None;
                    if inner.store.mark_in_flight(generation, vid.clone()) {
                        sample_req = Some((generation, vid.clone(), img));
                    }
                } else {
                    let keys = [
                        artwork_url_for_px(url, ROW_ART_PX),
                        artwork_url_for_px(url, HOME_ART_PX),
                        url.to_owned(),
                    ];
                    let same_pending = inner.pending_art.as_ref().is_some_and(|p| {
                        p.generation == generation && p.video_id == *vid && p.keys == keys
                    });
                    if !same_pending {
                        inner.pending_art = Some(PendingArt {
                            generation,
                            video_id: vid.clone(),
                            keys,
                        });
                    }
                }
            } else {
                inner.pending_art = None;
            }
            let next = lit_for(
                app.player.status,
                has_current,
                unplayable,
                inner.store.current_sampled(),
            );
            let changed = CURRENT_LIT.with(|lit| lit.replace(next)) != next;
            (sample_req, changed, inner.on_change.clone())
        };

        if cached_missing(vid, url, art_cache, &self.inner)
            && let Some(url) = url
        {
            let _ = art_cache.ensure_loaded(url, ROW_ART_PX);
        }
        if let Some((generation, video_id, img)) = sample_req {
            self.start_sample(generation, video_id, &img);
        }
        if lit_changed && let Some(cb) = cb {
            cb();
        }
    }

    fn handle_art_loaded(&self, url: &str, img: &NSImage) {
        let req = {
            let mut inner = self.inner.borrow_mut();
            let Some(pending) = inner.pending_art.as_ref() else {
                return;
            };
            if !pending.keys.iter().any(|k| k == url) {
                return;
            }
            let pending = inner.pending_art.take().unwrap();
            if inner
                .store
                .mark_in_flight(pending.generation, pending.video_id.clone())
            {
                Some((pending.generation, pending.video_id))
            } else {
                None
            }
        };
        if let Some((generation, video_id)) = req {
            self.start_sample(generation, video_id, img);
        }
    }

    fn start_sample(&self, generation: u64, video_id: VideoId, img: &NSImage) {
        let Some(rgba) = image_to_rgba32(img) else {
            Self::finish_sample(generation, video_id, None);
            return;
        };
        std::thread::spawn(move || {
            let sampled = sample_accent(&rgba);
            let main_block = RcBlock::new(move || {
                AccentController::finish_sample(generation, video_id.clone(), sampled);
            });
            unsafe {
                NSOperationQueue::mainQueue().addOperationWithBlock(&main_block);
            }
        });
    }

    fn finish_sample(generation: u64, video_id: VideoId, sampled: Option<Accent>) {
        let rc = MAIN_ACCENT_CONTROLLER.with(|slot| slot.borrow().as_ref().and_then(|w| w.upgrade()));
        let Some(rc) = rc else {
            return;
        };
        let cb = {
            let mut inner = rc.borrow_mut();
            if !inner.store.apply_result(generation, video_id, sampled) {
                return;
            }
            let (status, has_current, unplayable) = inner.playback;
            let next = lit_for(status, has_current, unplayable, inner.store.current_sampled());
            if CURRENT_LIT.with(|lit| lit.replace(next)) == next {
                return;
            }
            inner.on_change.clone()
        };
        if let Some(cb) = cb {
            cb();
        }
    }
}

fn cached_missing(
    vid: Option<&VideoId>,
    url: Option<&str>,
    art_cache: &ArtCache,
    inner: &Rc<RefCell<AccentControllerInner>>,
) -> bool {
    let Some(vid) = vid else {
        return false;
    };
    let Some(url) = url else {
        return false;
    };
    let guard = inner.borrow();
    guard.pending_art.as_ref().is_some_and(|p| p.video_id == *vid)
        && art_cache.cached_small_image(url).is_none()
}

#[derive(Clone, Copy, Default)]
struct HueBin {
    weight: f64,
    a: f64,
    b: f64,
}

// picks the cover's main hue and chroma from straight srgb 32x32 rgba pixels
pub fn sample_accent(rgba: &[u8; SAMPLE_BYTES]) -> Option<Accent> {
    let mut bins = [HueBin::default(); HUE_BINS];
    let mut colored = 0usize;

    for px in rgba.as_chunks::<4>().0 {
        if px[3] == 0 {
            continue;
        }
        let (l, a, b) = rgb_to_oklab(px[0], px[1], px[2]);
        let chroma = a.hypot(b);
        if !(0.18..=0.97).contains(&l) || chroma < 0.035 {
            continue;
        }
        let weight = chroma * (1.0 - (l - 0.62).abs());
        let hue = b.atan2(a).rem_euclid(TAU);
        let idx = ((hue / TAU) * HUE_BINS as f64) as usize % HUE_BINS;
        bins[idx].weight += weight;
        bins[idx].a += a * weight;
        bins[idx].b += b * weight;
        colored += 1;
    }

    if (colored as f64) < MIN_COLORED_PIXELS {
        return None;
    }

    let mut best_idx = 0usize;
    let mut best_score = f64::NEG_INFINITY;
    for i in 0..HUE_BINS {
        let prev = bins[(i + HUE_BINS - 1) % HUE_BINS].weight;
        let next = bins[(i + 1) % HUE_BINS].weight;
        let score = prev * 0.5 + bins[i].weight + next * 0.5;
        if score > best_score {
            best_score = score;
            best_idx = i;
        }
    }

    let group = [
        bins[(best_idx + HUE_BINS - 1) % HUE_BINS],
        bins[best_idx],
        bins[(best_idx + 1) % HUE_BINS],
    ];
    let total: f64 = group.iter().map(|e| e.weight).sum();
    if total <= 0.0 {
        return None;
    }
    let avg_a = group.iter().map(|e| e.a).sum::<f64>() / total;
    let avg_b = group.iter().map(|e| e.b).sum::<f64>() / total;
    let chroma = avg_a.hypot(avg_b);
    let hue = avg_b.atan2(avg_a);

    Some(accent_for(hue, chroma))
}

// fixed lightness keeps text in the accent readable on any cover
fn accent_for(hue: f64, chroma: f64) -> Accent {
    let lit_c = chroma.clamp(0.06, 0.13);
    Accent {
        lit_dark: oklch_to_srgb(0.80, lit_c, hue),
        lit_light: oklch_to_srgb(LIT_LIGHT_L, lit_c, hue),
        room_dark: oklch_to_srgb(0.23, lit_c.min(0.05), hue),
        room_light: oklch_to_srgb(0.91, lit_c.min(0.04), hue),
    }
}

// center-crops and draws img into a 32x32 straight srgb rgba buffer
pub fn image_to_rgba32(img: &NSImage) -> Option<[u8; SAMPLE_BYTES]> {
    let img_size = img.size();
    if img_size.width <= 0.0
        || img_size.height <= 0.0
        || !img_size.width.is_finite()
        || !img_size.height.is_finite()
    {
        return None;
    }

    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            SAMPLE_SIDE as isize,
            SAMPLE_SIDE as isize,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            NSBitmapFormat::empty(),
            0,
            32,
        )
    }?;
    // retag before drawing so Core Graphics converts source profiles straight into sRGB
    let srgb = NSColorSpace::sRGBColorSpace();
    let (rep, is_srgb) = match rep.bitmapImageRepByRetaggingWithColorSpace(&srgb) {
        Some(retagged) => (retagged, true),
        None => (rep, false),
    };
    rep.setSize(NSSize::new(SAMPLE_SIDE as f64, SAMPLE_SIDE as f64));

    let ctx = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    let prev_ctx = NSGraphicsContext::currentContext();
    NSGraphicsContext::setCurrentContext(Some(&ctx));
    ctx.saveGraphicsState();
    ctx.setImageInterpolation(NSImageInterpolation::High);
    let dst = NSRect::new(NSPoint::ZERO, NSSize::new(SAMPLE_SIDE as f64, SAMPLE_SIDE as f64));
    let draw_rect = aspect_fill_rect(dst, img_size);
    unsafe {
        img.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
            draw_rect,
            NSRect::ZERO,
            NSCompositingOperation::Copy,
            1.0,
            true,
            None,
        );
    }
    ctx.restoreGraphicsState();
    ctx.flushGraphics();
    NSGraphicsContext::setCurrentContext(prev_ctx.as_deref());

    let rep = if is_srgb {
        rep
    } else {
        rep.bitmapImageRepByConvertingToColorSpace_renderingIntent(
            &srgb,
            NSColorRenderingIntent::Default,
        )?
    };
    rgba32_from_bitmap_rep(&rep)
}

fn rgba32_from_bitmap_rep(rep: &NSBitmapImageRep) -> Option<[u8; SAMPLE_BYTES]> {
    if rep.pixelsWide() != SAMPLE_SIDE as isize
        || rep.pixelsHigh() != SAMPLE_SIDE as isize
        || rep.isPlanar()
        || rep.bitsPerSample() != 8
        || rep.samplesPerPixel() != 4
    {
        return None;
    }
    let fmt = rep.bitmapFormat();
    if fmt.contains(NSBitmapFormat::FloatingPointSamples) {
        return None;
    }
    let bpp = (rep.bitsPerPixel() / 8) as usize;
    let stride = rep.bytesPerRow() as usize;
    let data = rep.bitmapData();
    if data.is_null() || bpp < 4 || stride < SAMPLE_SIDE * bpp {
        return None;
    }

    let alpha_first = fmt.contains(NSBitmapFormat::AlphaFirst);
    let premul = !fmt.contains(NSBitmapFormat::AlphaNonpremultiplied);

    let mut out = [0u8; SAMPLE_BYTES];
    for y in 0..SAMPLE_SIDE {
        let row = unsafe { data.add(y * stride) };
        let dst_row = &mut out[y * SAMPLE_SIDE * 4..(y + 1) * SAMPLE_SIDE * 4];
        for x in 0..SAMPLE_SIDE {
            let px = unsafe { row.add(x * bpp) };
            let (r, g, b, a) = if alpha_first {
                unsafe { (*px.add(1), *px.add(2), *px.add(3), *px) }
            } else {
                unsafe { (*px, *px.add(1), *px.add(2), *px.add(3)) }
            };
            let dst = &mut dst_row[x * 4..x * 4 + 4];
            if premul && a == 0 {
                dst.copy_from_slice(&[0, 0, 0, 0]);
            } else if premul && a < 255 {
                dst.copy_from_slice(&[
                    unpremultiply(r, a),
                    unpremultiply(g, a),
                    unpremultiply(b, a),
                    a,
                ]);
            } else {
                dst.copy_from_slice(&[r, g, b, a]);
            }
        }
    }
    Some(out)
}

fn unpremultiply(channel: u8, alpha: u8) -> u8 {
    let a = u32::from(alpha);
    ((u32::from(channel) * 255 + a / 2) / a).min(255) as u8
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f64) -> f64 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn rgb_to_oklab(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    srgb_to_oklab(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
}

fn srgb_to_oklab(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let r = srgb_to_linear(r);
    let g = srgb_to_linear(g);
    let b = srgb_to_linear(b);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    (
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    )
}

fn oklab_to_linear_srgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let l_ = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m_ = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s_ = (l - 0.0894841775 * a - 1.291485548 * b).powi(3);
    (
        4.0767416621 * l_ - 3.3077115913 * m_ + 0.2309699292 * s_,
        -1.2684380046 * l_ + 2.6097574011 * m_ - 0.3413193965 * s_,
        -0.0041960863 * l_ - 0.7034186147 * m_ + 1.707614701 * s_,
    )
}

fn in_gamut(rgb: (f64, f64, f64)) -> bool {
    (0.0..=1.0).contains(&rgb.0) && (0.0..=1.0).contains(&rgb.1) && (0.0..=1.0).contains(&rgb.2)
}

// lower chroma until linear srgb fits 0..=1 instead of clipping channels
fn oklch_to_srgb(l: f64, chroma: f64, hue: f64) -> Srgb {
    let (sin_h, cos_h) = hue.sin_cos();
    let candidate = oklab_to_linear_srgb(l, chroma * cos_h, chroma * sin_h);
    let lin = if in_gamut(candidate) {
        candidate
    } else {
        let mut lo = 0.0;
        let mut hi = chroma;
        for _ in 0..32 {
            let mid = 0.5 * (lo + hi);
            let rgb = oklab_to_linear_srgb(l, mid * cos_h, mid * sin_h);
            if in_gamut(rgb) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        oklab_to_linear_srgb(l, lo * cos_h, lo * sin_h)
    };
    Srgb {
        r: linear_to_srgb(lin.0),
        g: linear_to_srgb(lin.1),
        b: linear_to_srgb(lin.2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DARK_CANVAS: Srgb = Srgb {
        r: 0x0f as f64 / 255.0,
        g: 0x0f as f64 / 255.0,
        b: 0x0e as f64 / 255.0,
    };
    const LIGHT_CANVAS: Srgb = Srgb {
        r: 0xfb as f64 / 255.0,
        g: 0xfb as f64 / 255.0,
        b: 0xf9 as f64 / 255.0,
    };

    fn solid(rgba: [u8; 4]) -> [u8; SAMPLE_BYTES] {
        let mut buf = [0u8; SAMPLE_BYTES];
        for px in buf.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&rgba);
        }
        buf
    }

    fn relative_luminance(c: Srgb) -> f64 {
        0.2126 * srgb_to_linear(c.r) + 0.7152 * srgb_to_linear(c.g) + 0.0722 * srgb_to_linear(c.b)
    }

    fn contrast_ratio(a: Srgb, b: Srgb) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    fn angle_diff(a: f64, b: f64) -> f64 {
        let d = (a - b).rem_euclid(TAU);
        d.min(TAU - d)
    }

    fn assert_in_ranges(accent: Accent) {
        let check = |c: Srgb, exp_l: f64, min_c: f64, max_c: f64, name: &str| {
            assert!(
                (0.0..=1.0).contains(&c.r)
                    && (0.0..=1.0).contains(&c.g)
                    && (0.0..=1.0).contains(&c.b),
                "{name} out of sRGB: {c:?}"
            );
            let (l, a, b) = srgb_to_oklab(c.r, c.g, c.b);
            let chroma = a.hypot(b);
            assert!(
                (l - exp_l).abs() < 1e-4,
                "{name} lightness {l} expected {exp_l}"
            );
            assert!(
                chroma >= min_c - 1e-4 && chroma <= max_c + 1e-4,
                "{name} chroma {chroma} outside [{min_c}, {max_c}]"
            );
        };
        check(accent.lit_dark, 0.80, 0.06, 0.13, "lit_dark");
        check(accent.lit_light, LIT_LIGHT_L, 0.06, 0.13, "lit_light");
        check(accent.room_dark, 0.23, 0.0, 0.05, "room_dark");
        check(accent.room_light, 0.91, 0.0, 0.04, "room_light");
        assert!(
            contrast_ratio(accent.lit_dark, DARK_CANVAS) >= 4.5,
            "lit_dark contrast too low: {}",
            contrast_ratio(accent.lit_dark, DARK_CANVAS)
        );
        assert!(
            contrast_ratio(accent.lit_light, LIGHT_CANVAS) >= 4.5,
            "lit_light contrast too low: {}",
            contrast_ratio(accent.lit_light, LIGHT_CANVAS)
        );
    }

    #[test]
    fn red_cover_returns_red_accent_in_range() {
        let accent = sample_accent(&solid([220, 40, 40, 255])).expect("red cover has accent");
        assert_in_ranges(accent);
        let (_, a_in, b_in) = rgb_to_oklab(220, 40, 40);
        let (_, a_out, b_out) = srgb_to_oklab(accent.lit_dark.r, accent.lit_dark.g, accent.lit_dark.b);
        assert!(angle_diff(b_in.atan2(a_in), b_out.atan2(a_out)) < 0.02);
    }

    #[test]
    fn grey_black_white_and_transparent_return_none() {
        assert_eq!(sample_accent(&solid([128, 128, 128, 255])), None);
        assert_eq!(sample_accent(&solid([0, 0, 0, 255])), None);
        assert_eq!(sample_accent(&solid([255, 255, 255, 255])), None);
        assert_eq!(sample_accent(&solid([0, 0, 0, 0])), None);
        // transparent pixels carrying non-zero rgb should still be ignored
        assert_eq!(sample_accent(&solid([255, 0, 0, 0])), None);
    }

    #[test]
    fn letterboxed_image_skips_black_bars() {
        let mut buf = solid([0, 0, 0, 255]);
        // middle band colored teal, top and bottom rows black
        for y in 6..26 {
            for x in 0..SAMPLE_SIDE {
                let i = (y * SAMPLE_SIDE + x) * 4;
                buf[i..i + 4].copy_from_slice(&[20, 140, 160, 255]);
            }
        }
        let accent = sample_accent(&buf).expect("letterboxed teal has accent");
        assert_in_ranges(accent);
        let (_, a_in, b_in) = rgb_to_oklab(20, 140, 160);
        let (_, a_out, b_out) =
            srgb_to_oklab(accent.lit_light.r, accent.lit_light.g, accent.lit_light.b);
        assert!(angle_diff(b_in.atan2(a_in), b_out.atan2(a_out)) < 0.02);
    }

    #[test]
    fn grey_cover_with_small_color_patch() {
        // 30 pixels is below the 4% threshold (40.96)
        let mut tiny = solid([128, 128, 128, 255]);
        for i in 0..30 {
            tiny[i * 4..i * 4 + 4].copy_from_slice(&[230, 50, 50, 255]);
        }
        assert_eq!(sample_accent(&tiny), None);

        // 48 pixels (~4.7%) clears the threshold and picks up the patch hue
        let mut patch = solid([128, 128, 128, 255]);
        for i in 0..48 {
            patch[i * 4..i * 4 + 4].copy_from_slice(&[50, 100, 230, 255]);
        }
        let accent = sample_accent(&patch).expect("patch above threshold has accent");
        assert_in_ranges(accent);
        let (_, a_in, b_in) = rgb_to_oklab(50, 100, 230);
        let (_, a_out, b_out) = srgb_to_oklab(accent.lit_dark.r, accent.lit_dark.g, accent.lit_dark.b);
        assert!(angle_diff(b_in.atan2(a_in), b_out.atan2(a_out)) < 0.02);
    }

    #[test]
    fn gamut_clamp_preserves_ranges_and_contrast_for_all_hues() {
        for deg in 0..360 {
            let hue = (deg as f64).to_radians();
            let accent = accent_for(hue, 0.13);
            assert_in_ranges(accent);
            // hue should stay preserved under chroma reduction
            for c in [accent.lit_dark, accent.lit_light, accent.room_dark, accent.room_light] {
                let (_, a, b) = srgb_to_oklab(c.r, c.g, c.b);
                assert!(angle_diff(hue, b.atan2(a)) < 1e-3, "hue drifted at {deg} deg");
            }
        }
    }

    #[test]
    fn accent_text_stays_readable_on_every_row_background() {
        let selected = |bg: Srgb, ink: u8, alpha: f64| {
            let mix = |c: f64| ink as f64 / 255.0 * alpha + c * (1.0 - alpha);
            Srgb { r: mix(bg.r), g: mix(bg.g), b: mix(bg.b) }
        };
        for deg in 0..360 {
            for chroma in [0.06, 0.09, 0.13] {
                let accent = accent_for((deg as f64).to_radians(), chroma);
                for (text, bg, ink, alpha) in [
                    (accent.lit_dark, DARK_CANVAS, 0xED, 0.12),
                    (accent.lit_dark, accent.room_dark, 0xED, 0.12),
                    (accent.lit_light, LIGHT_CANVAS, 0x15, 0.09),
                    (accent.lit_light, accent.room_light, 0x15, 0.09),
                ] {
                    let ratio = contrast_ratio(text, selected(bg, ink, alpha));
                    assert!(ratio >= 4.5, "{ratio:.2} at {deg} deg on {bg:?}");
                }
            }
        }
    }

    #[test]
    fn bitmap_helper_handles_padding_alpha_and_colorspace() {
        // row stride padded by 32 bytes, premultiplied rgba
        let stride = SAMPLE_SIDE * 4 + 32;
        let mut backing = vec![0xAAu8; stride * SAMPLE_SIDE];
        for y in 0..SAMPLE_SIDE {
            for x in 0..SAMPLE_SIDE {
                let i = y * stride + x * 4;
                if y == 0 && x == 0 {
                    backing[i..i + 4].copy_from_slice(&[128, 64, 0, 128]);
                } else if y == 0 && x == 1 {
                    backing[i..i + 4].copy_from_slice(&[50, 50, 50, 0]);
                } else {
                    backing[i..i + 4].copy_from_slice(&[10, 20, 30, 255]);
                }
            }
        }
        let mut planes = [backing.as_mut_ptr()];
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                planes.as_mut_ptr(),
                SAMPLE_SIDE as isize,
                SAMPLE_SIDE as isize,
                8,
                4,
                true,
                false,
                NSCalibratedRGBColorSpace,
                NSBitmapFormat::empty(),
                stride as isize,
                32,
            )
        }
        .unwrap();
        let px = rgba32_from_bitmap_rep(&rep).unwrap();
        assert_eq!(&px[0..4], &[255, 128, 0, 128]);
        assert_eq!(&px[4..8], &[0, 0, 0, 0]);
        assert_eq!(&px[8..12], &[10, 20, 30, 255]);

        // alpha-first premultiplied layout
        backing.fill(0);
        for y in 0..SAMPLE_SIDE {
            for x in 0..SAMPLE_SIDE {
                let i = y * stride + x * 4;
                backing[i..i + 4].copy_from_slice(&[128, 64, 32, 0]);
            }
        }
        let mut planes = [backing.as_mut_ptr()];
        let argb_rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                planes.as_mut_ptr(),
                SAMPLE_SIDE as isize,
                SAMPLE_SIDE as isize,
                8,
                4,
                true,
                false,
                NSCalibratedRGBColorSpace,
                NSBitmapFormat::AlphaFirst,
                stride as isize,
                32,
            )
        }
        .unwrap();
        let argb_px = rgba32_from_bitmap_rep(&argb_rep).unwrap();
        assert_eq!(&argb_px[0..4], &[128, 64, 0, 128]);

        // Display P3 source converts into sRGB when drawn through image_to_rgba32
        let src_rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                std::ptr::null_mut(),
                64,
                40,
                8,
                4,
                true,
                false,
                NSCalibratedRGBColorSpace,
                NSBitmapFormat::empty(),
                0,
                32,
            )
        }
        .unwrap();
        let p3 = NSColorSpace::displayP3ColorSpace();
        let src_rep = src_rep.bitmapImageRepByRetaggingWithColorSpace(&p3).unwrap();
        let ptr = src_rep.bitmapData();
        let src_stride = src_rep.bytesPerRow() as usize;
        for y in 0..40 {
            for x in 0..64 {
                unsafe {
                    let p = ptr.add(y * src_stride + x * 4);
                    *p = 200;
                    *p.add(1) = 50;
                    *p.add(2) = 50;
                    *p.add(3) = 255;
                }
            }
        }
        src_rep.setSize(NSSize::new(64.0, 40.0));
        let img = NSImage::initWithSize(NSImage::alloc(), NSSize::new(64.0, 40.0));
        img.addRepresentation(&src_rep);
        let converted = image_to_rgba32(&img).unwrap();
        let center = (16 * SAMPLE_SIDE + 16) * 4;
        // Display P3 (200, 50, 50) shifts noticeably more saturated red in sRGB (~217, 25, 36)
        assert!(converted[center] > 210, "expected P3->sRGB red shift, got {:?}", &converted[center..center + 4]);
        assert!(converted[center + 1] < 40, "expected P3->sRGB green drop, got {:?}", &converted[center..center + 4]);
        assert_eq!(converted[center + 3], 255);
    }

    #[test]
    fn cover_color_shows_only_while_a_song_plays() {
        let red = sample_accent(&solid([220, 40, 40, 255])).unwrap();
        let sampled = Some(red);
        let lit = |status, has_current, unplayable, sampled| lit_for(status, has_current, unplayable, sampled);
        assert_eq!(lit(PlaybackStatus::Playing, true, false, sampled), Lit::Cover(red));
        assert_eq!(lit(PlaybackStatus::Playing, true, false, None), Lit::Plain);
        assert_eq!(lit(PlaybackStatus::Buffering, true, false, sampled), Lit::Plain);
        assert_eq!(lit(PlaybackStatus::Paused, true, false, sampled), Lit::Quiet);
        assert_eq!(lit(PlaybackStatus::Stopped, true, false, sampled), Lit::Quiet);
        assert_eq!(lit(PlaybackStatus::Playing, false, false, sampled), Lit::Quiet);
        assert_eq!(lit(PlaybackStatus::Playing, true, true, sampled), Lit::Quiet);
    }

    #[test]
    fn accent_store_drops_late_result_for_earlier_song() {
        let red = sample_accent(&solid([220, 40, 40, 255])).expect("red accent");
        let blue = sample_accent(&solid([40, 80, 220, 255])).expect("blue accent");
        let a = VideoId("vid_a".into());
        let b = VideoId("vid_b".into());

        let mut store = AccentStore::new();
        let (gen_a1, cached) = store.select_song(Some(&a));
        assert_eq!(cached, None);
        assert!(store.mark_in_flight(gen_a1, a.clone()));

        // switching to b invalidates a's in-flight request
        let (gen_b, _) = store.select_song(Some(&b));
        assert!(!store.apply_result(gen_a1, a.clone(), Some(red)));
        assert_eq!(store.current_sampled(), None);
        assert!(!store.entries.contains_key(&a));

        assert!(store.apply_result(gen_b, b.clone(), Some(blue)));
        assert_eq!(store.current_sampled(), Some(blue));

        // returning to a bumps generation, so the first request for a is still dropped
        let (gen_a2, _) = store.select_song(Some(&a));
        assert_ne!(gen_a1, gen_a2);
        assert!(!store.apply_result(gen_a1, a.clone(), Some(red)));
        assert_eq!(store.current_sampled(), None);
        assert!(store.apply_result(gen_a2, a, Some(red)));
        assert_eq!(store.current_sampled(), Some(red));
    }

    #[test]
    fn accent_store_evicts_oldest_past_cache_limit() {
        let red = sample_accent(&solid([220, 40, 40, 255])).expect("red accent");
        let mut store = AccentStore::new();

        for i in 0..MAX_CACHED_ACCENTS {
            let vid = VideoId(format!("v{i}"));
            let (generation, _) = store.select_song(Some(&vid));
            assert!(store.apply_result(generation, vid, Some(red)));
        }
        assert_eq!(store.entries.len(), MAX_CACHED_ACCENTS);

        // touch v0 so v1 becomes the oldest entry
        let v0 = VideoId("v0".into());
        let v1 = VideoId("v1".into());
        let (_, cached) = store.select_song(Some(&v0));
        assert_eq!(cached, Some(Some(red)));

        for i in MAX_CACHED_ACCENTS..(MAX_CACHED_ACCENTS + 3) {
            let vid = VideoId(format!("v{i}"));
            let (generation, _) = store.select_song(Some(&vid));
            assert!(store.apply_result(generation, vid, None));
        }
        assert_eq!(store.entries.len(), MAX_CACHED_ACCENTS);
        assert!(store.entries.contains_key(&v0));
        assert!(!store.entries.contains_key(&v1));
        assert!(!store.entries.contains_key(&VideoId("v2".into())));
        assert!(!store.entries.contains_key(&VideoId("v3".into())));
    }

    #[test]
    fn accent_and_room_colors_resolve_for_dark_and_light() {
        let red = sample_accent(&solid([220, 40, 40, 255])).expect("red accent");
        let resolve = |color: &NSColor, name| -> Srgb {
            let look = NSAppearance::appearanceNamed(name).expect("named appearance");
            let out = RefCell::new(None);
            let block = block2::StackBlock::new(|| {
                *out.borrow_mut() = color.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
            });
            look.performAsCurrentDrawingAppearance(&block);
            let c = out.into_inner().expect("srgb");
            Srgb {
                r: c.redComponent(),
                g: c.greenComponent(),
                b: c.blueComponent(),
            }
        };
        let near = |a: Srgb, b: Srgb| {
            (a.r - b.r).abs() < 1e-3 && (a.g - b.g).abs() < 1e-3 && (a.b - b.b).abs() < 1e-3
        };
        let dark = unsafe { NSAppearanceNameDarkAqua };
        let light = unsafe { NSAppearanceNameAqua };

        assert!(near(resolve(&accent_color(Lit::Cover(red)), dark), red.lit_dark));
        assert!(near(resolve(&accent_color(Lit::Cover(red)), light), red.lit_light));
        assert!(near(resolve(&room_color(Lit::Cover(red)), dark), red.room_dark));
        assert!(near(resolve(&room_color(Lit::Cover(red)), light), red.room_light));

        assert!(near(
            resolve(&accent_color(Lit::Plain), dark),
            Srgb { r: 0xED as f64 / 255.0, g: 0xEC as f64 / 255.0, b: 0xE9 as f64 / 255.0 }
        ));
        assert!(near(
            resolve(&accent_color(Lit::Plain), light),
            Srgb { r: 0x17 as f64 / 255.0, g: 0x17 as f64 / 255.0, b: 0x15 as f64 / 255.0 }
        ));
        assert!(near(resolve(&room_color(Lit::Quiet), dark), ROOM_FALLBACK_DARK));
        assert!(near(resolve(&room_color(Lit::Quiet), light), ROOM_FALLBACK_LIGHT));
    }

    #[test]
    fn changed_appearance_or_contrast_marks_cached_color_stale() {
        let dark = LitKey { lit: Lit::Plain, dark: true, contrast: false };
        let light = LitKey { lit: Lit::Plain, dark: false, contrast: false };
        let light_hc = LitKey { lit: Lit::Plain, dark: false, contrast: true };
        let quiet_dark = LitKey { lit: Lit::Quiet, dark: true, contrast: false };

        assert_eq!(room_fill_fade(Some((true, dark)), (true, dark)), None);
        assert_eq!(room_fill_fade(Some((true, dark)), (true, light)), Some(false));
        assert_eq!(room_fill_fade(Some((true, light)), (true, light_hc)), Some(false));
        assert_eq!(room_fill_fade(Some((true, dark)), (true, quiet_dark)), Some(true));
        assert_eq!(room_fill_fade(Some((false, dark)), (true, quiet_dark)), Some(false));
        assert_eq!(room_fill_fade(Some((false, dark)), (false, light)), Some(false));
    }
}
