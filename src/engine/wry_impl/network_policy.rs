//! A [`NetworkPolicy`] applied to WebKitGTK views.
//!
//! Blocked hosts become a WebKit content blocker — the JSON rule format
//! Safari and the DuckDuckGo apps use — compiled once into a
//! `WebKitUserContentFilterStore` and attached to each content view's
//! `UserContentManager`. The engine refuses those loads in the network
//! process, so an image beacon or a `<script src>` is stopped as surely
//! as a `fetch`, which the document-script firewall cannot do.
//!
//! The cookie rule and Intelligent Tracking Prevention belong to the
//! website data manager, which every view of a window shares: the policy
//! of the latest view is the one in force, so a switch moves them for
//! the whole window at the next spawn.
//!
//! The safe `webkit2gtk` crate binds neither the filter store nor
//! `add_filter`, so those few calls go through its `ffi` re-export.

use std::cell::RefCell;
use std::ffi::{c_void, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;

use webkit2gtk::glib::translate::ToGlibPtr;
use webkit2gtk::{ffi, gio, glib};
use webkit2gtk::{
    CookieAcceptPolicy, CookieManagerExt, UserContentManager, WebView, WebViewExt,
    WebsiteDataManagerExt,
};

use crate::engine::NetworkPolicy;

/// The compiled blocker, shared by every view of one engine.
pub(super) struct NetworkFilters {
    store_dir: Option<PathBuf>,
    state: Rc<RefCell<Filter>>,
}

impl NetworkFilters {
    /// `store_dir` is where WebKit keeps the compiled rules; `None`
    /// leaves views without the blocker rather than writing elsewhere.
    pub(super) fn new(store_dir: Option<PathBuf>) -> Self {
        Self {
            store_dir,
            state: Rc::new(RefCell::new(Filter::NotStarted)),
        }
    }

    /// Give a freshly built content view the policy it was spawned with.
    pub(super) fn apply(&self, view: &WebView, policy: NetworkPolicy) {
        apply_tracking_prevention(view, policy.block_third_party_cookies);
        if policy.blocked_hosts.is_empty() {
            return;
        }
        let Some(manager) = view.user_content_manager() else {
            crate::report!("content blocker: view has no content manager");
            return;
        };
        self.attach(manager, policy.blocked_hosts);
    }

    /// The host list is compiled into the binary, so one compiled filter
    /// serves every view; views spawned while it compiles wait for it.
    fn attach(&self, manager: UserContentManager, hosts: &'static [&'static str]) {
        let mut state = self.state.borrow_mut();
        match &mut *state {
            Filter::Ready(compiled) => compiled.add_to(&manager),
            Filter::Compiling(waiting) => waiting.push(manager),
            Filter::Failed => {}
            Filter::NotStarted => match &self.store_dir {
                Some(dir) => {
                    *state = Filter::Compiling(vec![manager]);
                    drop(state);
                    compile(dir, &rules_json(hosts), self.state.clone());
                }
                None => *state = Filter::Failed,
            },
        }
    }
}

/// Where the shared blocker is in its one-time compile.
enum Filter {
    NotStarted,
    Compiling(Vec<UserContentManager>),
    Ready(Compiled),
    Failed,
}

/// An owned `WebKitUserContentFilter` reference.
struct Compiled(ptr::NonNull<ffi::WebKitUserContentFilter>);

impl Compiled {
    fn add_to(&self, manager: &UserContentManager) {
        let manager: *mut ffi::WebKitUserContentManager = manager.to_glib_none().0;
        // SAFETY: both pointers are live references this thread holds;
        // the manager takes its own reference to the filter.
        unsafe { ffi::webkit_user_content_manager_add_filter(manager, self.0.as_ptr()) };
    }
}

impl Drop for Compiled {
    fn drop(&mut self) {
        // SAFETY: the reference `save_finish` handed us, released once.
        unsafe { ffi::webkit_user_content_filter_unref(self.0.as_ptr()) };
    }
}

/// Third-party cookies and ITP are one decision: both stop a tracker
/// from recognising the reader across sites.
fn apply_tracking_prevention(view: &WebView, on: bool) {
    let Some(data) = view.website_data_manager() else {
        crate::report!("tracking prevention: view has no data manager");
        return;
    };
    data.set_itp_enabled(on);
    if let Some(cookies) = data.cookie_manager() {
        cookies.set_accept_policy(if on {
            CookieAcceptPolicy::NoThirdParty
        } else {
            CookieAcceptPolicy::Always
        });
    }
}

/// The rule set WebKit compiles, in its content-blocker JSON: each host
/// and its subdomains, blocked when third-party to the page. A tracker's
/// own site still opens when the reader goes there on purpose.
fn rules_json(hosts: &[&str]) -> String {
    let rules: Vec<serde_json::Value> = hosts
        .iter()
        .map(|host| {
            let host = host.replace('.', "\\.");
            serde_json::json!({
                "trigger": {
                    "url-filter": format!("^[^:]+://+([^:/]+\\.)?{host}[:/]"),
                    "load-type": ["third-party"],
                },
                "action": { "type": "block" },
            })
        })
        .collect();
    serde_json::Value::Array(rules).to_string()
}

/// The identifier the compiled rules are stored under in the store.
const FILTER_ID: &str = "cryo-trackers";

/// Start WebKit's asynchronous compile; `finish` lands on this (the GTK
/// main) thread and hands the result to every view that waited.
fn compile(dir: &Path, json: &str, state: Rc<RefCell<Filter>>) {
    let (Ok(dir), Ok(id)) = (
        CString::new(dir.to_string_lossy().as_bytes()),
        CString::new(FILTER_ID),
    ) else {
        *state.borrow_mut() = Filter::Failed;
        return;
    };
    let source = glib::Bytes::from(json.as_bytes());
    let data = Box::into_raw(Box::new(state)).cast::<c_void>();
    // SAFETY: the store is created with a reference we pass to `finish`
    // through the GTask's source object and release there; `data` is a
    // leaked `Box` that `finish` takes back exactly once.
    unsafe {
        let store = ffi::webkit_user_content_filter_store_new(dir.as_ptr());
        ffi::webkit_user_content_filter_store_save(
            store,
            id.as_ptr(),
            source.to_glib_none().0,
            ptr::null_mut(),
            Some(finish),
            data,
        );
    }
}

unsafe extern "C" fn finish(
    source: *mut glib::gobject_ffi::GObject,
    result: *mut gio::ffi::GAsyncResult,
    data: *mut c_void,
) {
    // SAFETY: `data` is the `Box` `compile` leaked; `source` is the store
    // `compile` created, whose reference ends here.
    let state = unsafe { Box::from_raw(data.cast::<Rc<RefCell<Filter>>>()) };
    let store = source.cast::<ffi::WebKitUserContentFilterStore>();
    let mut error: *mut glib::ffi::GError = ptr::null_mut();
    let filter =
        unsafe { ffi::webkit_user_content_filter_store_save_finish(store, result, &mut error) };
    unsafe { glib::gobject_ffi::g_object_unref(source) };
    let waiting = match std::mem::replace(&mut *state.borrow_mut(), Filter::Failed) {
        Filter::Compiling(waiting) => waiting,
        _ => Vec::new(),
    };
    let Some(filter) = ptr::NonNull::new(filter) else {
        let message = if error.is_null() {
            "no filter returned".to_owned()
        } else {
            // SAFETY: a non-null GError from `save_finish` is ours to free.
            let error: glib::Error = unsafe { glib::translate::from_glib_full(error) };
            error.to_string()
        };
        crate::report!("content blocker failed to compile: {message}");
        return;
    };
    let compiled = Compiled(filter);
    for manager in &waiting {
        compiled.add_to(manager);
    }
    *state.borrow_mut() = Filter::Ready(compiled);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_host_blocks_itself_and_its_subdomains_as_third_party() {
        let json: serde_json::Value =
            serde_json::from_str(&rules_json(&["doubleclick.net", "a.b.example"])).unwrap();
        let rules = json.as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(
            rules[0]["trigger"]["url-filter"],
            "^[^:]+://+([^:/]+\\.)?doubleclick\\.net[:/]"
        );
        assert_eq!(rules[0]["trigger"]["load-type"][0], "third-party");
        assert_eq!(rules[0]["action"]["type"], "block");
        assert_eq!(
            rules[1]["trigger"]["url-filter"],
            "^[^:]+://+([^:/]+\\.)?a\\.b\\.example[:/]"
        );
    }

    #[test]
    fn the_url_filter_matches_the_host_and_subdomains_only() {
        // WebKit's url-filter is a regex subset this pattern stays inside;
        // the `regex` crate reads that subset the same way.
        let json: serde_json::Value =
            serde_json::from_str(&rules_json(&["doubleclick.net"])).unwrap();
        let filter = json[0]["trigger"]["url-filter"].as_str().unwrap();
        let re = regex::Regex::new(filter).unwrap();
        assert!(re.is_match("https://doubleclick.net/x"));
        assert!(re.is_match("https://ad.doubleclick.net/pixel"));
        assert!(re.is_match("http://doubleclick.net:8080/"));
        assert!(!re.is_match("https://notdoubleclick.net/"));
        assert!(!re.is_match("https://example.com/?u=doubleclick.net/"));
    }
}
