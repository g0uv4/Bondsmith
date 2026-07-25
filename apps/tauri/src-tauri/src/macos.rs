//! macOS notch support.
//!
//! The island docks against the camera housing, which sits *outside* the work
//! area — `NSScreen::visibleFrame` and Tauri's `work_area()` both stop below the
//! menu bar, so neither can describe where the notch is. AppKit is the only
//! source for that geometry, and only an elevated window level can draw there.

use objc2_app_kit::{NSScreen, NSWindow};
use objc2_foundation::{MainThreadMarker, NSPoint};

/// Above `NSMainMenuWindowLevel` (24), matching `kCGStatusWindowLevel`.
///
/// This module owns the window level on macOS, and `alwaysOnTop` is off in
/// `tauri.macos.conf.json` for the same reason: tao writes
/// `kCGFloatingWindowLevelKey` (5) as though it were a level — it is an index
/// into Core Graphics' level table, not a level — and whichever way you read
/// it, the result sits below the menu bar. Tauri re-applies that value after
/// the webview loads, which silently undocks the island from the notch.
const STATUS_WINDOW_LEVEL: isize = 25;

/// Lift the window above the menu bar so it can occupy the notch strip.
///
/// # Safety
/// `ns_window` must be the `NSWindow` Tauri owns for this webview window, and
/// this must run on the main thread.
pub unsafe fn raise_above_menu_bar(ns_window: *mut std::ffi::c_void) {
    if ns_window.is_null() {
        return;
    }
    let window: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
    window.setLevel(STATUS_WINDOW_LEVEL);
}

/// Notch geometry in logical points, converted to Tauri's coordinate space
/// (top-left origin, y growing downwards).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NotchMetrics {
    /// Full screen width, including the area beside the notch.
    pub screen_width: f64,
    /// Distance from the screen's left edge to the notch's left edge.
    pub notch_x: f64,
    /// Width of the camera housing itself.
    pub notch_width: f64,
    /// Height of the camera housing — the menu bar is this tall on such screens.
    pub notch_height: f64,
}

impl NotchMetrics {
    /// Centre of the notch, measured from the screen's left edge.
    pub fn center_x(&self) -> f64 {
        self.notch_x + self.notch_width / 2.0
    }
}

/// Move the window by its top-left corner, in Tauri's coordinate space.
///
/// Tauri's `set_position` goes through `setFrame:`, which runs
/// `constrainFrameRect:toScreen:` and shoves any window clear of the menu bar —
/// exactly what docking to the notch must defeat. `setFrameOrigin:` is
/// documented not to apply that constraint, so the island can reach y = 0.
///
/// # Safety
/// `ns_window` must be the `NSWindow` Tauri owns for this webview window, and
/// this must run on the main thread.
#[cfg(target_os = "macos")]
pub unsafe fn set_top_left(ns_window: *mut std::ffi::c_void, x: f64, y_from_top: f64) {
    if ns_window.is_null() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let screens = NSScreen::screens(mtm);
    let Some(screen) = screens.iter().next() else {
        return;
    };
    let screen_height = screen.frame().size.height;
    let window: &NSWindow = unsafe { &*(ns_window as *const NSWindow) };
    let height = window.frame().size.height;
    // Cocoa measures from the bottom-left of the screen, y growing upwards.
    let cocoa_y = screen_height - y_from_top - height;
    window.setFrameOrigin(NSPoint::new(x, cocoa_y));
}

/// Read the notch geometry of the screen carrying the menu bar.
///
/// Returns `None` on a screen without a camera housing (external displays, and
/// every Mac before the 2021 MacBook Pro), so callers must keep a placement that
/// works without one.
#[cfg(target_os = "macos")]
pub fn notch_metrics() -> Option<NotchMetrics> {
    // NSScreen is main-thread-only. Callers on a worker thread get `None`
    // rather than a crash; geometry is refreshed from the main thread anyway.
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("[bondsmiths] notch probe: not on the main thread");
        return None;
    };
    // `mainScreen` follows the key window, so with an external display attached
    // it can be the wrong one entirely. The menu bar — and therefore the notch —
    // always lives on the first entry of `screens`.
    let screens = NSScreen::screens(mtm);
    let Some(screen) = screens.iter().next() else {
        eprintln!("[bondsmiths] notch probe: no screens");
        return None;
    };
    let frame = screen.frame();

    // The top safe-area inset is the camera housing's height, and it is the
    // only reliable "has a notch" signal: the auxiliary rects below are plain
    // CGRects that come back zeroed — not nil — on an ordinary screen.
    let notch_height = screen.safeAreaInsets().top;
    // Strips of menu bar either side of the housing.
    let left = screen.auxiliaryTopLeftArea();
    let right = screen.auxiliaryTopRightArea();
    if notch_height <= 0.0 {
        return None;
    }

    let screen_width = frame.size.width;
    let notch_x = left.size.width;
    let notch_width = screen_width - left.size.width - right.size.width;

    // Guard against the rects not describing a housing after all, rather than
    // placing the island across a sliver or the whole screen.
    if notch_width <= 1.0 || notch_width >= screen_width {
        return None;
    }

    Some(NotchMetrics {
        screen_width,
        notch_x,
        notch_width,
        notch_height,
    })
}

#[cfg(not(target_os = "macos"))]
pub fn notch_metrics() -> Option<NotchMetrics> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Geometry maths only — the AppKit probe itself needs a real screen.
    #[test]
    fn center_x_sits_between_the_auxiliary_areas() {
        let m = NotchMetrics {
            screen_width: 1512.0,
            notch_x: 626.0,
            notch_width: 260.0,
            notch_height: 37.0,
        };
        assert_eq!(m.center_x(), 756.0);
        // Symmetric housing: the centre is the screen centre.
        assert_eq!(m.center_x(), m.screen_width / 2.0);
    }
}
