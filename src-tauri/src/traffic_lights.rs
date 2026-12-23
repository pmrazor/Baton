//! macOS traffic lights (close/minimise/zoom), placed per UI mode: simple mode
//! uses `trafficLightPosition` from `tauri.conf.json`, pro mode sits higher to
//! match its thinner title bar.
//!
//! Tauri can only set the position when the window is built: tao and wry each
//! keep that value and re-apply it on every redraw. So the window is built
//! without one and the buttons are placed here, again each time AppKit lays the
//! title bar out (resize, leaving full screen, title or focus changes).

use std::cell::Cell;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSButton, NSView, NSViewFrameDidChangeNotification, NSWindow, NSWindowButton, NSWindowDidExitFullScreenNotification,
    NSWindowDidResizeNotification, NSWindowStyleMask,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSNotificationName, NSOperationQueue, NSPoint};
use tauri::WebviewWindow;

/// Same meaning as `trafficLightPosition`; the buttons' centre is at y - 2.
type Inset = (f64, f64);

/// Centred at 20pt, like the search box in the 38px pro title bar.
const PRO: Inset = (13.0, 22.0);

// AppKit is only touched on the main thread, so the state lives there.
thread_local! {
    static SIMPLE: Cell<Option<Inset>> = const { Cell::new(None) };
    static IS_PRO: Cell<bool> = const { Cell::new(false) };
    /// Distance between the buttons, as AppKit laid them out.
    static SPACING: Cell<f64> = const { Cell::new(0.0) };
    static PLACING: Cell<bool> = const { Cell::new(false) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

/// Places the buttons at `simple` and keeps them placed. Main thread only.
pub fn install(window: &WebviewWindow, simple: Inset) -> tauri::Result<()> {
    SIMPLE.set(Some(simple));
    let Some(ns_window) = ns_window(window) else { return Ok(()) };
    let (Some(container), Some(buttons)) = (title_bar_container(&ns_window), buttons(&ns_window)) else {
        return Ok(());
    };
    SPACING.set(buttons[1].frame().origin.x - buttons[0].frame().origin.x);
    place(&ns_window);
    for view in std::iter::once(&*container).chain(buttons.iter().map(|b| -> &NSView { b })) {
        view.setPostsFrameChangedNotifications(true);
        observe(unsafe { NSViewFrameDidChangeNotification }, view, &ns_window);
    }
    observe(unsafe { NSWindowDidResizeNotification }, &ns_window, &ns_window);
    observe(unsafe { NSWindowDidExitFullScreenNotification }, &ns_window, &ns_window);
    Ok(())
}

/// Switches between the simple and pro positions.
pub fn set_pro(window: &WebviewWindow, pro: bool) -> tauri::Result<()> {
    let target = window.clone();
    window.run_on_main_thread(move || {
        IS_PRO.set(pro);
        if let Some(ns_window) = ns_window(&target) {
            place(&ns_window);
        }
    })
}

fn ns_window(window: &WebviewWindow) -> Option<Retained<NSWindow>> {
    let ptr = window.ns_window().ok()?;
    // SAFETY: tauri returns the live NSWindow of this window.
    unsafe { Retained::retain(ptr.cast::<NSWindow>()) }
}

fn title_bar_container(window: &NSWindow) -> Option<Retained<NSView>> {
    let close = window.standardWindowButton(NSWindowButton::CloseButton)?;
    // SAFETY: plain view hierarchy lookups on the main thread.
    unsafe { close.superview()?.superview() }
}

/// Re-places the buttons on `name`. The observer stays for the app's lifetime,
/// like its only window.
fn observe(name: &NSNotificationName, object: &AnyObject, window: &Retained<NSWindow>) {
    let window = window.clone();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        if PLACING.get() {
            return;
        }
        place(&window);
        // AppKit may still be moving the other buttons, so check once more
        // after this layout pass.
        if !PENDING.replace(true) {
            let window = window.clone();
            let again = RcBlock::new(move || {
                PENDING.set(false);
                place(&window);
            });
            // SAFETY: the main queue runs the block on this same thread.
            unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&again) };
        }
    });
    // SAFETY: these notifications are posted on the main thread, and without a
    // queue the block runs right there, before the frame is drawn.
    let observer = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(name),
            Some(object),
            None,
            &block,
        )
    };
    std::mem::forget(observer);
}

fn place(window: &NSWindow) {
    // In full screen the title bar belongs to the system's own overlay.
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let Some((x, y)) = (if IS_PRO.get() { Some(PRO) } else { SIMPLE.get() }) else { return };
    // Moving the views posts the notifications observed above.
    if PLACING.replace(true) {
        return;
    }
    place_at(window, x, y);
    PLACING.set(false);
}

/// Like tao's and wry's `inset_traffic_lights`, but also sets the buttons'
/// height: AppKit moves them inside the title bar when it lays it out.
fn place_at(window: &NSWindow, x: f64, y: f64) -> Option<()> {
    let container = title_bar_container(window)?;
    let buttons = buttons(window)?;
    let window_height = window.frame().size.height;
    let size = buttons[0].frame().size;

    let height = size.height + y;
    let mut bar = container.frame();
    bar.size.height = height;
    bar.origin.y = window_height - height;
    container.setFrame(bar);

    for (i, button) in buttons.iter().enumerate() {
        // SAFETY: plain view hierarchy lookup on the main thread.
        let parent = unsafe { button.superview() }?;
        let origin = NSPoint::new(x + i as f64 * SPACING.get(), window_height - (y - 2.0) - size.height / 2.0);
        button.setFrameOrigin(parent.convertPoint_fromView(origin, None));
    }
    Some(())
}

fn buttons(window: &NSWindow) -> Option<[Retained<NSButton>; 3]> {
    Some([
        window.standardWindowButton(NSWindowButton::CloseButton)?,
        window.standardWindowButton(NSWindowButton::MiniaturizeButton)?,
        window.standardWindowButton(NSWindowButton::ZoomButton)?,
    ])
}
