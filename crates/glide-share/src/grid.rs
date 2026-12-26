use smithay::utils::{Logical, Point, Rectangle, Size};

pub type Area = Rectangle<f64, Logical>;

const WINDOW_GAP: u32 = 16;

fn window_grid(count: usize) -> (usize, usize) {
    let cols = (1..=count).find(|cols| cols * cols >= count).unwrap_or(1);
    (cols, count.div_ceil(cols))
}

#[must_use]
pub fn multi_window_canvas(window_sizes: &[(u32, u32)], limit: (u32, u32)) -> (u32, u32) {
    if let [only] = window_sizes {
        return (only.0.min(limit.0), only.1.min(limit.1));
    }
    let (cols, rows) = window_grid(window_sizes.len());
    let side = |count: usize, longest: Option<u32>, limit: u32| {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        count.saturating_mul(longest.unwrap_or(0) + WINDOW_GAP).saturating_add(WINDOW_GAP).min(limit)
    };
    (
        side(cols, window_sizes.iter().map(|size| size.0).max(), limit.0),
        side(rows, window_sizes.iter().map(|size| size.1).max(), limit.1),
    )
}

#[must_use]
pub fn multi_window_slots(canvas: (u32, u32), window_sizes: &[(u32, u32)]) -> Vec<Area> {
    let n = window_sizes.len();
    if n == 0 || canvas.0 == 0 || canvas.1 == 0 {
        return Vec::new();
    }
    let (canvas_w, canvas_h) = (f64::from(canvas.0), f64::from(canvas.1));
    if n == 1 {
        let (win_w, win_h) = (f64::from(window_sizes[0].0.max(1)), f64::from(window_sizes[0].1.max(1)));
        let scale = (canvas_w / win_w).min(canvas_h / win_h).min(1.0);
        let slot_w = (win_w * scale).round();
        let slot_h = (win_h * scale).round();
        let slot_x = ((canvas_w - slot_w) / 2.0).round();
        let slot_y = ((canvas_h - slot_h) / 2.0).round();
        return vec![Rectangle::new(Point::from((slot_x, slot_y)), Size::from((slot_w, slot_h)))];
    }

    let (cols, rows) = window_grid(n);
    let pad = f64::from(WINDOW_GAP);

    let total_pad_w = pad * (cols as f64 + 1.0);
    let total_pad_h = pad * (rows as f64 + 1.0);
    let cell_w = ((canvas_w - total_pad_w) / cols as f64).max(1.0);
    let cell_h = ((canvas_h - total_pad_h) / rows as f64).max(1.0);

    let mut slots = Vec::with_capacity(n);
    for (i, &(w, h)) in window_sizes.iter().enumerate() {
        let c = i % cols;
        let r = i / cols;
        let cell_x = pad + c as f64 * (cell_w + pad);
        let cell_y = pad + r as f64 * (cell_h + pad);
        let (win_w, win_h) = (f64::from(w.max(1)), f64::from(h.max(1)));
        let scale = (cell_w / win_w).min(cell_h / win_h).min(1.0);
        let slot_w = (win_w * scale).round();
        let slot_h = (win_h * scale).round();
        let slot_x = cell_x + ((cell_w - slot_w) / 2.0).round();
        let slot_y = cell_y + ((cell_h - slot_h) / 2.0).round();
        slots.push(Rectangle::new(Point::from((slot_x, slot_y)), Size::from((slot_w, slot_h))));
    }
    slots
}
