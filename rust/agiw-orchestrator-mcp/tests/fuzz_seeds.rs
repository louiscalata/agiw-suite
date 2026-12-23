pub mod fuzz_support;

use fuzz_support::XorShift64Star;
use std::collections::BTreeSet;

#[test]
// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
fn consecutive_seeds_produce_distinct_streams() {
    let counts = [20261217001..=20261217010, 0..=9].map(|seeds| {
        let mut streams = BTreeSet::new();
        for seed in seeds {
            let mut rng = XorShift64Star::new(seed);
            let prefix = [rng.next_u64(), rng.next_u64()];
            assert_ne!(prefix, [0, 0], "seed {seed}");
            streams.insert(prefix);
        }
        streams.len()
    });
    assert_eq!(counts, [10, 10]);
}
