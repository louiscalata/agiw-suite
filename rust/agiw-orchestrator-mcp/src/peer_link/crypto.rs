use super::{lower_hex, try_canonical, Error, PREFIX, PROTOCOL};
use crate::{json::Value, sha256};
use std::sync::LazyLock;

const K: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

// peer_link.py: def _hash_to_group(label) calls hashlib.sha512
fn sha512(message: &[u8]) -> [u8; 64] {
    let mut state: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];
    let mut padded = message.to_vec();
    padded.push(0x80);
    padded.resize((message.len() + 17).next_multiple_of(128) - 16, 0);
    padded.extend_from_slice(&((message.len() as u128) * 8).to_be_bytes());
    for block in padded.as_chunks::<128>().0 {
        let mut w = [0u64; 80];
        for (slot, word) in w.iter_mut().zip(block.as_chunks::<8>().0) {
            *slot = u64::from_be_bytes(*word);
        }
        for i in 16..80 {
            let x = w[i - 15];
            let y = w[i - 2];
            let s0 = x.rotate_right(1) ^ x.rotate_right(8) ^ (x >> 7);
            let s1 = y.rotate_right(19) ^ y.rotate_right(61) ^ (y >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (k, word) in K.into_iter().zip(w) {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(word);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, word) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(word);
        }
    }
    let mut output = [0; 64];
    for (slot, word) in output.as_chunks_mut::<8>().0.iter_mut().zip(state) {
        *slot = word.to_be_bytes();
    }
    output
}

// peer_link.py: def finish(self, other_hex) calls hmac.new
fn hmac<const N: usize>(key: &[u8], message: &[u8], digest: fn(&[u8]) -> [u8; N]) -> [u8; N] {
    let mut block = vec![0; 2 * N];
    if key.len() > block.len() {
        block[..N].copy_from_slice(&digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(message);
    let mut outer: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&digest(&inner));
    digest(&outer)
}

// peer_link.py: def _hex(value)
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut text = String::with_capacity(2 * bytes.len());
    for b in bytes {
        text.push(DIGITS[(b >> 4) as usize] as char);
        text.push(DIGITS[(b & 15) as usize] as char);
    }
    text
}

// peer_link.py: def finish(self, other_hex)
pub fn hmac_hex(key: &[u8], message: &[u8]) -> String {
    hex(&hmac(key, message, sha256::digest))
}

// peer_link.py: def _password_scalar(pin, inviter, joiner, invite)
fn password_scalar(pin: &str, inviter: &str, joiner: &str, invite: &str) -> Number {
    let salt = format!("{PROTOCOL} w|{inviter}|{joiner}|{invite}\0\0\0\x01");
    let mut u = hmac(pin.as_bytes(), salt.as_bytes(), sha512);
    let mut w = u;
    for _ in 1..10_000 {
        u = hmac(pin.as_bytes(), &u, sha512);
        for (slot, byte) in w.iter_mut().zip(u) {
            *slot ^= byte;
        }
    }
    Number::from_bytes(&w)
}

const LIMBS: usize = 32;
const ELEMENT_HEX: usize = LIMBS * 16;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Number([u64; LIMBS]);

const MODULUS: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF0598DA48361C55D39A69163FA8FD24CF5F",
    "83655D23DCA3AD961C62F356208552BB9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
    "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF6955817183995497CEA956AE515D2261898FA0510",
    "15728E5A8AACAA68FFFFFFFFFFFFFFFF",
);
static P: LazyLock<Number> = LazyLock::new(|| Number::from_hex(MODULUS));
static Q: LazyLock<Number> = LazyLock::new(|| {
    let mut q = *P;
    let mut carry = 0;
    for word in q.0.iter_mut().rev() {
        let next = *word << 63;
        *word = (*word >> 1) | carry;
        carry = next;
    }
    q
});
static R: LazyLock<Number> = LazyLock::new(|| Number::ZERO.subtract(&P).0);
static R2: LazyLock<Number> = LazyLock::new(|| (0..LIMBS * 64).fold(*R, |v, _| v.shift_in(0)));
static M: LazyLock<Number> = LazyLock::new(|| hash_to_group(b"agiw-peer/2 SPAKE2 M"));
static N: LazyLock<Number> = LazyLock::new(|| hash_to_group(b"agiw-peer/2 SPAKE2 N"));

impl Number {
    const ZERO: Self = Self([0; LIMBS]);
    const ONE: Self = Self::small(1);

    // peer_link.py: def _in_group(value)
    const fn small(n: u64) -> Self {
        let mut value = Self::ZERO;
        value.0[0] = n;
        value
    }

    // peer_link.py: def _element(text)
    fn from_hex(text: &str) -> Self {
        assert_eq!(text.len(), ELEMENT_HEX);
        let mut number = Self::ZERO;
        for (slot, chunk) in number.0.iter_mut().zip(text.as_bytes().rchunks_exact(16)) {
            *slot = u64::from_str_radix(std::str::from_utf8(chunk).expect("ASCII"), 16)
                .expect("hex digits");
        }
        number
    }

    // peer_link.py: def _password_scalar(pin, inviter, joiner, invite)
    fn from_bytes(bytes: &[u8]) -> Self {
        assert!(bytes.len() <= 8 * LIMBS && bytes.len().is_multiple_of(8));
        let mut number = Self::ZERO;
        for (slot, chunk) in number.0.iter_mut().zip(bytes.rchunks_exact(8)) {
            *slot = u64::from_be_bytes(chunk.try_into().expect("64 bits"));
        }
        number
    }

    // peer_link.py: def finish(self, other_hex)
    fn bytes(&self) -> [u8; 8 * LIMBS] {
        let mut bytes = [0; 8 * LIMBS];
        for (slot, word) in bytes.rchunks_exact_mut(8).zip(self.0) {
            slot.copy_from_slice(&word.to_be_bytes());
        }
        bytes
    }

    // peer_link.py: def _hex(value)
    fn hex(&self) -> String {
        hex(&self.bytes())
    }

    // peer_link.py: def _in_group(value)
    fn subtract(&self, rhs: &Self) -> (Self, u64) {
        let mut borrow = 0;
        let mut difference = Self::ZERO;
        for (i, word) in difference.0.iter_mut().enumerate() {
            let (v, a) = self.0[i].overflowing_sub(rhs.0[i]);
            let (v, b) = v.overflowing_sub(borrow);
            *word = v;
            borrow = u64::from(a | b);
        }
        (difference, borrow)
    }

    // peer_link.py: def _in_group(value)
    fn select(&self, alternative: &Self, choose: u64) -> Self {
        let mask = choose.wrapping_neg();
        Self(std::array::from_fn(|i| {
            (self.0[i] & !mask) | (alternative.0[i] & mask)
        }))
    }

    // peer_link.py: def _in_group(value)
    fn reduce(&self, high: u64) -> Self {
        let (difference, borrow) = self.subtract(&P);
        self.select(&difference, high | (1 - borrow))
    }

    // peer_link.py: def _hash_to_group(label)
    fn shift_in(mut self, mut bit: u64) -> Self {
        for word in &mut self.0 {
            let next = *word >> 63;
            *word = (*word << 1) | bit;
            bit = next;
        }
        self.reduce(bit)
    }

    // peer_link.py: def _in_group(value) uses pow(value, Q, P)
    fn add_multiple(words: &mut [u64], factor: u64, value: &Self) -> u64 {
        let mut carry = 0;
        for (word, limb) in words.iter_mut().zip(value.0) {
            let sum = u128::from(factor) * u128::from(limb) + u128::from(*word) + carry;
            *word = sum as u64;
            carry = sum >> 64;
        }
        carry as u64
    }

    // peer_link.py: def _in_group(value) uses pow(value, Q, P)
    fn montgomery_mul(&self, rhs: &Self) -> Self {
        let mut product = [0; 2 * LIMBS];
        for (i, factor) in self.0.iter().enumerate() {
            product[i + LIMBS] = Self::add_multiple(&mut product[i..], *factor, rhs);
        }
        let mut high = 0u128;
        let modulus = &*P;
        debug_assert_eq!(modulus.0[0], u64::MAX);
        for i in 0..LIMBS {
            let factor = product[i];
            let carry = Self::add_multiple(&mut product[i..], factor, modulus);
            let sum = u128::from(product[i + LIMBS]) + u128::from(carry) + high;
            product[i + LIMBS] = sum as u64;
            high = sum >> 64;
        }
        Self(product[LIMBS..].try_into().expect("high limbs")).reduce(high as u64)
    }

    // peer_link.py: def __init__(self, role, pin, inviter, joiner, invite)
    fn mul(&self, rhs: &Self) -> Self {
        self.montgomery_mul(rhs).montgomery_mul(&R2)
    }

    // peer_link.py: def _in_group(value)
    fn pow(&self, exponent: &Self) -> Self {
        let base = self.montgomery_mul(&R2);
        let mut result = *R;
        for word in exponent.0.iter().rev() {
            for bit in (0..64).rev() {
                let square = result.montgomery_mul(&result);
                result = square.select(&square.montgomery_mul(&base), (word >> bit) & 1);
            }
        }
        result.montgomery_mul(&Self::ONE)
    }

    // peer_link.py: def _in_group(value)
    fn in_group(&self) -> bool {
        self != &Self::ZERO
            && self != &Self::ONE
            && self.subtract(&P.subtract(&Self::ONE).0).1 == 1
            && self.pow(&Q) == Self::ONE
    }

    // peer_link.py: def __init__(self, role, pin, inviter, joiner, invite)
    fn secret() -> Result<Self, Error> {
        loop {
            let mut bytes = super::random_bytes::<{ 8 * LIMBS }>()?;
            bytes[0] &= 0x7f;
            let value = Self::from_bytes(&bytes);
            if value != Self::ZERO && value.subtract(&Q).1 == 1 {
                return Ok(value);
            }
        }
    }
}

// peer_link.py: def _hash_to_group(label)
fn hash_to_group(label: &[u8]) -> Number {
    let mut stream = Vec::with_capacity(320);
    for i in 0u32..5 {
        stream.extend_from_slice(&sha512(&[label, &i.to_be_bytes()].concat()));
    }
    let mut v = Number::ZERO;
    for byte in &stream[..288] {
        for bit in (0..8).rev() {
            v = v.shift_in(u64::from((byte >> bit) & 1));
        }
    }
    v.mul(&v)
}

// peer_link.py: def _element(text)
fn element(text: &Value) -> Result<Number, Error> {
    let Some(text) = text.as_str() else {
        return Err(Error::value("bad group element"));
    };
    if !lower_hex(text, ELEMENT_HEX) {
        return Err(Error::value("bad group element"));
    }
    let value = Number::from_hex(text);
    if !value.in_group() {
        return Err(Error::value("element outside the group"));
    }
    Ok(value)
}

// peer_link.py: def _lp(*parts)
fn lp(parts: &[&[u8]]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(
            &u32::try_from(part.len())
                .map_err(|_| Error::new("OVERFLOWERROR", "int too big to convert"))?
                .to_be_bytes(),
        );
        out.extend_from_slice(part);
    }
    Ok(out)
}

#[derive(Clone)]
// peer_link.py: class Spake
pub struct Spake {
    pub public: String,
    is_joiner: bool,
    inviter: Value,
    joiner: Value,
    invite: String,
    w: Number,
    secret: Number,
}

#[derive(Clone)]
pub struct Keys {
    pub link: [u8; 32],
    pub inviter_confirm: String,
    pub joiner_confirm: String,
    pub finish_ack: String,
}

// peer_link.py: def finish(self, other_hex)
fn info(peer: &Value) -> Result<Vec<u8>, Error> {
    let mut fields = Vec::new();
    for key in ["node", "name", "host"] {
        fields.push((key, super::required(peer, key)?.clone()));
    }
    try_canonical(&Value::object(fields))
}

impl Spake {
    // peer_link.py: def __init__(self, role, pin, inviter, joiner, invite)
    pub fn new(
        role: &str,
        pin: &str,
        inviter: &Value,
        joiner: &Value,
        invite: &str,
    ) -> Result<Self, Error> {
        let is_joiner = role == "joiner";
        let w = password_scalar(
            pin,
            &crate::mem_guard_common::py_str(Some(super::required(inviter, "node")?)),
            &crate::mem_guard_common::py_str(Some(super::required(joiner, "node")?)),
            invite,
        );
        let secret = Number::secret()?;
        let blind = if is_joiner { &M } else { &N };
        let public = Number::small(4).pow(&secret).mul(&blind.pow(&w)).hex();
        Ok(Self {
            public,
            is_joiner,
            inviter: inviter.clone(),
            joiner: joiner.clone(),
            invite: invite.to_owned(),
            w,
            secret,
        })
    }

    // peer_link.py: def finish(self, other_hex)
    pub fn finish(&self, other_hex: &Value) -> Result<Keys, Error> {
        let other = element(other_hex)?;
        let unblind = if self.is_joiner { &N } else { &M };
        let inverse = unblind.pow(&Q.subtract(&self.w).0);
        let k = other.mul(&inverse).pow(&self.secret);
        let other_hex = other.hex();
        let (x, y) = if self.is_joiner {
            (&self.public, &other_hex)
        } else {
            (&other_hex, &self.public)
        };
        let transcript = lp(&[
            PROTOCOL.as_bytes(),
            self.invite.as_bytes(),
            &info(&self.joiner)?,
            &info(&self.inviter)?,
            x.as_bytes(),
            y.as_bytes(),
            k.hex().as_bytes(),
            &self.w.bytes(),
        ])?;
        let digest = sha512(&transcript);
        let (ke, ka) = digest.split_at(32);
        let inviter = hmac(ka, b"ConfirmationKeys inviter", sha256::digest);
        let joiner = hmac(ka, b"ConfirmationKeys joiner", sha256::digest);
        Ok(Keys {
            link: hmac(ke, b"agiw-peer link key", sha256::digest),
            inviter_confirm: hmac_hex(&inviter, &transcript),
            joiner_confirm: hmac_hex(&joiner, &transcript),
            finish_ack: hmac_hex(&inviter, &[&b"pinned\n"[..], &transcript].concat()),
        })
    }
}

// peer_link.py: class Subkeys
pub struct Subkeys {
    pub request: [u8; 32],
    pub reply: [u8; 32],
}

impl Subkeys {
    // peer_link.py: def __init__(self, link)
    pub fn new(link: &[u8]) -> Self {
        Self {
            request: hmac(link, b"agiw-peer request", sha256::digest),
            reply: hmac(link, b"agiw-peer reply", sha256::digest),
        }
    }
}

// peer_link.py: def control_token_id(token)
pub fn control_token_id(token: &str) -> String {
    sha256::hexdigest(format!("agiw-control token id\n{token}").as_bytes())
}

// peer_link.py: def control_server_proof(token, nc, ns)
pub fn control_server_proof(token: &str, nc: &str, ns: &str) -> String {
    hmac_hex(
        token.as_bytes(),
        format!("agiw-control server\n{nc}\n{ns}").as_bytes(),
    )
}

// peer_link.py: def control_client_proof(token, ns, nc, method, path, body)
pub fn control_client_proof(
    token: &str,
    ns: &str,
    nc: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> String {
    let digest = sha256::hexdigest(body);
    let text = format!("agiw-control client\n{ns}\n{nc}\n{method}\n{path}\n{digest}");
    hmac_hex(token.as_bytes(), text.as_bytes())
}

pub(super) fn status_request(
    client: &str,
    server: &str,
    ts: &str,
    nonce: &str,
    local: std::net::SocketAddr,
) -> String {
    let destination = std::net::SocketAddr::new(local.ip().to_canonical(), local.port());
    format!("GET\n{PREFIX}/status\n{client}\n{server}\n{ts}\n{nonce}\n{destination}")
}

// peer_link.py: def _reply_header(nonce, server, client)
pub fn reply_header(nonce: &str, server: &str, client: &str) -> Vec<u8> {
    format!("200\n{PREFIX}/status\n{server}\n{client}\n{nonce}\n").into_bytes()
}
