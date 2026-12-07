use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSHTTPCookie, NSNotification, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest,
    ns_string,
};
use objc2_web_kit::{
    WKNavigation, WKNavigationDelegate, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore,
};

use crate::audio::session::extract_sapisid;

// lands on music.youtube.com once google hands the session back to youtube
const SIGN_IN_URL: &str = "https://accounts.google.com/ServiceLogin?ltmpl=music&service=youtube&passive=true&continue=https%3A%2F%2Fwww.youtube.com%2Fsignin%3Faction_handle_signin%3Dtrue%26app%3Ddesktop%26hl%3Den%26next%3Dhttps%253A%252F%252Fmusic.youtube.com%252F&hl=en";
// google refuses sign-in from user agents it flags as embedded webviews
const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

pub enum PremiumSignInOutcome {
    /// `Cookie` header value for youtube.com, containing SAPISID
    Cookies(String),
    Cancelled,
}

pub struct SignInIvars {
    done: Cell<bool>,
    window: RefCell<Option<Retained<NSWindow>>>,
    on_done: RefCell<Option<Box<dyn FnOnce(PremiumSignInOutcome)>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SignInIvars]
    pub struct SignInDelegate;

    unsafe impl NSObjectProtocol for SignInDelegate {}

    unsafe impl NSWindowDelegate for SignInDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            self.finish(PremiumSignInOutcome::Cancelled);
        }
    }

    unsafe impl WKNavigationDelegate for SignInDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        unsafe fn web_view_did_finish_navigation(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            let host = unsafe { web_view.URL() }
                .and_then(|u| u.host())
                .map(|h| h.to_string());
            if host.as_deref() != Some("music.youtube.com") || self.ivars().done.get() {
                return;
            }
            let store = unsafe { web_view.configuration().websiteDataStore().httpCookieStore() };
            let this = self.retain();
            let block = RcBlock::new(move |cookies: NonNull<NSArray<NSHTTPCookie>>| {
                let cookies = unsafe { cookies.as_ref() };
                let pairs: Vec<(String, String, String)> = cookies
                    .iter()
                    .map(|c| (c.domain().to_string(), c.name().to_string(), c.value().to_string()))
                    .collect();
                if let Some(header) = youtube_cookie_header(&pairs) {
                    this.finish(PremiumSignInOutcome::Cookies(header));
                }
            });
            unsafe { store.getAllCookies(&block) };
        }
    }
);

impl SignInDelegate {
    fn finish(&self, outcome: PremiumSignInOutcome) {
        if self.ivars().done.replace(true) {
            return;
        }
        // the callback drops the owning PremiumSignIn; keep self alive until we return
        let _alive = self.retain();
        let window = self.ivars().window.borrow_mut().take();
        if let Some(window) = &window {
            if matches!(outcome, PremiumSignInOutcome::Cookies(_)) {
                window.close();
            }
        }
        if let Some(cb) = self.ivars().on_done.borrow_mut().take() {
            cb(outcome);
        }
    }
}

/// a small window that signs in to youtube music in an isolated, non-persistent webview.
/// only the resulting youtube.com cookies leave it, and they go to the keychain.
pub struct PremiumSignIn {
    delegate: Retained<SignInDelegate>,
    window: Retained<NSWindow>,
    _web_view: Retained<WKWebView>,
}

impl PremiumSignIn {
    pub fn open(
        mtm: MainThreadMarker,
        on_done: impl FnOnce(PremiumSignInOutcome) + 'static,
    ) -> Self {
        let delegate: Retained<SignInDelegate> = {
            let this = SignInDelegate::alloc(mtm).set_ivars(SignInIvars {
                done: Cell::new(false),
                window: RefCell::new(None),
                on_done: RefCell::new(Some(Box::new(on_done))),
            });
            unsafe { msg_send![super(this), init] }
        };

        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(480.0, 640.0));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Sign in to YouTube Music"));
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        unsafe { config.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm)) };
        let web_view = unsafe {
            WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config)
        };
        web_view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        unsafe {
            web_view.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));
            web_view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        }
        if let Some(url) = NSURL::URLWithString(&NSString::from_str(SIGN_IN_URL)) {
            unsafe { web_view.loadRequest(&NSURLRequest::requestWithURL(&url)) };
        }
        window.setContentView(Some(&web_view));
        *delegate.ivars().window.borrow_mut() = Some(window.clone());

        window.center();
        window.makeKeyAndOrderFront(None);

        Self {
            delegate,
            window,
            _web_view: web_view,
        }
    }

    pub fn focus(&self) {
        self.window.makeKeyAndOrderFront(None);
    }
}

impl Drop for PremiumSignIn {
    fn drop(&mut self) {
        self.window.setDelegate(None);
        self.delegate.ivars().done.set(true);
        self.window.orderOut(None);
    }
}

/// joins youtube.com cookies into a `Cookie` header; `None` until the session cookie exists.
/// `.youtube.com` wins over host-only duplicates such as `music.youtube.com`.
pub fn youtube_cookie_header(cookies: &[(String, String, String)]) -> Option<String> {
    let mut picked: Vec<(&str, &str, bool)> = Vec::new();
    for (domain, name, value) in cookies {
        let domain = domain.trim_start_matches('.');
        if !(domain == "youtube.com" || domain.ends_with(".youtube.com")) || value.is_empty() {
            continue;
        }
        let shared = domain == "youtube.com";
        match picked.iter_mut().find(|(n, _, _)| n == name) {
            Some(slot) if shared && !slot.2 => *slot = (name, value, shared),
            Some(_) => {}
            None => picked.push((name, value, shared)),
        }
    }
    let header = picked
        .iter()
        .map(|(n, v, _)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ");
    extract_sapisid(&header).map(|_| header)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(domain: &str, name: &str, value: &str) -> (String, String, String) {
        (domain.into(), name.into(), value.into())
    }

    #[test]
    fn builds_header_from_youtube_cookies_only() {
        let jar = vec![
            c(".google.com", "SAPISID", "google-only"),
            c("music.youtube.com", "PREF", "host"),
            c(".youtube.com", "PREF", "shared"),
            c(".youtube.com", "SAPISID", "abc"),
            c(".youtube.com", "SID", "sid"),
        ];
        assert_eq!(
            youtube_cookie_header(&jar).as_deref(),
            Some("PREF=shared; SAPISID=abc; SID=sid")
        );
    }

    #[test]
    fn waits_for_the_session_cookie() {
        let jar = vec![c(".youtube.com", "VISITOR_INFO1_LIVE", "x")];
        assert_eq!(youtube_cookie_header(&jar), None);
    }
}
