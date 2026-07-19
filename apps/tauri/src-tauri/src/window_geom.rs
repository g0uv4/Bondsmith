//! Pure window geometry helpers (unit-tested; used by lib for prefs clamp).

/// Clamp expanded size into work area (logical pixels).
pub fn clamp_expanded_size(
    width: f64,
    height: f64,
    work_w: f64,
    work_h: f64,
    min_w: f64,
    min_h: f64,
) -> (f64, f64) {
    let max_w = (work_w * 0.92).max(min_w);
    let max_h = (work_h * 0.92).max(min_h);
    let w = width.clamp(min_w, max_w);
    let h = height.clamp(min_h, max_h);
    (w.round(), h.round())
}

/// Clamp position so window of size (w,h) stays inside work area.
pub fn clamp_position_in_work(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    ax: f64,
    ay: f64,
    aw: f64,
    ah: f64,
) -> (f64, f64) {
    let max_x = (ax + aw - w).max(ax);
    let max_y = (ay + ah - h).max(ay);
    (x.clamp(ax, max_x).round(), y.clamp(ay, max_y).round())
}

/// Sanitize prefs width/height (reject NaN / absurd).
pub fn sanitize_pref_size(
    width: f64,
    height: f64,
    min_w: f64,
    min_h: f64,
    def_w: f64,
    def_h: f64,
) -> (f64, f64) {
    let width = if width.is_finite() && width >= min_w {
        width.min(3000.0)
    } else {
        def_w
    };
    let height = if height.is_finite() && height >= min_h {
        height.min(2000.0)
    } else {
        def_h
    };
    (width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_expanded_respects_min_and_work_area() {
        let (w, h) = clamp_expanded_size(100.0, 50.0, 1920.0, 1080.0, 320.0, 280.0);
        assert_eq!((w, h), (320.0, 280.0));
        let (w2, h2) = clamp_expanded_size(5000.0, 5000.0, 1000.0, 800.0, 320.0, 280.0);
        assert!(w2 <= 920.0);
        assert!(h2 <= 736.0);
    }

    #[test]
    fn clamp_position_keeps_window_on_screen() {
        let (x, y) = clamp_position_in_work(-100.0, -50.0, 300.0, 52.0, 0.0, 0.0, 1920.0, 1080.0);
        assert_eq!((x, y), (0.0, 0.0));
        let (x2, y2) =
            clamp_position_in_work(3000.0, 2000.0, 300.0, 52.0, 0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(x2, 1620.0);
        assert_eq!(y2, 1028.0);
    }

    #[test]
    fn sanitize_pref_rejects_nan() {
        let (w, h) = sanitize_pref_size(f64::NAN, f64::INFINITY, 320.0, 280.0, 440.0, 520.0);
        assert_eq!((w, h), (440.0, 520.0));
    }
}
