//! Linux accessibility backend over AT-SPI2: the same lookups as the macOS
//! backend, read from the accessibility bus. On Wayland, `Component.GetExtents`
//! with the SCREEN coordinate type reports nothing but zeroes, so positions
//! come from `hyprctl` (the focused window's global position) plus the
//! element's WINDOW-relative extents, minus the target monitor's origin.

use super::{Element, pressable};
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

/// The accessibility bus connection, created on first use. A failed attempt
/// is not cached, so the next call retries.
static A11Y: OnceLock<zbus::Connection> = OnceLock::new();
/// Whether the connection has been announced in the log already.
static ANNOUNCED: AtomicBool = AtomicBool::new(false);

/// The accessibility bus connection, created lazily: asks the session bus
/// where the AT-SPI bus lives (`org.a11y.Bus.GetAddress`) and connects to
/// that address; once, sets `IsEnabled` on `org.a11y.Status` so Chromium,
/// Firefox and Qt build their trees. `None` until the connection succeeds; a
/// failed attempt is retried on the next call.
fn a11y() -> Option<&'static zbus::Connection> {
    if let Some(c) = A11Y.get() {
        return Some(c);
    }
    let c = connect_a11y()?;
    let _ = A11Y.set(c);
    A11Y.get()
}

/// Ask the session bus for the accessibility bus address and connect to it;
/// also, once, switch accessibility on.
fn connect_a11y() -> Option<zbus::Connection> {
    let connection = zbus::block_on(async {
        let session = zbus::Connection::session().await?;
        let reply = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .await?;
        let address: String = reply.body().deserialize()?;
        let a11y = zbus::connection::Builder::address(address.as_str()).build().await?;
        // Once: tell the a11y bus that accessibility is on, so Chromium,
        // Firefox and Qt build their trees. Best-effort: some buses refuse.
        let status =
            zbus::Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status").await?;
        if let Err(e) = status.set_property("IsEnabled", true).await {
            log::warn!("could not set org.a11y.Status.IsEnabled: {e}");
        }
        Ok::<_, zbus::Error>(a11y)
    });
    match connection {
        Ok(c) => {
            if !ANNOUNCED.swap(true, Ordering::Relaxed) {
                log::info!("connected to the AT-SPI accessibility bus");
            }
            Some(c)
        }
        Err(e) => {
            log::debug!("accessibility bus not available: {e}");
            None
        }
    }
}

/// Whether the accessibility backend can see and act: the AT-SPI bus is
/// connected and the session runs Hyprland, whose `hyprctl` reports window
/// positions (other compositors are a follow-up).
pub fn trusted() -> bool {
    let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|s| !s.is_empty());
    hyprland && a11y().is_some()
}

// Step 2/3 fills this in.
pub fn element_at(_: f64, _: f64) -> Option<Element> {
    None
}
// Step 2/3 fills this in.
pub fn controls_near(_: (f64, f64), _: f64) -> Vec<Element> {
    Vec::new()
}
// Step 2/3 fills this in.
pub fn labelled_near(_: (f64, f64), _: f64, _: &str) -> Vec<Element> {
    Vec::new()
}
// Step 2/3 fills this in.
pub fn focused() -> Option<(Element, Option<String>, bool)> {
    None
}
pub fn press(e: &Element) -> Result<(), &'static str> {
    if !pressable(&e.role) {
        return Err("not a button or link");
    }
    // Step 2/3 fills this in.
    Err("not supported yet")
}
// Step 2/3 fills this in.
pub fn on_top(_: &Element) -> bool {
    true
}
// Step 2/3 fills this in.
pub fn named_on_screen(_: Option<(f64, f64)>) -> Vec<Element> {
    Vec::new()
}
// Step 2/3 fills this in.
pub fn board_labels() -> Vec<Element> {
    Vec::new()
}
// Step 2/3 fills this in.
pub fn screen_key(_: Option<(f64, f64)>) -> Option<String> {
    None
}
// Step 2/3 fills this in.
pub fn web_area() -> Option<(f64, f64, f64, f64)> {
    None
}

/// The macOS role name `ax.rs` uses for an AT-SPI role: `GetRoleName`
/// returns lowercase names with spaces; `editable` and `multi_line` come from
/// the element's text attributes and tell a field from a label.
#[allow(dead_code)] // Step 2/3 uses it.
fn ax_role(role_name: &str, editable: bool, multi_line: bool) -> &'static str {
    match role_name {
        "push button" | "button" => "AXButton",
        "toggle button" => "AXToggle",
        "check box" | "check menu item" => "AXCheckBox",
        "radio button" | "radio menu item" => "AXRadioButton",
        "switch" => "AXSwitch",
        "link" => "AXLink",
        "menu item" => "AXMenuItem",
        "menu" => "AXMenuButton",
        "combo box" => "AXComboBox",
        "entry" | "password text" | "spin button" => "AXTextField",
        "text" => {
            if editable && multi_line {
                "AXTextArea"
            } else if editable {
                "AXTextField"
            } else {
                "AXStaticText"
            }
        }
        "label" | "static" | "heading" | "paragraph" => "AXStaticText",
        "page tab" => "AXTab",
        "table cell" | "tree item" => "AXCell",
        "list item" | "table row" => "AXRow",
        "slider" => "AXSlider",
        "image" | "icon" => "AXImage",
        "frame" | "window" | "dialog" => "AXWindow",
        "document web" | "document frame" => "AXWebArea",
        "search bar" => "AXSearchField",
        _ => "AXGroup",
    }
}

/// Monitor-relative frame of an element: the window's global position (from
/// `hyprctl`) plus the element's WINDOW-relative extents, minus the target
/// monitor's global origin.
#[allow(dead_code)] // Step 2/3 uses it.
fn to_monitor_frame(
    window_at: (f64, f64),
    monitor_origin: (f64, f64),
    ext: (i32, i32, i32, i32),
) -> (f64, f64, f64, f64) {
    (
        window_at.0 + ext.0 as f64 - monitor_origin.0,
        window_at.1 + ext.1 as f64 - monitor_origin.1,
        ext.2 as f64,
        ext.3 as f64,
    )
}

/// The focused window, from `hyprctl activewindow -j`.
#[derive(serde::Deserialize)]
#[allow(dead_code)] // Step 2/3 uses it.
struct HyprWindow {
    pid: i64,
    at: (f64, f64),
    size: (f64, f64),
    title: String,
}

/// The focused window from `hyprctl activewindow -j`. Hyprland prints `{}`
/// when nothing is focused, and any missing field fails the parse, so both
/// are `None`.
#[allow(dead_code)] // Step 2/3 uses it.
fn parse_active_window(json: &str) -> Option<HyprWindow> {
    serde_json::from_str(json).ok()
}

/// The index of the frame whose window-extents size matches the focused
/// window's within 2 points, preferring an exact title match; `None` when
/// none fits.
#[allow(dead_code)] // Step 2/3 uses it.
fn pick_frame(candidates: &[(usize, (i32, i32), String)], win: &HyprWindow) -> Option<usize> {
    let fits = |size: (i32, i32)| {
        (size.0 as f64 - win.size.0).abs() <= 2.0 && (size.1 as f64 - win.size.1).abs() <= 2.0
    };
    let mut first = None;
    for (index, size, title) in candidates {
        if !fits(*size) {
            continue;
        }
        if title == &win.title {
            return Some(*index);
        }
        first.get_or_insert(*index);
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_map_to_the_mac_names() {
        assert_eq!(ax_role("push button", false, false), "AXButton");
        assert_eq!(ax_role("button", false, false), "AXButton");
        assert_eq!(ax_role("toggle button", false, false), "AXToggle");
        assert_eq!(ax_role("check box", false, false), "AXCheckBox");
        assert_eq!(ax_role("check menu item", false, false), "AXCheckBox");
        assert_eq!(ax_role("radio button", false, false), "AXRadioButton");
        assert_eq!(ax_role("radio menu item", false, false), "AXRadioButton");
        assert_eq!(ax_role("switch", false, false), "AXSwitch");
        assert_eq!(ax_role("link", false, false), "AXLink");
        assert_eq!(ax_role("menu item", false, false), "AXMenuItem");
        assert_eq!(ax_role("menu", false, false), "AXMenuButton");
        assert_eq!(ax_role("combo box", false, false), "AXComboBox");
        assert_eq!(ax_role("entry", true, false), "AXTextField");
        assert_eq!(ax_role("password text", true, false), "AXTextField");
        assert_eq!(ax_role("spin button", true, false), "AXTextField");
        assert_eq!(ax_role("text", true, true), "AXTextArea");
        assert_eq!(ax_role("text", true, false), "AXTextField");
        assert_eq!(ax_role("text", false, true), "AXStaticText");
        assert_eq!(ax_role("label", false, false), "AXStaticText");
        assert_eq!(ax_role("static", false, false), "AXStaticText");
        assert_eq!(ax_role("heading", false, false), "AXStaticText");
        assert_eq!(ax_role("paragraph", false, false), "AXStaticText");
        assert_eq!(ax_role("page tab", false, false), "AXTab");
        assert_eq!(ax_role("table cell", false, false), "AXCell");
        assert_eq!(ax_role("tree item", false, false), "AXCell");
        assert_eq!(ax_role("list item", false, false), "AXRow");
        assert_eq!(ax_role("table row", false, false), "AXRow");
        assert_eq!(ax_role("slider", false, false), "AXSlider");
        assert_eq!(ax_role("image", false, false), "AXImage");
        assert_eq!(ax_role("icon", false, false), "AXImage");
        assert_eq!(ax_role("frame", false, false), "AXWindow");
        assert_eq!(ax_role("window", false, false), "AXWindow");
        assert_eq!(ax_role("dialog", false, false), "AXWindow");
        assert_eq!(ax_role("document web", false, false), "AXWebArea");
        assert_eq!(ax_role("document frame", false, false), "AXWebArea");
        assert_eq!(ax_role("search bar", false, false), "AXSearchField");
        assert_eq!(ax_role("section", false, false), "AXGroup");
        assert_eq!(ax_role("", false, false), "AXGroup");
    }

    #[test]
    fn window_extents_become_monitor_relative_frames() {
        // Nautilus at [2618, 44] on Hyprland, monitor DP-6 with origin
        // (2560, 0): a table cell at window (240, 76) 2307x44 sits at
        // (298, 120) on the monitor.
        let frame = to_monitor_frame((2618.0, 44.0), (2560.0, 0.0), (240, 76, 2307, 44));
        assert_eq!(frame, (298.0, 120.0, 2307.0, 44.0));
    }

    #[test]
    fn the_active_window_is_read_from_hyprctl_json() {
        let json = r#"{"index":6,"mapped":true,"pid":12345,"at":[2618,44],"size":[2806,1560],"output":"DP-6","workspace":{"id":2,"name":"2"},"title":"invoice-7731.txt — Nautilus","class":"org.gnome.Nautilus"}"#;
        let w = parse_active_window(json).unwrap();
        assert_eq!(w.pid, 12345);
        assert_eq!(w.at, (2618.0, 44.0));
        assert_eq!(w.size, (2806.0, 1560.0));
        assert_eq!(w.title, "invoice-7731.txt — Nautilus");
    }

    #[test]
    fn no_focused_window_is_none() {
        // Hyprland prints {} when nothing is focused.
        assert!(parse_active_window("{}").is_none());
        assert!(parse_active_window("not json").is_none());
    }

    #[test]
    fn the_focused_window_picks_its_frame() {
        let win = HyprWindow {
            pid: 1,
            at: (2618.0, 44.0),
            size: (2806.0, 1560.0),
            title: "Nautilus".into(),
        };
        // Only the second candidate's size matches the focused window.
        let candidates = [
            (0usize, (800, 600), "Other".to_string()),
            (1, (2806, 1560), "Nautilus".to_string()),
        ];
        assert_eq!(pick_frame(&candidates, &win), Some(1));
        // With two frames of the same size, the exact title wins.
        let candidates = [
            (0usize, (2806, 1560), "Files".to_string()),
            (1, (2806, 1560), "Nautilus".to_string()),
        ];
        assert_eq!(pick_frame(&candidates, &win), Some(1));
        // No title matches: the first size match still fits.
        let win2 = HyprWindow {
            pid: 1,
            at: (0.0, 0.0),
            size: (2806.0, 1560.0),
            title: "Unknown".into(),
        };
        assert_eq!(pick_frame(&candidates, &win2), Some(0));
        // Nothing fits.
        assert_eq!(pick_frame(&[], &win), None);
        let candidates = [(0usize, (800, 600), "Nautilus".to_string())];
        assert_eq!(pick_frame(&candidates, &win), None);
    }
}