use allenheath_sq::taper::{db_to_raw, raw_to_db};

#[test]
fn linear_taper_interpolates_fractional_levels_and_rounds_half_steps() {
    // Fractional settings exercise interpolation between the protocol anchors,
    // including the quietest segment and rounding in both halves of the range.
    for (db, raw) in [
        (-89.875, 579),
        (-87.625, 4793),
        (-52.25, 8993),
        (-37.875, 10699),
        (-23.25, 12436),
        (-9.375, 14083),
        (2.25, 15463),
        (8.75, 16235),
    ] {
        assert_eq!(db_to_raw(db), raw, "{db} dB");
        assert!((f64::from(raw_to_db(raw)) - db).abs() < 0.006, "{raw}");
    }
}

#[test]
fn linear_taper_reports_fractional_levels_for_arbitrary_codes() {
    for (raw, db) in [
        (1171, -89.74708),
        (4738, -88.09053),
        (8455, -56.77909),
        (10815, -36.89916),
        (12412, -23.44915),
        (14761, -3.66387),
        (15501, 2.57143),
        (16109, 7.68908),
    ] {
        assert!((raw_to_db(raw) - db).abs() < 0.00002, "{raw}");
    }
}

#[test]
fn linear_taper_round_trips_the_entire_raw_range_and_clamps_outliers() {
    assert_eq!(db_to_raw(f64::NEG_INFINITY), 0);
    assert_eq!(db_to_raw(-99.0), 0);
    assert_eq!(db_to_raw(11.0), 16383);
    assert_eq!(raw_to_db(u16::MAX), 10.0);
    assert!(raw_to_db(1) > -90.0);
    assert!(raw_to_db(4629) < -89.0);
    for raw in 0..=16383 {
        assert_eq!(db_to_raw(f64::from(raw_to_db(raw))), raw);
    }
}
