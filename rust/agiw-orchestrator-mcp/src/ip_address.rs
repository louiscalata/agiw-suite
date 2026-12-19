#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpAddress {
    V4(u32),
    V6(u128),
}

// CPython 3.13, Lib/ipaddress.py: IPv4Address._parse_octet(cls, octet_str)
fn parse_octet(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 3 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if text != "0" && text.starts_with('0') {
        return None;
    }
    let value: u32 = text.parse().expect("ASCII digits");
    (value <= 255).then_some(value)
}

// CPython 3.13, Lib/ipaddress.py: IPv4Address._ip_int_from_string(cls, ip_str)
pub fn ipv4_from_string(text: &str) -> Option<u32> {
    if text.is_empty() || text.contains('/') {
        return None;
    }
    let octets: Vec<&str> = text.split('.').collect();
    if octets.len() != 4 {
        return None;
    }
    octets.iter().try_fold(0u32, |value, octet| {
        Some((value << 8) | parse_octet(octet)?)
    })
}

// CPython 3.13, Lib/ipaddress.py: IPv6Address._parse_hextet(cls, hextet_str)
fn parse_hextet(text: &str) -> Option<u128> {
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(u128::from_str_radix(text, 16).expect("hex digits"))
}

// CPython 3.13, Lib/ipaddress.py: IPv6Address._ip_int_from_string(cls, ip_str)
fn ipv6_int_from_string(text: &str) -> Option<u128> {
    if text.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = text.split(':').map(str::to_string).collect();
    if parts.len() < 3 {
        return None;
    }
    if parts.last().expect("three parts").contains('.') {
        let ipv4 = ipv4_from_string(&parts.pop().expect("three parts"))?;
        parts.push(format!("{:x}", (ipv4 >> 16) & 0xFFFF));
        parts.push(format!("{:x}", ipv4 & 0xFFFF));
    }
    if parts.len() > 9 {
        return None;
    }
    let mut skip_index = None;
    for (index, part) in parts.iter().enumerate().take(parts.len() - 1).skip(1) {
        if part.is_empty() {
            if skip_index.is_some() {
                return None;
            }
            skip_index = Some(index);
        }
    }
    let (parts_hi, parts_lo, skipped) = match skip_index {
        Some(skip) => {
            let mut hi = skip;
            let mut lo = parts.len() - skip - 1;
            if parts[0].is_empty() {
                hi -= 1;
                if hi != 0 {
                    return None;
                }
            }
            if parts.last().expect("parts").is_empty() {
                lo -= 1;
                if lo != 0 {
                    return None;
                }
            }
            if hi + lo >= 8 {
                return None;
            }
            (hi, lo, 8 - (hi + lo))
        }
        None => {
            if parts.len() != 8 || parts[0].is_empty() || parts[7].is_empty() {
                return None;
            }
            (8, 0, 0)
        }
    };
    let mut value: u128 = 0;
    for part in &parts[..parts_hi] {
        value = (value << 16) | parse_hextet(part)?;
    }
    for _ in 0..skipped {
        value <<= 16;
    }
    for part in &parts[parts.len() - parts_lo..] {
        value = (value << 16) | parse_hextet(part)?;
    }
    Some(value)
}

// CPython 3.13, Lib/ipaddress.py: IPv6Address.__init__(self, address) with _split_scope_id(ip_str)
pub fn ipv6_from_string(text: &str) -> Option<u128> {
    if text.contains('/') {
        return None;
    }
    let address = match text.split_once('%') {
        Some((_, scope)) if scope.is_empty() || scope.contains('%') => return None,
        Some((address, _)) => address,
        None => text,
    };
    ipv6_int_from_string(address)
}

// CPython 3.13, Lib/ipaddress.py: def ip_address(address)
pub fn ip_address(text: &str) -> Option<IpAddress> {
    ipv4_from_string(text)
        .map(IpAddress::V4)
        .or_else(|| ipv6_from_string(text).map(IpAddress::V6))
}

impl IpAddress {
    // CPython 3.13, Lib/ipaddress.py: IPv4Address.is_loopback and IPv6Address.is_loopback
    pub fn is_loopback(self) -> bool {
        match self {
            IpAddress::V4(value) => value >> 24 == 127,
            IpAddress::V6(value) if value >> 32 == 0xFFFF => (value as u32) >> 24 == 127,
            IpAddress::V6(value) => value == 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_like_ipaddress() {
        assert_eq!(ip_address("127.0.0.1"), Some(IpAddress::V4(0x7f00_0001)));
        assert_eq!(ip_address("1.2.3.04"), None);
        assert_eq!(ip_address("127.1"), None);
        assert!(ip_address("::ffff:127.0.0.1").is_some_and(IpAddress::is_loopback));
        assert!(ip_address("::1%lo0").is_some_and(IpAddress::is_loopback));
        assert_eq!(ip_address("::1%"), None);
        assert!(!ip_address("::127.0.0.1").expect("valid").is_loopback());
        assert_eq!(ip_address("1::2::3"), None);
        assert_eq!(ip_address("1:2:3:4:5:6:7:8:9"), None);
    }
}
