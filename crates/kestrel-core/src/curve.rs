//! Fan curves: temperature (°C) → fan duty (percent), linear between points.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub temp: u8,
    pub duty: u8, // percent 0..=100
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanCurve {
    pub points: Vec<Point>,
}

impl FanCurve {
    pub fn new(points: &[(u8, u8)]) -> Self {
        let mut c = FanCurve {
            points: points.iter().map(|&(temp, duty)| Point { temp, duty }).collect(),
        };
        c.normalize();
        c
    }

    /// Sort by temperature, clamp duty, and make duty non-decreasing so that a
    /// hotter chip can never get *less* cooling than a cooler one.
    pub fn normalize(&mut self) {
        self.points.sort_by_key(|p| p.temp);
        self.points.dedup_by_key(|p| p.temp);
        let mut floor = 0;
        for p in &mut self.points {
            p.duty = p.duty.min(100).max(floor);
            floor = p.duty;
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.points.len() < 2 {
            return Err("a fan curve needs at least 2 points".into());
        }
        if self.points.iter().any(|p| p.duty > 100 || p.temp > 110) {
            return Err("duty must be 0-100 % and temperature ≤ 110 °C".into());
        }
        // Safety: every curve must reach full speed by 90 °C.
        if self.duty_at(90.0) < 100.0 {
            return Err("a fan curve must reach 100 % at or below 90 °C".into());
        }
        Ok(())
    }

    /// Duty in percent for a temperature in °C.
    pub fn duty_at(&self, temp: f32) -> f32 {
        let pts = &self.points;
        let Some(first) = pts.first() else { return 100.0 };
        if temp <= first.temp as f32 {
            return first.duty as f32;
        }
        for w in pts.windows(2) {
            let (a, b) = (w[0], w[1]);
            if temp <= b.temp as f32 {
                let f = (temp - a.temp as f32) / (b.temp as f32 - a.temp as f32);
                return a.duty as f32 + f * (b.duty as f32 - a.duty as f32);
            }
        }
        pts.last().map(|p| p.duty as f32).unwrap_or(100.0)
    }
}

/// Duty percent → PWM. NaN fails safe to full speed.
pub fn duty_to_pwm(duty: f32) -> u8 {
    if duty.is_nan() {
        return 255;
    }
    (duty.clamp(0.0, 100.0) * 255.0 / 100.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_and_clamps() {
        let c = FanCurve::new(&[(40, 20), (60, 60), (80, 100)]);
        assert_eq!(c.duty_at(30.0), 20.0);
        assert_eq!(c.duty_at(50.0), 40.0);
        assert_eq!(c.duty_at(95.0), 100.0);
    }

    #[test]
    fn nan_is_full_speed_and_weak_curves_rejected() {
        assert_eq!(duty_to_pwm(f32::NAN), 255);
        assert!(FanCurve::new(&[(40, 0), (95, 100)]).validate().is_err());
        assert!(FanCurve::new(&[(40, 0), (90, 100)]).validate().is_ok());
    }

    #[test]
    fn normalize_is_monotonic() {
        let c = FanCurve::new(&[(70, 30), (40, 50), (90, 100)]);
        let duties: Vec<u8> = c.points.iter().map(|p| p.duty).collect();
        assert_eq!(duties, vec![50, 50, 100]);
    }
}
