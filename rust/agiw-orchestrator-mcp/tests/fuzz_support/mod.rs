use std::sync::OnceLock;

#[allow(dead_code, reason = "Some test binaries only use the fixed generator")]
// CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
pub fn sweep_seed() -> Option<u64> {
    static SEED: OnceLock<Option<u64>> = OnceLock::new();
    *SEED.get_or_init(|| {
        std::env::var_os("AGIW_FUZZ_SEED").map(|seed| {
            seed.to_str()
                .and_then(|text| text.parse().ok())
                .expect("AGIW_FUZZ_SEED must be a u64")
        })
    })
}

pub struct XorShift64Star {
    state: u64,
}

impl XorShift64Star {
    // CPython 3.13, Lib/random.py: def seed(self, a=None, version=2)
    pub fn new(seed: u64) -> XorShift64Star {
        let z = (seed ^ (seed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let splitmix64 = z ^ (z >> 31);
        XorShift64Star {
            state: splitmix64.max(1),
        }
    }

    // Sebastiano Vigna, An experimental exploration of Marsaglia's xorshift generators, scrambled (2016): uint64_t next(void)
    pub fn next_u64(&mut self) -> u64 {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        self.state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    // Daniel Lemire, Fast Random Integer Generation in an Interval (2019): uint64_t bounded(uint64_t range)
    pub fn below(&mut self, bound: usize) -> usize {
        ((u128::from(self.next_u64()) * bound as u128) >> 64) as usize
    }

    // CPython 3.13, Lib/random.py: def choice(self, seq)
    pub fn choice<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

pub const PIECES: &[&str] = &[
    "a",
    "Z",
    "x",
    "X",
    "0",
    "9",
    " ",
    "\t",
    "\n",
    "\r\n",
    "\r",
    "\u{b}",
    "\u{c}",
    "\u{1c}",
    "\u{85}",
    "\u{a0}",
    "\u{2028}",
    "\u{feff}",
    "\u{e9}",
    "\u{17f}",
    "\u{212a}",
    "\u{131}",
    "\u{130}",
    "\u{663}",
    "\u{ff19}",
    "\u{1F600}",
    "_",
    "-",
    "=",
    ":",
    "'",
    "\"",
    "{",
    "}",
    "[",
    "]",
    ",",
    ".",
    "/",
    "+",
    "~",
    "<",
    ">",
    "sk-",
    "sk-proj-",
    "ghp_",
    "github_pat_",
    "AKIA",
    "ASIA",
    "xoxb-",
    "xapp-",
    "-----BEGIN ",
    "RSA ",
    "PRIVATE KEY",
    "-----",
    "Bearer ",
    "bearer\t",
    "AIza",
    "api_key",
    "api-Key",
    "secret",
    "token",
    "TOKEN",
    "password",
    "passwd",
    "auth",
    "credential",
    "private_key",
    "abcdefghijklmnop",
    "ABCDEFGHIJKLMNOP",
    "0123456789",
    "xxxxxxxxxxxxxxxx",
    "INFO",
    "warning",
    "WARN",
    "Error",
    "debug",
    "2024-01-01T10:00",
    "2024-01-01 10:00",
    "Jan  3 10:00:00",
    "sep 12 23:59:59",
    "<13>",
    "<1>12 ",
    "[",
    "{\"level\":1}",
    "{\"ts\":",
    "Traceback (most recent call last):",
    "  File \"",
    "notion.so",
    "LINEAR.APP",
    ".env",
    "granola",
    "null",
    "true",
    "false",
    "NaN",
    "Infinity",
    "-Infinity",
    "1e400",
    "-0",
    "0.5",
    "1E-7",
    "12345678901234567890",
    "\\",
    "\\n",
    "\\u00e9",
    "\\ud83d\\ude00",
    "\\/",
    "\u{1}",
];

// agiw-orchestrator-mcp, tests/fuzz_support/mod.rs: token soup over PIECES
pub fn soup(rng: &mut XorShift64Star, max_pieces: usize) -> String {
    let count = rng.below(max_pieces + 1);
    (0..count).map(|_| *rng.choice(PIECES)).collect()
}
