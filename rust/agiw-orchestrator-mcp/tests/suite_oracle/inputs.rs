#[path = "../fuzz_support/mod.rs"]
pub mod fuzz_support;
pub use fuzz_support::{soup, XorShift64Star};

// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn corpus(default_cases: usize) -> (XorShift64Star, usize) {
    let seed = std::env::var("AGIW_FUZZ_SEED").map_or(0x5EED_A61F, |s| s.parse().expect("seed"));
    let count =
        std::env::var("AGIW_FUZZ_CASES").map_or(default_cases, |s| s.parse().expect("cases"));
    (XorShift64Star::new(seed), count)
}
