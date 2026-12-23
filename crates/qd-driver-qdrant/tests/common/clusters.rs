//! `qd_test_clusters`: 600 points in five groups of 120 that a placing must keep apart, group 4 in
//! two kinds of 60, and 12 points without the Manhattan vector. The driver's tests and the engine's
//! (`crates/qd-engine/tests/visualize.rs`) make it from this file, as plain text: the engine's
//! tests have no JSON crate.

pub const NAME: &str = "qd_test_clusters";
pub const POINTS: u64 = 600;
pub const GROUP: u64 = 120;
pub const GROUPS: u64 = POINTS / GROUP;
/// On point 1, so a collection left by an older setup is made again.
pub const SETUP: &str = "clusters v1";
pub const VECTORS: &str =
    r#"{"dense":{"size":16,"distance":"Cosine"},"manhattan":{"size":16,"distance":"Manhattan"}}"#;
pub const INDEXES: &[(&str, &str)] = &[("group", "integer"), ("sub", "keyword")];
pub const WITHOUT_MANHATTAN: u64 = 12;

const DIMENSIONS: usize = 16;

pub fn group(id: u64) -> u64 {
    (id - 1) / GROUP
}

/// Group 4 alone has kinds: `a` for its first 60 points, `b` for the rest.
pub fn sub(id: u64) -> Option<&'static str> {
    (group(id) == 4).then(|| if (id - 1) % GROUP < 60 { "a" } else { "b" })
}

/// Points 50, 100, …, 600 have no `manhattan`.
pub fn has_manhattan(id: u64) -> bool {
    !id.is_multiple_of(50)
}

/// SplitMix64, so the points are the same on every machine.
struct Draw(u64);

impl Draw {
    /// In -1..1.
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

fn centre(seed: u64) -> [f64; DIMENSIONS] {
    let mut draw = Draw(seed.wrapping_mul(0xA24B_AED4_963E_E407));
    std::array::from_fn(|_| draw.next())
}

/// The group's centre, moved towards its kind's for group 4, and a little noise.
pub fn vector(id: u64) -> [f64; DIMENSIONS] {
    let mut values = centre(group(id) + 1);
    if let Some(sub) = sub(id) {
        let shift = centre(if sub == "a" { 101 } else { 102 });
        for (value, by) in values.iter_mut().zip(shift) {
            *value += 0.45 * by;
        }
    }
    let mut draw = Draw(id.wrapping_mul(0x5851_F42D_4C95_7F2D));
    for value in &mut values {
        *value += 0.12 * draw.next();
    }
    values
}

/// The point as JSON, for `PUT /collections/{name}/points`.
pub fn point(id: u64) -> String {
    let numbers: Vec<String> = vector(id)
        .iter()
        .map(|value| format!("{value:.5}"))
        .collect();
    let numbers = numbers.join(",");
    let mut vectors = format!(r#""dense":[{numbers}]"#);
    if has_manhattan(id) {
        vectors.push_str(&format!(r#","manhattan":[{numbers}]"#));
    }
    let sub = sub(id).map_or(String::new(), |sub| format!(r#","sub":"{sub}""#));
    let setup = if id == 1 {
        format!(r#","setup":"{SETUP}""#)
    } else {
        String::new()
    };
    format!(
        r#"{{"id":{id},"vector":{{{vectors}}},"payload":{{"group":{},"n":{id}{sub}{setup}}}}}"#,
        group(id)
    )
}
