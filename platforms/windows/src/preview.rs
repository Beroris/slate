//! The reading view: a Markdown or HTML file as it looks rendered, in a WebView2 that sits where
//! the text does. One view is shared by every tab, made the first time it's wanted and closed
//! when no tab shows one.
//!
//! Nothing here calls into the app. What the page asks for (a link, one of Slate's shortcuts) is
//! queued and posted to the main window, so the app never runs inside a WebView2 callback.

use crate::gfx::{self, Rgb};
use crate::util::{self, key_held, wide};
use slate_core::preview::{self as page, Look};
use slate_core::syntax::Language;
use std::cell::RefCell;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::path::{Component, Path, PathBuf};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler, ContextMenuRequestedEventHandler, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    DownloadStartingEventHandler, PermissionRequestedEventHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    WebMessageReceivedEventHandler, WebResourceRequestedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{BOOL, HRESULT, Interface, PCWSTR, PWSTR, w};

/// Posted to the main window when [`events`] has something to hand over.
pub const WM_PREVIEW: u32 = WM_APP + 90;

/// The made-up site the page is served from. Nothing is listening there: every request for it is
/// answered here, from the text in the editor and the files beside it.
const SITE: &str = "https://slate.preview/";

/// Added for web pages that aren't allowed the internet: no address leads anywhere. A policy on
/// the page alone would still let it say hello to a server with a `preconnect`.
const NOWHERE: &str = "--host-resolver-rules=\"MAP * ~NOTFOUND\"";

/// Goes with the files beside a web page that's allowed scripts. In a frame they show, but the
/// page can't read them.
const BESIDE_POLICY: &str = "sandbox allow-scripts allow-forms allow-modals allow-popups";

/// What the page may do. Each has a browser of its own, so nothing one page keeps or starts is
/// there for the next.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ground {
    /// Pictures from the internet, and nothing that runs.
    Markdown,
    /// A web page with no scripts and no internet.
    Closed,
    /// A web page the user allowed both.
    Open { tab: isize, path: PathBuf },
}
const FONT: &str = "__slate/Geist.ttf";

/// How the browser behind the page is told to run. It's there to show a page of text, which
/// needs no graphics card, and its graphics and network parts can live in its main process
/// rather than in two more of their own. Measured, that's about half the memory.
const BROWSER_ARGUMENTS: &str = "--in-process-gpu --disable-gpu --enable-features=NetworkServiceInProcess2";

/// The page's side of scrolling together, run in every page before anything of its own.
///
/// It tells Slate where the reader has scrolled to, and scrolls where Slate says. A Markdown
/// page is measured in lines of its text, from the marks its blocks carry (`data-l`); any
/// other page as a fraction of its height. Only scrolling the reader did is reported: a page
/// that moves because its text changed, or because Slate moved it, says nothing.
const PAGE_SCRIPT: &str = r#"(function () {
  if (window.top !== window) return;
  var port = window.chrome && window.chrome.webview;
  if (!port) return;
  var PAD = 36, FOOT = 96;
  var input = 0, held = false, expect = -1, sent = -1, queued = false, lines = 0, cache = null, key = '';
  function scroller() { return document.scrollingElement || document.documentElement; }
  function range() { var s = scroller(); return s ? Math.max(0, s.scrollHeight - window.innerHeight) : 0; }
  function points() {
    var s = scroller();
    if (!s) return [];
    var now = s.scrollHeight + '|' + window.innerWidth + '|' + lines;
    if (cache && key === now) return cache;
    var out = [], marks = document.querySelectorAll('[data-l]'), lastLine = -1, lastY = -1;
    for (var i = 0; i < marks.length; i++) {
      var line = parseInt(marks[i].getAttribute('data-l'), 10);
      var box = marks[i].closest('pre') || marks[i].parentElement || marks[i];
      var y = Math.max(0, box.getBoundingClientRect().top + window.scrollY - PAD);
      if (!(line > lastLine) || !(y > lastY)) continue;
      out.push([line, y]);
      lastLine = line;
      lastY = y;
    }
    if (out.length) {
      if (out[0][0] > 0 && out[0][1] > 0) out.unshift([0, 0]);
      var end = s.scrollHeight - FOOT - PAD;
      if (lines > lastLine && end > lastY) out.push([lines, end]);
    }
    cache = out;
    key = now;
    return out;
  }
  function at(p, from, value) {
    var to = 1 - from;
    if (value <= p[0][from]) return p[0][to];
    for (var i = 1; i < p.length; i++) {
      if (value <= p[i][from]) {
        var a = p[i - 1], b = p[i];
        return a[to] + (b[to] - a[to]) * (value - a[from]) / (b[from] - a[from]);
      }
    }
    return p[p.length - 1][to];
  }
  function report() {
    queued = false;
    if (!held && Date.now() - input > 1200) return;
    var y = window.scrollY;
    if (y === sent || (expect >= 0 && Math.abs(y - expect) < 2)) return;
    expect = -1;
    sent = y;
    var p = points();
    if (p.length) {
      port.postMessage('L|' + at(p, 1, y).toFixed(3));
    } else {
      var r = range();
      port.postMessage('F|' + (r > 0 ? Math.min(1, y / r) : 0).toFixed(5));
    }
  }
  function touch() { input = Date.now(); }
  function let_go() { held = false; touch(); }
  var quiet = { passive: true, capture: true };
  window.addEventListener('scroll', function () {
    if (!queued) { queued = true; requestAnimationFrame(report); }
  }, { passive: true });
  window.addEventListener('wheel', touch, quiet);
  window.addEventListener('touchstart', touch, quiet);
  window.addEventListener('touchmove', touch, quiet);
  window.addEventListener('keydown', touch, true);
  window.addEventListener('pointerdown', function () { held = true; touch(); }, quiet);
  window.addEventListener('pointerup', let_go, quiet);
  window.addEventListener('pointercancel', let_go, quiet);
  window.addEventListener('pointermove', function (e) { if (e.buttons) touch(); else held = false; }, quiet);
  window.addEventListener('blur', function () { held = false; input = 0; });
  document.addEventListener('slate-changed', function () { cache = null; });
  port.addEventListener('message', function (e) {
    if (typeof e.data !== 'string') return;
    var part = e.data.split('|');
    if (part[0] !== 'S') return;
    lines = parseInt(part[3], 10) || 0;
    var p = points(), r = range();
    var y = p.length ? at(p, 0, parseFloat(part[1]) || 0) : (parseFloat(part[2]) || 0) * r;
    y = Math.round(Math.max(0, Math.min(r, y)));
    input = 0;
    held = false;
    expect = y;
    sent = y;
    window.scrollTo({ left: window.scrollX, top: y, behavior: 'instant' });
  });
})();"#;

// The loader is built into the exe, so there's no WebView2Loader.dll to ship beside it.
#[link(name = "WebView2LoaderStatic", kind = "static")]
unsafe extern "system" {
    fn CreateCoreWebView2EnvironmentWithOptions(browser_folder: PCWSTR, data_folder: PCWSTR, options: *mut c_void, handler: *mut c_void) -> HRESULT;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Markdown,
    /// HTML and SVG: shown as they are, with their scripts and the internet only if allowed.
    Html,
}

/// The kind of preview a file gets, going by its name.
pub fn kind_of(path: &str) -> Option<Kind> {
    if Language::for_name(path) == Language::Markdown {
        return Some(Kind::Markdown);
    }
    let extension = Path::new(path).extension()?.to_string_lossy().to_ascii_lowercase();
    matches!(extension.as_str(), "html" | "htm" | "xhtml" | "svg").then_some(Kind::Html)
}

/// What to show.
pub struct Source {
    /// The tab it belongs to, to tell a new version of the same document from another one.
    pub tab: isize,
    pub path: String,
    pub kind: Kind,
    pub text: String,
    /// The user lets this web page run its scripts and use the internet.
    pub allowed: bool,
    pub look: Look,
    pub background: Rgb,
}

/// Something the page asked for, for the app to do.
pub enum Event {
    /// A link to another file: open it in Slate.
    Open(String),
    /// A link to the web: open it in the browser.
    Browse(String),
    /// One of Slate's shortcuts, pressed while the page had the keyboard.
    Key { vk: u16, ctrl: bool, shift: bool, system: bool },
    /// The reader scrolled the page: to a line of the text, counted from 0, or when the page
    /// has no lines to go by, to a fraction of the way through it.
    Scrolled { line: Option<f64>, through: f64 },
    /// A right click, at a place in the main window: what's selected, and the link under it.
    Menu { x: i32, y: i32, selection: String, link: String },
    /// The view couldn't be made: WebView2 isn't on this PC, or wouldn't start.
    Failed,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Idle,
    Starting,
    Ready,
    Failed,
}

struct Page {
    tab: isize,
    kind: Kind,
    look: Look,
    background: Rgb,
    /// The document's file, and the folder it's in.
    path: PathBuf,
    folder: PathBuf,
    /// What's served as the document.
    document: Vec<u8>,
    /// A Markdown document's rendered body, to swap in without loading the page again.
    body: Option<String>,
    /// Counts versions of the document, to notice one the page missed.
    version: u64,
}

struct Host {
    main: HWND,
    stage: Stage,
    ground: Ground,
    /// Where the page is served from: [`SITE`], or for a page with scripts an address never used
    /// before, so it finds nothing another page left.
    site: String,
    /// Counts starts, so a start that was given up on is recognised when it finishes.
    start: u32,
    environment: Option<ICoreWebView2Environment>,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    rect: RECT,
    shown: bool,
    wants_focus: bool,
    page: Option<Page>,
    /// The version of the document the page last asked for.
    served: u64,
    /// The page has finished loading, and hears what it's told.
    loaded: bool,
    /// Where the page should be scrolled to once it has loaded.
    wanted: Option<String>,
    events: Vec<Event>,
}

thread_local! {
    static HOST: RefCell<Host> = const {
        RefCell::new(Host {
            main: HWND(std::ptr::null_mut()),
            stage: Stage::Idle,
            ground: Ground::Markdown,
            site: String::new(),
            start: 0,
            environment: None,
            controller: None,
            webview: None,
            rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            shown: false,
            wants_focus: false,
            page: None,
            served: 0,
            loaded: false,
            wanted: None,
            events: Vec::new(),
        })
    };
}

fn host<T>(act: impl FnOnce(&mut Host) -> T) -> T {
    HOST.with(|host| act(&mut host.borrow_mut()))
}

fn send(event: Event) {
    let main = host(|host| {
        // Only the latest place the page was scrolled to matters.
        if matches!(event, Event::Scrolled { .. }) && matches!(host.events.last(), Some(Event::Scrolled { .. })) {
            host.events.pop();
        }
        host.events.push(event);
        host.main
    });
    unsafe {
        let _ = PostMessageW(Some(main), WM_PREVIEW, WPARAM(0), LPARAM(0));
    }
}

/// What the page has asked for since this was last called.
pub fn events() -> Vec<Event> {
    host(|host| std::mem::take(&mut host.events))
}

/// Shows `source` in `rect` of the main window. A newer version of the document already showing
/// is swapped in where it is; anything else loads afresh, from the top, which is what a return
/// of true says.
pub fn show(main: HWND, rect: RECT, source: Source) -> bool {
    let path = PathBuf::from(&source.path);
    let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let (document, body) = match source.kind {
        Kind::Markdown => {
            let body = page::markdown_body(&source.text);
            (page::markdown_page(&body, &source.look, &format!("/{FONT}")).into_bytes(), Some(body))
        }
        Kind::Html => (source.text.into_bytes(), None),
    };
    let ground = match source.kind {
        Kind::Markdown => Ground::Markdown,
        Kind::Html if source.allowed => Ground::Open { tab: source.tab, path: path.clone() },
        Kind::Html => Ground::Closed,
    };
    if host(|host| host.stage != Stage::Idle && host.ground != ground) {
        close();
    }
    let (stage, same) = host(|host| {
        if host.stage == Stage::Idle {
            host.site = match ground {
                Ground::Open { .. } => format!("https://{:016x}.slate.preview/", RandomState::new().build_hasher().finish()),
                _ => SITE.to_string(),
            };
            host.ground = ground;
        }
        let same = host.page.as_ref().is_some_and(|old| old.tab == source.tab && old.kind == source.kind && old.path == path && old.look == source.look);
        let version = host.page.as_ref().map_or(1, |old| old.version + 1);
        host.page = Some(Page { tab: source.tab, kind: source.kind, look: source.look, background: source.background, path, folder, document, body, version });
        host.main = main;
        host.rect = rect;
        host.shown = true;
        if !same {
            host.wanted = None;
        }
        (host.stage, same)
    });
    match stage {
        Stage::Idle => start(main),
        Stage::Starting => {}
        Stage::Failed => send(Event::Failed),
        Stage::Ready => {
            arrange();
            if same { refresh() } else { load() }
        }
    }
    !(same && stage == Stage::Ready)
}

/// Scrolls the page to where the text is: to a line, counted from 0, of the `lines` it has, or
/// for a page with no lines to go by, to a fraction of the way through. A page still loading is
/// scrolled when it's ready.
pub fn scroll_to(line: f64, through: f64, lines: usize) {
    let message = format!("S|{line:.3}|{through:.5}|{lines}");
    let webview = host(|host| {
        host.wanted = Some(message.clone());
        host.webview.clone().filter(|_| host.loaded)
    });
    if let Some(webview) = webview {
        tell(&webview, &message);
    }
}

fn tell(webview: &ICoreWebView2, message: &str) {
    unsafe {
        let _ = webview.PostWebMessageAsString(PCWSTR(wide(message).as_ptr()));
    }
}

/// Selects everything on the page.
pub fn select_all() {
    run("(function(){var s=window.getSelection();if(s)s.selectAllChildren(document.body||document.documentElement);})()");
}

/// Opens the browser's tools for looking into a web page.
pub fn inspect() {
    if let Some(webview) = host(|host| host.webview.clone()) {
        unsafe {
            let _ = webview.OpenDevToolsWindow();
        }
    }
}

fn run(script: &str) -> bool {
    let Some(webview) = host(|host| host.webview.clone()) else { return false };
    let done = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
    unsafe { webview.ExecuteScript(PCWSTR(wide(script).as_ptr()), &done).is_ok() }
}

/// Moves the view, when the window changes size.
pub fn place(rect: RECT) {
    host(|host| host.rect = rect);
    arrange();
}

/// Takes the view off the screen, keeping it ready. A page allowed its scripts stops instead: they
/// don't run where nobody sees them.
pub fn hide() {
    if host(|host| matches!(host.ground, Ground::Open { .. })) {
        close();
        return;
    }
    host(|host| {
        host.shown = false;
        host.wants_focus = false;
    });
    arrange();
}

/// Whether the view is on the screen, or will be once it has started.
pub fn showing() -> bool {
    host(|host| host.shown)
}

/// Gives the page the keyboard.
pub fn focus() {
    let controller = host(|host| {
        host.wants_focus = host.stage != Stage::Ready;
        host.controller.clone().filter(|_| host.stage == Stage::Ready)
    });
    if let Some(controller) = controller {
        unsafe {
            let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    }
}

/// Closes the view and its browser processes. The next [`show`] starts them again.
pub fn close() {
    let controller = host(|host| {
        host.stage = Stage::Idle;
        host.start += 1;
        host.shown = false;
        host.wants_focus = false;
        host.page = None;
        host.loaded = false;
        host.wanted = None;
        host.webview = None;
        host.environment = None;
        host.controller.take()
    });
    if let Some(controller) = controller {
        unsafe {
            let _ = controller.Close();
        }
    }
}

/// Tells the view the main window moved, so its pop-ups (a list, a tooltip) follow.
pub fn window_moved() {
    if let Some(controller) = host(|host| host.controller.clone()) {
        unsafe {
            let _ = controller.NotifyParentWindowPositionChanged();
        }
    }
}

fn arrange() {
    let (controller, rect, shown) = host(|host| (host.controller.clone().filter(|_| host.stage == Stage::Ready), host.rect, host.shown));
    let Some(controller) = controller else { return };
    unsafe {
        if shown {
            let _ = controller.SetBounds(rect);
        }
        let _ = controller.SetIsVisible(shown);
    }
}

/// Where the browser keeps its cache and settings: out of the roaming profile, and beside a
/// portable copy's own settings. Browsers told to run differently can't share one.
fn data_folder(ground: &Ground) -> PathBuf {
    let name = if *ground == Ground::Closed { "preview-offline" } else { "preview" };
    if std::env::var_os("SLATE_DATA_DIR").is_some() || util::is_portable() {
        return util::data_dir().join(name);
    }
    match std::env::var_os("LOCALAPPDATA") {
        Some(local) => PathBuf::from(local).join("Slate").join(name),
        None => util::data_dir().join(name),
    }
}

fn start(main: HWND) {
    let (start, ground) = host(|host| {
        host.stage = Stage::Starting;
        host.start += 1;
        (host.start, host.ground.clone())
    });
    let folder = data_folder(&ground);
    let arguments = if ground == Ground::Closed { format!("{BROWSER_ARGUMENTS} {NOWHERE}") } else { BROWSER_ARGUMENTS.to_string() };
    let _ = std::fs::create_dir_all(&folder);
    let folder = wide(&folder.to_string_lossy());
    let main_handle = main.0 as isize;
    let made = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, environment| {
        let current = host(|host| host.stage == Stage::Starting && host.start == start);
        if !current {
            return Ok(());
        }
        let Some(environment) = environment.filter(|_| result.is_ok()) else {
            failed();
            return Ok(());
        };
        host(|host| host.environment = Some(environment.clone()));
        let made = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
            let current = host(|host| host.stage == Stage::Starting && host.start == start);
            match controller.filter(|_| result.is_ok()) {
                Some(controller) if current => {
                    if ready(&controller, start).is_err() {
                        unsafe {
                            let _ = controller.Close();
                        }
                        failed();
                    }
                }
                // Closed while it was starting.
                Some(controller) => unsafe {
                    let _ = controller.Close();
                },
                None if current => failed(),
                None => {}
            }
            Ok(())
        }));
        let main = HWND(main_handle as *mut _);
        // A web page leaves nothing behind: no cookies, no storage, no history. Without that, there's
        // no preview.
        let private = || unsafe {
            let environment = environment.cast::<ICoreWebView2Environment10>()?;
            let options = environment.CreateCoreWebView2ControllerOptions()?;
            options.SetIsInPrivateModeEnabled(true)?;
            environment.CreateCoreWebView2ControllerWithOptions(main, &options, &made)
        };
        let asked = if ground == Ground::Markdown { unsafe { environment.CreateCoreWebView2Controller(main, &made) } } else { private() };
        if asked.is_err() {
            failed();
        }
        Ok(())
    }));
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_additional_browser_arguments(arguments);
    }
    let options: ICoreWebView2EnvironmentOptions = options.into();
    let result = unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), PCWSTR(folder.as_ptr()), options.as_raw(), made.as_raw()) };
    if result.is_err() {
        failed();
    }
}

fn failed() {
    host(|host| {
        host.stage = Stage::Failed;
        host.environment = None;
        host.controller = None;
        host.webview = None;
    });
    send(Event::Failed);
}

/// The view exists: listen to it, then put it in place and load the page that's waiting.
fn ready(controller: &ICoreWebView2Controller, start: u32) -> windows::core::Result<()> {
    unsafe {
        let webview = controller.CoreWebView2()?;
        let settings = webview.Settings()?;
        let _ = settings.SetIsStatusBarEnabled(false);
        let mut token = 0i64;
        webview.AddWebResourceRequestedFilter(PCWSTR(wide(&format!("{}*", host(|host| host.site.clone()))).as_ptr()), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(|_, arguments| {
                let Some(arguments) = arguments else { return Ok(()) };
                let mut address = PWSTR::null();
                arguments.Request()?.Uri(&mut address)?;
                let address = take_pwstr(address);
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
                arguments.ResourceContext(&mut context)?;
                let (environment, answer) = host(|host| (host.environment.clone(), host.answer(&address, context)));
                let Some(environment) = environment else { return Ok(()) };
                let response = match answer {
                    Some(Answer { kind, content, keep, policy }) => {
                        let mut headers = format!("Content-Type: {kind}\r\nCache-Control: {}\r\nX-Content-Type-Options: nosniff", if keep { "max-age=31536000, immutable" } else { "no-store" });
                        if let Some(policy) = policy {
                            headers.push_str("\r\nContent-Security-Policy: ");
                            headers.push_str(policy);
                        }
                        environment.CreateWebResourceResponse(SHCreateMemStream(Some(&content)).as_ref(), 200, w!("OK"), PCWSTR(wide(&headers).as_ptr()))?
                    }
                    None => environment.CreateWebResourceResponse(None, 404, w!("Not Found"), w!("Content-Type: text/plain"))?,
                };
                arguments.SetResponse(&response)
            })),
            &mut token,
        )?;
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, arguments| {
                let Some(arguments) = arguments else { return Ok(()) };
                let mut address = PWSTR::null();
                arguments.Uri(&mut address)?;
                let address = take_pwstr(address);
                let mut by_user = BOOL::default();
                arguments.IsUserInitiated(&mut by_user)?;
                match host(|host| host.route(&address)) {
                    Route::Allow => {}
                    route => {
                        arguments.SetCancel(true)?;
                        follow(route, by_user.as_bool());
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|webview, arguments| {
                let Some(arguments) = arguments else { return Ok(()) };
                let mut address = PWSTR::null();
                arguments.Uri(&mut address)?;
                let address = take_pwstr(address);
                let mut by_user = BOOL::default();
                arguments.IsUserInitiated(&mut by_user)?;
                // Never a second window: a link that wants one goes where a plain link would.
                arguments.SetHandled(true)?;
                match host(|host| host.route(&address)) {
                    // Another page of the same site: it loads here.
                    Route::Allow => {
                        if let Some(webview) = webview {
                            let _ = webview.Navigate(PCWSTR(wide(&address).as_ptr()));
                        }
                    }
                    route => follow(route, by_user.as_bool()),
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(|webview, _| {
                // The text changed while the page was loading: bring it up to date.
                let behind = host(|host| host.page.as_ref().is_some_and(|page| page.version != host.served));
                if behind && webview.as_ref().is_some_and(shows_document) {
                    refresh();
                }
                // A page that has just loaded goes to where the text is. A jump within the page
                // also ends up here, and stays where it jumped to.
                let wanted = host(|host| if std::mem::replace(&mut host.loaded, true) { None } else { host.wanted.clone() });
                if let (Some(webview), Some(wanted)) = (webview, wanted) {
                    tell(&webview, &wanted);
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, arguments| {
                let Some(arguments) = arguments else { return Ok(()) };
                let mut message = PWSTR::null();
                if arguments.TryGetWebMessageAsString(&mut message).is_err() {
                    return Ok(());
                }
                if let Some(event) = scrolled(&take_pwstr(message)) {
                    // The reader has moved the page: it's no longer waiting to be put anywhere.
                    host(|host| host.wanted = None);
                    send(event);
                }
                Ok(())
            })),
            &mut token,
        )?;
        if let Ok(newer) = webview.cast::<ICoreWebView2_11>() {
            let _ = newer.add_ContextMenuRequested(
                &ContextMenuRequestedEventHandler::create(Box::new(|_, arguments| {
                    let Some(arguments) = arguments else { return Ok(()) };
                    // Slate's own menu, in place of the browser's.
                    arguments.SetHandled(true)?;
                    let mut at = POINT::default();
                    arguments.Location(&mut at)?;
                    let target = arguments.ContextMenuTarget()?;
                    let mut has = BOOL::default();
                    let mut selection = String::new();
                    if target.HasSelection(&mut has).is_ok() && has.as_bool() {
                        let mut text = PWSTR::null();
                        if target.SelectionText(&mut text).is_ok() {
                            selection = take_pwstr(text);
                        }
                    }
                    let mut link = String::new();
                    if target.HasLinkUri(&mut has).is_ok() && has.as_bool() {
                        let mut text = PWSTR::null();
                        if target.LinkUri(&mut text).is_ok() {
                            link = take_pwstr(text);
                        }
                    }
                    // A link to a file beside the document has no address worth copying.
                    if host(|host| link.starts_with(&host.site)) {
                        link.clear();
                    }
                    let rect = host(|host| host.rect);
                    send(Event::Menu { x: rect.left + at.x, y: rect.top + at.y, selection, link });
                    Ok(())
                })),
                &mut token,
            );
        }
        // A page to look at has no business saving files, or asking for the camera or the clipboard.
        if let Ok(newer) = webview.cast::<ICoreWebView2_4>() {
            let _ = newer.add_DownloadStarting(
                &DownloadStartingEventHandler::create(Box::new(|_, arguments| {
                    let Some(arguments) = arguments else { return Ok(()) };
                    arguments.SetHandled(true)?;
                    arguments.SetCancel(true)
                })),
                &mut token,
            );
        }
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, arguments| {
                let Some(arguments) = arguments else { return Ok(()) };
                arguments.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            })),
            &mut token,
        )?;
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(|_, arguments| {
                let Some(arguments) = arguments else { return Ok(()) };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                arguments.KeyEventKind(&mut kind)?;
                let system = kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && !system {
                    return Ok(());
                }
                let mut vk = 0u32;
                arguments.VirtualKey(&mut vk)?;
                let vk = vk as u16;
                let alt = key_held(VK_MENU);
                let ctrl = key_held(VK_CONTROL) && !alt;
                let shift = key_held(VK_SHIFT);
                if is_slates(vk, ctrl, shift, alt, system) {
                    arguments.SetHandled(true)?;
                    send(Event::Key { vk, ctrl, shift, system });
                }
                Ok(())
            })),
            &mut token,
        )?;
        host(|host| {
            host.controller = Some(controller.clone());
            host.webview = Some(webview.clone());
        });
        // The page's side of scrolling together has to be in place before the first page loads.
        let added = AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(move |_, _| {
            begin(start);
            Ok(())
        }));
        if webview.AddScriptToExecuteOnDocumentCreated(PCWSTR(wide(PAGE_SCRIPT).as_ptr()), &added).is_err() {
            begin(start);
        }
    }
    Ok(())
}

/// Everything is in place: show the view and load the page that's waiting.
fn begin(start: u32) {
    let current = host(|host| {
        let current = host.stage == Stage::Starting && host.start == start && host.controller.is_some();
        if current {
            host.stage = Stage::Ready;
        }
        current
    });
    if !current {
        return;
    }
    arrange();
    load();
    if host(|host| std::mem::take(&mut host.wants_focus)) {
        focus();
    }
}

/// What the page says about where it has been scrolled to. Any page with scripts can send a
/// message, so it's taken as nothing more than a number.
fn scrolled(message: &str) -> Option<Event> {
    let (kind, number) = message.split_once('|')?;
    let number: f64 = number.parse().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    match kind {
        "L" => Some(Event::Scrolled { line: Some(number.min(10_000_000.0)), through: 0.0 }),
        "F" => Some(Event::Scrolled { line: None, through: number.min(1.0) }),
        _ => None,
    }
}

/// Whether a key pressed in the page is one of Slate's own shortcuts, which the page mustn't
/// keep. Find, copy, select all and zoom stay the page's.
fn is_slates(vk: u16, ctrl: bool, shift: bool, alt: bool, system: bool) -> bool {
    let key = VIRTUAL_KEY(vk);
    if system {
        // Alt+Z: wrap lines.
        return alt && vk == 0x5A;
    }
    if ctrl {
        // N, O, S, W, T, H, P, Q; Ctrl+Shift+V turns the preview off again.
        return matches!(vk, 0x4E | 0x4F | 0x53 | 0x57 | 0x54 | 0x48 | 0x50 | 0x51) || (shift && vk == 0x56) || matches!(key, VK_F4 | VK_TAB | VK_PRIOR | VK_NEXT | VK_OEM_5);
    }
    !shift && !alt && key == VK_F11
}

/// Loads the waiting page from the start.
fn load() {
    let (controller, webview, page) = host(|host| {
        let page = host.page.as_ref().map(|page| (page.kind, page.look.dark, page.background, address_of(&host.site, &page.path)));
        host.loaded = false;
        (host.controller.clone(), host.webview.clone(), page)
    });
    let (Some(controller), Some(webview), Some((kind, dark, background, address))) = (controller, webview, page) else { return };
    unsafe {
        if let Ok(settings) = webview.Settings() {
            // Scripts are on for Slate's own, which scrolls the page with the text. A page that
            // may run none of its own is held to that by its content security policy.
            let _ = settings.SetIsScriptEnabled(true);
            let _ = settings.SetAreDevToolsEnabled(kind == Kind::Html);
        }
        if let Ok(controller) = controller.cast::<ICoreWebView2Controller2>() {
            // Behind the page until it draws. A web page expects white unless it says otherwise.
            let Rgb(r, g, b) = if kind == Kind::Markdown { background } else { Rgb(255, 255, 255) };
            let _ = controller.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: r, G: g, B: b });
        }
        if let Ok(profile) = webview.cast::<ICoreWebView2_13>().and_then(|webview| webview.Profile()) {
            let _ = profile.SetPreferredColorScheme(if dark { COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK } else { COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT });
        }
        let _ = webview.Navigate(PCWSTR(wide(&address).as_ptr()));
    }
}

/// Brings the page that's showing up to date with the text, keeping its place.
fn refresh() {
    let (webview, page) = host(|host| {
        let page = host.page.as_ref().map(|page| (page.body.clone(), page.version));
        (host.webview.clone(), page)
    });
    let (Some(webview), Some((body, version))) = (webview, page) else { return };
    unsafe {
        match body {
            Some(body) => {
                let script = format!("(function(){{var e=document.getElementById('content');if(e){{e.innerHTML={};document.dispatchEvent(new Event('slate-changed'));}}}})()", page::js_string(&body));
                let done = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
                if webview.ExecuteScript(PCWSTR(wide(&script).as_ptr()), &done).is_ok() {
                    host(|host| host.served = version);
                }
            }
            None if shows_document(&webview) => {
                host(|host| host.loaded = false);
                let _ = webview.Reload();
            }
            // A link led to another page. The text that changed is this one's.
            None => load(),
        }
    }
}

/// Whether the page is the document itself, rather than one it led to.
fn shows_document(webview: &ICoreWebView2) -> bool {
    let mut address = PWSTR::null();
    if unsafe { webview.Source(&mut address) }.is_err() {
        return true;
    }
    let address = take_pwstr(address);
    host(|host| host.page.as_ref().is_none_or(|page| address.split('#').next() == Some(address_of(&host.site, &page.path).as_str())))
}

enum Route {
    Allow,
    Open(String),
    Browse(String),
    Block,
}

fn follow(route: Route, by_user: bool) {
    match route {
        // Only a click opens something: a page can't send the browser somewhere by itself.
        Route::Open(path) if by_user => send(Event::Open(path)),
        Route::Browse(address) if by_user && !address.is_empty() => send(Event::Browse(address)),
        _ => {}
    }
}

impl Host {
    /// Where a link may go.
    fn route(&self, address: &str) -> Route {
        let Some(page) = self.page.as_ref() else { return Route::Block };
        if let Some(rest) = address.strip_prefix(self.site.as_str()) {
            let Some(path) = path_of(rest) else { return Route::Block };
            if same_file(&path, &page.path) {
                return Route::Allow;
            }
            if !stays_near(&path, &page.path) {
                return Route::Block;
            }
            return match page.kind {
                // A site's other pages, as long as they're in its folder. What the user allowed was
                // this file, so from one that's allowed they open on their own.
                Kind::Html if !within(&path, &page.folder) => Route::Block,
                Kind::Html if self.ground == Ground::Closed => Route::Allow,
                Kind::Html if path.is_file() && is_text(&path) => Route::Open(path.to_string_lossy().into_owned()),
                // A Markdown link to another document opens it in Slate.
                Kind::Markdown if path.is_file() && is_text(&path) => Route::Open(path.to_string_lossy().into_owned()),
                _ => Route::Block,
            };
        }
        let lower = address.to_ascii_lowercase();
        if lower == "about:blank" {
            Route::Allow
        } else if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:") {
            Route::Browse(address.to_string())
        } else {
            Route::Block
        }
    }

    /// What a request for something on the page's site gets.
    fn answer(&mut self, address: &str, context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> Option<Answer> {
        let rest = address.strip_prefix(self.site.as_str())?;
        if rest.split(['?', '#']).next() == Some(FONT) {
            return Some(Answer { kind: "font/ttf", content: gfx::GEIST.to_vec(), keep: true, policy: None });
        }
        let path = path_of(rest)?;
        let page = self.page.as_ref()?;
        if same_file(&path, &page.path) {
            self.served = page.version;
            let kind = if page.kind == Kind::Markdown { "text/html; charset=utf-8" } else { type_of(&path).unwrap_or("text/html; charset=utf-8") };
            let policy = match self.ground {
                // A Markdown page is only ever something to read: nothing in it gets to run.
                Ground::Markdown => Some(page::MARKDOWN_POLICY),
                Ground::Closed => Some(page::PAGE_POLICY),
                Ground::Open { .. } => None,
            };
            return Some(Answer { kind, content: page.document.clone(), keep: false, policy });
        }
        if !stays_near(&path, &page.path) {
            return None;
        }
        let kind = type_of(&path)?;
        let allowed = match page.kind {
            // A web page sees its own folder and nothing else on the disk. Its scripts can't ask
            // for a file to read, the same as in a browser that opened it from the disk.
            Kind::Html => within(&path, &page.folder) && (self.ground == Ground::Closed || is_part(context, kind)),
            // Markdown reaches for pictures wherever they are, and can do nothing with them
            // but show them.
            Kind::Markdown => kind.starts_with("image/") || kind.starts_with("video/") || kind.starts_with("audio/"),
        };
        if !allowed {
            return None;
        }
        let policy = match self.ground {
            Ground::Markdown => None,
            Ground::Closed => Some(page::PAGE_POLICY),
            Ground::Open { .. } if kind == "application/pdf" => None,
            Ground::Open { .. } => Some(BESIDE_POLICY),
        };
        Some(Answer { kind, content: std::fs::read(&path).ok()?, keep: false, policy })
    }
}

struct Answer {
    /// Its type, as the web names them.
    kind: &'static str,
    content: Vec<u8>,
    /// The browser may keep it.
    keep: bool,
    /// The content security policy to send with it.
    policy: Option<&'static str>,
}

/// Whether a request for a file of type `kind` is for part of a page, rather than for a script to
/// read. A script can import JSON as if it were one, which reads it.
fn is_part(context: COREWEBVIEW2_WEB_RESOURCE_CONTEXT, kind: &str) -> bool {
    if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
        return kind.starts_with("text/javascript");
    }
    [
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_TEXT_TRACK,
    ]
    .contains(&context)
}

/// A file's address on the page's site: its whole path, so a link to `../other/thing.png` still
/// names a real file.
fn address_of(site: &str, path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let (prefix, rest) = match text.strip_prefix("//") {
        Some(share) => ("u/", share.to_string()),
        None => ("f/", text),
    };
    let mut address = format!("{site}{prefix}");
    for byte in rest.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            address.push(byte as char);
        } else {
            address.push_str(&format!("%{byte:02X}"));
        }
    }
    address
}

/// The file an address on the page's site names, given what follows the site's name.
fn path_of(rest: &str) -> Option<PathBuf> {
    let rest = rest.split(['?', '#']).next()?;
    let mut bytes = Vec::with_capacity(rest.len());
    let mut input = rest.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = (input.next()? as char).to_digit(16)?;
            let low = (input.next()? as char).to_digit(16)?;
            bytes.push((high * 16 + low) as u8);
        } else {
            bytes.push(byte);
        }
    }
    let text = String::from_utf8(bytes).ok()?;
    let (share, rest) = match text.strip_prefix("f/") {
        Some(rest) => (false, rest),
        None => (true, text.strip_prefix("u/")?),
    };
    if rest.is_empty() || rest.contains('\0') || rest.split(['/', '\\']).any(|part| part == "..") {
        return None;
    }
    let local = rest.replace('/', "\\");
    Some(PathBuf::from(if share { format!(r"\\{local}") } else { local }))
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Whether a file `document` points at may be looked at. Only asking whether a file is there makes
/// Windows sign in to the computer it's on, so a document can't name another one: only this PC's
/// drives, and the shared folder the document itself was opened from.
fn reachable(path: &Path, document: &Path) -> bool {
    let path = path.to_string_lossy();
    if let [drive, b':', b'\\', ..] = path.as_bytes() {
        return drive.is_ascii_alphabetic();
    }
    share_of(&path).is_some_and(|share| share_of(&document.to_string_lossy()).is_some_and(|own| own.eq_ignore_ascii_case(share)))
}

/// The same, following any links on the way there, each looked at before it's gone through.
fn stays_near(path: &Path, document: &Path) -> bool {
    let mut path = path.to_path_buf();
    // Links can go round in circles.
    'links: for _ in 0..16 {
        if !reachable(&path, document) {
            return false;
        }
        let mut so_far = PathBuf::new();
        let mut parts = path.components();
        while let Some(part) = parts.next() {
            let folder = so_far.clone();
            so_far.push(part);
            // To Windows, `C:` with nothing after it is the folder Slate was started in.
            if !matches!(part, Component::Normal(_)) {
                continue;
            }
            if !std::fs::symlink_metadata(&so_far).is_ok_and(|meta| meta.is_symlink()) {
                continue;
            }
            let Ok(target) = std::fs::read_link(&so_far) else { return false };
            let target = target.to_string_lossy();
            // A drive that's been given a folder, rather than a letter.
            if target.starts_with(r"\\?\Volume{") {
                continue;
            }
            let target = util::plain_path(&target);
            path = folder.join(target).join(parts.as_path());
            continue 'links;
        }
        return true;
    }
    false
}

/// Whether `path` really is in `folder`, once links are followed.
fn within(path: &Path, folder: &Path) -> bool {
    inside(path, folder) && std::fs::canonicalize(path).is_ok_and(|path| std::fs::canonicalize(folder).is_ok_and(|folder| inside(&path, &folder)))
}

/// The computer and shared folder a network path starts with, as in `\\computer\folder`.
fn share_of(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(r"\\")?;
    let mut parts = rest.split('\\');
    let (computer, folder) = (parts.next()?, parts.next()?);
    // `\\?\` and `\\.\` name devices, and reach the network by another way.
    let named = !folder.is_empty() && !matches!(computer, "" | "?" | ".");
    named.then(|| &path[..2 + computer.len() + 1 + folder.len()])
}

/// Whether `path` is in `folder` or a folder under it.
fn inside(path: &Path, folder: &Path) -> bool {
    let path = path.to_string_lossy().to_ascii_lowercase();
    let mut folder = folder.to_string_lossy().to_ascii_lowercase();
    if folder.is_empty() {
        return false;
    }
    if !folder.ends_with('\\') {
        folder.push('\\');
    }
    path.starts_with(&folder)
}

/// Whether a linked file is one Slate opens as text.
fn is_text(path: &Path) -> bool {
    let name = path.to_string_lossy();
    Language::for_name(&name) != Language::Plain || Path::new(&*name).extension().is_some_and(|e| e.eq_ignore_ascii_case("txt"))
}

/// A file's type on the web, for the kinds a page is made of.
fn type_of(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
    Some(match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "xhtml" => "application/xhtml+xml",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "xml" => "application/xml",
        "txt" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_survives_the_trip_to_an_address_and_back() {
        for path in [r"C:\Users\me\My notes\read me.md", r"D:\a#b\100% done?.html", r"\\server\share\docs\page.htm", "C:\\caf\u{e9}\\na\u{ef}ve.md"] {
            let address = address_of(SITE, Path::new(path));
            assert!(address.starts_with(SITE), "{address}");
            assert_eq!(path_of(&address[SITE.len()..]), Some(PathBuf::from(path)), "{address}");
        }
    }

    #[test]
    fn an_address_cannot_climb_out() {
        assert_eq!(path_of("f/C:/a/%2e%2e/b.png"), None);
        assert_eq!(path_of("f/C:/a/../b.png"), None);
        assert_eq!(path_of("elsewhere/C:/a.png"), None);
        assert_eq!(path_of("f/"), None);
    }

    #[test]
    fn a_page_cannot_reach_another_computer() {
        let there = |address: &str, document: &str| path_of(address).is_some_and(|path| reachable(&path, Path::new(document)));
        let local = r"C:\docs\a.md";
        assert!(there("f/C:/docs/b.png", local));
        assert!(there("f/D:/pictures/b.png", local));
        for address in [
            "u/evil/share/b.png",
            "u/evil@80/share/b.png",
            "f///evil/share/b.png",
            "f/%5C%5Cevil%5Cshare%5Cb.png",
            "f//evil/share/b.png",
            "u/?/UNC/evil/share/b.png",
            "u/./UNC/evil/share/b.png",
            "f/%3F%3F/UNC/evil/share/b.png",
            "u//evil/share/b.png",
            "u/evil",
            "f/C:b.png",
            "f/b.png",
        ] {
            assert!(!there(address, local), "{address}");
        }
        // A document on a shared folder has its pictures there.
        let shared = r"\\Server\Team\docs\a.md";
        assert!(there("u/server/team/pictures/b.png", shared));
        assert!(!there("u/server/private/b.png", shared));
        assert!(!there("u/server2/team/b.png", shared));
        assert!(!there("u/?/UNC/evil/b.png", r"\\?\UNC\server\a.md"));
    }

    #[test]
    fn a_link_cannot_lead_away() {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let folder = std::env::temp_dir().join(format!("slate-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("site")).unwrap();
        std::fs::write(folder.join("outside.png"), "x").unwrap();
        std::fs::write(folder.join("site").join("real.png"), "x").unwrap();
        let site = folder.join("site");
        let document = site.join("page.html");
        // Making a link takes a right that not every account has.
        if symlink_file(r"\\slate-nowhere.invalid\share\a.png", site.join("away.png")).is_err() {
            eprintln!("skipped: this account can't make links");
            let _ = std::fs::remove_dir_all(&folder);
            return;
        }
        symlink_dir(r"\\slate-nowhere.invalid\share", site.join("away")).unwrap();
        symlink_file("away.png", site.join("chain.png")).unwrap();
        symlink_file("round.png", site.join("round.png")).unwrap();
        symlink_file("real.png", site.join("near.png")).unwrap();
        symlink_file(r"..\outside.png", site.join("out.png")).unwrap();
        for name in ["away.png", r"away\a.png", "chain.png", "round.png"] {
            assert!(!stays_near(&site.join(name), &document), "{name}");
        }
        for name in ["near.png", "real.png", "out.png", "missing.png"] {
            assert!(stays_near(&site.join(name), &document), "{name}");
        }
        assert!(within(&site.join("near.png"), &site));
        assert!(!within(&site.join("out.png"), &site));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_folder_holds_only_what_is_under_it() {
        let folder = Path::new(r"C:\site");
        assert!(inside(Path::new(r"C:\Site\css\main.css"), folder));
        assert!(!inside(Path::new(r"C:\site-secrets\key.txt"), folder));
        assert!(!inside(Path::new(r"C:\other\main.css"), folder));
    }

    /// A page of `name` in a folder of its own, with a file of each kind beside it.
    fn a_host(name: &str, ground: Ground) -> (PathBuf, Host) {
        let folder = std::env::temp_dir().join(format!("slate-preview-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for file in ["notes.txt", "data.json", "other.html", "code.js", "look.css", "a.png"] {
            std::fs::write(folder.join(file), file).unwrap();
        }
        let path = folder.join(name);
        let look = Look { dark: false, ..Default::default() };
        let kind = if ground == Ground::Markdown { Kind::Markdown } else { Kind::Html };
        let page = Page { tab: 1, kind, look, background: Rgb(0, 0, 0), path, folder: folder.clone(), document: b"page".to_vec(), body: None, version: 1 };
        let host = Host {
            main: HWND::default(),
            stage: Stage::Ready,
            ground,
            site: SITE.to_string(),
            start: 0,
            environment: None,
            controller: None,
            webview: None,
            rect: RECT::default(),
            shown: true,
            wants_focus: false,
            page: Some(page),
            served: 0,
            loaded: true,
            wanted: None,
            events: Vec::new(),
        };
        (folder, host)
    }

    #[test]
    fn a_web_page_gets_only_what_it_is_allowed() {
        const DOCUMENT: COREWEBVIEW2_WEB_RESOURCE_CONTEXT = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
        const FETCH: COREWEBVIEW2_WEB_RESOURCE_CONTEXT = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH;
        let (folder, mut host) = a_host("closed.html", Ground::Closed);
        let at = |name: &str| address_of(SITE, &folder.join(name));
        for name in ["closed.html", "other.html", "look.css", "a.png"] {
            assert_eq!(host.answer(&at(name), DOCUMENT).unwrap().policy, Some(page::PAGE_POLICY), "{name}");
        }
        assert!(host.answer(&address_of(SITE, &folder.with_file_name("elsewhere.html")), DOCUMENT).is_none());
        let _ = std::fs::remove_dir_all(&folder);

        let name = "open.html";
        let (folder, mut host) = a_host(name, Ground::Open { tab: 1, path: PathBuf::new() });
        let at = |name: &str| address_of(SITE, &folder.join(name));
        assert_eq!(host.answer(&at(name), DOCUMENT).unwrap().policy, None);
        assert!(host.answer(&at("code.js"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT).is_some());
        assert!(host.answer(&at("data.json"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT).is_none());
        // In a frame, a page beside it is there to see and not to read.
        assert_eq!(host.answer(&at("other.html"), DOCUMENT).unwrap().policy, Some(BESIDE_POLICY));
        for name in ["notes.txt", "data.json", "other.html", "a.png"] {
            assert!(host.answer(&at(name), FETCH).is_none(), "{name}");
            assert!(host.answer(&at(name), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST).is_none(), "{name}");
        }
        // What was allowed is this file, so a link to another opens it on its own.
        assert!(matches!(host.route(&at("open.html")), Route::Allow));
        assert!(matches!(host.route(&at("other.html")), Route::Open(_)));
        host.ground = Ground::Closed;
        assert!(matches!(host.route(&at("other.html")), Route::Allow));
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// `C:` alone is the folder Slate was started in, which may be a link.
    #[test]
    fn being_started_in_a_linked_folder_changes_nothing() {
        let (folder, _) = a_host("started.html", Ground::Closed);
        let link = folder.with_file_name(format!("slate-started-in-{}", std::process::id()));
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&folder).output().unwrap();
        assert!(made.status.success());
        let before = std::env::current_dir().unwrap();
        std::env::set_current_dir(&link).unwrap();
        let near = stays_near(&folder.join("a.png"), &folder.join("started.html"));
        std::env::set_current_dir(before).unwrap();
        let _ = std::fs::remove_dir(&link);
        let _ = std::fs::remove_dir_all(&folder);
        assert!(near);
    }

    #[test]
    fn markdown_and_web_files_can_be_previewed() {
        assert_eq!(kind_of(r"C:\a\README.md"), Some(Kind::Markdown));
        assert_eq!(kind_of(r"C:\a\index.HTML"), Some(Kind::Html));
        assert_eq!(kind_of(r"C:\a\logo.svg"), Some(Kind::Html));
        assert_eq!(kind_of(r"C:\a\notes.txt"), None);
    }

    #[test]
    fn a_page_can_only_say_where_it_is() {
        assert!(matches!(scrolled("L|12.500"), Some(Event::Scrolled { line: Some(line), .. }) if line == 12.5));
        assert!(matches!(scrolled("F|0.25"), Some(Event::Scrolled { line: None, through }) if through == 0.25));
        assert!(matches!(scrolled("F|7"), Some(Event::Scrolled { line: None, through }) if through == 1.0));
        for junk in ["", "L", "L|", "L|-1", "L|nan", "L|inf", "X|3", "open|C:\\secrets.txt"] {
            assert!(scrolled(junk).is_none(), "{junk}");
        }
    }

    #[test]
    fn the_page_keeps_find_and_copy_and_slate_keeps_its_own() {
        assert!(is_slates(0x53, true, false, false, false), "Ctrl+S");
        assert!(is_slates(0x56, true, true, false, false), "Ctrl+Shift+V");
        assert!(!is_slates(0x56, true, false, false, false), "Ctrl+V");
        assert!(!is_slates(0x46, true, false, false, false), "Ctrl+F");
        assert!(!is_slates(0x43, true, false, false, false), "Ctrl+C");
    }
}
