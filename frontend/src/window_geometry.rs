//! Remembered main-window placement (desktop): where a saved window goes on
//! the monitors present at launch. Positions are physical pixels, sizes are
//! logical (inner) pixels so they survive monitors with other scale factors.

/// What the desktop saves per device when the main window moves or resizes.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    /// Outer top-left corner of the restored (not maximized) window.
    pub x: i32,
    pub y: i32,
    /// Inner size of the restored window.
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
}

/// A monitor's work area (excluding taskbars and docks) in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
}

/// Visible pixels of a saved window that keep it on its monitor; less than
/// this and the window moves fully onto a visible monitor.
const VISIBLE: i64 = 64;

/// Where to put the saved window, clamped fully onto the monitor it mostly
/// was on, or centered on the first (primary) monitor when that monitor is
/// gone. `None` for unusable saves or when no monitor is known.
pub fn place(saved: Saved, monitors: &[Area], min: (f64, f64)) -> Option<Saved> {
    if !(saved.width.is_finite() && saved.height.is_finite())
        || saved.width < min.0
        || saved.height < min.1
    {
        return None;
    }
    let overlap = |area: &Area| {
        let width = (saved.width * area.scale) as i64;
        let height = (saved.height * area.scale) as i64;
        let left = i64::from(saved.x).max(i64::from(area.x));
        let top = i64::from(saved.y).max(i64::from(area.y));
        let right = (i64::from(saved.x) + width).min(i64::from(area.x) + i64::from(area.width));
        let bottom = (i64::from(saved.y) + height).min(i64::from(area.y) + i64::from(area.height));
        let (w, h) = (right - left, bottom - top);
        (w >= VISIBLE && h >= VISIBLE).then_some(w * h)
    };
    let (area, kept) = match monitors
        .iter()
        .filter_map(|area| overlap(area).map(|size| (area, size)))
        .max_by_key(|(_, size)| *size)
    {
        Some((area, _)) => (area, true),
        None => (monitors.first()?, false),
    };
    if !(area.scale.is_finite() && area.scale > 0.0) {
        return None;
    }
    let fit_width = f64::from(area.width) / area.scale;
    let fit_height = f64::from(area.height) / area.scale;
    let width = saved.width.min(fit_width).max(min.0.min(fit_width));
    let height = saved.height.min(fit_height).max(min.1.min(fit_height));
    let physical_width = (width * area.scale).round() as i64;
    let physical_height = (height * area.scale).round() as i64;
    let (left, top) = (i64::from(area.x), i64::from(area.y));
    let right = left + i64::from(area.width) - physical_width;
    let bottom = top + i64::from(area.height) - physical_height;
    let (x, y) = if kept {
        (
            i64::from(saved.x).clamp(left, right.max(left)),
            i64::from(saved.y).clamp(top, bottom.max(top)),
        )
    } else {
        ((left + right) / 2, (top + bottom) / 2)
    };
    Some(Saved {
        x: x as i32,
        y: y as i32,
        width,
        height,
        maximized: saved.maximized,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: (f64, f64) = (700.0, 500.0);
    const PRIMARY: Area = Area {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
        scale: 1.0,
    };
    // A 4K monitor at 150% to the right of the primary one.
    const RIGHT: Area = Area {
        x: 1920,
        y: 0,
        width: 3840,
        height: 2100,
        scale: 1.5,
    };
    fn saved(x: i32, y: i32, width: f64, height: f64) -> Saved {
        Saved {
            x,
            y,
            width,
            height,
            maximized: false,
        }
    }

    #[test]
    fn a_window_on_a_present_monitor_returns_where_it_was() {
        let window = saved(100, 80, 1200.0, 800.0);
        assert_eq!(place(window, &[PRIMARY, RIGHT], MIN), Some(window));
        let right = Saved {
            maximized: true,
            ..saved(2500, 300, 1600.0, 1000.0)
        };
        assert_eq!(place(right, &[PRIMARY, RIGHT], MIN), Some(right));
    }

    #[test]
    fn a_window_partly_off_screen_is_pulled_fully_onto_its_monitor() {
        let placed = place(saved(1500, 900, 1000.0, 700.0), &[PRIMARY], MIN).unwrap();
        assert_eq!((placed.x, placed.y), (920, 340));
        assert_eq!((placed.width, placed.height), (1000.0, 700.0));
        // Too big for the monitor: shrinks to its work area.
        let placed = place(saved(0, 0, 3000.0, 2000.0), &[PRIMARY], MIN).unwrap();
        assert_eq!(
            (placed.x, placed.y, placed.width, placed.height),
            (0, 0, 1920.0, 1040.0)
        );
    }

    #[test]
    fn a_window_on_a_disconnected_monitor_is_centered_on_the_primary_one() {
        let gone = Saved {
            maximized: true,
            ..saved(2500, 300, 1100.0, 750.0)
        };
        let placed = place(gone, &[PRIMARY], MIN).unwrap();
        assert_eq!((placed.x, placed.y), (410, 145));
        assert_eq!((placed.width, placed.height), (1100.0, 750.0));
        assert!(placed.maximized);
        // Only a sliver visible counts as gone too.
        let sliver = place(saved(1900, 1000, 1100.0, 750.0), &[PRIMARY], MIN).unwrap();
        assert_eq!((sliver.x, sliver.y), (410, 145));
    }

    #[test]
    fn unusable_saves_and_missing_monitors_keep_the_default_placement() {
        assert_eq!(place(saved(0, 0, f64::NAN, 700.0), &[PRIMARY], MIN), None);
        assert_eq!(place(saved(0, 0, 300.0, 700.0), &[PRIMARY], MIN), None);
        assert_eq!(place(saved(0, 0, 1100.0, 750.0), &[], MIN), None);
    }
}
