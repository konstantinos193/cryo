//! Engine surfaces: spawning the chrome and content views, and the
//! freeze/discard/restore lifecycle. A live tab owns its `ContentView`
//! inside the registry; every surface is spawned under the `ViewKey` its
//! callbacks report with, so a dropped surface's reports die at the gate
//! in `App::on_view_event`.

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use tao::event_loop::EventLoopProxy;

use crate::engine::{ContentView, DropEvent, Engine, LoadFailure, NetworkPolicy, Rect, ViewSpec};
use crate::privacy::{Rewrite, Shields};
use crate::shell::chrome::ChromeCommand;
use crate::shell::pages::{CHROME_URL, NEW_TAB_URL};
use crate::shell::theme::Theme;
use crate::shell::{self, error, settings};
use crate::tabs::{TabId, TabSnapshot, ViewKey};

use super::{content_url_for, post, App, AppEvent, ViewEvent, DEFAULT_URL};

/// Hard bound on strip entries, live or frozen — see `tab_limit_notice`.
const MAX_TABS: usize = 200;

/// The one script a content document runs before its own code: the
/// autofill bridge every page gets, followed by whatever the shields ask
/// for. Both are main-world scripts because that is where the page's own
/// code looks for them.
fn page_script(shields: &Shields) -> Cow<'static, str> {
    match shields.page_script() {
        Some(privacy) => Cow::Owned(format!("{}\n{privacy}", super::autofill::PAGE_SCRIPT)),
        None => Cow::Borrowed(super::autofill::PAGE_SCRIPT),
    }
}

impl App {
    /// The chrome strip view: transparent so the content shows through
    /// wherever the document paints nothing (the view grows over the
    /// whole window while an overlay is open).
    pub(super) fn spawn_chrome(
        engine: &dyn Engine,
        proxy: &EventLoopProxy<AppEvent>,
        bounds: Rect,
        theme: Theme,
    ) -> anyhow::Result<Box<dyn ContentView>> {
        // The engine's command transport runs inside the protocol handler,
        // which is Sync-bound — the proxy goes behind a Mutex (uncontended;
        // WebView2 calls it on the UI thread anyway).
        let ipc_proxy = Mutex::new(proxy.clone());
        let drop_proxy = proxy.clone();
        let chrome = engine.spawn(ViewSpec {
            access: crate::engine::ViewAccess::Chrome,
            bounds,
            visible: true,
            transparent: true,
            background: Some(theme.chrome_background()),
            on_accelerator: Some(Self::accelerator_forwarder(proxy, None)),
            // File drops on the strip are ours, not the document's: a
            // file landing anywhere on it (a shelf row dragged back, or
            // one dragged in from Explorer) opens in a new tab.
            on_drop: Some(Box::new(move |event| {
                if let DropEvent::Dropped { paths, .. } = event {
                    post(&drop_proxy, AppEvent::FilesDropped(paths));
                }
            })),
            on_ipc: Some(Box::new(move |body| {
                if let Ok(cmd) = serde_json::from_str::<ChromeCommand>(&body) {
                    let proxy = ipc_proxy.lock().expect("ipc proxy lock");
                    post(&proxy, AppEvent::Chrome(cmd));
                }
            })),
            // The strip is the one surface that may load the chrome
            // document — and the only one with a command channel.
            ..ViewSpec::url(CHROME_URL)
        })?;
        Ok(chrome)
    }

    /// Spawn a content surface whose every report carries `key` — the
    /// incarnation it belongs to, so the app can tell a dead surface's
    /// late callbacks from the live one's.
    // Each argument is a separate input the spawn needs; it is called
    // from `App::new` before `self` exists, so it cannot read them off
    // the app, and a struct made only to carry them would be the anemic
    // layer AGENTS §4 rules out.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_content_view(
        engine: &dyn Engine,
        proxy: &EventLoopProxy<AppEvent>,
        content_rect: Rect,
        key: ViewKey,
        url: &str,
        visible: bool,
        theme: Theme,
        shields: &Arc<Shields>,
    ) -> anyhow::Result<Box<dyn ContentView>> {
        let report = |proxy: &EventLoopProxy<AppEvent>| {
            let proxy = proxy.clone();
            move |event: ViewEvent| post(&proxy, AppEvent::View(key, event))
        };
        let page = report(proxy);
        let title = report(proxy);
        let nav = report(proxy);
        let favicon = report(proxy);
        let fullscreen = report(proxy);
        let download = report(proxy);
        let load = report(proxy);
        let fail = report(proxy);
        let permission = report(proxy);
        let nw_proxy = proxy.clone();
        let navigation_shields = shields.clone();
        let view = engine.spawn(ViewSpec {
            access: crate::engine::ViewAccess::Content,
            bounds: content_rect,
            visible,
            background: Some(theme.content_background()),
            page_script: Some(page_script(shields)),
            network: NetworkPolicy {
                blocked_hosts: shields.blocked_hosts(),
                block_third_party_cookies: shields.blocks_third_party_cookies(),
            },
            // New-tab, settings and error pages — never the chrome
            // document, and no `/cmd`: content views carry no `on_ipc`.
            on_page_message: Some(Box::new(move |m| page(ViewEvent::PageMessage(m)))),
            on_title_change: Some(Box::new(move |t| title(ViewEvent::TitleChanged(t)))),
            on_navigate: Some(Box::new(move |uri| {
                if let Some(choose) = settings::download_folder_request(&uri) {
                    nav(ViewEvent::DownloadFolder(choose));
                    return false;
                }
                // The settings page reporting a theme pick, not a place
                // to go: the app needs it for the window icon and for
                // what the next view paints before its first frame.
                if let Some(picked) = settings::theme_request(&uri) {
                    nav(ViewEvent::ThemePicked(picked));
                    return false;
                }
                if let Some(request) = settings::privacy_request(&uri) {
                    nav(ViewEvent::Privacy(request));
                    return false;
                }
                // A shields rewrite is a navigation the reader meant, with
                // the trackers taken off. Cancel the dirty request and
                // load the clean address instead.
                if let Some(rewrite) = navigation_shields.rewrite(&uri) {
                    nav(ViewEvent::Rewrite(rewrite));
                    return false;
                }
                nav(ViewEvent::Navigated(uri));
                true
            })),
            on_favicon: Some(Box::new(move |png| favicon(ViewEvent::FaviconChanged(png)))),
            on_accelerator: Some(Self::accelerator_forwarder(proxy, Some(key))),
            on_new_window: Some(Box::new(move |url| {
                post(&nw_proxy, AppEvent::View(key, ViewEvent::OpenInNewTab(url)));
            })),
            on_fullscreen: Some(Box::new(move |on| {
                fullscreen(ViewEvent::PageFullscreen(on))
            })),
            on_load_failure: Some(Box::new(move |failure| {
                fail(ViewEvent::LoadFailed(failure))
            })),
            on_download: Some(Box::new(move |update| {
                download(ViewEvent::Download(update))
            })),
            on_load_change: Some(Box::new(move |loading| {
                load(ViewEvent::LoadChanged(loading))
            })),
            // The engine defers the request until trusted chrome collects
            // consent for this origin and this surface incarnation.
            on_permission: Some(Box::new(move |request| {
                permission(ViewEvent::Permission(request))
            })),
            ..ViewSpec::url(url)
        })?;
        Ok(view)
    }

    /// Open a tab at `domain` around a fresh surface loading `load`.
    /// Always spawned hidden — `activate` owns the switch. A view created
    /// visible paints the engine's white default for a frame before its
    /// background colour applies; one shown only once it exists never
    /// does.
    pub(super) fn open_tab(&mut self, domain: String, load: &str) -> anyhow::Result<TabId> {
        let (_, content_rect) = shell::layout(self.logical_size.0, self.logical_size.1);
        let shields = self.shields.clone();
        let id = self.registry.create_with(domain, |key| {
            Self::spawn_content_view(
                &*self.engine,
                &self.proxy,
                content_rect,
                key,
                load,
                false,
                self.theme,
                &shields,
            )
        })?;
        self.adopt_view(id)?;
        Ok(id)
    }

    /// Clone `id`'s address into a fresh tab right after it, around its
    /// own surface. The new tab comes up hidden, like `open_tab`'s.
    pub(super) fn duplicate_tab(&mut self, id: TabId) -> anyhow::Result<TabId> {
        let (_, content_rect) = shell::layout(self.logical_size.0, self.logical_size.1);
        let shields = self.shields.clone();
        let dup = self.registry.duplicate_with(id, |key, url| {
            let load = content_url_for(url);
            Self::spawn_content_view(
                &*self.engine,
                &self.proxy,
                content_rect,
                key,
                load,
                false,
                self.theme,
                &shields,
            )
        })?;
        self.adopt_view(dup)?;
        Ok(dup)
    }

    /// Destroy a surface the registry just handed back, and everything
    /// hanging off that incarnation: its shelf entries and any capability
    /// request it still had open. Freeze, discard and close all funnel
    /// here.
    pub(super) fn drop_view(&mut self, key: ViewKey, view: Box<dyn ContentView>) {
        debug_assert!(
            self.registry.live(key).is_none(),
            "dropped surface is no longer owned by a live tab"
        );
        drop(view);
    }

    /// Put `id`'s surface on screen: awake, sized, visible, holding the
    /// keyboard. `restore_view` spawns hidden, so this is the step that
    /// makes a restored tab the page the window shows.
    pub(super) fn show_view(&mut self, id: TabId) -> anyhow::Result<()> {
        let Some(view) = self.view_of(id) else {
            return Ok(());
        };
        let (_, content_rect) = shell::layout(self.logical_size.0, self.logical_size.1);
        // A suspended view needs waking before it paints — a failed resume
        // is reported but must not block the switch.
        if let Err(e) = view.resume() {
            crate::report!("resume tab {id}: {e:?}");
        }
        view.set_bounds(content_rect)?;
        view.set_visible(true)?;
        view.focus()?;
        self.chrome_focused = false;
        Ok(())
    }

    /// Give a view-less tab — frozen, discarded, or one coming back from
    /// the closed stack — a fresh surface under a new generation. If the
    /// spawn fails the tab stays as it was, so the next activation can
    /// retry.
    pub(super) fn restore_view(&mut self, id: TabId) -> anyhow::Result<()> {
        let Some(tab) = self.registry.get(id) else {
            return Ok(());
        };
        let snap = tab.snapshot();
        let url = snap.map(|s| s.url.as_str()).unwrap_or_else(|| tab.url());
        let load = content_url_for(url).to_string();
        // Snapshot extras exist only for frozen tabs; discarded starts clean.
        let zoom = snap.map(|s| s.zoom).unwrap_or(1.0);
        let muted = snap.map(|s| s.muted).unwrap_or(false);
        let theme = self.theme;
        let shields = self.shields.clone();
        let (_, content_rect) = shell::layout(self.logical_size.0, self.logical_size.1);
        self.registry.restore_with(id, |key| {
            let view = Self::spawn_content_view(
                &*self.engine,
                &self.proxy,
                content_rect,
                key,
                &load,
                false,
                theme,
                &shields,
            )?;
            if zoom != 1.0 {
                view.set_zoom_factor(zoom)?;
            }
            if muted {
                view.set_muted(true)?;
            }
            anyhow::Ok(view)
        })?;
        self.adopt_view(id)
    }

    /// Freeze `id`: snapshot its surface state, destroy the view, leave a
    /// dimmed marker in the strip. Freezing the active tab hands focus to
    /// the same neighbour a close would; a lone tab can't freeze because
    /// nothing would be left to paint, so the command just does nothing.
    pub(super) fn freeze_tab(&mut self, id: TabId) -> anyhow::Result<()> {
        if !self.leave_foreground(id)? {
            return Ok(());
        }
        self.freeze_view(id)?;
        self.sync_chrome()
    }

    /// Freeze `id`'s surface without touching focus or chrome — the core
    /// `freeze_tab` and the view budget both spend. Only a live surface
    /// has anything worth snapshotting — a tab without one is already
    /// frozen or discarded.
    pub(super) fn freeze_view(&mut self, id: TabId) -> anyhow::Result<()> {
        let Some(tab) = self.registry.get_mut(id) else {
            return Ok(());
        };
        let (Some(view), Some(key)) = (tab.view(), tab.view_key()) else {
            return Ok(());
        };
        let snapshot = TabSnapshot {
            url: tab.url().to_string(),
            frozen_at: self.clock.now(),
            zoom: view.zoom_factor().unwrap_or(1.0),
            muted: view.muted().unwrap_or(false),
        };
        let view = tab.freeze(snapshot)?;
        self.drop_view(key, view);
        Ok(())
    }

    /// Discard `id`: drop the surface keeping nothing but the address —
    /// freeze without a snapshot. Under memory pressure this is what the
    /// (Phase 2) enforcer will pick; the trigger here is manual.
    pub(super) fn discard_tab(&mut self, id: TabId) -> anyhow::Result<()> {
        if !self.leave_foreground(id)? {
            return Ok(());
        }
        let Some(tab) = self.registry.get_mut(id) else {
            return Ok(());
        };
        let key = tab.view_key();
        if let (Some(key), Some(view)) = (key, tab.discard()?) {
            self.drop_view(key, view);
        }
        self.sync_chrome()
    }

    /// Move focus off `id` when it's the showing tab — freeze and discard
    /// leave the tab in the strip, so the neighbour a close would pick
    /// takes over first. Returns `false` when `id` is the only tab: with
    /// nothing left to paint, its view must stay alive.
    fn leave_foreground(&mut self, id: TabId) -> anyhow::Result<bool> {
        if self.registry.active_id() != Some(id) {
            return Ok(true);
        }
        let Some(next) = self.registry.focus_fallback(id) else {
            return Ok(false);
        };
        // A fullscreen page owns the whole window — leave fullscreen
        // before the switch or the strip stays hidden under it.
        if self.page_fullscreen {
            self.page_fullscreen(id, false)?;
        }
        self.activate(next)?;
        Ok(true)
    }

    /// Paint the error page over the tab whose load failed.
    ///
    /// The tab keeps its own address, so reload and the address bar still
    /// point at the destination rather than at the error page — and because
    /// internal URLs are never recorded, the error page cannot become a
    /// tab's address and send the next failure back to itself.
    pub(super) fn show_error(&mut self, id: TabId, failure: LoadFailure) -> anyhow::Result<()> {
        // HTTPS-first: the shields moved this navigation to `https`; the
        // host did not answer. Retry its `http` address once rather than
        // paint an error over a site that works without TLS, and stop
        // upgrading that host for the rest of the window.
        let transport = matches!(
            failure,
            LoadFailure::ConnectionFailed | LoadFailure::TimedOut | LoadFailure::HostNotFound
        );
        if let Some(tab) = self.registry.get(id) {
            if let Some(fallback) = self.shields.fallback(tab.url(), transport) {
                if let Some(view) = tab.view() {
                    view.load_url(&fallback)?;
                }
                return Ok(());
            }
        }
        let Some(tab) = self.registry.get(id) else {
            return Ok(());
        };
        // A Web Store install fails as an unresolvable host, which is true
        // and tells the reader nothing. That address was a download target,
        // never a page: the store opens a tab for it and the tab has nowhere
        // to go back to. Closing it and asking in the prompt is the whole
        // interaction — an error page behind a dialog is two answers to one
        // question. A tab that *does* have history keeps its page and gets
        // the explanation instead.
        let store_install = crate::extensions::web_store::install_request(tab.url());
        if let Some(request) = store_install {
            // The error page is for the case cryo cannot help with. Where it
            // can — and it is about to ask — a page explaining a manual
            // workaround would contradict the card offering to do it.
            if self.extensions.is_none() {
                if let Some(view) = tab.view() {
                    view.load_url(&error::web_store_url(tab.url()))?;
                }
                return self.offer_store_install(request);
            }
            let throwaway = tab
                .view()
                .map(|view| view.can_go_back().unwrap_or(false))
                .is_some_and(|back| !back);
            if throwaway && self.registry.len() == 1 {
                // The only tab: nothing to fall back to, so it becomes a new
                // tab rather than a dead end behind the card.
                if let Some(view) = tab.view() {
                    view.load_url(NEW_TAB_URL)?;
                }
            } else if throwaway {
                // Through the event loop rather than straight into
                // `close_tab`: that one needs the `ControlFlow` a failure
                // handler does not carry, and a tab should not be destroyed
                // from inside the handler for its own failed load.
                super::post(
                    &self.proxy,
                    super::AppEvent::Chrome(crate::shell::chrome::ChromeCommand::Close {
                        id: id.get(),
                    }),
                );
            }
            // A tab with somewhere to go back to keeps whatever it is
            // showing: the card is the answer, and replacing the page with
            // one that explains the same thing twice is not an improvement.
            return self.offer_store_install(request);
        }
        if let Some(view) = tab.view() {
            view.load_url(&error::error_url(failure, tab.url()))?;
        }
        Ok(())
    }

    pub(super) fn new_tab(&mut self) -> anyhow::Result<()> {
        if let Some(notice) = self.tab_limit_notice() {
            return notice;
        }
        let id = self.open_tab(DEFAULT_URL.to_string(), NEW_TAB_URL)?;
        if let Some(tab) = self.registry.get_mut(id) {
            tab.set_title("New tab".to_string());
        }
        self.activate(id)?;
        // A fresh tab means "type an address" — hand focus to the bar
        // like every browser does, not to the new-tab page.
        self.focus_address_bar()
    }

    /// Load the address the shields built in place of the one the engine
    /// started on. The tab's own address moves when the new navigation
    /// commits, exactly as it would for a link.
    pub(super) fn on_navigation_rewrite(
        &mut self,
        id: TabId,
        rewrite: Rewrite,
    ) -> anyhow::Result<()> {
        if let Some(view) = self.view_of(id) {
            view.load_url(&rewrite.target)?;
        }
        Ok(())
    }

    /// Bring back the most recently closed tab — `activate` respawns the
    /// surface, so a tab that was closed while frozen comes back through
    /// the same restore path.
    pub(super) fn reopen_closed(&mut self) -> anyhow::Result<()> {
        match self.registry.reopen_closed() {
            Some(id) => self.activate(id),
            None => Ok(()),
        }
    }

    /// Open `url` in a fresh tab — foreground for target=_blank /
    /// Alt+Enter, background for Alt+Shift+Enter.
    pub(super) fn spawn_tab(&mut self, url: &str, foreground: bool) -> anyhow::Result<()> {
        if let Some(notice) = self.tab_limit_notice() {
            return notice;
        }
        let id = self.open_tab(url.to_string(), url)?;
        if foreground {
            self.activate(id)
        } else {
            self.sync_chrome()
        }
    }

    /// The strip is bounded too: frozen and discarded tabs are cheap,
    /// but unbounded strip entries are still unbounded state — a
    /// `window.open` loop or a folder's worth of dropped files must hit
    /// a wall. The notice doubles as the refusal.
    fn tab_limit_notice(&mut self) -> Option<anyhow::Result<()>> {
        if self.registry.len() < MAX_TABS {
            return None;
        }
        Some(self.notice(
            false,
            "Too many tabs",
            vec![format!(
                "cryo keeps at most {MAX_TABS} tabs — close or freeze some first."
            )],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::privacy::{Settings, Switch};

    #[test]
    fn a_page_always_gets_the_autofill_bridge_and_shields_when_they_are_on() {
        let shields = Shields::open(None);
        let script = page_script(&shields);
        assert!(script.contains("installRequestFirewall(CFG);"));
        assert!(script.starts_with(super::super::autofill::PAGE_SCRIPT));
    }

    #[test]
    fn turning_every_injected_protection_off_leaves_only_the_bridge() {
        let shields = Shields::open(None);
        for switch in [Switch::Trackers, Switch::Fingerprint, Switch::Gpc] {
            shields.set(switch, false);
        }
        assert_eq!(
            page_script(&shields),
            Cow::Borrowed(super::super::autofill::PAGE_SCRIPT)
        );
    }

    /// The defaults are the ones a fresh profile ships with; a test that
    /// changes them must not depend on `Settings`'s private shape.
    #[test]
    fn the_default_shields_are_all_on() {
        assert_eq!(Shields::open(None).settings(), Settings::default());
    }
}
