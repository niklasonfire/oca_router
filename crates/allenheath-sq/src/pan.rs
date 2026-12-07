//! Pan and balance use one linear segment on each side of the SQ midpoint.

use crate::taper::MAX_RAW;

pub(crate) const CENTRE_RAW: u16 = 8191;

pub(crate) fn position_to_raw(position: f64) -> u16 {
    // Round the signed displacement so a half step moves away from centre.
    let displacement = (position * f64::from(half_width(position < 0.0))).round();
    (f64::from(CENTRE_RAW) + displacement) as u16
}

pub(crate) fn raw_to_position(raw: u16) -> f32 {
    let displacement = f32::from(raw) - f32::from(CENTRE_RAW);
    displacement / f32::from(half_width(raw < CENTRE_RAW))
}

fn half_width(left: bool) -> u16 {
    if left {
        CENTRE_RAW
    } else {
        MAX_RAW - CENTRE_RAW
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_and_centre_map_exactly() {
        for (raw, position) in [(0, -1.0), (8191, 0.0), (16383, 1.0)] {
            assert_eq!(position_to_raw(position), raw);
            assert_eq!(raw_to_position(raw), position as f32);
        }
    }

    #[test]
    fn fractional_positions_round_away_from_centre_at_half_steps() {
        for (position, raw) in [
            (-0.875, 1024),
            (-0.3125, 5631),
            (0.3125, 10751),
            (0.875, 15359),
        ] {
            assert_eq!(position_to_raw(position), raw, "{position}");
            let steps = if position < 0.0 { 8191.0 } else { 8192.0 };
            assert!(
                (f64::from(raw_to_position(raw)) - position).abs() <= 1.0 / steps,
                "{raw}"
            );
        }
        let half_step_left = -0.5 / f64::from(CENTRE_RAW);
        let half_step_right = 0.5 / f64::from(MAX_RAW - CENTRE_RAW);
        assert_eq!(position_to_raw(half_step_left), CENTRE_RAW - 1);
        assert_eq!(position_to_raw(half_step_right), CENTRE_RAW + 1);
    }

    #[test]
    fn every_wire_code_round_trips_to_its_original_side_of_centre() {
        for raw in 0..=MAX_RAW {
            let position = raw_to_position(raw);
            assert_eq!(raw.cmp(&CENTRE_RAW), position.partial_cmp(&0.0).unwrap());
            assert_eq!(position_to_raw(f64::from(position)), raw);
        }
    }
}
