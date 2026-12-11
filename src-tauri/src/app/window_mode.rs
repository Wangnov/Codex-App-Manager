//! Place the initial desktop window in the current monitor's usable area.
use tauri::{
    LogicalSize, PhysicalPosition, PhysicalSize, WebviewWindow, utils::config::WindowConfig,
};

#[derive(Debug, PartialEq)]
struct Axis {
    client: u32,
    minimum_logical: f64,
    start: i32,
}

fn center_axis(origin: i32, work: u32, frame: u32, scale: f64, default: f64, minimum: f64) -> Axis {
    let available = work.saturating_sub(frame).max(1);
    let preferred = (default * scale).round() as u32;
    let client = preferred.clamp(1, available);
    let minimum_logical = minimum.max(1.0).min(f64::from(client) / scale);
    let start = i64::from(origin) + i64::from(available - client) / 2;
    Axis {
        client,
        minimum_logical,
        start: start.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    }
}

pub fn center_at_startup(window: &WebviewWindow, config: &WindowConfig) -> tauri::Result<()> {
    let monitor = window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return Ok(());
    };
    let work = monitor.work_area();
    let scale = monitor.scale_factor();
    let outer = window.outer_size()?;
    let inner = window.inner_size()?;
    let x = center_axis(
        work.position.x,
        work.size.width,
        outer.width.saturating_sub(inner.width),
        scale,
        config.width,
        config.min_width.unwrap_or(1.0),
    );
    let y = center_axis(
        work.position.y,
        work.size.height,
        outer.height.saturating_sub(inner.height),
        scale,
        config.height,
        config.min_height.unwrap_or(1.0),
    );
    // Update the minimum first so a small work area can override the configured minimum.
    // Logical units let the OS rescale the minimum when the window changes monitor.
    window.set_min_size(Some(LogicalSize::new(x.minimum_logical, y.minimum_logical)))?;
    window.set_size(PhysicalSize::new(x.client, y.client))?;
    window.set_position(PhysicalPosition::new(x.start, y.start))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn centers_in_a_secondary_monitors_work_area_with_fractional_dpi() {
        assert_eq!(
            center_axis(-1920, 1920, 0, 1.25, 1160.0, 960.0),
            Axis {
                client: 1450,
                minimum_logical: 960.0,
                start: -1685
            }
        );
        assert_eq!(
            center_axis(40, 1040, 0, 1.25, 740.0, 640.0),
            Axis {
                client: 925,
                minimum_logical: 640.0,
                start: 97
            }
        );
    }
    #[test]
    fn keeps_the_outer_frame_reachable_below_the_nominal_minimum() {
        assert_eq!(
            center_axis(-920, 920, 8, 1.5, 1160.0, 960.0),
            Axis {
                client: 912,
                minimum_logical: 608.0,
                start: -920
            }
        );
        assert_eq!(
            center_axis(24, 656, 12, 1.25, 740.0, 640.0),
            Axis {
                client: 644,
                minimum_logical: 515.2,
                start: 24
            }
        );
    }
}
