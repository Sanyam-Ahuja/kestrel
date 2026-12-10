//! Software lighting effects. The firmware only stores one static colour per
//! zone, so every animation is rendered here and streamed (~30 fps; a zone
//! write takes ~4 ms on 8BCD).

use crate::profile::{Effect, Lighting, Rgb};

/// 20 fps: smooth enough, and keeps firmware calls modest.
pub const FRAME_MS: u64 = 50;

pub fn hsv(h: f32, s: f32, v: f32) -> Rgb {
    let h = h.rem_euclid(1.0) * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Rgb([(r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8])
}

/// True if the effect changes over time (needs a render loop).
pub fn is_animated(e: &Effect) -> bool {
    !matches!(e, Effect::Static { .. })
}

/// Render one frame in firmware zone order [right, middle, left, wasd].
/// `t_ms` is time since start, `hot_c` the hottest chip temperature,
/// `level` the latest audio level 0..1 (Audio effect only).
pub fn render(l: &Lighting, t_ms: u64, hot_c: f32, level: f32) -> [Rgb; 4] {
    let phase = |period: u32| (t_ms % period.max(100) as u64) as f32 / period.max(100) as f32;
    let mut z = match &l.effect {
        Effect::Static { zones } => *zones,
        Effect::Breathing { color, period_ms, wasd } => {
            let k = 0.5 - 0.5 * (phase(*period_ms) * std::f32::consts::TAU).cos();
            let c = color.scale(0.08 + 0.92 * k);
            [c, c, c, wasd.unwrap_or(c)]
        }
        Effect::Cycle { period_ms, wasd } => {
            let c = hsv(phase(*period_ms), 1.0, 1.0);
            [c, c, c, wasd.unwrap_or(c)]
        }
        Effect::Wave { period_ms, wasd } => {
            // Physical order left → right is zones 2, 3(WASD), 1, 0.
            let p = phase(*period_ms);
            let at = |x: f32| hsv(p - x, 1.0, 1.0);
            let (left, wasd_c, mid, right) = (at(0.0), at(0.12), at(0.33), at(0.66));
            [right, mid, left, wasd.unwrap_or(wasd_c)]
        }
        Effect::Thermal { cool, hot, cool_c, hot_c: hc } => {
            let span = (*hc as f32 - *cool_c as f32).max(1.0);
            let c = cool.lerp(*hot, (hot_c - *cool_c as f32) / span);
            [c; 4]
        }
        Effect::Audio { low, high, wasd } => {
            let lv = level.clamp(0.0, 1.0);
            let c = low.lerp(*high, lv).scale(0.15 + 0.85 * lv);
            // Outer zones react a little less, so peaks "push outward".
            let edge = low.lerp(*high, lv * 0.7).scale(0.15 + 0.85 * lv * 0.8);
            [edge, c, edge, wasd.unwrap_or(c)]
        }
    };
    let b = l.brightness.min(100) as f32 / 100.0;
    for c in &mut z {
        *c = c.scale(b);
    }
    z
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsv_primaries() {
        assert_eq!(hsv(0.0, 1.0, 1.0), Rgb([255, 0, 0]));
        assert_eq!(hsv(1.0 / 3.0, 1.0, 1.0).0[1], 255);
    }

    #[test]
    fn brightness_scales() {
        let l = Lighting { on: true, brightness: 50, effect: Effect::Static { zones: [Rgb([200, 100, 0]); 4] } };
        assert_eq!(render(&l, 0, 40.0, 0.0)[0], Rgb([100, 50, 0]));
    }
}
