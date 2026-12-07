//! Numeric wire mapping for the SQ and SQ+ Linear Taper fader law.
//!
//! The reference anchors reproduce the raw fader codes defined by [SQ MIDI
//! Protocol Issue 5, p. 20]. Interpolation keeps the existing raw values for
//! fractional settings. A single fitted line can shift those raw codes.
//!
//! [SQ MIDI Protocol Issue 5, p. 20]: https://www.allen-heath.com/content/uploads/2023/11/SQ-MIDI-Protocol-Issue5.pdf#page=20

pub const MIN_DB: f32 = -90.0;
pub const MAX_DB: f32 = 10.0;
pub const MAX_RAW: u16 = 16383;

// AES70 represents the vendor's -∞ endpoint as -90 dB. The vendor gives
// no finite dB examples for raw 1 to 4629. Interpolating across (-90, 0)
// and (-89, 4630) reserves -90 for raw 0 and round-trips the low codes.
const ANCHORS: [(i8, u16); 60] = [
    (-90, 0),
    (-89, 4630),
    (-85, 5105),
    (-80, 5698),
    (-75, 6292),
    (-70, 6885),
    (-65, 7479),
    (-60, 8073),
    (-55, 8666),
    (-50, 9260),
    (-45, 9853),
    (-40, 10447),
    (-38, 10684),
    (-36, 10922),
    (-35, 11041),
    (-34, 11159),
    (-33, 11278),
    (-32, 11397),
    (-31, 11516),
    (-30, 11634),
    (-29, 11753),
    (-28, 11872),
    (-27, 11990),
    (-26, 12109),
    (-25, 12228),
    (-24, 12347),
    (-23, 12465),
    (-22, 12584),
    (-21, 12703),
    (-20, 12822),
    (-19, 12940),
    (-18, 13059),
    (-17, 13178),
    (-16, 13296),
    (-15, 13415),
    (-14, 13534),
    (-13, 13653),
    (-12, 13771),
    (-11, 13890),
    (-10, 14009),
    (-9, 14127),
    (-8, 14246),
    (-7, 14365),
    (-6, 14484),
    (-5, 14602),
    (-4, 14721),
    (-3, 14840),
    (-2, 14959),
    (-1, 15077),
    (0, 15196),
    (1, 15315),
    (2, 15433),
    (3, 15552),
    (4, 15671),
    (5, 15790),
    (6, 15908),
    (7, 16027),
    (8, 16146),
    (9, 16264),
    (10, 16383),
];

pub fn db_to_raw(db: f64) -> u16 {
    let db = db.clamp(f64::from(MIN_DB), f64::from(MAX_DB));
    let [(low_db, low_raw), (high_db, high_raw)] =
        interval(ANCHORS.partition_point(|&(anchor, _)| f64::from(anchor) < db));
    let fraction = (db - f64::from(low_db)) / f64::from(high_db - low_db);
    (f64::from(low_raw) + fraction * f64::from(high_raw - low_raw)).round() as u16
}

pub fn raw_to_db(raw: u16) -> f32 {
    let raw = raw.min(MAX_RAW);
    let [(low_db, low_raw), (high_db, high_raw)] =
        interval(ANCHORS.partition_point(|&(_, anchor)| anchor < raw));
    let fraction = f32::from(raw - low_raw) / f32::from(high_raw - low_raw);
    f32::from(low_db) + fraction * f32::from(high_db - low_db)
}

fn interval(upper: usize) -> [(i8, u16); 2] {
    let upper = upper.max(1);
    [ANCHORS[upper - 1], ANCHORS[upper]]
}
