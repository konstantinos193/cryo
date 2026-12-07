//! cryo — a memory-obsessed browser shell.
//!
//! `run()` builds the window, engine and app, then hands the thread to the
//! tao event loop. After it returns, disk workers drain before process exit.

/// The one reporting seam: a message with no user-facing surface goes
/// through `crate::report!`, so the `cryo: ` prefix and the sink exist
/// in exactly one place — any module can reach the crate root, so the
/// facade lives here, not in `app` (AGENTS §10).
#[macro_export]
macro_rules! report {
    ($($arg:tt)*) => {
        eprintln!("cryo: {}", format_args!($($arg)*))
    };
}

pub mod account;
pub mod app;
pub mod bookmarks;
pub mod engine;
pub mod extensions;
pub mod instance;
pub mod mail;
mod memory;
pub mod persist;
pub mod privacy;
pub mod shell;
pub mod tabs;
pub mod transfer;
pub mod update;
pub mod vault;

use std::rc::Rc;

use raw_window_handle::HasWindowHandle;
use tao::dpi::LogicalSize;
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::WindowBuilder;

use crate::app::{App, AppEvent};
use crate::engine::wry_impl::WryEngine;
use crate::engine::Engine;

/// The per-user data root every store hangs off (the composition root
/// names paths, AGENTS §5): `%LOCALAPPDATA%\cryo` on Windows,
/// `$XDG_DATA_HOME/cryo` or `~/.local/share/cryo` on Linux,
/// `~/Library/Application Support/cryo` on macOS. The temp dir is the
/// last-resort fallback — a box without HOME has no profile anyway.
pub(crate) fn data_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| {
        std::path::PathBuf::from(h)
            .join("Library")
            .join("Application Support")
    });
    #[cfg(all(unix, not(target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".local").join("share"))
        });
    base.unwrap_or_else(std::env::temp_dir).join("cryo")
}

/// Where unpacked extensions live: one directory under the data root with
/// one subdirectory per extension, which is the shape the engine adapter
/// loads. Named here because the composition root names paths (AGENTS §5).
pub(crate) fn extensions_root() -> std::path::PathBuf {
    data_dir().join("extensions")
}

/// The user data folder's home and the old location it may still be at.
/// `None` leaves WebView2's default in place: a packaged process has its
/// own private storage, and a dev build keeps a profile of its own beside
/// the binary rather than opening the installed browser's.
#[cfg(all(windows, not(feature = "servo-engine")))]
fn webview_places() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    if cfg!(debug_assertions) || update::store_managed() {
        return None;
    }
    let old = engine::wry_impl::profile_folder::beside_exe()?;
    Some((data_dir().join("webview"), old))
}

/// The folder this process opens its browser on.
#[cfg(not(feature = "servo-engine"))]
fn webview_folder() -> Option<std::path::PathBuf> {
    #[cfg(windows)]
    {
        let (home, old) = webview_places()?;
        Some(engine::wry_impl::profile_folder::current(&home, &old))
    }
    // WebKitGTK keeps its profile in its own XDG folders; what lands
    // here is cryo's — the compiled content-blocking rules.
    #[cfg(not(windows))]
    {
        Some(data_dir().join("webview"))
    }
}

/// Read a whole file — `Ok(None)` when it isn't there, since a missing
/// file is a fresh profile, not an error. Every store adapter reads
/// through this so the rule lives once (AGENTS §2).
pub(crate) fn read_file(path: &std::path::Path) -> Result<Option<Vec<u8>>, std::io::Error> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Write `bytes` to `path` atomically: the parent dir is created, the
/// payload lands on a sibling `.tmp` name, and a rename puts it in
/// place — a crash mid-write leaves the old file whole. Every store
/// adapter writes through this so the dance lives once (AGENTS §2).
pub(crate) fn write_file_atomic(
    path: &std::path::Path,
    bytes: &[u8],
) -> Result<(), std::io::Error> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Standard base64 with padding — one small encoder beats a dependency
/// for the places a `data:` URL is built (the favicon strip, the account
/// picture). Lives here for the same reason `read_file` does: the rule
/// exists once, at the crate root every module can reach.
pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(ALPHA[(n >> 18) as usize & 63] as char);
        out.push(ALPHA[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHA[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHA[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The inverse of `base64`, forgiving the way foreign wires are:
/// whitespace and stray bytes outside the alphabet are skipped rather
/// than failing the decode — a truncated or padded reply still yields
/// what it carried.
pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for &b in s.as_bytes() {
        if b == b'=' {
            break;
        }
        let Some(v) = val(b) else { continue };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    // Bits short of a full byte at the end are padding's remainder —
    // a reply cut mid-quad still decodes its whole bytes.
    Some(out)
}

/// A temp dir no other test on this machine shares — the store
/// adapters' file tests all scratch in one.
#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("cryo-{tag}-{}", std::process::id()))
}

/// Run GTK on X11 (XWayland under a Wayland session) unless the user
/// chose a backend. Views used to be wry X11 child windows, which fail on
/// a Wayland handle; they are GTK widgets now (`view_container`) and need
/// no X11, but the fractional-scaling layout (`content_zoom`) has only
/// been measured on XWayland, so X11 stays the default until it is
/// measured on native Wayland. Must run before tao creates the event
/// loop, which initializes GTK.
#[cfg(target_os = "linux")]
fn prefer_x11() {
    if std::env::var_os("GDK_BACKEND").is_none() {
        std::env::set_var("GDK_BACKEND", "x11");
    }
}

/// The GTK container a window's views are built into: a `gtk::Layout`
/// filling tao's default box. See `WryEngine::with_view_container`.
#[cfg(target_os = "linux")]
fn view_container(window: &tao::window::Window) -> anyhow::Result<gtk::Layout> {
    use gtk::prelude::*;
    use tao::platform::unix::WindowExtUnix as _;
    let vbox = window
        .default_vbox()
        .ok_or_else(|| anyhow::anyhow!("the window has no default GTK box"))?;
    let layout = gtk::Layout::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
    vbox.pack_start(&layout, true, true, 0);
    layout.show();
    Ok(layout)
}

pub fn run(incognito: bool, new_window: bool, open_url: Option<String>) -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    prefer_x11();
    let memory_budget =
        match std::env::var("CRYO_MEMORY_BUDGET_MIB") {
            Ok(value) => memory::ByteBudget::from_mib(value.parse().map_err(|_| {
                anyhow::anyhow!("CRYO_MEMORY_BUDGET_MIB must be a positive integer")
            })?)?,
            Err(std::env::VarError::NotPresent) => memory::ByteBudget::default(),
            Err(e) => return Err(e.into()),
        };
    let mut event_loop = EventLoopBuilder::<AppEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    // Who are we, before a window is paid for? The first normal window
    // claims the single-instance mutex and serves the link pipe; a
    // later process carrying an address hands it over and exits — the
    // link becomes a tab in the running window, not a new window.
    // Incognito stays out of the handoff entirely: its links belong to
    // no profile. `--new-window` is how a spawned window says it was
    // asked for on purpose, so it never forwards.
    let primary = if incognito {
        None
    } else {
        let ipc_proxy = proxy.clone();
        instance::claim(move |url| app::post(&ipc_proxy, AppEvent::ExternalOpen(url)))
    };
    if !incognito
        && !new_window
        && primary.is_none()
        && open_url.as_deref().is_some_and(instance::forwarded)
    {
        return Ok(());
    }
    let _primary = primary;

    let title = if incognito {
        "cryo — incognito"
    } else {
        "cryo"
    };
    // The window itself paints the content colour: whatever shows through
    // between one view hiding and the next painting is then the same dark
    // the pages use, not the system's white.
    // Built hidden so placement (position, maximized) is applied before
    // the first frame, then shown at once — before the views exist. The
    // first WebView2 controller takes the better part of a second to come
    // up (the browser process boots inside that wait), and a launch that
    // shows nothing for that long reads as a hang. A window in the pages'
    // own colour, filled in a moment later, reads as a browser opening.
    // Where the last window closed is where this one opens — size,
    // position and maximized come back from `window.json`. Incognito
    // still gets the size but never writes it: its closing shape isn't
    // the profile's to keep.
    let state_path = if incognito {
        None
    } else {
        Some(shell::geometry::default_path())
    };
    let saved = state_path.as_deref().and_then(shell::geometry::load);
    // Which palette this window opens in. The documents read the pick
    // out of the shell origin's own storage; the app needs it before any
    // of them runs, for the window icon and for the colour a view paints
    // before its first frame. An incognito window has its own storage
    // area, where no pick exists, so it opens in the default rather than
    // wearing a palette its own pages would not.
    let theme_state = (!incognito).then(shell::theme::default_path);
    let theme = theme_state
        .as_deref()
        .and_then(shell::theme::load)
        .unwrap_or(shell::theme::Theme::DEFAULT);
    let builder = WindowBuilder::new()
        .with_title(title)
        .with_inner_size(match saved {
            Some(p) => LogicalSize::new(p.width, p.height),
            None => LogicalSize::new(1280.0, 800.0),
        })
        .with_visible(false)
        .with_background_color(theme.content_background());
    #[cfg(windows)]
    let builder = with_icons(builder, theme)?;
    let window = Rc::new(builder.build(&event_loop)?);
    if let Some(p) = saved {
        // Re-seat only onto a monitor that still exists — a removed
        // display's coordinates would park the window off-screen.
        if let (Some(x), Some(y)) = (p.x, p.y) {
            let on_screen = event_loop.available_monitors().any(|m| {
                let scale = m.scale_factor();
                let pos = m.position().to_logical::<f64>(scale);
                let size = m.size().to_logical::<f64>(scale);
                x >= pos.x && x < pos.x + size.width && y >= pos.y && y < pos.y + size.height
            });
            if on_screen {
                window.set_outer_position(tao::dpi::LogicalPosition::new(x, y));
            }
        }
        if p.maximized {
            window.set_maximized(true);
        }
    } else {
        // No remembered placement yet: first launch and incognito open
        // maximized — a bare 1280x800 floating window reads as broken
        // on a desktop monitor.
        window.set_maximized(true);
    }
    window.set_visible(true);
    // tao queues the show as a request the event loop pumps later, and a
    // GTK widget owns no GdkWindow — and so no window handle — until it
    // is realized. Realize now, without mapping, so the handle below
    // exists on Linux instead of reporting `Unavailable`.
    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::WidgetExt as _;
        use tao::platform::unix::WindowExtUnix as _;
        window.gtk_window().realize();
    }

    #[cfg(not(feature = "servo-engine"))]
    // The composition root names the path (AGENTS §5). An incognito window
    // loads none: an extension sees the pages it is granted, and a private
    // window is not the place to decide that on the user's behalf.
    let extensions_dir = (!incognito).then(|| extensions::Catalogue::new(extensions_root()));
    let engine = WryEngine::new(
        window.window_handle()?.as_raw(),
        shell::pages::internal_page,
        incognito,
        extensions_dir.as_ref().map(|c| c.root().to_path_buf()),
        webview_folder(),
    );
    #[cfg(target_os = "linux")]
    let engine = engine.with_view_container(view_container(&window)?);
    let engine: Rc<dyn Engine> = Rc::new(engine);
    #[cfg(feature = "servo-engine")]
    let engine: Rc<dyn Engine> = {
        use raw_window_handle::HasDisplayHandle;
        let wake = proxy.clone();
        Rc::new(engine::servo_impl::ServoEngine::new(
            window.window_handle()?.as_raw(),
            window.display_handle()?.as_raw(),
            shell::pages::internal_page,
            move || app::post(&wake, AppEvent::EngineWake),
            incognito,
        ))
    };
    // Update checks only make sense for installed release builds — a dev
    // binary would just offer to replace itself with a tagged release.
    // A Store install updates through the Store: asking the feed from a
    // packaged process would stage an installer the package can't apply.
    #[cfg(all(windows, not(debug_assertions)))]
    if !update::store_managed() {
        let update_proxy = proxy.clone();
        update::spawn_check(move |outcome| {
            app::post(&update_proxy, AppEvent::UpdateChecked(outcome));
        });
    }
    // Incognito keeps no history — not even in memory — and its kept
    // pages and passwords live only as long as the window. Everything
    // else is stored per user under %LOCALAPPDATA%\cryo: history and
    // bookmarks as JSON, the vault sealed by DPAPI against this Windows
    // account. The composition root is the only place that names a path
    // or picks a protector (AGENTS §5).
    let mut profile = if incognito {
        app::Profile::session_only()
    } else {
        // The history file is read on a worker: it is megabytes, the
        // last window rewrote it on its way out, and reading a file the
        // antivirus is still scanning blocks for seconds (3.7 s measured
        // against 15 ms once the scan is done). The recorder starts
        // empty and is hydrated when the rows arrive.
        let recorder =
            persist::Recorder::pending(persist::JsonFile::new(persist::JsonFile::default_path()));
        let history_proxy = proxy.clone();
        std::thread::Builder::new()
            .name("cryo-history-load".into())
            .spawn(move || {
                use persist::Store;
                let loaded = persist::JsonFile::new(persist::JsonFile::default_path()).load();
                app::post(&history_proxy, AppEvent::HistoryLoaded(loaded));
            })?;
        let bookmarks =
            bookmarks::Keeper::open(bookmarks::JsonFile::new(bookmarks::JsonFile::default_path()));
        let vault = vault::Vault::open(vault::SealedFile::new(
            vault::SealedFile::default_path(),
            vault_protector(),
        ));
        app::Profile {
            recorder: Some(recorder),
            bookmarks,
            vault,
            extensions: Some(extensions::Catalogue::new(extensions_root())),
            incognito: false,
            theme,
            theme_state,
            mail_dir: Some(data_dir().join("mail")),
            permissions: Some(data_dir().join("permissions.json")),
            privacy: Some(data_dir().join("privacy.json")),
        }
    };
    let mut writers = Vec::new();
    if !incognito {
        if let Some(recorder) = &mut profile.recorder {
            let proxy = proxy.clone();
            writers
                .push(recorder.background(move |e| app::post(&proxy, AppEvent::StoreFailed(e)))?);
        }
        let bookmark_proxy = proxy.clone();
        writers.push(
            profile
                .bookmarks
                .background(move |e| app::post(&bookmark_proxy, AppEvent::StoreFailed(e)))?,
        );
        let vault_proxy = proxy.clone();
        writers.push(
            profile
                .vault
                .background(move |e| app::post(&vault_proxy, AppEvent::StoreFailed(e)))?,
        );
    }
    // Outlives the app: the keeper spawned at exit needs the browser
    // process the engine booted, after the views that used it are gone.
    let engine_for_keeper = engine.clone();
    // A settled keeper is attached to below; one still booting is
    // dismissed first, since a view created against it would be slower
    // than the cold boot this window then does itself.
    instance::warm::prepare_launch();
    let mut app = App::new(
        window.clone(),
        engine,
        Rc::new(tabs::SystemClock),
        proxy,
        open_url,
        profile,
        state_path,
    )?;
    app.set_memory_budget(memory_budget);
    // The views exist, so the browser process has a holder of its own —
    // a keeper left by the last window may let go now.
    instance::warm::signal_launched();
    let mut next_tick = std::time::Instant::now() + app::IDLE_TICK;

    event_loop.run_return(move |event, _target, control_flow| {
        // A heartbeat, not a poll: the loop wakes at least this often so
        // background tabs that have gone cold can be suspended — the
        // timer is the event loop's own, no second thread (AGENTS §9).
        let now = std::time::Instant::now();
        if now >= next_tick {
            app.resource_tick();
            next_tick = now + app::IDLE_TICK;
        }
        *control_flow = ControlFlow::WaitUntil(next_tick);
        app.handle_event(event, control_flow);
    });
    drop(writers);
    // The window is gone; leave a keeper so the next one finds a browser
    // process already booted (`instance::warm`). After the stores drain,
    // so a keeper never races a flush for the disk.
    instance::warm::keep_alive_after_exit(engine_for_keeper.browser_process());
    Ok(())
}

/// The `--warm` process: one hidden view on the normal profile's
/// environment, held until a window launches or the keeper times out
/// (`instance::warm` explains why this exists). It opens no window the
/// user can see, claims no single-instance mutex and touches no store —
/// it exists to keep a WebView2 browser process alive, nothing else.
/// `old_browser` is the closing window's browser process: the keeper
/// boots its own only once that one has ended.
pub fn run_warm(old_browser: Option<u32>) -> anyhow::Result<()> {
    #[cfg(all(windows, not(feature = "servo-engine")))]
    {
        let keep = instance::warm::keep_for();
        if keep.is_zero() {
            return Ok(());
        }
        // Claimed first, so a window launching during the boot below
        // finds the ready flag to wait on, and one signalling during it
        // lands on a handle this process holds.
        let Some(keeper) = instance::warm::Keeper::claim() else {
            return Ok(());
        };
        if let Some(pid) = old_browser {
            instance::warm::wait_for_process_end(engine::accounting::ProcessId(pid));
        }
        // Nobody is waiting on this process and the old browser has gone,
        // which makes it the one moment moving the profile costs no one
        // anything. A launch cancels it; the next close tries again.
        if let Some((home, old)) = webview_places() {
            let moved = engine::wry_impl::profile_folder::relocate(&home, &old, || {
                keeper.launch_signalled()
            });
            if let Err(e) = moved {
                crate::report!("moving the browser profile: {e}");
            }
        }
        let mut event_loop = EventLoopBuilder::<()>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        // Hidden, and it has to stay hidden: WebView2 is slower to create
        // a controller on a window it cannot see, which a keeper can
        // afford — but a keeper whose view was *shown*, off-screen or as
        // one pixel on it, made the next window's attach slower than a
        // cold boot (1.6–2.7 s measured against 0.3 s with it hidden).
        // What the keeper holds is the browser process; it must not
        // hold a live surface beside it.
        let window = WindowBuilder::new()
            .with_title("cryo")
            .with_visible(false)
            .build(&event_loop)?;
        // The environment options are the same as a window's whatever
        // is passed here (`create_environment`), so the keeper loads no
        // extensions of its own: a window attaching while a browser
        // process was still registering them took seconds, and the
        // window's first view registers them anyway.
        let engine: Rc<dyn Engine> = Rc::new(WryEngine::new(
            window.window_handle()?.as_raw(),
            shell::pages::internal_page,
            false,
            None,
            webview_folder(),
        ));
        let _held = engine.spawn(engine::ViewSpec {
            access: engine::ViewAccess::Web,
            visible: false,
            bounds: engine::Rect {
                x: 0.0,
                y: 0.0,
                w: 1.0,
                h: 1.0,
            },
            ..engine::ViewSpec::url("about:blank")
        })?;
        // A window that arrived during the boot and ran out of patience
        // has dismissed this keeper already; otherwise the flag goes up
        // and the keeper waits to be told a window has attached.
        let dismissed = keeper.launch_signalled();
        if !dismissed {
            keeper.announce();
            let waiting = std::sync::Arc::new(keeper);
            std::thread::spawn(move || {
                waiting.wait_for_launch(keep);
                // A failed send means the loop is already gone.
                let _ = proxy.send_event(());
            });
            event_loop.run_return(|event, _target, control_flow| {
                *control_flow = match event {
                    tao::event::Event::UserEvent(()) => ControlFlow::Exit,
                    _ => ControlFlow::Wait,
                };
            });
        }
        // Dismissed: leave the user data folder free before the ready
        // flag goes with this process, since the dismissing window boots
        // the moment the flag is gone and must not meet a browser process
        // still ending. Attached to instead, the window owns that process
        // now — waiting for it to end would be waiting for the window to
        // close, with the stale signal held open the whole time.
        if dismissed {
            drop(_held);
            if let Some(pid) = engine.browser_process() {
                instance::warm::wait_for_process_end(pid);
            }
        }
        drop(engine);
        drop(window);
        drop(event_loop);
    }
    // Without WebView2 there is no browser process to keep, so there is
    // nothing to wait for either.
    #[cfg(not(all(windows, not(feature = "servo-engine"))))]
    let _ = old_browser;
    Ok(())
}

/// The vault's protector, chosen here at the composition root (AGENTS
/// §6): DPAPI ties the key to the Windows account; off Windows a random
/// key lives in the OS keychain (`vault::Keyring`).
#[cfg(windows)]
fn vault_protector() -> impl vault::Protector {
    vault::Dpapi
}

#[cfg(not(windows))]
fn vault_protector() -> impl vault::Protector {
    vault::Keyring
}

/// The two icon handles Windows reads, in the theme's colours: the one
/// the title bar draws and the one the taskbar does. Compiled into the
/// executable, one resource per theme (`assets/icon.rc`), so a theme
/// change is a reload of an embedded icon and not a file read.
///
/// Lives at the crate root because both the launch path below and
/// `app::window`'s theme change need it, and the rule for loading an
/// icon exists once (AGENTS §2).
#[cfg(windows)]
pub(crate) fn window_icons(
    theme: shell::theme::Theme,
) -> Result<(tao::window::Icon, tao::window::Icon), tao::window::BadIcon> {
    use tao::dpi::PhysicalSize;
    use tao::platform::windows::IconExtWindows;
    use tao::window::Icon;

    let id = theme.icon_resource();
    Ok((
        Icon::from_resource(id, Some(PhysicalSize::new(16, 16)))?,
        Icon::from_resource(id, Some(PhysicalSize::new(32, 32)))?,
    ))
}

/// Attach the embedded icon to both slots Windows reads.
///
/// `with_window_icon` only fills `ICON_SMALL`, which the title bar uses. The
/// taskbar button reads `ICON_BIG` and needs a handle of its own, otherwise it
/// falls back to the generic application icon.
#[cfg(windows)]
fn with_icons(builder: WindowBuilder, theme: shell::theme::Theme) -> anyhow::Result<WindowBuilder> {
    use tao::platform::windows::WindowBuilderExtWindows;

    let (title_bar, taskbar) = window_icons(theme)?;
    Ok(builder
        .with_window_icon(Some(title_bar))
        .with_taskbar_icon(Some(taskbar)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64_pads_to_quads() {
        // Vectors from RFC 4648.
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"foob"), "Zm9vYg==");
        assert_eq!(super::base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
    }
}
